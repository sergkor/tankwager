use futures_util::{
    stream,
    StreamExt,
};
use mysql::Pool;
use rand::Rng;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
        SystemTime,
        UNIX_EPOCH,
    },
};
use tokio::sync::{
    mpsc::{
        unbounded_channel,
        UnboundedReceiver,
        UnboundedSender,
    },
    Mutex as AsyncMutex,
};

use crate::{
    error,
    game::pot::{
        PotResult,
        PotRules,
        Winner,
    },
    randstr,
    server::{
        match_server,
        Server,
    },
};
use settler::{
    ChainMatch,
    ChainStatus,
    EscrowStatus,
    Settler,
    SettlerError,
};

pub mod routes;
pub mod settler;
pub mod store;

/// How often matches with a possible deposit are looked up on the chain.
const CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Lookups at the same time.
const CHECKS_AT_ONCE: usize = 4;
/// How long the escrow's settings are reused.
const STATUS_LIFETIME: Duration = Duration::from_secs(15);
/// Delays between attempts to submit a result.
const FIRST_RETRY: Duration = Duration::from_secs(5);
const LONGEST_RETRY: Duration = Duration::from_secs(10 * 60);
/// A game lasts at most about 25 minutes. With less time until players can take a refund, the loser
/// could take it before the result arrives.
const TIME_TO_PLAY: u64 = 30 * 60;

pub fn unix_now() -> u64
{
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs())
}

/// Games for USDC. Follows the chain through the signing service. The chain decides who has paid,
/// and the database remembers everything else, so a restart loses nothing.
pub struct Pots
{
    pool: Pool,
    settler: Settler,
    server: Arc<AsyncMutex<Server>>,
    results: UnboundedSender<PotResult>,
    /// Hosts waiting for an opponent, by match ID.
    waiting: Mutex<HashMap<String, UnboundedSender<String>>>,
    /// Matches to look up on the chain, and until when.
    watched: Mutex<HashMap<String, u64>>,
    /// The game servers of matches, by match ID.
    games: Mutex<HashMap<String, String>>,
    escrow: AsyncMutex<Option<(Instant, Option<EscrowStatus>)>>,
}

impl Pots
{
    fn new(
        pool: Pool,
        settler: Settler,
        server: Arc<AsyncMutex<Server>>,
    ) -> (Arc<Self>, UnboundedReceiver<PotResult>)
    {
        let (results, receiver) = unbounded_channel();
        let pots = Pots {
            pool,
            settler,
            server,
            results,
            waiting: Default::default(),
            watched: Default::default(),
            games: Default::default(),
            escrow: Default::default(),
        };
        (Arc::new(pots), receiver)
    }

    /// Recovers from the last run, then follows the chain and submits results in the background.
    pub async fn start(
        pool: Pool,
        settler: Settler,
        server: Arc<AsyncMutex<Server>>,
    ) -> Result<Arc<Self>, String>
    {
        let (pots, mut results) = Self::new(pool, settler, server);
        pots.recover().await?;

        let watcher = pots.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(CHECK_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                watcher.check_watched().await;
            }
        });
        let finisher = pots.clone();
        tokio::spawn(async move {
            while let Some(PotResult { match_id, winner }) = results.recv().await {
                tokio::spawn(finisher.clone().finish(match_id, winner));
            }
        });
        Ok(pots)
    }

    /// Runs a database call without blocking the async runtime.
    async fn db<T, F>(&self, call: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&Pool) -> mysql::Result<T> + Send + 'static,
    {
        let pool = self.pool.clone();
        match tokio::task::spawn_blocking(move || call(&pool)).await {
            Ok(result) => result.map_err(|e| format!("database error: {e}")),
            Err(e) => Err(format!("database task failed: {e}")),
        }
    }

    async fn recover(self: &Arc<Self>) -> Result<(), String>
    {
        let (watched, finished) = self.db(store::recover).await?;
        // Each needs one look, in case something happened while the server was down.
        for id in watched {
            self.watch(&id, 0);
        }
        for id in finished {
            tokio::spawn(self.clone().settle(id));
        }
        Ok(())
    }

    /// What the contract accepts now, or `None` if the service or chain is unavailable.
    pub async fn escrow_status(&self) -> Option<EscrowStatus>
    {
        let mut cached = self.escrow.lock().await;
        if let Some((since, status)) = &*cached
            && since.elapsed() < STATUS_LIFETIME
        {
            return status.clone();
        }
        let status = self
            .settler
            .status()
            .await
            .map_err(|e| error!("Pot games are unavailable: {:?}", e))
            .ok();
        *cached = Some((Instant::now(), status.clone()));
        status
    }

    // ------------------------------------------------------------------ Hosts

    /// Marks the host as waiting. The receiver gets the game server ID when an opponent has paid,
    /// or at once if one already has.
    fn wait(&self, id: &str) -> UnboundedReceiver<String>
    {
        let (notify, games) = unbounded_channel();
        // In this order, a game that starts right now is found by one side or the other.
        self.waiting.lock().unwrap().insert(id.to_string(), notify.clone());
        if let Some(game_id) = self.game_of(id) {
            let _ = notify.send(game_id);
        }
        games
    }

    fn host_online(&self, id: &str) -> bool
    {
        let waiting = self.waiting.lock().unwrap();
        waiting.get(id).is_some_and(|notify| !notify.is_closed())
    }

    /// Forgets hosts whose connection has ended.
    fn forget_absent_hosts(&self)
    {
        self.waiting.lock().unwrap().retain(|_, notify| !notify.is_closed());
    }

    /// The game server of a running match.
    fn game_of(&self, id: &str) -> Option<String>
    {
        self.games.lock().unwrap().get(id).cloned()
    }

    // ------------------------------------------------------------------ Chain

    /// Looks a match up on the chain until a time, and at least once.
    fn watch(&self, id: &str, until: u64)
    {
        let mut watched = self.watched.lock().unwrap();
        let current = watched.entry(id.to_string()).or_insert(until);
        *current = until.max(*current);
    }

    async fn check_watched(self: &Arc<Self>)
    {
        let watched: Vec<_> = self.watched.lock().unwrap().clone().into_iter().collect();
        let errors: Vec<String> = stream::iter(watched)
            .map(|(id, until)| async move {
                match self.check(&id, unix_now() > until).await {
                    // Another request may have extended the time.
                    Ok(true) => {
                        let mut watched = self.watched.lock().unwrap();
                        if watched.get(&id) == Some(&until) {
                            watched.remove(&id);
                        }
                        None
                    }
                    Ok(false) => None,
                    Err(e) => Some(format!("{id}: {e}")),
                }
            })
            .buffer_unordered(CHECKS_AT_ONCE)
            .filter_map(|e| async move { e })
            .collect()
            .await;
        // Every match fails in the same way if the service is down.
        if let Some(e) = errors.first() {
            error!("Could not check {} pot matches, such as {}", errors.len(), e);
        }
    }

    /// Follows what happened to a match on the chain. Returns whether nothing more can happen.
    async fn check(&self, id: &str, is_last: bool) -> Result<bool, String>
    {
        let chain = self.settler.chain_match(id).await.map_err(|e| format!("{e:?}"))?;
        let key = id.to_string();
        match chain.status {
            ChainStatus::None => Ok(is_last),
            ChainStatus::Open => {
                self.db(move |pool| store::opened(pool, &key, chain.host_deposit)).await?;
                Ok(is_last)
            }
            ChainStatus::Active => self.start_game(id, chain).await.map(|_| true),
            ChainStatus::Cancelled | ChainStatus::Settled => {
                self.close(id, chain.status).await.map(|_| true)
            }
        }
    }

    async fn close(&self, id: &str, status: ChainStatus) -> Result<(), String>
    {
        let status = if status == ChainStatus::Settled { "settled" } else { "cancelled" };
        let key = id.to_string();
        self.db(move |pool| store::close(pool, &key, status)).await?;
        self.waiting.lock().unwrap().remove(id);
        Ok(())
    }

    /// Creates the game of a match that both players have paid for.
    async fn start_game(&self, id: &str, chain: ChainMatch) -> Result<(), String>
    {
        let has_time = chain.refundable_at >= unix_now() + TIME_TO_PLAY;
        let key = id.to_string();
        // Everything that can fail comes first. Until the match is marked as joined, all of it is
        // simply tried again.
        let (is_first, status, players) = self
            .db(move |pool| {
                let host = store::find(pool, &key, 0)?.map(|record| record.host);
                let mut players = Vec::new();
                for wallet in [host.as_ref(), chain.opponent.as_ref()].into_iter().flatten() {
                    players.extend(store::player(pool, &key, wallet)?);
                }
                let is_first = store::joined(pool, &key, &chain)?;
                let status = store::find(pool, &key, 0)?.map(|record| record.status);
                Ok((is_first, status, players))
            })
            .await?;
        // If the answer to an earlier update was lost, the match is marked but has no game.
        let is_lost = status.as_deref() == Some("playing") && self.game_of(id).is_none();
        if !is_first && !is_lost {
            return Ok(());
        }

        let players: Option<[_; 2]> = players.try_into().ok();
        let Some(players) = players.filter(|_| has_time && is_first) else {
            error!("Pot match {} cannot be played, so it is a draw.", id);
            let _ = self.results.send(PotResult {
                match_id: id.to_string(),
                winner: Winner::Draw,
            });
            return Ok(());
        };

        let uids = players.each_ref().map(|player| player.user_data.id.clone());
        let mut game_server = match_server(players, true);
        let rules = PotRules::new(id.to_string(), uids, self.results.clone(), Instant::now());
        game_server.pot = Some(rules);
        let game_id = randstr!(16);
        self.server.lock().await.game_servers.insert(game_id.clone(), game_server);

        self.games.lock().unwrap().insert(id.to_string(), game_id.clone());
        if let Some(notify) = self.waiting.lock().unwrap().remove(id) {
            let _ = notify.send(game_id);
        }
        Ok(())
    }

    // ---------------------------------------------------------------- Results

    /// Writes the result of a game, then submits it. Never gives up, because a match without a
    /// result would leave the winner with nothing but a refund.
    async fn finish(self: Arc<Self>, id: String, winner: Winner)
    {
        let mut delay = FIRST_RETRY;
        loop {
            let key = id.clone();
            match self.db(move |pool| store::finish(pool, &key, winner)).await {
                Ok(_) => break,
                Err(e) => error!("Could not write the result of {} ({:?}): {}", &id, winner, e),
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(LONGEST_RETRY);
        }
        // Not earlier: a match that is being played but has no game counts as lost.
        self.games.lock().unwrap().remove(&id);
        self.settle(id).await;
    }

    /// Submits a written result until it is final.
    async fn settle(self: Arc<Self>, id: String)
    {
        let mut delay = FIRST_RETRY;
        loop {
            match self.try_settle(&id).await {
                Ok(()) => return,
                Err(e) => error!("The result of {} is not final yet: {}", &id, e),
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(LONGEST_RETRY);
        }
    }

    async fn try_settle(&self, id: &str) -> Result<(), String>
    {
        let key = id.to_string();
        let record = self.db(move |pool| store::find(pool, &key, 0)).await?;
        let Some(record) = record.filter(|record| record.status == "finished") else {
            return Ok(());
        };
        // Only a written result may be signed.
        let winner = match record.result.ok_or("it has no result")? {
            Winner::Host => Some(record.host),
            Winner::Opponent => Some(record.opponent.ok_or("it has no opponent")?),
            Winner::Draw => None,
        };
        match self.settler.settle(id, winner.as_deref()).await {
            Ok(settlement) => {
                let state = settlement.state.clone();
                let key = id.to_string();
                self.db(move |pool| store::save_settlement(pool, &key, &settlement)).await?;
                match state.as_str() {
                    "settled" => Ok(()),
                    "signed" => Err("it is signed but not sent. Check the gas wallet".to_string()),
                    _ => Err(format!("it is {state}")),
                }
            }
            Err(SettlerError::Conflict(reason)) => {
                let chain = self.settler.chain_match(id).await.map_err(|e| format!("{e:?}"))?;
                if !matches!(chain.status, ChainStatus::Cancelled | ChainStatus::Settled) {
                    return Err(reason);
                }
                error!("The result of {} was refused: {}", id, reason);
                self.close(id, chain.status).await
            }
            Err(SettlerError::Unavailable(reason)) => Err(reason),
        }
    }
}

#[cfg(test)]
mod tests;
