use crate::{
    auth::{
        account,
        optional_setting,
        session,
    },
    env,
    error,
    game::entity::components::entity_identity::TankCategories,
    utils::config::PRODUCTION,
};
use futures_util::{
    StreamExt,
    TryStreamExt,
};
use mysql::{
    params,
    prelude::Queryable,
    Pool,
    PooledConn,
};
use skillratings::glicko2::Glicko2Rating;
use std::{
    cell::LazyCell,
    collections::HashMap,
    net::IpAddr,
    sync::LazyLock,
    time::Instant,
};
use strum::EnumCount;
use tokio::sync::OnceCell;

/// Wraps around `reqwest::get` and logs to the console any errors.
pub async fn safe_get(url: String) -> Result<String, Box<dyn std::error::Error>>
{
    Ok(reqwest::get(url).await?.text().await?)
}

/// DATABASE API ///
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UserData
{
    pub id: String,
    pub name: String,
    pub elo: [Glicko2Rating; TankCategories::COUNT - 1],
}

#[derive(Default, Clone, serde::Serialize)]
pub struct LeaderboardEntry
{
    pub name: String,
    pub elo: f64,
}

pub struct DatabaseContext
{
    pub pool: Pool,
    /// The top 10 ELO players per category.
    pub leaderboard: [[LeaderboardEntry; 10]; TankCategories::COUNT - 1 + 1],
}

/// MySQL's error code for a violated unique index.
const DUPLICATE_ENTRY: u16 = 1062;

/// Adds a unique index on player names if the table does not have one yet.
fn ensure_unique_names(conn: &mut PooledConn) -> mysql::Result<()>
{
    let exists: Option<u8> = conn.query_first(
        "SELECT 1 FROM information_schema.statistics
         WHERE table_schema = DATABASE() AND table_name = 'USERS' AND index_name = 'unique_name'
         LIMIT 1",
    )?;
    if exists.is_none() {
        conn.query_drop("ALTER TABLE USERS ADD UNIQUE INDEX unique_name (name)")?;
    }
    Ok(())
}

/// Builds the database address from the contents of `tokens.txt`.
/// Production needs its own user, so a leaked password does not open the whole MySQL server.
fn database_url(settings: &str, production: bool) -> Result<String, &'static str>
{
    let address = optional_setting(settings, "MYSQL_IP").ok_or("Set MYSQL_IP in tokens.txt.")?;
    let password =
        optional_setting(settings, "MYSQL_PASSWORD").ok_or("Set MYSQL_PASSWORD in tokens.txt.")?;
    let user = optional_setting(settings, "MYSQL_USER").unwrap_or("root".to_string());
    if production && user == "root" {
        return Err("Set MYSQL_USER in tokens.txt to a MySQL user other than root.");
    }

    let database = if production {
        "tankwager_prod"
    } else {
        "tankwager_dev"
    };
    Ok(format!("mysql://{user}:{password}@{address}/{database}"))
}

impl DatabaseContext
{
    pub fn new() -> Self
    {
        let settings = std::fs::read_to_string("tokens.txt").expect("Unable to read tokens.txt.");
        let url = database_url(&settings, PRODUCTION).unwrap_or_else(|e| panic!("{e}"));
        Self::from_url(&url)
    }

    /// Connects to a database and creates the tables it needs.
    pub fn from_url(url: &str) -> Self
    {
        let pool = Pool::new(url).expect("Could not initialise database connection.");

        let mut conn = pool
            .get_conn()
            .expect("Could not get connection from pool.");

        conn.query_drop(
            r"CREATE TABLE IF NOT EXISTS USERS (
                id VARCHAR(255) PRIMARY KEY,
                name VARCHAR(18),
                elo TEXT
            )",
        )
        .expect("Could not ensure the USERS table exists.");
        ensure_unique_names(&mut conn).expect("Could not make player names unique.");
        account::ensure_table(&pool).expect("Could not ensure the ACCOUNTS table exists.");
        session::ensure_table(&pool).expect("Could not ensure the SESSIONS table exists.");

        DatabaseContext {
            pool,
            leaderboard: Default::default(),
        }
    }

    pub fn ping(&self) -> Result<(), mysql::Error>
    {
        let mut conn: PooledConn = self.pool.get_conn()?;
        conn.query_drop("SELECT 1;")
    }

    /// Sets a player's name, creating the player on first registration. Keeps existing ELO.
    /// Returns `false` if another player has the name.
    pub fn register_name(pool: &Pool, id: &str, name: &str) -> mysql::Result<bool>
    {
        let mut conn = pool.get_conn()?;
        let exists: Option<u8> = conn.exec_first(
            "SELECT 1 FROM USERS WHERE id = :id",
            params! { "id" => id },
        )?;

        let result = if exists.is_some() {
            conn.exec_drop(
                "UPDATE USERS SET name = :name WHERE id = :id",
                params! { "id" => id, "name" => name },
            )
        } else {
            let elo = [Glicko2Rating::default(); TankCategories::COUNT - 1];
            conn.exec_drop(
                "INSERT INTO USERS (id, name, elo) VALUES (:id, :name, :elo)",
                params! {
                    "id" => id,
                    "name" => name,
                    "elo" => serde_json::to_string(&elo).expect("ELO is always serialisable."),
                },
            )
        };

        match result {
            Ok(()) => Ok(true),
            Err(mysql::Error::MySqlError(e)) if e.code == DUPLICATE_ENTRY => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Saves a player's ELO after a match. Leaves the name alone, as it may have changed.
    pub fn save_elo(&self, user_data: &UserData) -> Result<(), Box<dyn std::error::Error>>
    {
        self.pool.get_conn()?.exec_drop(
            "UPDATE USERS SET elo = :elo WHERE id = :id",
            params! {
                "id" => &user_data.id,
                "elo" => serde_json::to_string(&user_data.elo)?,
            },
        )?;
        Ok(())
    }

    pub fn read_user_by_id(
        &self,
        id: &String,
    ) -> Result<Option<UserData>, Box<dyn std::error::Error>>
    {
        // dbg!("read started!");
        // let time = Instant::now();

        let mut conn = self.pool.get_conn()?;
        let result: Option<(String, String)> = conn.exec_first(
            r"SELECT elo, name FROM USERS WHERE id = :id",
            params! {
                "id" => id,
            },
        )?;

        // println!("Read time: {:?}", time.elapsed());

        if let Some((elo_json, name)) = result {
            let elo: [Glicko2Rating; TankCategories::COUNT - 1] = serde_json::from_str(&elo_json)?;
            Ok(Some(UserData {
                id: id.clone(),
                elo,
                name,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn read_user_by_name(
        &self,
        name: &String,
    ) -> Result<Option<UserData>, Box<dyn std::error::Error>>
    {
        // dbg!("read started!");
        // let time = Instant::now();

        let mut conn = self.pool.get_conn()?;
        let result: Option<(String, String)> = conn.exec_first(
            r"SELECT elo, id FROM USERS WHERE name = :name",
            params! {
                "name" => name,
            },
        )?;

        // println!("Read time: {:?}", time.elapsed());

        if let Some((elo_json, id)) = result {
            let elo: [Glicko2Rating; TankCategories::COUNT - 1] = serde_json::from_str(&elo_json)?;
            Ok(Some(UserData {
                id,
                elo,
                name: name.clone(),
            }))
        } else {
            Ok(None)
        }
    }

    pub fn read_all_users(&self) -> Result<Vec<UserData>, Box<dyn std::error::Error>>
    {
        // dbg!("read started!");
        // let time = Instant::now();

        let mut conn = self.pool.get_conn()?;
        let result: Vec<(String, String, String)> = conn
            .query_map(r"SELECT id, name, elo FROM USERS", |(id, name, elo)| {
                (id, name, elo)
            })?;

        // println!("Read time: {:?}", time.elapsed());

        let mut users = Vec::new();
        for (id, name, elo_json) in result {
            let elo: [Glicko2Rating; TankCategories::COUNT - 1] = serde_json::from_str(&elo_json)?;
            users.push(UserData { id, elo, name });
        }

        Ok(users)
    }

    pub fn delete_user(&self, id: &String) -> Result<(), Box<dyn std::error::Error>>
    {
        // dbg!("delete started!");
        let time = Instant::now();

        let mut conn = self.pool.get_conn()?;
        conn.exec_drop(
            r"DELETE FROM USERS WHERE id = :id",
            params! {
                "id" => id,
            },
        )?;

        // println!("Delete time: {:?}", time.elapsed());

        Ok(())
    }

    pub fn drop_database(&self)
    {
        if PRODUCTION {
            panic!("you dont wanna do this");
        }

        let mut conn: PooledConn = self.pool.get_conn().unwrap();
        conn.query_drop("DROP TABLE USERS").unwrap();
    }
}

/// PROXY DETECTOR API ///
pub struct ProxyDetector
{
    /// A hashmap caching all known IPs with their blacklist status.
    pub ip_map: HashMap<IpAddr, bool>,
}

impl ProxyDetector
{
    pub fn new() -> Self
    {
        ProxyDetector {
            ip_map: HashMap::new(),
        }
    }

    pub async fn check_proxy(&mut self, ip: IpAddr) -> Result<bool, Box<dyn std::error::Error>>
    {
        if let Some(is_proxy) = self.ip_map.get(&ip) {
            return Ok(*is_proxy);
        }

        let url = format!(
            "http://proxycheck.io/v2/{}?key={}&vpn=1",
            ip,
            env!("PROXY_API_KEY")
        );
        let request = safe_get(url).await?;
        let json: Result<serde_json::Value, serde_json::Error> = serde_json::from_str(&request);

        if let Err(e) = json {
            error!("Failed to parse JSON for IP: {}", ip);
            error!("{}", e);
            return Err("Failed to parse JSON for IP".into());
        }

        let json = json.unwrap();

        if let Some(information) = json[ip.to_string()].as_object() {
            if let Some(proxy) = information["proxy"].as_str() {
                if proxy == "yes" {
                    self.ip_map.insert(ip, true);
                    return Ok(true);
                }
            } else {
                error!("Failed to find proxy in JSON for IP: {}", ip);
                return Err("Failed to find proxy in JSON for IP.".into());
            }

            if let Some(ip_type) = information["type"].as_str() {
                if ip_type.to_lowercase() == "vpn" {
                    self.ip_map.insert(ip, true);
                    return Ok(true);
                }
            } else {
                error!("Failed to find type in JSON for IP: {}", ip);
                return Err("Failed to find type in JSON for IP.".into());
            }
        } else {
            error!("Failed to find IP in JSON for IP: {}", ip);
            return Err("Failed to find IP in JSON for IP.".into());
        }

        Ok(false)
    }
}

pub static PROXY_DETECTOR: LazyLock<ProxyDetector> = LazyLock::new(ProxyDetector::new);

#[cfg(test)]
pub mod tests
{
    use super::*;

    #[test]
    fn production_needs_its_own_database_user()
    {
        let settings = "MYSQL_IP= 127.0.0.1:3306\nMYSQL_PASSWORD= abc\n";
        let with_user = |user: &str| format!("{settings}MYSQL_USER= {user}\n");

        assert_eq!(
            database_url(&with_user("tankwager"), true).unwrap(),
            "mysql://tankwager:abc@127.0.0.1:3306/tankwager_prod"
        );
        assert!(database_url(settings, true).is_err());
        assert!(database_url(&with_user("root"), true).is_err());

        // Local containers only have root.
        assert_eq!(
            database_url(settings, false).unwrap(),
            "mysql://root:abc@127.0.0.1:3306/tankwager_dev"
        );
        assert!(database_url("MYSQL_USER= tankwager\n", true).is_err());
    }
    use crate::auth::random_hex;
    use std::sync::Once;

    /// A connection to the `tankwager_test` database in the local MySQL container.
    pub fn test_pool() -> Pool
    {
        const SERVER: &str = "mysql://root:localdev@127.0.0.1:3306";
        static SETUP: Once = Once::new();

        let url = format!("{SERVER}/tankwager_test");
        SETUP.call_once(|| {
            Pool::new(SERVER)
                .and_then(|pool| pool.get_conn())
                .and_then(|mut conn| {
                    // Starts empty, so changes to the tables always apply.
                    conn.query_drop("DROP DATABASE IF EXISTS tankwager_test")?;
                    conn.query_drop("CREATE DATABASE tankwager_test")
                })
                .expect("Start the database with `docker start tankwager-mysql`.");
            DatabaseContext::from_url(&url);
        });
        Pool::new(url.as_str()).unwrap()
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn renaming_keeps_elo_and_saving_elo_keeps_the_name()
    {
        let db = DatabaseContext {
            pool: test_pool(),
            leaderboard: Default::default(),
        };
        let id = random_hex::<16>();
        let (old, new) = (random_hex::<6>(), random_hex::<6>());

        assert!(DatabaseContext::register_name(&db.pool, &id, &old).unwrap());
        let mut user = db.read_user_by_id(&id).unwrap().unwrap();
        user.elo[0].rating = 1800.0;
        db.save_elo(&user).unwrap();

        assert!(DatabaseContext::register_name(&db.pool, &id, &new).unwrap());
        db.save_elo(&user).unwrap(); // `user` still has the old name.
        let user = db.read_user_by_id(&id).unwrap().unwrap();
        assert_eq!((user.name, user.elo[0].rating), (new, 1800.0));
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn names_are_unique()
    {
        let pool = test_pool();
        let name = random_hex::<6>();
        let (first, second) = (random_hex::<16>(), random_hex::<16>());
        assert!(DatabaseContext::register_name(&pool, &first, &name).unwrap());
        assert!(DatabaseContext::register_name(&pool, &first, &name).unwrap());
        assert!(!DatabaseContext::register_name(&pool, &second, &name).unwrap());
    }
}
