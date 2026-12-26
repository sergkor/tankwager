use mysql::{
    params,
    prelude::Queryable,
    Params,
    Pool,
    Row,
    TxOpts,
};
use strum::EnumCount;

use super::settler::{
    ChainMatch,
    Settlement,
    HOST_SEAT,
    OPPONENT_SEAT,
};
use crate::{
    connection::{
        apis::UserData,
        packets::UpgradeStats,
    },
    game::pot::Winner,
    server::{
        RankedRequest,
        TankInfo,
    },
};

/// How long a seat is held: a ticket's 5 minutes, and time to confirm a deposit made at the end.
pub const HOLD: u64 = 6 * 60;
/// Tickets a wallet can get for one match, so that nobody holds a seat forever.
const MAX_TICKETS: u32 = 3;
/// Unused tickets from one address or wallet at the same time. Each is checked on the chain.
const MAX_HELD: u32 = 10;
/// Hosts can try again after rejecting a transaction, but not flood the chain with checks.
const MAX_HELD_PER_WALLET: u32 = 4;

/// A player's place in a match, as fixed by their ticket.
#[derive(Clone, Debug)]
pub struct Seat
{
    pub wallet: String,
    pub elo: u16,
    pub tanks: [TankInfo; 6],
    pub ip: String,
}

#[derive(Debug, PartialEq)]
pub enum HoldOutcome
{
    /// The seat's ELO, which stays the same for every ticket.
    Held(u16),
    /// The match does not exist, or is not waiting for an opponent.
    NotOpen,
    OwnMatch,
    /// Somebody else is depositing.
    Taken,
    TooMany,
}

/// Everything known about a match. Amounts are in USDC units.
#[derive(Clone, Debug)]
pub struct Record
{
    pub id: String,
    /// `new` (no deposit yet), `open`, `playing`, `finished` (not settled yet), `settled` or
    /// `cancelled`.
    pub status: String,
    pub listed: bool,
    pub host: String,
    pub host_name: String,
    pub host_elo: u16,
    pub host_deposit: u64,
    pub host_risk: u64,
    pub opponent: Option<String>,
    pub opponent_name: Option<String>,
    pub opponent_elo: Option<u16>,
    pub opponent_deposit: u64,
    pub opponent_risk: u64,
    pub refundable_at: u64,
    pub result: Option<Winner>,
    pub signature: Option<String>,
    pub transaction: Option<String>,
    /// Who holds the opponent's seat while the match is open.
    pub held_by: Option<String>,
}

pub fn ensure_tables(pool: &Pool) -> mysql::Result<()>
{
    let mut conn = pool.get_conn()?;
    conn.query_drop(
        "CREATE TABLE IF NOT EXISTS POT_MATCHES (
            id CHAR(66) PRIMARY KEY,
            status VARCHAR(10) NOT NULL,
            listed BOOLEAN NOT NULL,
            host CHAR(42) NOT NULL,
            host_deposit BIGINT UNSIGNED NOT NULL DEFAULT 0,
            host_risk BIGINT UNSIGNED NOT NULL DEFAULT 0,
            opponent CHAR(42) NULL,
            opponent_deposit BIGINT UNSIGNED NOT NULL DEFAULT 0,
            opponent_risk BIGINT UNSIGNED NOT NULL DEFAULT 0,
            refundable_at BIGINT UNSIGNED NOT NULL DEFAULT 0,
            result VARCHAR(8) NULL,
            signature VARCHAR(200) NULL,
            transaction_hash CHAR(66) NULL,
            created_at DATETIME NOT NULL,
            INDEX (status), INDEX (host), INDEX (opponent)
        )",
    )?;
    // Every ticket given out. A deposit can arrive with any of them until it expires.
    conn.query_drop(
        "CREATE TABLE IF NOT EXISTS POT_SEATS (
            match_id CHAR(66) NOT NULL,
            wallet CHAR(42) NOT NULL,
            seat TINYINT UNSIGNED NOT NULL,
            elo SMALLINT UNSIGNED NOT NULL,
            tanks TEXT NOT NULL,
            ip VARCHAR(45) NOT NULL,
            tickets INT UNSIGNED NOT NULL DEFAULT 1,
            held_until BIGINT UNSIGNED NOT NULL,
            PRIMARY KEY (match_id, wallet), INDEX (wallet), INDEX (ip, held_until)
        )",
    )
}

pub fn result_name(winner: Winner) -> &'static str
{
    match winner {
        Winner::Host => "host",
        Winner::Opponent => "opponent",
        Winner::Draw => "draw",
    }
}

fn tanks_to_text(tanks: &[TankInfo; 6]) -> String
{
    let tanks: Vec<_> = tanks.iter().map(|tank| (tank.identity as u8, tank.build)).collect();
    serde_json::to_string(&tanks).expect("Tanks are always serialisable.")
}

fn tanks_from_text(text: &str) -> Option<[TankInfo; 6]>
{
    let tanks: Vec<(u8, [u8; UpgradeStats::COUNT])> = serde_json::from_str(text).ok()?;
    let tanks: Option<Vec<_>> =
        tanks.iter().map(|(identity, build)| TankInfo::parse(*identity, build)).collect();
    tanks?.try_into().ok()
}

/// Whether a wallet or address already has as many unused tickets as allowed.
fn too_many_held(conn: &mut impl Queryable, seat: &Seat, now: u64) -> mysql::Result<bool>
{
    let counts: Option<(u32, u32)> = conn.exec_first(
        "SELECT CAST(COALESCE(SUM(s.wallet = :wallet), 0) AS UNSIGNED),
                CAST(COALESCE(SUM(s.ip = :ip), 0) AS UNSIGNED)
         FROM POT_SEATS s JOIN POT_MATCHES m ON m.id = s.match_id
         WHERE (s.wallet = :wallet OR s.ip = :ip) AND s.held_until > :now
           AND (m.status = 'new' OR (m.status = 'open' AND s.seat = :opponent))",
        params! {
            "wallet" => &seat.wallet, "ip" => &seat.ip, "now" => now, "opponent" => OPPONENT_SEAT,
        },
    )?;
    Ok(counts.is_some_and(|(wallet, ip)| wallet >= MAX_HELD_PER_WALLET || ip >= MAX_HELD))
}

fn insert_seat(
    conn: &mut impl Queryable,
    id: &str,
    number: u8,
    seat: &Seat,
    now: u64,
) -> mysql::Result<()>
{
    conn.exec_drop(
        "INSERT INTO POT_SEATS (match_id, wallet, seat, elo, tanks, ip, held_until)
         VALUES (:id, :wallet, :seat, :elo, :tanks, :ip, :until)",
        params! {
            "id" => id,
            "wallet" => &seat.wallet,
            "seat" => number,
            "elo" => seat.elo,
            "tanks" => tanks_to_text(&seat.tanks),
            "ip" => &seat.ip,
            "until" => now + HOLD,
        },
    )
}

/// Records a match before its host gets a ticket. Returns `false` if they have too many.
pub fn create(pool: &Pool, id: &str, host: &Seat, listed: bool, now: u64) -> mysql::Result<bool>
{
    let mut tx = pool.start_transaction(TxOpts::default())?;
    if too_many_held(&mut tx, host, now)? {
        return Ok(false);
    }
    tx.exec_drop(
        "INSERT INTO POT_MATCHES (id, status, listed, host, created_at)
         VALUES (:id, 'new', :listed, :host, UTC_TIMESTAMP())",
        params! { "id" => id, "listed" => listed, "host" => &host.wallet },
    )?;
    insert_seat(&mut tx, id, HOST_SEAT, host, now)?;
    tx.commit()?;
    Ok(true)
}

/// Holds the opponent's seat for one wallet. The ELO and tanks of its first ticket stay.
pub fn hold(pool: &Pool, id: &str, seat: &Seat, now: u64) -> mysql::Result<HoldOutcome>
{
    let mut tx = pool.start_transaction(TxOpts::default())?;
    // Locks the match, so that two players cannot both find the seat free.
    let row: Option<(String, String)> = tx.exec_first(
        "SELECT status, host FROM POT_MATCHES WHERE id = :id FOR UPDATE",
        params! { "id" => id },
    )?;
    let Some((status, host)) = row else {
        return Ok(HoldOutcome::NotOpen);
    };
    if status != "open" {
        return Ok(HoldOutcome::NotOpen);
    }
    if host == seat.wallet {
        return Ok(HoldOutcome::OwnMatch);
    }

    let seats: Vec<(String, u16, u32, u64)> = tx.exec(
        "SELECT wallet, elo, tickets, held_until FROM POT_SEATS WHERE match_id = :id AND seat = :seat",
        params! { "id" => id, "seat" => OPPONENT_SEAT },
    )?;
    let is_taken = |(wallet, _, _, until): &(String, u16, u32, u64)| {
        *wallet != seat.wallet && *until > now
    };
    if seats.iter().any(is_taken) {
        return Ok(HoldOutcome::Taken);
    }
    let elo = match seats.iter().find(|(wallet, ..)| *wallet == seat.wallet) {
        Some((_, _, tickets, _)) if *tickets >= MAX_TICKETS => return Ok(HoldOutcome::TooMany),
        Some((_, elo, ..)) => {
            tx.exec_drop(
                "UPDATE POT_SEATS SET tickets = tickets + 1, held_until = :until
                 WHERE match_id = :id AND wallet = :wallet",
                params! { "until" => now + HOLD, "id" => id, "wallet" => &seat.wallet },
            )?;
            *elo
        }
        None if too_many_held(&mut tx, seat, now)? => return Ok(HoldOutcome::TooMany),
        None => {
            insert_seat(&mut tx, id, OPPONENT_SEAT, seat, now)?;
            seat.elo
        }
    };
    tx.commit()?;
    Ok(HoldOutcome::Held(elo))
}

/// Gives up the opponent's seat. The ticket still works until it expires, so the seat's record
/// stays.
pub fn release(pool: &Pool, id: &str, wallet: &str) -> mysql::Result<()>
{
    pool.get_conn()?.exec_drop(
        "UPDATE POT_SEATS SET held_until = 0
         WHERE match_id = :id AND wallet = :wallet AND seat = :seat",
        params! { "id" => id, "wallet" => wallet, "seat" => OPPONENT_SEAT },
    )
}

/// Runs an update of one match and returns whether it applied.
fn update(pool: &Pool, sql: &str, params: Params) -> mysql::Result<bool>
{
    let mut conn = pool.get_conn()?;
    conn.exec_drop(sql, params)?;
    Ok(conn.affected_rows() > 0)
}

/// The host's deposit is on the chain.
pub fn opened(pool: &Pool, id: &str, deposit: u64) -> mysql::Result<bool>
{
    update(
        pool,
        "UPDATE POT_MATCHES SET status = 'open', host_deposit = :deposit
         WHERE id = :id AND status = 'new'",
        params! { "id" => id, "deposit" => deposit },
    )
}

/// The opponent's deposit is on the chain. Applies once, so only one game can start.
pub fn joined(pool: &Pool, id: &str, chain: &ChainMatch) -> mysql::Result<bool>
{
    update(
        pool,
        "UPDATE POT_MATCHES SET status = 'playing', host_deposit = :host_deposit,
             host_risk = :host_risk, opponent = :opponent, opponent_deposit = :opponent_deposit,
             opponent_risk = :opponent_risk, refundable_at = :refundable_at
         WHERE id = :id AND status IN ('new', 'open')",
        params! {
            "id" => id,
            "host_deposit" => chain.host_deposit,
            "host_risk" => chain.host_risk,
            "opponent" => &chain.opponent,
            "opponent_deposit" => chain.opponent_deposit,
            "opponent_risk" => chain.opponent_risk,
            "refundable_at" => chain.refundable_at,
        },
    )
}

/// Writes the one result of a match. Later results change nothing.
pub fn finish(pool: &Pool, id: &str, winner: Winner) -> mysql::Result<bool>
{
    update(
        pool,
        "UPDATE POT_MATCHES SET status = 'finished', result = :result
         WHERE id = :id AND status = 'playing' AND result IS NULL",
        params! { "id" => id, "result" => result_name(winner) },
    )
}

/// Keeps the signed result, so that the players can submit it too.
pub fn save_settlement(pool: &Pool, id: &str, settlement: &Settlement) -> mysql::Result<()>
{
    let is_final = settlement.state == "settled";
    update(
        pool,
        "UPDATE POT_MATCHES SET status = IF(:final, 'settled', status), signature = :signature,
             transaction_hash = :transaction
         WHERE id = :id AND status = 'finished'",
        params! {
            "id" => id,
            "final" => is_final,
            "signature" => &settlement.signature,
            "transaction" => &settlement.transaction,
        },
    )
    .map(|_| ())
}

/// The match ended on the chain without the server, for example by a cancellation or refund.
pub fn close(pool: &Pool, id: &str, status: &str) -> mysql::Result<bool>
{
    update(
        pool,
        "UPDATE POT_MATCHES SET status = :status
         WHERE id = :id AND status IN ('new', 'open', 'finished')",
        params! { "id" => id, "status" => status },
    )
}

/// Games that were running when the server stopped are draws. Call before starting any game.
/// Returns the matches to look up on the chain, and the results to submit.
pub fn recover(pool: &Pool) -> mysql::Result<(Vec<String>, Vec<String>)>
{
    let mut conn = pool.get_conn()?;
    conn.query_drop(
        "UPDATE POT_MATCHES SET status = 'finished', result = 'draw' WHERE status = 'playing'",
    )?;
    let watched = conn.query(
        "SELECT id FROM POT_MATCHES WHERE status = 'open'
         OR (status = 'new' AND created_at > UTC_TIMESTAMP() - INTERVAL 1 DAY)",
    )?;
    let finished = conn.query("SELECT id FROM POT_MATCHES WHERE status = 'finished'")?;
    Ok((watched, finished))
}

const SELECT: &str = "SELECT m.*, hs.elo AS host_elo, hu.name AS host_name, os.elo AS opponent_elo,
        ou.name AS opponent_name,
        (SELECT wallet FROM POT_SEATS WHERE match_id = m.id AND seat = 2 AND held_until > :now
         LIMIT 1) AS held_by
    FROM POT_MATCHES m
    JOIN POT_SEATS hs ON hs.match_id = m.id AND hs.wallet = m.host
    LEFT JOIN ACCOUNTS ha ON ha.wallet = m.host LEFT JOIN USERS hu ON hu.id = ha.uid
    LEFT JOIN POT_SEATS os ON os.match_id = m.id AND os.wallet = m.opponent
    LEFT JOIN ACCOUNTS oa ON oa.wallet = m.opponent LEFT JOIN USERS ou ON ou.id = oa.uid";

fn record(row: Row) -> Record
{
    fn get<T: mysql::prelude::FromValue>(row: &Row, column: &str) -> T
    {
        row.get(column).unwrap_or_else(|| panic!("The query returns {column}."))
    }
    let result: Option<String> = get(&row, "result");
    Record {
        id: get(&row, "id"),
        status: get(&row, "status"),
        listed: get(&row, "listed"),
        host: get(&row, "host"),
        host_name: get::<Option<String>>(&row, "host_name").unwrap_or_default(),
        host_elo: get(&row, "host_elo"),
        host_deposit: get(&row, "host_deposit"),
        host_risk: get(&row, "host_risk"),
        opponent: get(&row, "opponent"),
        opponent_name: get(&row, "opponent_name"),
        opponent_elo: get(&row, "opponent_elo"),
        opponent_deposit: get(&row, "opponent_deposit"),
        opponent_risk: get(&row, "opponent_risk"),
        refundable_at: get(&row, "refundable_at"),
        result: result.map(|result| match result.as_str() {
            "host" => Winner::Host,
            "opponent" => Winner::Opponent,
            _ => Winner::Draw,
        }),
        signature: get(&row, "signature"),
        transaction: get(&row, "transaction_hash"),
        held_by: get(&row, "held_by"),
    }
}

pub fn find(pool: &Pool, id: &str, now: u64) -> mysql::Result<Option<Record>>
{
    let row = pool
        .get_conn()?
        .exec_first(format!("{SELECT} WHERE m.id = :id"), params! { "id" => id, "now" => now })?;
    Ok(row.map(record))
}

/// The public open matches whose seat is free.
pub fn listed(pool: &Pool, now: u64) -> mysql::Result<Vec<Record>>
{
    let sql = format!(
        "{SELECT} WHERE m.status = 'open' AND m.listed HAVING held_by IS NULL
         ORDER BY m.created_at DESC LIMIT 500"
    );
    pool.get_conn()?.exec_map(sql, params! { "now" => now }, record)
}

/// A wallet's matches that still matter, and its latest finished ones, newest first.
pub fn of_player(pool: &Pool, wallet: &str, now: u64) -> mysql::Result<Vec<Record>>
{
    let sql = format!(
        "{SELECT} WHERE (m.host = :wallet AND (m.status <> 'new' OR hs.held_until > :now))
            OR m.opponent = :wallet
            OR (m.status = 'open' AND EXISTS (SELECT 1 FROM POT_SEATS s
                WHERE s.match_id = m.id AND s.wallet = :wallet AND s.held_until > :now))
         ORDER BY m.status IN ('new', 'open', 'playing', 'finished') DESC, m.created_at DESC
         LIMIT 20"
    );
    pool.get_conn()?.exec_map(sql, params! { "wallet" => wallet, "now" => now }, record)
}

/// A session's wallet and registered name.
pub fn wallet_and_name(
    pool: &Pool,
    uid: &str,
) -> mysql::Result<Option<(Option<String>, Option<String>)>>
{
    pool.get_conn()?.exec_first(
        "SELECT a.wallet, u.name FROM ACCOUNTS a LEFT JOIN USERS u ON u.id = a.uid
         WHERE a.uid = :uid",
        params! { "uid" => uid },
    )
}

/// The player behind a wallet with their current ratings, and the tanks fixed by their ticket.
/// `None` if they never had a ticket or cannot play any more.
pub fn player(pool: &Pool, id: &str, wallet: &str) -> mysql::Result<Option<RankedRequest>>
{
    let row: Option<(String, String, String, String)> = pool.get_conn()?.exec_first(
        "SELECT s.tanks, u.id, u.name, u.elo FROM POT_SEATS s
         JOIN ACCOUNTS a ON a.wallet = s.wallet JOIN USERS u ON u.id = a.uid
         WHERE s.match_id = :id AND s.wallet = :wallet",
        params! { "id" => id, "wallet" => wallet },
    )?;
    Ok(row.and_then(|(tanks, id, name, elo)| {
        let elo = serde_json::from_str(&elo).ok()?;
        Some(RankedRequest::new(tanks_from_text(&tanks)?, UserData { id, name, elo }))
    }))
}
