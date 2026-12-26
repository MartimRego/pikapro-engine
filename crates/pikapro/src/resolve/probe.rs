//! What-if questions about a position, for encoders and search: what would
//! this move do to that target now, who is faster, what is still queued.
//!
//! A probe plays the move on a copy of the battle through the real move
//! pipeline ([`moves::use_move`]) with fixed dice ([`BattleRng::probe`]): it
//! hits, doesn't crit unless certain, deals the highest or lowest roll and
//! triggers no chance-based extra. So abilities, items, weather, screens,
//! type changes, immunities, Focus Sash and the like count exactly as in
//! the battle. It never touches the battle itself.
//!
//! Three things a move waits for are taken as given: Sucker Punch's (and
//! Thunderclap's, Upper Hand's) target is about to attack, a two-turn move
//! is already charged, and nothing has redirected the move yet.

use pikapro_data::gen9::moves as ids;
use pikapro_data::{MoveCategory, MoveId, MoveTarget, Type};

use super::queue::{self, Action, ActionKind, MonRef};
use super::{abilities, mega, mon_action_speed, moves, order};
use crate::battle::Battle;
use crate::format::Gimmick;
use crate::rng::BattleRng;
use crate::state::{MAX_TEAM, Position, SideId, Status, Volatiles};
use crate::util::StackVec;

/// What a probed move left behind on the copy it ran on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct ProbeRecord {
    /// Damage of all hits before the target's HP caps it, by target
    /// (`2 * side + slot`).
    pub raw: [u32; 4],
    /// Hit chance in percent by target; 101: can't miss; 0: never got there.
    pub accuracy: [u8; 4],
    /// Critical-hit stage (0..=4), 4: certain.
    pub crit: u8,
    /// The targets it took effect on: not one that was immune, behind a
    /// substitute (status moves), already had the status, ...
    pub worked: [bool; 4],
}

/// How a hidden duration was drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Draw {
    /// Nothing drawn.
    #[default]
    None,
    /// Sleep under the Champions mod: 2, 3 or 3 turns.
    SleepChampions,
    /// Sleep in Scarlet/Violet: 2 to 4 turns.
    Sleep,
    /// Rest: 3 turns, no secret.
    Rest,
    /// Confusion: 2 to 5 checks.
    Confusion,
    /// Axe Kick's confusion: 3 to 5 checks.
    ConfusionAxeKick,
    /// Outrage and the like: 2 or 3 turns.
    Locked,
    /// Fire Spin and the like: 5 or 6 turns.
    Trap,
    /// With Grip Claw: 8 turns, no secret.
    TrapGripClaw,
}

impl Draw {
    /// The lengths it can give, with their weights.
    pub const fn lengths(self) -> &'static [(u8, u8)] {
        match self {
            Draw::None => &[],
            Draw::SleepChampions => &[(2, 1), (3, 2)],
            Draw::Sleep => &[(2, 1), (3, 1), (4, 1)],
            Draw::Rest => &[(3, 1)],
            Draw::Confusion => &[(2, 1), (3, 1), (4, 1), (5, 1)],
            Draw::ConfusionAxeKick => &[(3, 1), (4, 1), (5, 1)],
            Draw::Locked => &[(2, 1), (3, 1)],
            Draw::Trap => &[(5, 1), (6, 1)],
            Draw::TrapGripClaw => &[(8, 1)],
        }
    }
}

/// A drawn duration: its kind and the length only the simulator knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Drawn {
    /// How it was drawn.
    pub kind: Draw,
    /// What came out.
    pub total: u8,
}

/// What a player can work out about a duration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnownDuration {
    /// Checks or turns it has lasted.
    pub elapsed: u8,
    /// The fewest it can still last.
    pub min_left: u8,
    /// The most it can still last.
    pub max_left: u8,
    /// The chance, in percent, that it ends at the next check.
    pub ends_next: u8,
}

impl Drawn {
    /// What `left` of it says to someone who saw it start but not the draw.
    pub fn known(self, left: u8) -> KnownDuration {
        let elapsed = self.total.saturating_sub(left);
        let open = || self.kind.lengths().iter().filter(move |&&(n, _)| n > elapsed);
        let weight: u32 = open().map(|&(_, w)| w as u32).sum();
        if weight == 0 {
            // Set by hand (tests), or an effect that rewrote the counter.
            return KnownDuration {
                elapsed,
                min_left: left,
                max_left: left,
                ends_next: if left <= 1 { 100 } else { 0 },
            };
        }
        let next: u32 = open().filter(|&&(n, _)| n == elapsed + 1).map(|&(_, w)| w as u32).sum();
        KnownDuration {
            elapsed,
            min_left: open().map(|&(n, _)| n - elapsed).min().unwrap_or(left),
            max_left: open().map(|&(n, _)| n - elapsed).max().unwrap_or(left),
            ends_next: (100 * next / weight) as u8,
        }
    }

    /// The length drawn again, given that it has lasted this long.
    fn redraw(&mut self, left: &mut u8, rng: &mut BattleRng) {
        let elapsed = self.total.saturating_sub(*left);
        let open = || self.kind.lengths().iter().filter(move |&&(n, _)| n > elapsed);
        let weight: u32 = open().map(|&(_, w)| w as u32).sum();
        if weight == 0 {
            return;
        }
        let mut x = rng.random(weight);
        for &(n, w) in open() {
            if x < w as u32 {
                (self.total, *left) = (n, n - elapsed);
                return;
            }
            x -= w as u32;
        }
    }
}

/// The hidden durations of one Pokémon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Draws {
    /// Sleep.
    pub sleep: Drawn,
    /// Confusion.
    pub confusion: Drawn,
    /// Outrage, Petal Dance, ...
    pub locked: Drawn,
    /// Fire Spin, Infestation, ...
    pub trapped: Drawn,
}

/// What happened earlier that the state no longer says. It changes nothing
/// in the battle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Memory {
    /// Per side and stable id: how its hidden durations were drawn.
    pub draws: [[Draws; MAX_TEAM]; 2],
    /// Per side: the Pokémon (bit per stable id) that have been on the field.
    pub seen: [u8; 2],
}

/// An action still queued in the turn being played.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Queued {
    /// The side of the Pokémon that acts.
    pub side: SideId,
    /// Its stable id.
    pub id: u8,
    /// The move it will use and the target location (Showdown's
    /// `targetLoc`), if it is a move.
    pub mv: Option<(MoveId, i8)>,
    /// The gimmick chosen with it.
    pub gimmick: Option<Gimmick>,
    /// The stable id of the Pokémon it switches to, if it is a switch.
    pub switch_to: Option<u8>,
}

/// What a move would do to one target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetProbe {
    /// The move was aimed at it (directly or as a spread move).
    pub aimed: bool,
    /// It takes damage, or a status move does something.
    pub works: bool,
    /// Highest damage, not capped by its HP.
    pub max: u32,
    /// Lowest damage; only worked out if the highest one knocks out.
    pub min: u32,
    /// HP it loses at the highest roll (Focus Sash, Disguise, berries count);
    /// negative if it gains some (Water Absorb, Pollen Puff on a partner).
    pub lost: i32,
    /// It faints at the highest roll.
    pub ko_max: bool,
    /// It faints at the lowest roll.
    pub ko_min: bool,
    /// Hit chance in percent; 101: can't miss.
    pub accuracy: u8,
    /// Type effectiveness exponent (2: x4, -1: x0.5).
    pub type_mod: i8,
}

/// What a move would do now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoveProbe {
    /// By target, `2 * side + slot`.
    pub targets: [TargetProbe; 4],
    /// Its priority, in tenths (Quick Claw's kind of bonus is 1).
    pub priority: i16,
    /// Its type and category when used.
    pub ty: Option<Type>,
    /// See `ty`.
    pub category: Option<MoveCategory>,
    /// Critical-hit stage (0..=4), 4: certain.
    pub crit: u8,
    /// Change of the user's HP at the highest roll (recoil, drain, Life Orb,
    /// Rough Skin).
    pub user_hp: i32,
}

/// The battle as probes use it: no log, fixed dice.
#[derive(Clone, Debug)]
pub struct Prober {
    world: Battle,
    /// Action speed by `2 * side + slot`; `None`: no one able to act there.
    speeds: [Option<i32>; 4],
    /// Between turns: who still has to act is worked out, not read.
    idle: bool,
}

/// Moves whose probe would say nothing true: they answer what others do
/// this turn, call another move or land later.
fn unprobed(move_id: MoveId) -> bool {
    matches!(
        move_id,
        ids::COUNTER
            | ids::MIRROR_COAT
            | ids::METAL_BURST
            | ids::COMEUPPANCE
            | ids::FUTURE_SIGHT
            | ids::DOOM_DESIRE
            | ids::METRONOME
            | ids::COPYCAT
            | ids::SLEEP_TALK
            | ids::ME_FIRST
            | ids::QUASH
            | ids::AFTER_YOU
            | ids::INSTRUCT
    )
}

fn index(p: Position) -> usize {
    p.side.index() * 2 + (p.slot as usize & 1)
}

impl Prober {
    /// A prober for `battle` as it stands.
    pub fn new(battle: &Battle) -> Prober {
        let mut world = battle.quiet_copy();
        world.fresh_speeds = 0;
        let idle = !battle.mid_turn || battle.queue.as_slice().is_empty();
        let mut p = Prober { world, speeds: [None; 4], idle };
        p.read_speeds();
        p
    }

    fn read_speeds(&mut self) {
        for i in 0..4 {
            let at = Position::new(SideId::BOTH[i / 2], (i % 2) as u8);
            self.speeds[i] = match self.world.state.at(at) {
                Some(m) if !m.is_fainted() => {
                    let id = m.id;
                    Some(mon_action_speed(&mut self.world, MonRef { side: at.side, id }))
                }
                _ => None,
            };
        }
    }

    /// The Pokémon that would Mega Evolve if its side did so now: one per
    /// side, `user` if it can, else the first.
    pub fn mega_users(battle: &Battle, user: Option<Position>) -> [Option<Position>; 2] {
        SideId::BOTH.map(|side| {
            let s = battle.state.side(side);
            if s.gimmicks_used.contains(Gimmick::MegaEvolve) {
                return None;
            }
            let can = |slot: usize| s.active(slot).is_some_and(|m| !m.is_fainted() && m.can_mega_evo.is_some());
            user.filter(|u| u.side == side && can(u.slot as usize)).or_else(|| {
                (0..battle.format.active_per_side()).find(|&n| can(n)).map(|n| Position::new(side, n as u8))
            })
        })
    }

    /// The same if [`Prober::mega_users`] Mega Evolved now, the faster one
    /// first. `None` if no one can.
    pub fn mega_evolved(battle: &Battle, [a, b]: [Option<Position>; 2]) -> Option<Prober> {
        if a.is_none() && b.is_none() {
            return None;
        }
        let mut p = Prober::new(battle);
        let [sa, sb] = [a, b].map(|at| at.and_then(|at| p.speed(at)).unwrap_or(0));
        for at in if sb > sa { [b, a] } else { [a, b] }.into_iter().flatten() {
            mega::run_mega_evo(&mut p.world, at);
        }
        p.world.fresh_speeds = 0;
        p.read_speeds();
        Some(p)
    }

    /// The battle it asks.
    pub fn battle(&self) -> &Battle {
        &self.world
    }

    /// Showdown's `getActionSpeed()` now: items, abilities, paralysis,
    /// Tailwind and stages counted, negative under Trick Room (Champions).
    /// `None` for an empty slot or a fainted Pokémon.
    pub fn speed(&self, at: Position) -> Option<i32> {
        self.speeds[index(at)]
    }

    /// What `user`'s move in `slot` would do. `target`: whom a move with a
    /// chosen target is aimed at (spread moves hit whom they hit).
    /// `None` for an empty slot and for moves a probe can't answer: moves
    /// that don't act on a foe, and those of [`unprobed`].
    pub fn probe(&mut self, user: Position, slot: usize, target: Position) -> Option<MoveProbe> {
        let mon = self.world.state.at(user)?;
        let (id, move_id) = (mon.id, mon.moves.get(slot)?.id);
        let data = self.world.format.dex.moves.get(move_id.0 as usize)?;
        if unprobed(move_id) || !acts_on_foe(data.target) || self.world.state.at(target).is_none() {
            return None;
        }
        let priority = self.priority(MonRef { side: user.side, id }, slot, move_id, target);
        let first = self.run(user, move_id, target, (priority / 10) as i8, 0);
        let mut out = MoveProbe {
            priority,
            ty: first.move_state.ty.or(Some(data.ty)),
            category: first.move_state.category.or(Some(data.category)),
            crit: first.probe.crit,
            user_hp: hp(&first, user) as i32 - hp(&self.world, user) as i32,
            ..MoveProbe::default()
        };
        let spread = matches!(data.target, MoveTarget::AllAdjacent | MoveTarget::AllAdjacentFoes);
        let mut knocked = false;
        for side in SideId::BOTH {
            for s in 0..2u8 {
                let at = Position::new(side, s);
                let Some(before) = self.world.state.at(at) else { continue };
                let i = index(at);
                let hit = first.probe.raw[i] > 0;
                let aimed = at == target
                    || spread && at != user && (side != user.side || data.target == MoveTarget::AllAdjacent)
                    || hit && at != user;
                if !aimed {
                    continue;
                }
                let after = hp(&first, at);
                let t = &mut out.targets[i];
                *t = TargetProbe {
                    aimed,
                    works: hit || out.category == Some(MoveCategory::Status) && first.probe.worked[i],
                    max: first.probe.raw[i],
                    min: first.probe.raw[i],
                    lost: before.hp as i32 - after as i32,
                    ko_max: after == 0 && before.hp > 0,
                    ko_min: false,
                    accuracy: first.probe.accuracy[i],
                    type_mod: first.move_state.hit[i].type_mod as i8,
                };
                knocked |= t.ko_max;
            }
        }
        if knocked {
            let low = self.run(user, move_id, target, (priority / 10) as i8, 15);
            for side in SideId::BOTH {
                for s in 0..2u8 {
                    let at = Position::new(side, s);
                    let t = &mut out.targets[index(at)];
                    if t.aimed {
                        t.min = low.probe.raw[index(at)];
                        t.ko_min = t.ko_max && hp(&low, at) == 0;
                    }
                }
            }
        }
        Some(out)
    }

    /// The move's priority in tenths, as its action would be sorted.
    fn priority(&mut self, mon: MonRef, slot: usize, move_id: MoveId, target: Position) -> i16 {
        let Some(user) = super::position_of_mon(&self.world, mon) else { return 0 };
        let target_loc = super::targeting::loc_of(user, target);
        let kind = ActionKind::Move { slot: slot as u8, move_id, target_loc, gimmick: None };
        let mut action = Action::new(kind, Some(mon));
        queue::get_action_speed(&mut self.world, &mut action);
        let data = self.world.format.dex.move_(move_id);
        let relay = super::events::Relay::Num(0);
        let event = pikapro_data::Event::FractionalPriority;
        let extra = match super::events::move_event(&mut self.world, event, user, None, move_id, data, relay) {
            super::events::Relay::Num(n) => n.clamp(-10, 10) as i16,
            _ => 0,
        };
        action.priority as i16 * 10 + extra
    }

    /// Plays the move on a copy with damage roll `roll` (0: highest).
    fn run(&self, user: Position, move_id: MoveId, target: Position, priority: i8, roll: u8) -> Battle {
        let mut b = self.world.clone();
        b.rng = BattleRng::probe(roll);
        if self.idle {
            // Payback, Bolt Beak, Analytic: who is slower acts later (with a
            // move of the usual priority).
            let mine = self.speeds[index(user)].unwrap_or(0);
            b.queue.clear();
            for side in SideId::BOTH {
                for s in 0..2u8 {
                    let at = Position::new(side, s);
                    let Some(theirs) = self.speeds[index(at)] else { continue };
                    if at == user || priority < 0 || priority == 0 && theirs > mine {
                        continue;
                    }
                    let Some(id) = b.state.at(at).map(|m| m.id) else { continue };
                    let kind = ActionKind::Move { slot: 0, move_id: ids::SPLASH, target_loc: 0, gimmick: None };
                    b.queue.push(Action::new(kind, Some(MonRef { side, id })));
                }
            }
        }
        b.active_move = Some((user, move_id));
        abilities::misc::begin_move_action(&mut b, user, move_id);
        order::set_active_move(&mut b, move_id, None, Some(priority));
        b.order.source_ignores_ability = false;
        b.move_state.active_target = Some(target);
        let data = b.format.dex.move_(move_id);
        let typed;
        let data = match moves::modify_type(&b, user, move_id) {
            Some(ty) => {
                typed = pikapro_data::MoveData { ty, ..*data };
                &typed
            }
            None => data,
        };
        moves::use_move(&mut b, user, move_id, data, Some(target), None);
        b
    }
}

/// HP of whoever stands (or fell) at `at`.
fn hp(battle: &Battle, at: Position) -> u16 {
    battle.state.side(at.side).team.get(at.slot as usize).map_or(0, |m| m.hp)
}

fn acts_on_foe(target: MoveTarget) -> bool {
    matches!(
        target,
        MoveTarget::Normal
            | MoveTarget::Any
            | MoveTarget::AdjacentFoe
            | MoveTarget::AllAdjacent
            | MoveTarget::AllAdjacentFoes
            | MoveTarget::RandomNormal
    )
}

/// The moves whose `onTry` asks what the target is about to do.
pub(crate) fn waits_for_target(move_id: MoveId) -> bool {
    matches!(move_id, ids::SUCKER_PUNCH | ids::THUNDERCLAP | ids::UPPER_HAND)
}

/// The queued actions of `battle`, front first (moves and switches only).
pub(crate) fn queued(battle: &Battle) -> StackVec<Queued, { queue::QUEUE_CAPACITY }> {
    let mut out = StackVec::new();
    for a in battle.queue.as_slice() {
        let Some(mon) = a.mon else { continue };
        let q = Queued { side: mon.side, id: mon.id, ..Queued::default() };
        match a.kind {
            ActionKind::Move { move_id, target_loc, gimmick, .. } => {
                out.push(Queued { mv: Some((move_id, target_loc)), gimmick, ..q });
            }
            ActionKind::Switch { target } | ActionKind::InstaSwitch { target, .. } => {
                out.push(Queued { switch_to: Some(target.id), ..q });
            }
            _ => {}
        }
    }
    out
}

/// Notes how a hidden duration of the Pokémon at `at` was drawn.
pub(crate) fn remember(battle: &mut Battle, at: Position, field: fn(&mut Draws) -> &mut Drawn, kind: Draw, total: u8) {
    let Some(id) = battle.state.side(at.side).team.get(at.slot as usize).map(|m| m.id) else { return };
    *field(&mut battle.memory.draws[at.side.index()][id as usize % MAX_TEAM]) = Drawn { kind, total };
}

/// Draws every hidden duration again, given how long it has lasted: a copy
/// played for search then doesn't know what a player can't.
pub(crate) fn redraw_hidden(battle: &mut Battle) {
    for side in SideId::BOTH {
        for m in battle.state.sides[side.index()].team.iter_mut() {
            let d = &mut battle.memory.draws[side.index()][m.id as usize % MAX_TEAM];
            if let Status::Sleep { turns } = &mut m.status {
                d.sleep.redraw(turns, &mut battle.rng);
            }
            let c = &mut m.volatile_counters;
            if m.volatiles.has(Volatiles::CONFUSION) {
                d.confusion.redraw(&mut c.confusion, &mut battle.rng);
            }
            if m.volatiles.has(Volatiles::LOCKED_MOVE) {
                d.locked.redraw(&mut c.locked_true_duration, &mut battle.rng);
            }
            if m.volatiles.has(Volatiles::PARTIALLY_TRAPPED) {
                d.trapped.redraw(&mut c.partially_trapped, &mut battle.rng);
            }
        }
    }
}
