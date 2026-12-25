use mysql::{
    params,
    prelude::Queryable,
    Pool,
    TxOpts,
};

use super::random_hex;

const DUPLICATE_ENTRY: u16 = 1062;
const DEADLOCK: u16 = 1213;

/// A verified way to log in.
#[derive(Debug, Clone, PartialEq)]
pub enum Login
{
    /// A lowercase wallet address.
    Wallet(String),
    /// Google's permanent account ID.
    Google(String),
}

impl Login
{
    /// The `ACCOUNTS` column and value of this login.
    fn parts(&self) -> (&'static str, &str)
    {
        match self {
            Login::Wallet(address) => ("wallet", address),
            Login::Google(id) => ("google_id", id),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum LinkOutcome
{
    /// The player ID to use from now on.
    Linked(String),
    /// A login belongs to another full account, or the account already has a different one.
    Conflict,
    /// The current account no longer exists.
    NoAccount,
}

struct Account
{
    uid: String,
    wallet: Option<String>,
    google_id: Option<String>,
}

pub fn ensure_table(pool: &Pool) -> mysql::Result<()>
{
    pool.get_conn()?.query_drop(
        "CREATE TABLE IF NOT EXISTS ACCOUNTS (
            uid CHAR(32) PRIMARY KEY,
            wallet CHAR(42) NULL UNIQUE,
            google_id VARCHAR(255) CHARACTER SET ascii COLLATE ascii_bin NULL UNIQUE,
            created_at DATETIME NOT NULL
        )",
    )
}

/// Returns the player ID for a login, creating the account on first use.
pub fn log_in(pool: &Pool, login: &Login) -> mysql::Result<String>
{
    let (column, id) = login.parts();
    let mut conn = pool.get_conn()?;
    // The update changes nothing, so simultaneous first logins share one account.
    conn.exec_drop(
        format!(
            "INSERT INTO ACCOUNTS (uid, {column}, created_at) VALUES (:uid, :id, UTC_TIMESTAMP())
             ON DUPLICATE KEY UPDATE {column} = {column}"
        ),
        params! { "uid" => random_hex::<16>(), "id" => id },
    )?;
    let uid = conn.exec_first(
        format!("SELECT uid FROM ACCOUNTS WHERE {column} = :id"),
        params! { "id" => id },
    )?;
    Ok(uid.expect("The account was just inserted."))
}

/// Adds a login to an existing account. See the linking table in the design document.
pub fn link(pool: &Pool, current: &str, login: &Login) -> mysql::Result<LinkOutcome>
{
    let mut attempts = 0;
    loop {
        attempts += 1;
        match try_link(pool, current, login) {
            // Another link changed the same rows first. Look again at what it left behind.
            Err(mysql::Error::MySqlError(e))
                if attempts < 5 && (e.code == DUPLICATE_ENTRY || e.code == DEADLOCK) => {}
            result => return result,
        }
    }
}

fn try_link(pool: &Pool, current: &str, login: &Login) -> mysql::Result<LinkOutcome>
{
    let (column, id) = login.parts();
    let mut tx = pool.start_transaction(TxOpts::default())?;
    let accounts: Vec<Account> = tx.exec_map(
        format!(
            "SELECT uid, wallet, google_id FROM ACCOUNTS WHERE uid = :uid OR {column} = :id
             FOR UPDATE"
        ),
        params! { "uid" => current, "id" => id },
        |(uid, wallet, google_id)| Account {
            uid,
            wallet,
            google_id,
        },
    )?;
    let (mine, others): (Vec<_>, Vec<_>) = accounts
        .into_iter()
        .partition(|account| account.uid == current);

    let Some(mine) = mine.into_iter().next() else {
        return Ok(LinkOutcome::NoAccount);
    };
    let existing = match login {
        Login::Wallet(_) => &mine.wallet,
        Login::Google(_) => &mine.google_id,
    };
    if let Some(existing) = existing {
        return Ok(if existing == id {
            LinkOutcome::Linked(mine.uid)
        } else {
            LinkOutcome::Conflict
        });
    }

    let Some(other) = others.into_iter().next() else {
        tx.exec_drop(
            format!("UPDATE ACCOUNTS SET {column} = :id WHERE uid = :uid"),
            params! { "id" => id, "uid" => &mine.uid },
        )?;
        tx.commit()?;
        return Ok(LinkOutcome::Linked(mine.uid));
    };
    if other.wallet.is_some() && other.google_id.is_some() {
        return Ok(LinkOutcome::Conflict);
    }

    // One account has only a wallet and the other only Google. Locking the rows, or the gaps
    // where they would be, stops either player from registering a name until this is done.
    let registered: Vec<String> = tx.exec(
        "SELECT id FROM USERS WHERE id IN (:mine, :other) FOR UPDATE",
        params! { "mine" => &mine.uid, "other" => &other.uid },
    )?;
    let has_name = |account: &Account| registered.contains(&account.uid);
    let keep_mine = match (has_name(&mine), has_name(&other)) {
        // Each has a name and ELO of its own, and one would be lost.
        (true, true) => return Ok(LinkOutcome::Conflict),
        (false, false) => mine.wallet.is_some(),
        (mine_has_name, _) => mine_has_name,
    };
    let (keep, remove) = if keep_mine { (mine, other) } else { (other, mine) };

    tx.exec_drop(
        "DELETE FROM ACCOUNTS WHERE uid = :uid",
        params! { "uid" => &remove.uid },
    )?;
    tx.exec_drop(
        "DELETE FROM SESSIONS WHERE uid = :uid",
        params! { "uid" => &remove.uid },
    )?;
    tx.exec_drop(
        "UPDATE ACCOUNTS SET wallet = :wallet, google_id = :google_id WHERE uid = :uid",
        params! {
            "wallet" => keep.wallet.or(remove.wallet),
            "google_id" => keep.google_id.or(remove.google_id),
            "uid" => &keep.uid,
        },
    )?;
    tx.commit()?;
    Ok(LinkOutcome::Linked(keep.uid))
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::session::{
            create_session,
            find_session,
        },
        connection::apis::{
            tests::test_pool,
            DatabaseContext,
        },
    };
    use LinkOutcome::*;

    fn wallet() -> Login
    {
        Login::Wallet(format!("0x{}", random_hex::<20>()))
    }

    fn google() -> Login
    {
        Login::Google(random_hex::<10>())
    }

    /// Creates an account that has both logins.
    fn full(pool: &Pool, wallet: &Login, google: &Login) -> String
    {
        let uid = log_in(pool, wallet).unwrap();
        assert_eq!(link(pool, &uid, google).unwrap(), Linked(uid.clone()));
        uid
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn each_login_keeps_one_account()
    {
        let pool = test_pool();
        for login in [wallet(), google()] {
            assert_eq!(log_in(&pool, &login).unwrap(), log_in(&pool, &login).unwrap());
        }
        assert_ne!(log_in(&pool, &google()).unwrap(), log_in(&pool, &google()).unwrap());
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn an_unused_login_is_added_to_the_current_account()
    {
        let pool = test_pool();
        for (first, second) in [(wallet(), google()), (google(), wallet())] {
            let uid = log_in(&pool, &first).unwrap();
            assert_eq!(link(&pool, &uid, &second).unwrap(), Linked(uid.clone()));
            assert_eq!(log_in(&pool, &second).unwrap(), uid);
            // Linking it again changes nothing.
            assert_eq!(link(&pool, &uid, &second).unwrap(), Linked(uid));
        }
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn the_wallet_account_survives_with_its_name()
    {
        let pool = test_pool();
        for current_is_google in [true, false] {
            let (wallet, google) = (wallet(), google());
            let wallet_uid = log_in(&pool, &wallet).unwrap();
            let google_uid = log_in(&pool, &google).unwrap();
            let name = random_hex::<6>();
            assert!(DatabaseContext::register_name(&pool, &wallet_uid, &name).unwrap());
            let google_session = create_session(&pool, &google_uid, 60).unwrap();

            let outcome = if current_is_google {
                link(&pool, &google_uid, &wallet)
            } else {
                link(&pool, &wallet_uid, &google)
            };
            assert_eq!(outcome.unwrap(), Linked(wallet_uid.clone()));
            assert_eq!(log_in(&pool, &google).unwrap(), wallet_uid);
            assert_eq!(log_in(&pool, &wallet).unwrap(), wallet_uid);
            assert_eq!(find_session(&pool, &google_session).unwrap(), None);
            assert_eq!(link(&pool, &google_uid, &wallet).unwrap(), NoAccount);

            let kept: Option<String> = pool
                .get_conn()
                .unwrap()
                .exec_first("SELECT name FROM USERS WHERE id = ?", (&wallet_uid,))
                .unwrap();
            assert_eq!(kept, Some(name));
        }
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn conflicting_logins_are_refused()
    {
        let pool = test_pool();
        let (taken_wallet, taken_google) = (wallet(), google());
        full(&pool, &taken_wallet, &taken_google);

        let google_only = log_in(&pool, &google()).unwrap();
        assert_eq!(link(&pool, &google_only, &taken_wallet).unwrap(), Conflict);
        let wallet_only = log_in(&pool, &wallet()).unwrap();
        assert_eq!(link(&pool, &wallet_only, &taken_google).unwrap(), Conflict);

        // An account cannot have two wallets or two Google logins.
        assert_eq!(link(&pool, &wallet_only, &wallet()).unwrap(), Conflict);
        assert_eq!(link(&pool, &google_only, &google()).unwrap(), Conflict);
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn simultaneous_links_leave_one_owner()
    {
        let pool = test_pool();
        for _ in 0..10 {
            let google = google();
            let uids: Vec<String> = (0..4).map(|_| log_in(&pool, &wallet()).unwrap()).collect();
            let outcomes: Vec<LinkOutcome> = std::thread::scope(|scope| {
                let threads: Vec<_> = uids
                    .iter()
                    .map(|uid| scope.spawn(|| link(&pool, uid, &google).unwrap()))
                    .collect();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            let linked = outcomes.iter().filter(|o| matches!(o, Linked(_))).count();
            assert_eq!(linked, 1, "{outcomes:?}");
        }
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn the_registered_account_survives_and_two_conflict()
    {
        let pool = test_pool();
        let register =
            |uid: &str| assert!(DatabaseContext::register_name(&pool, uid, &random_hex::<6>()).unwrap());

        for current_is_google in [true, false] {
            for (wallet_named, google_named) in [(false, false), (true, false), (false, true), (true, true)] {
                let (wallet, google) = (wallet(), google());
                let wallet_uid = log_in(&pool, &wallet).unwrap();
                let google_uid = log_in(&pool, &google).unwrap();
                if wallet_named {
                    register(&wallet_uid);
                }
                if google_named {
                    register(&google_uid);
                }

                let outcome = if current_is_google {
                    link(&pool, &google_uid, &wallet)
                } else {
                    link(&pool, &wallet_uid, &google)
                }
                .unwrap();

                if wallet_named && google_named {
                    assert_eq!(outcome, Conflict);
                    assert_eq!(log_in(&pool, &wallet).unwrap(), wallet_uid);
                    assert_eq!(log_in(&pool, &google).unwrap(), google_uid);
                } else {
                    let kept = if google_named { &google_uid } else { &wallet_uid };
                    assert_eq!(outcome, Linked(kept.clone()));
                    assert_eq!(log_in(&pool, &wallet).unwrap(), *kept);
                    assert_eq!(log_in(&pool, &google).unwrap(), *kept);
                }
            }
        }
    }
}
