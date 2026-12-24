use rand::Rng;

use crate::{
    lerp,
    physics::vec2::Vec2,
    randf,
};

use super::tank_entity::DeadType;

pub const MIN_BOT_ELO: f32 = 800.0;
pub const MAX_BOT_ELO: f32 = 2200.0;

/// Bullets slow down in flight, so their average speed is below their launch speed.
const AVERAGE_BULLET_SPEED: f32 = 0.8;

/// How well a bot plays. Every value follows from its ELO.
#[derive(Debug, Clone, PartialEq)]
pub struct BotSkill
{
    pub elo: f32,
    /// The furthest the aim drifts from the target, in radians.
    pub aim_error: f32,
    /// How much of the way to its target angle the bot turns each tick.
    pub turn_rate: f32,
    /// The share of incoming projectiles the bot tries to dodge.
    pub dodge_chance: f32,
    /// How much of a target's movement the bot aims ahead for.
    pub lead: f32,
    /// The share of health below which the bot backs off.
    pub retreat_health: f32,
}

impl BotSkill
{
    /// Creates the skill of a new bot. Its ELO is never saved.
    pub fn random() -> Self
    {
        Self::from_elo(randf!(MIN_BOT_ELO, MAX_BOT_ELO))
    }

    pub fn from_elo(elo: f32) -> Self
    {
        let elo = elo.clamp(MIN_BOT_ELO, MAX_BOT_ELO);
        let level = (elo - MIN_BOT_ELO) / (MAX_BOT_ELO - MIN_BOT_ELO);
        BotSkill {
            elo,
            aim_error: lerp!(0.35, level, 0.02),
            turn_rate: lerp!(0.06, level, 0.2),
            dodge_chance: lerp!(0.1, level, 0.95),
            lead: level,
            retreat_health: 0.4 * level,
        }
    }

    /// The current aim drift. It sways smoothly, as random noise would look like shaking.
    pub fn aim_offset(&self, bot_id: u32, tick: u32) -> f32
    {
        self.aim_error * (tick as f32 * 0.08 + bot_id as f32).sin()
    }

    /// Whether the bot tries to dodge a projectile. The answer stays the same for each projectile.
    pub fn dodges(&self, bot_id: u32, projectile_id: u32) -> bool
    {
        let hash = (projectile_id ^ bot_id.rotate_left(16)).wrapping_mul(2_654_435_769);
        (hash as f32 / u32::MAX as f32) < self.dodge_chance
    }

    /// The position to shoot at to hit a moving target.
    pub fn aim_at(&self, owner: Vec2, target: Vec2, velocity: Vec2, bullet_speed: f32) -> Vec2
    {
        if bullet_speed <= 0.0 {
            return target;
        }
        let travel_ticks = owner.distance(target) / (bullet_speed * AVERAGE_BULLET_SPEED);
        target + velocity * (travel_ticks * self.lead)
    }
}

/// Picks which bot joins next from each bot's state and remaining respawn ticks.
/// Bots which waited long enough come first, then unused ones, then the shortest wait.
pub fn pick_bot(bots: impl IntoIterator<Item = (DeadType, u32)>) -> Option<usize>
{
    bots.into_iter()
        .enumerate()
        .filter_map(|(index, (dead, respawn))| match dead {
            DeadType::NotDead => None,
            DeadType::WantsRespawn if respawn == 0 => Some((0, 0, index)),
            DeadType::Inactive => Some((1, 0, index)),
            DeadType::WantsRespawn => Some((2, respawn, index)),
        })
        .min()
        .map(|(_, _, index)| index)
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn random_elo_stays_in_range_and_varies()
    {
        let elos: Vec<f32> = (0..500).map(|_| BotSkill::random().elo).collect();
        assert!(elos.iter().all(|elo| (MIN_BOT_ELO..=MAX_BOT_ELO).contains(elo)));
        assert!(elos.iter().any(|elo| *elo < 1200.0));
        assert!(elos.iter().any(|elo| *elo > 1800.0));
    }

    #[test]
    fn a_higher_elo_is_better_at_everything()
    {
        let (low, mid, high) =
            (BotSkill::from_elo(800.0), BotSkill::from_elo(1500.0), BotSkill::from_elo(2200.0));
        for (worse, better) in [(&low, &mid), (&mid, &high)] {
            assert!(better.aim_error < worse.aim_error);
            assert!(better.turn_rate > worse.turn_rate);
            assert!(better.dodge_chance > worse.dodge_chance);
            assert!(better.lead > worse.lead);
            assert!(better.retreat_health > worse.retreat_health);
        }
        assert_eq!(low.lead, 0.0);
        assert_eq!(low.retreat_health, 0.0);
    }

    #[test]
    fn elo_outside_the_range_is_clamped()
    {
        assert_eq!(BotSkill::from_elo(0.0), BotSkill::from_elo(MIN_BOT_ELO));
        assert_eq!(BotSkill::from_elo(9000.0), BotSkill::from_elo(MAX_BOT_ELO));
    }

    #[test]
    fn aim_wobble_never_exceeds_the_aim_error()
    {
        let skill = BotSkill::from_elo(800.0);
        assert!((0..1000).all(|tick| skill.aim_offset(7, tick).abs() <= skill.aim_error));
        assert!((0..1000).any(|tick| skill.aim_offset(7, tick).abs() > skill.aim_error / 2.0));
    }

    #[test]
    fn dodging_is_decided_once_per_projectile_at_the_expected_rate()
    {
        for elo in [800.0, 1500.0, 2200.0] {
            let skill = BotSkill::from_elo(elo);
            let dodged = (0..10_000).filter(|id| skill.dodges(7, *id)).count() as f32 / 10_000.0;
            assert!((dodged - skill.dodge_chance).abs() < 0.03, "{elo}: {dodged}");
            assert_eq!(skill.dodges(7, 42), skill.dodges(7, 42));
        }
    }

    #[test]
    fn only_skilled_bots_lead_moving_targets()
    {
        let (owner, target, velocity) =
            (Vec2::new(0.0, 0.0), Vec2::new(400.0, 0.0), Vec2::new(0.0, 10.0));
        let aim = |elo| BotSkill::from_elo(elo).aim_at(owner, target, velocity, 20.0);

        assert_eq!(aim(800.0), target);
        assert!(aim(2200.0).y > aim(1500.0).y && aim(1500.0).y > 0.0);
        // 400 units at an average of 16 units per tick is 25 ticks of target movement.
        assert!((aim(2200.0).y - 250.0).abs() < 1.0);
        // A turret without bullets must not produce an invalid angle.
        assert_eq!(BotSkill::from_elo(2200.0).aim_at(owner, target, velocity, 0.0), target);
    }

    #[test]
    fn a_dead_bot_is_replaced_by_another_one()
    {
        use DeadType::*;
        // The bot which just died waits while an unused one joins.
        assert_eq!(pick_bot([(NotDead, 0), (WantsRespawn, 100), (Inactive, 0)]), Some(2));
        // It comes back before unused bots once its wait is over.
        assert_eq!(pick_bot([(NotDead, 0), (Inactive, 0), (WantsRespawn, 0)]), Some(2));
        // With nobody else left, the shortest wait is cut short.
        assert_eq!(pick_bot([(WantsRespawn, 90), (NotDead, 0), (WantsRespawn, 30)]), Some(2));
        assert_eq!(pick_bot([(NotDead, 0)]), None);
    }
}
