use std::{
    collections::HashMap,
    time::{
        Duration,
        Instant,
    },
};
#[cfg(test)]
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{
    unbounded_channel,
    UnboundedReceiver,
    UnboundedSender,
};

use crate::{
    auth::random_hex,
    server::RankedRequest,
};

pub mod routes;

/// How long an invitation stays open after its host leaves.
const LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long a host can still enter a game whose start they missed.
const GAME_LIFETIME: Duration = Duration::from_secs(90);
/// Guests can create any number of identities, so addresses are limited too.
const MAX_PER_ADDRESS: usize = 5;
const MAX_INVITES: usize = 10_000;
/// The most games shown in the menu.
const MAX_SHOWN: usize = 50;

/// A player ready for a 1v1.
pub struct Seat
{
    pub player: RankedRequest,
    /// Guests and players without a registered name have no ELO.
    pub registered: bool,
}

struct Invite
{
    host: Seat,
    listed: bool,
    ip: String,
    /// Tells the waiting host which game server to join.
    notify: Option<UnboundedSender<String>>,
    /// When the host was last known to wait.
    last_seen: Instant,
}

impl Invite
{
    fn host_uid(&self) -> &str
    {
        &self.host.player.user_data.id
    }

    /// The channel closes when the host's connection ends.
    fn host_online(&self) -> bool
    {
        self.notify.as_ref().is_some_and(|notify| !notify.is_closed())
    }

    fn view(&self, id: &str, uid: Option<&str>) -> InviteView
    {
        InviteView {
            id: id.to_string(),
            host_name: self.host.player.user_data.name.clone(),
            host_elo: self.host.registered.then(|| self.host.player.elo().round() as u32),
            listed: self.listed,
            mine: uid == Some(self.host_uid()),
            host_online: self.host_online(),
        }
    }
}

/// What players may know about an invitation.
#[derive(Clone, Debug, serde::Serialize)]
pub struct InviteView
{
    pub id: String,
    pub host_name: String,
    pub host_elo: Option<u32>,
    pub listed: bool,
    pub mine: bool,
    pub host_online: bool,
}

/// Kept because the host's connection may have died before the server could tell them.
struct StartedGame
{
    host_uid: String,
    game_id: String,
    /// What the host saw before.
    view: InviteView,
    since: Instant,
}

pub struct Accepted
{
    pub host: Seat,
    pub notify: UnboundedSender<String>,
}

#[derive(Debug, PartialEq)]
pub enum AcceptError
{
    NotFound,
    OwnInvite,
    HostAway,
}

/// Every open invitation. Kept in memory only, like the games themselves.
#[derive(Default)]
pub struct InviteStore
{
    invites: HashMap<String, Invite>,
    /// The games of accepted invitations, by invitation ID.
    started: HashMap<String, StartedGame>,
}

impl InviteStore
{
    fn remove_expired(&mut self, now: Instant)
    {
        self.invites.retain(|_, invite| {
            // The connection can end without `left`, so the countdown follows the waiting host.
            if invite.host_online() {
                invite.last_seen = now;
            }
            now.duration_since(invite.last_seen) < LIFETIME
        });
        self.started.retain(|_, game| now.duration_since(game.since) < GAME_LIFETIME);
    }

    /// The game an accepted invitation led to. Only its host may know.
    fn started_game(&self, id: &str, uid: &str) -> Option<&StartedGame>
    {
        self.started.get(id).filter(|game| game.host_uid == uid)
    }

    /// Opens an invitation and returns its ID. Replaces the host's previous one.
    /// Returns `None` if there are too many.
    pub fn create(&mut self, host: Seat, listed: bool, ip: String, now: Instant) -> Option<String>
    {
        self.remove_expired(now);
        let uid = host.player.user_data.id.clone();

        // The previous invitation does not count, and stays if this one is refused.
        let others = self.invites.values().filter(|invite| invite.host_uid() != uid);
        let from_address = others.clone().filter(|invite| invite.ip == ip).count();
        if from_address >= MAX_PER_ADDRESS || others.count() >= MAX_INVITES {
            return None;
        }
        self.invites.retain(|_, invite| invite.host_uid() != uid);

        let id = random_hex::<16>();
        let invite = Invite { host, listed, ip, notify: None, last_seen: now };
        self.invites.insert(id.clone(), invite);
        Some(id)
    }

    /// Hosts also see an invitation that was just accepted, so that they wait on it again and get
    /// the game.
    pub fn view(&mut self, id: &str, uid: Option<&str>, now: Instant) -> Option<InviteView>
    {
        self.remove_expired(now);
        if let Some(invite) = self.invites.get(id) {
            return Some(invite.view(id, uid));
        }
        self.started_game(id, uid?).map(|game| game.view.clone())
    }

    /// The address an invitation was opened from.
    pub fn host_address(&self, id: &str) -> Option<&str>
    {
        self.invites.get(id).map(|invite| invite.ip.as_str())
    }

    /// The public invitations whose host is waiting.
    pub fn open_games(&mut self, uid: Option<&str>, now: Instant) -> Vec<InviteView>
    {
        self.remove_expired(now);
        self.invites
            .iter()
            .filter(|(_, invite)| invite.listed && invite.host_online())
            .take(MAX_SHOWN)
            .map(|(id, invite)| invite.view(id, uid))
            .collect()
    }

    /// Marks the host as waiting. The receiver gets the game server ID when somebody accepts, or
    /// at once if somebody just did.
    pub fn wait(&mut self, id: &str, uid: &str, now: Instant) -> Option<UnboundedReceiver<String>>
    {
        self.remove_expired(now);
        let (notify, games) = unbounded_channel();
        if let Some(game) = self.started_game(id, uid) {
            notify.send(game.game_id.clone()).ok()?;
            return Some(games);
        }
        let invite = self.invites.get_mut(id).filter(|invite| invite.host_uid() == uid)?;
        invite.notify = Some(notify);
        invite.last_seen = now;
        Some(games)
    }

    /// Starts the countdown to expiry. Call after dropping the receiver from `wait`.
    pub fn left(&mut self, id: &str, now: Instant)
    {
        if let Some(invite) = self.invites.get_mut(id) {
            invite.last_seen = now;
        }
    }

    /// Takes the invitation for a new game, so only one opponent can get the seat.
    pub fn accept(
        &mut self,
        id: &str,
        uid: &str,
        game_id: &str,
        now: Instant,
    ) -> Result<Accepted, AcceptError>
    {
        self.remove_expired(now);
        let invite = self.invites.get(id).ok_or(AcceptError::NotFound)?;
        if invite.host_uid() == uid {
            return Err(AcceptError::OwnInvite);
        }
        if !invite.host_online() {
            return Err(AcceptError::HostAway);
        }

        let invite = self.invites.remove(id).ok_or(AcceptError::NotFound)?;
        let host_uid = invite.host_uid().to_string();
        let view = invite.view(id, Some(&host_uid));
        let notify = invite.notify.ok_or(AcceptError::HostAway)?;
        let game = StartedGame { host_uid, game_id: game_id.to_string(), view, since: now };
        self.started.insert(id.to_string(), game);
        Ok(Accepted { host: invite.host, notify })
    }

    /// Returns whether the player had this invitation.
    pub fn cancel(&mut self, id: &str, uid: &str) -> bool
    {
        let is_host = self.invites.get(id).is_some_and(|invite| invite.host_uid() == uid);
        is_host && self.invites.remove(id).is_some()
    }
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::server::tests::test_player;

    fn seat(uid: &str) -> Seat
    {
        Seat { player: test_player(uid), registered: !uid.starts_with("guest:") }
    }

    fn create(store: &mut InviteStore, uid: &str, listed: bool, now: Instant) -> String
    {
        store.create(seat(uid), listed, uid.to_string(), now).unwrap()
    }

    #[test]
    fn the_first_to_accept_gets_the_seat()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, now);
        assert_eq!(store.accept(&id, "a", "game", now).err(), Some(AcceptError::HostAway));

        let mut games = store.wait(&id, "host", now).unwrap();
        assert_eq!(store.accept(&id, "host", "game", now).err(), Some(AcceptError::OwnInvite));
        let accepted = store.accept(&id, "a", "game", now).ok().unwrap();
        assert_eq!(accepted.host.player.user_data.id, "host");
        accepted.notify.send("game".to_string()).unwrap();
        assert_eq!(games.try_recv().unwrap(), "game");
        assert_eq!(store.accept(&id, "b", "game", now).err(), Some(AcceptError::NotFound));
    }

    #[test]
    fn only_listed_games_with_a_present_host_are_shown()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let listed = create(&mut store, "host", true, now);
        let hidden = create(&mut store, "guest:1", false, now);
        assert!(store.open_games(None, now).is_empty());

        let games = store.wait(&listed, "host", now).unwrap();
        let _hidden_games = store.wait(&hidden, "guest:1", now).unwrap();
        let open = store.open_games(Some("host"), now);
        assert_eq!(open.len(), 1);
        assert_eq!((open[0].id.as_str(), open[0].mine, open[0].host_elo), (listed.as_str(), true, Some(1500)));
        let view = store.view(&hidden, None, now).unwrap();
        assert_eq!((view.mine, view.host_online, view.host_elo), (false, true, None));

        drop(games);
        assert!(store.open_games(None, now).is_empty());
    }

    #[test]
    fn invitations_expire_ten_minutes_after_the_host_leaves()
    {
        let (mut store, start) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, start);
        let games = store.wait(&id, "host", start).unwrap();

        // Waiting never expires.
        let later = start + LIFETIME * 5;
        assert!(store.view(&id, None, later).is_some());

        drop(games);
        store.left(&id, later);
        let almost = later + LIFETIME - Duration::from_secs(1);
        assert!(store.view(&id, None, almost).is_some());
        assert!(store.view(&id, None, later + LIFETIME).is_none());
    }

    #[test]
    fn expiry_counts_from_when_the_host_leaves()
    {
        let (mut store, start) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, start);
        let games = store.wait(&id, "host", start).unwrap();
        let later = start + LIFETIME * 2;
        assert!(store.view(&id, None, later).is_some());

        // The connection can end before anybody calls `left`.
        drop(games);
        let almost = later + LIFETIME - Duration::from_secs(60);
        assert!(store.view(&id, None, almost).is_some());
        assert!(store.view(&id, None, later + LIFETIME).is_none());
    }

    #[test]
    fn a_failed_connection_still_counts_as_waiting()
    {
        let (mut store, start) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, start);
        let waited = start + LIFETIME - Duration::from_secs(1);
        drop(store.wait(&id, "host", waited).unwrap());
        assert!(store.view(&id, None, waited + LIFETIME - Duration::from_secs(1)).is_some());
    }

    #[test]
    fn a_refused_invitation_keeps_the_previous_one()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let old = create(&mut store, "host", true, now);
        for i in 0..MAX_PER_ADDRESS {
            assert!(store.create(seat(&format!("guest:{i}")), false, "ip".to_string(), now).is_some());
        }
        assert!(store.create(seat("host"), true, "ip".to_string(), now).is_none());
        assert!(store.view(&old, None, now).is_some());
    }

    #[test]
    fn only_the_host_can_wait_or_cancel()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, now);
        assert!(store.wait(&id, "a", now).is_none());
        assert!(!store.cancel(&id, "a"));

        // A second tab replaces the first one, which then stops waiting.
        let mut first = store.wait(&id, "host", now).unwrap();
        let mut second = store.wait(&id, "host", now).unwrap();
        assert_eq!(first.try_recv(), Err(TryRecvError::Disconnected));
        assert_eq!(second.try_recv(), Err(TryRecvError::Empty));

        assert!(store.cancel(&id, "host"));
        assert_eq!(second.try_recv(), Err(TryRecvError::Disconnected));
        assert!(store.view(&id, None, now).is_none());
    }

    #[test]
    fn hosts_have_one_invitation_and_addresses_five()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let first = create(&mut store, "host", true, now);
        let second = create(&mut store, "host", true, now);
        assert!(store.view(&first, None, now).is_none());
        assert!(store.view(&second, None, now).is_some());

        for i in 0..MAX_PER_ADDRESS {
            assert!(store.create(seat(&format!("guest:{i}")), false, "ip".to_string(), now).is_some());
        }
        assert!(store.create(seat("guest:x"), false, "ip".to_string(), now).is_none());
        // Replacing an invitation does not count twice.
        assert!(store.create(seat("guest:0"), false, "ip".to_string(), now).is_some());
    }

    #[test]
    fn a_host_who_missed_the_accept_still_gets_the_game()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, now);
        // The server has not noticed yet that this connection is dead.
        let _dead = store.wait(&id, "host", now).unwrap();
        store.accept(&id, "a", "game", now).ok().unwrap();

        let almost = now + GAME_LIFETIME - Duration::from_secs(1);
        let view = store.view(&id, Some("host"), almost).unwrap();
        assert!(view.mine);
        let mut games = store.wait(&id, "host", almost).unwrap();
        assert_eq!(games.try_recv().unwrap(), "game");

        // To everybody else, the invitation is gone.
        for uid in ["a", "b"] {
            assert!(store.wait(&id, uid, almost).is_none());
            assert!(store.view(&id, Some(uid), almost).is_none());
        }
        assert!(store.view(&id, None, almost).is_none());
        assert_eq!(store.accept(&id, "b", "other", almost).err(), Some(AcceptError::NotFound));
        assert!(store.open_games(None, almost).is_empty());

        assert!(store.wait(&id, "host", now + GAME_LIFETIME).is_none());
        assert!(store.view(&id, Some("host"), now + GAME_LIFETIME).is_none());
        assert!(store.started.is_empty());
    }
}
