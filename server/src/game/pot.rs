use std::time::{
    Duration,
    Instant,
};
use tokio::sync::mpsc::UnboundedSender;

/// How long both players have to connect after the opponent's deposit.
const CONNECT_LIMIT: Duration = Duration::from_secs(3 * 60);
/// How long a player may be gone once the game has started.
const RETURN_LIMIT: Duration = Duration::from_secs(60);
const GAME_LIMIT: Duration = Duration::from_secs(20 * 60);
/// Round wins that win the game.
const WINS: i32 = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Winner
{
    Host,
    Opponent,
    Draw,
}

/// The one result of a pot game.
#[derive(Debug, PartialEq)]
pub struct PotResult
{
    pub match_id: String,
    pub winner: Winner,
}

/// The rules of a 1v1 played for USDC. Unlike other 1v1s, it always ends with exactly one result.
pub struct PotRules
{
    match_id: String,
    /// The player IDs of the host and the opponent.
    pub players: [String; 2],
    results: UnboundedSender<PotResult>,
    created: Instant,
    /// When both players were connected for the first time.
    started: Option<Instant>,
    gone_since: [Option<Instant>; 2],
    decided: bool,
}

impl PotRules
{
    pub fn new(
        match_id: String,
        players: [String; 2],
        results: UnboundedSender<PotResult>,
        now: Instant,
    ) -> Self
    {
        PotRules {
            match_id,
            players,
            results,
            created: now,
            started: None,
            gone_since: [None; 2],
            decided: false,
        }
    }

    pub fn has_started(&self) -> bool
    {
        self.started.is_some()
    }

    /// Reports the result once the game is decided. Returns it only that one time.
    /// The players are in the order host, opponent.
    pub fn update(
        &mut self,
        now: Instant,
        connected: [bool; 2],
        wins: [i32; 2],
        arena_closed: bool,
    ) -> Option<Winner>
    {
        if self.decided {
            return None;
        }
        let winner = self.decide(now, connected, wins, arena_closed)?;
        self.decided = true;
        // The receiver lives as long as the server.
        let _ = self.results.send(PotResult { match_id: self.match_id.clone(), winner });
        Some(winner)
    }

    fn decide(
        &mut self,
        now: Instant,
        connected: [bool; 2],
        wins: [i32; 2],
        arena_closed: bool,
    ) -> Option<Winner>
    {
        let leader = match wins[0].cmp(&wins[1]) {
            std::cmp::Ordering::Greater => Winner::Host,
            std::cmp::Ordering::Less => Winner::Opponent,
            std::cmp::Ordering::Equal => Winner::Draw,
        };
        if wins[0].max(wins[1]) >= WINS {
            return Some(leader);
        }
        // Something other than these rules ended the game.
        if arena_closed {
            return Some(Winner::Draw);
        }

        if self.started.is_none() && connected == [true, true] {
            self.started = Some(now);
        }
        let Some(started) = self.started else {
            return (now.duration_since(self.created) >= CONNECT_LIMIT).then_some(Winner::Draw);
        };
        if now.duration_since(started) >= GAME_LIMIT {
            return Some(leader);
        }

        for (since, connected) in self.gone_since.iter_mut().zip(connected) {
            *since = if connected { None } else { Some(since.unwrap_or(now)) };
        }
        let gone = |since: Option<Instant>| {
            since.is_some_and(|since| now.duration_since(since) >= RETURN_LIMIT)
        };
        match self.gone_since.map(gone) {
            [true, true] => Some(Winner::Draw),
            // Nobody wins by default while they are gone themselves.
            [true, false] if connected[1] => Some(Winner::Opponent),
            [false, true] if connected[0] => Some(Winner::Host),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests
{
    use super::*;
    use tokio::sync::mpsc::{
        unbounded_channel,
        UnboundedReceiver,
    };

    const BOTH: [bool; 2] = [true, true];
    const HOST: [bool; 2] = [true, false];
    const OPPONENT: [bool; 2] = [false, true];
    const NOBODY: [bool; 2] = [false, false];

    struct Game
    {
        rules: PotRules,
        start: Instant,
        results: UnboundedReceiver<PotResult>,
    }

    fn game() -> Game
    {
        let (sender, results) = unbounded_channel();
        let start = Instant::now();
        let players = ["host", "opponent"].map(str::to_string);
        Game { rules: PotRules::new("0x1".to_string(), players, sender, start), start, results }
    }

    impl Game
    {
        fn at(&mut self, seconds: u64, connected: [bool; 2], wins: [i32; 2]) -> Option<Winner>
        {
            self.rules.update(self.start + Duration::from_secs(seconds), connected, wins, false)
        }
    }

    #[test]
    fn six_wins_end_the_game_once()
    {
        let mut game = game();
        assert_eq!(game.at(1, BOTH, [5, 5]), None);
        assert_eq!(game.at(2, BOTH, [5, 6]), Some(Winner::Opponent));
        assert_eq!(game.at(3, BOTH, [6, 6]), None);
        let result = PotResult { match_id: "0x1".to_string(), winner: Winner::Opponent };
        assert_eq!(game.results.try_recv(), Ok(result));
        assert!(game.results.try_recv().is_err());
    }

    #[test]
    fn a_player_who_never_connects_makes_it_a_draw()
    {
        for connected in [HOST, OPPONENT, NOBODY] {
            let mut game = game();
            assert_eq!(game.at(179, connected, [0, 0]), None);
            assert_eq!(game.at(180, connected, [0, 0]), Some(Winner::Draw));
        }
        // Being online at different times is not enough.
        let mut game = game();
        assert_eq!(game.at(100, HOST, [0, 0]), None);
        assert_eq!(game.at(170, OPPONENT, [0, 0]), None);
        assert_eq!(game.at(180, OPPONENT, [0, 0]), Some(Winner::Draw));
    }

    #[test]
    fn the_leader_wins_after_twenty_minutes()
    {
        let limit = 10 + 20 * 60;
        for (wins, winner) in [([1, 0], Winner::Host), ([2, 4], Winner::Opponent), ([3, 3], Winner::Draw)] {
            let mut game = game();
            assert_eq!(game.at(10, BOTH, [0, 0]), None);
            assert_eq!(game.at(limit - 1, BOTH, wins), None);
            assert_eq!(game.at(limit, BOTH, wins), Some(winner));
        }
    }

    #[test]
    fn a_player_has_a_minute_to_return()
    {
        let mut game = game();
        game.at(0, BOTH, [0, 0]);
        assert_eq!(game.at(10, HOST, [0, 5]), None);
        assert_eq!(game.at(69, HOST, [0, 5]), None);
        assert_eq!(game.at(69, BOTH, [0, 5]), None);
        // The minute starts again after every return.
        assert_eq!(game.at(100, HOST, [0, 5]), None);
        assert_eq!(game.at(159, HOST, [0, 5]), None);
        assert_eq!(game.at(160, HOST, [0, 5]), Some(Winner::Host));
    }

    #[test]
    fn nobody_wins_while_both_are_gone()
    {
        let mut game = game();
        game.at(0, BOTH, [0, 0]);
        assert_eq!(game.at(10, OPPONENT, [3, 0]), None);
        assert_eq!(game.at(40, NOBODY, [3, 0]), None);
        assert_eq!(game.at(99, NOBODY, [3, 0]), None);
        assert_eq!(game.at(100, NOBODY, [3, 0]), Some(Winner::Draw));

        // The first to return wins if the other has been gone for a minute.
        let mut game = self::game();
        game.at(0, BOTH, [0, 0]);
        game.at(10, OPPONENT, [3, 0]);
        game.at(40, NOBODY, [3, 0]);
        assert_eq!(game.at(80, OPPONENT, [3, 0]), Some(Winner::Opponent));
    }

    #[test]
    fn an_arena_that_closes_early_is_a_draw()
    {
        let mut game = game();
        let now = game.start;
        assert_eq!(game.rules.update(now, BOTH, [4, 2], true), Some(Winner::Draw));
        let mut game = self::game();
        assert_eq!(game.rules.update(now, BOTH, [6, 2], true), Some(Winner::Host));
    }
}
