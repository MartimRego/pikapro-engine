//! What-if questions about a position, for encoders and search: what would
//! this move do to that target now, who is faster, what is still queued.
//!
//! A probe plays the move on a copy of the battle through the real move
//! pipeline ([`moves::use_move`]) with fixed dice ([`BattleRng::probe`]): it
//! hits, as often as it can, deals the highest roll and triggers no
//! chance-based extra; once without and once with critical hits. So
//! abilities, items, weather, screens, type changes, immunities, Focus Sash
//! and the like count exactly as in the battle. Each hit leaves what its 16
//! rolls share ([`Rolls`]), from which the chance of a knock-out follows
//! ([`ko`]). It never touches the battle itself.
//!
//! Three things a move waits for are taken as given: Sucker Punch's (and
//! Thunderclap's, Upper Hand's) target is about to attack, a two-turn move
//! is already charged, and nothing has redirected the move yet. Counter and
//! its kind answer the target's own moves ([`Prober::answer`]).
//!
//! For encoders: mechanics never read any of it (hence the floats).
#![allow(clippy::float_arithmetic)]

use pikapro_data::gen9::moves as ids;
use pikapro_data::{MoveCategory, MoveId, MoveTarget, Type};

pub use super::ko::{Hit, Hits, Rolls};
use super::queue::{self, Action, ActionKind, MonRef};
use super::seen::Shown;
use super::{abilities, items, ko, mega, mon_action_speed, moves, multiturn, order, tera};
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
    /// Every hit, in order.
    pub hits: Hits,
    /// Weight of each number of hits.
    pub counts: [u8; 11],
    /// Chance in a thousand that each hit after the first lands; 0: they all
    /// do.
    pub later_accuracy: u16,
    /// It works one time in this many (Protect used again); 0: always.
    pub one_in: u16,
    /// It changed who acts when (After You, Quash, Instruct).
    pub queue_moved: bool,
    /// The targets (bit per place) holding a Focus Band.
    pub may_hold: u8,
    /// The last damage calculation, until its hit is recorded.
    pub rolls: Option<Rolls>,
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
    /// Per side: what the log has shown of its Pokémon.
    pub shown: [Shown; 2],
    /// Whose chosen move the last `|move|` line is, if it is one.
    pub line: Option<(crate::state::Position, u8)>,
    /// By side and slot: whom the Pokémon whose Wish or Future Sight is on
    /// its way there looked like (its id).
    pub wish_by: [[u8; 2]; 2],
    /// The same for Future Sight.
    pub future_by: [[u8; 2]; 2],
    /// What that move cost its user extra for whom it was aimed at
    /// (Pressure): move slot, PP.
    pub extra_pp: (u8, u8),
    /// Per side and stable id: how much less and more than it has its
    /// substitute could have for all the log says, in half points.
    pub substitute: [[(u16, u16); MAX_TEAM]; 2],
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
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TargetProbe {
    /// The move was aimed at it (directly or as a spread move).
    pub aimed: bool,
    /// It takes damage, or a status move does something.
    pub works: bool,
    /// Highest damage: most hits, highest rolls, no critical hit; not
    /// capped by its HP (but hits after it has fallen may be missing).
    pub max: u32,
    /// Lowest damage: fewest hits, lowest rolls.
    pub min: u32,
    /// Highest damage with critical hits.
    pub max_crit: u32,
    /// Average damage, critical hits and numbers of hits by their chances.
    pub mean: f32,
    /// HP it loses at the highest roll (Focus Sash, Disguise, berries count);
    /// negative if it gains some (Water Absorb, Pollen Puff on a partner).
    pub lost: i32,
    /// The chance that a move that hits knocks it out: over damage rolls,
    /// critical hits, the number of hits and the HP it may have.
    pub ko: f32,
    /// The chance that it breaks its substitute.
    pub breaks: f32,
    /// Hit chance in percent; 101: can't miss.
    pub accuracy: u8,
    /// Type effectiveness exponent (2: x4, -1: x0.5).
    pub type_mod: i8,
    /// Chance of a critical hit on it (0 with Shell Armor or no damage).
    pub crit: f32,
}

/// What a move would do now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MoveProbe {
    /// By target, `2 * side + slot`.
    pub targets: [TargetProbe; 4],
    /// It does something: to a target, its user, a side or the field.
    pub works: bool,
    /// It works one time in this many (Protect used again).
    pub one_in: u16,
    /// Its priority, in tenths (Quick Claw's kind of bonus is 1).
    pub priority: i16,
    /// Its type and category when used.
    pub ty: Option<Type>,
    /// See `ty`.
    pub category: Option<MoveCategory>,
    /// Chance of a critical hit on a target that doesn't prevent it.
    pub crit: f32,
    /// The fewest and most hits.
    pub hits: (u8, u8),
    /// Change of the user's HP at the highest roll (recoil, drain, Life Orb,
    /// Rough Skin).
    pub user_hp: i32,
    /// It is worked out from what the target's own moves would do (Counter).
    pub answer: bool,
}

impl MoveProbe {
    /// The chance of a critical hit on any one of those it hits.
    pub fn crit_chance(&self) -> f32 {
        let hit = self.targets.iter().filter(|t| t.max > 0).map(|t| t.crit).reduce(f32::max);
        hit.unwrap_or(self.crit)
    }
}

/// The battle as probes use it: no log, fixed dice.
#[derive(Clone, Debug)]
pub struct Prober {
    world: Battle,
    /// Action speed by `2 * side + slot`; `None`: no one able to act there.
    speeds: [Option<i32>; 4],
    /// The fewest and most HP each can have.
    hp: [(u16, u16); 4],
    /// The same of their substitutes, in half points.
    substitute: [(u16, u16); 4],
    /// Between turns: who still has to act is worked out, not read.
    idle: bool,
    /// Where moves are played.
    scratch: Option<Box<Battle>>,
}

/// What a probe plays.
#[derive(Clone, Copy)]
enum Play {
    /// `user` uses a move.
    Move { user: Position, move_id: MoveId, target: Position, priority: i8 },
    /// Future Sight lands.
    Lands { target: Position, fm: crate::state::FutureMove },
}

/// Moves whose probe would say nothing: they call a move no one knows, or
/// the one their target is about to use.
fn unprobed(move_id: MoveId) -> bool {
    matches!(move_id, ids::METRONOME | ids::ME_FIRST | ids::SLEEP_TALK)
}

/// Moves that return the damage their user took this turn.
fn answers(move_id: MoveId) -> bool {
    matches!(move_id, ids::COUNTER | ids::MIRROR_COAT | ids::METAL_BURST | ids::COMEUPPANCE)
}

/// Showdown's `critMult`: a critical hit one time in this many, by stage.
const ONE_CRIT_IN: [u8; 5] = [0, 24, 8, 2, 1];

fn index(p: Position) -> usize {
    p.side.index() * 2 + (p.slot as usize & 1)
}

fn place(i: usize) -> Position {
    Position::new(SideId::BOTH[i / 2], (i % 2) as u8)
}

impl Prober {
    /// A prober for `battle` as it stands, everyone's HP known.
    pub fn new(battle: &Battle) -> Prober {
        let mut world = battle.quiet_copy();
        world.fresh_speeds = 0;
        let idle = !battle.mid_turn || battle.queue.as_slice().is_empty();
        let mut p = Prober { world, speeds: [None; 4], hp: [(0, 0); 4], substitute: [(0, 0); 4], idle, scratch: None };
        for i in 0..4 {
            if let Some(m) = battle.state.at(place(i)) {
                p.hp[i] = (m.hp, m.hp);
                let halves = m.volatile_counters.substitute_hp_halves;
                p.substitute[i] = (halves, halves);
            }
        }
        p.read_speeds();
        p
    }

    /// A prober for what a player knows.
    pub fn of_seen(seen: &super::seen::Seen) -> Prober {
        let mut p = Prober::new(&seen.battle);
        for i in 0..4 {
            let k = &seen.known[i / 2][i % 2];
            (p.hp[i], p.substitute[i]) = (k.hp, k.substitute);
        }
        p
    }

    fn read_speeds(&mut self) {
        for i in 0..4 {
            let at = place(i);
            self.speeds[i] = match self.world.state.at(at) {
                Some(m) if !m.is_fainted() => {
                    let id = m.id;
                    Some(mon_action_speed(&mut self.world, MonRef { side: at.side, id }))
                }
                _ => None,
            };
        }
    }

    /// The gimmick each active Pokémon could use with its next move.
    pub fn gimmicks(battle: &Battle) -> [Option<Gimmick>; 4] {
        core::array::from_fn(|i| {
            let at = place(i);
            let side = battle.state.side(at.side);
            side.active(at.slot as usize).filter(|m| !m.is_fainted())?;
            let g = crate::legal::available_gimmicks::<false>(battle, side, at.slot as usize);
            [Gimmick::MegaEvolve, Gimmick::Terastallize].into_iter().find(|&x| g.contains(x))
        })
    }

    /// The same once `who` (at most one per side) have Mega Evolved or
    /// Terastallized, the faster one first.
    pub fn after_gimmicks(&self, who: [Option<(Position, Gimmick)>; 2]) -> Prober {
        let mut p = Prober { world: self.world.clone(), scratch: None, ..*self };
        let speed = |x: Option<(Position, Gimmick)>| x.and_then(|(at, _)| self.speed(at)).unwrap_or(0);
        let [a, b] = who;
        for (at, gimmick) in if speed(b) > speed(a) { [b, a] } else { [a, b] }.into_iter().flatten() {
            match gimmick {
                Gimmick::MegaEvolve => mega::run_mega_evo(&mut p.world, at),
                Gimmick::Terastallize => tera::terastallize(&mut p.world, at),
            }
        }
        p.world.fresh_speeds = 0;
        p.read_speeds();
        p
    }

    /// Whether nothing but the Pokémon at `changed` differs from `other`:
    /// what the rest do to each other is then the same.
    pub fn same_but(&self, other: &Prober, changed: [bool; 4]) -> bool {
        let (a, b) = (&self.world.state, &other.world.state);
        a.field == b.field
            && (0..4).all(|i| {
                let at = place(i);
                changed[i] || a.at(at) == b.at(at) && self.speeds[i] == other.speeds[i]
            })
            && SideId::BOTH.iter().all(|&s| {
                // (Auras, Flower Gift and the like reach others.)
                let reaches = |p: &Prober| p.world.state.side(s).team.iter().take(2).any(|m| reaches_others(m.ability));
                a.side(s).conditions == b.side(s).conditions && !reaches(self) && !reaches(other)
            })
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

    /// The move `user` would really use: the one Copycat copies.
    fn called(&self, move_id: MoveId) -> Option<MoveId> {
        if move_id != ids::COPYCAT {
            return Some(move_id);
        }
        let last = self.world.order.last_move?;
        order::copycat_can_call(&self.world, last).then_some(last)
    }

    /// What `user`'s move in `slot` would do. `target`: whom a move with a
    /// chosen target is aimed at (spread moves hit whom they hit; a move for
    /// its user, a side or the field ignores it). `None` for an empty slot
    /// and for moves a probe can't answer ([`unprobed`]).
    pub fn probe(&mut self, user: Position, slot: usize, target: Position) -> Option<MoveProbe> {
        let mon = self.world.state.at(user)?;
        let (id, chosen) = (mon.id, mon.moves.get(slot)?.id);
        let target = if aims(self.world.format.dex.moves.get(chosen.0 as usize)?.target) { target } else { user };
        if unprobed(chosen) || self.world.state.at(target).is_none() {
            return None;
        }
        let priority = self.priority(MonRef { side: user.side, id }, slot, chosen, target);
        let Some(move_id) = self.called(chosen) else {
            // Copycat with nothing to copy.
            return Some(MoveProbe { priority, ..MoveProbe::default() });
        };
        if answers(move_id) {
            let data = self.world.format.dex.move_(move_id);
            let (ty, category) = (Some(data.ty), Some(data.category));
            return Some(MoveProbe { priority, ty, category, answer: true, ..MoveProbe::default() });
        }
        let data = self.world.format.dex.moves.get(move_id.0 as usize)?;
        let play = if matches!(move_id, ids::FUTURE_SIGHT | ids::DOOM_DESIRE) {
            // As it will land, on whom it is aimed at now.
            let fm = crate::state::FutureMove { move_id, source_side: user.side, source_id: id, ending_turn: 0 };
            Play::Lands { target, fm }
        } else {
            Play::Move { user, move_id, target, priority: (priority / 10) as i8 }
        };
        let mut out = self.read(user, target, data, priority, play);
        if matches!(move_id, ids::FUTURE_SIGHT | ids::DOOM_DESIRE) {
            // It fails while another is on its way there.
            let waiting = self.world.state.side(target.side).future_moves[target.slot as usize].is_some();
            out.works = !waiting;
            if waiting {
                out.targets = Default::default();
            }
        }
        Some(out)
    }

    /// What the attack on its way to `target` (Future Sight) would do if it
    /// landed now.
    pub fn incoming(&mut self, target: Position) -> Option<TargetProbe> {
        let fm = self.world.state.side(target.side).future_moves[target.slot as usize]?;
        self.world.state.at(target)?;
        let data = self.world.format.dex.moves.get(fm.move_id.0 as usize)?;
        let out = self.read(target, target, data, 0, Play::Lands { target, fm });
        Some(out.targets[index(target)])
    }

    /// Reads what a move did off playing it, by damage roll.
    fn read(
        &mut self,
        user: Position,
        target: Position,
        data: &pikapro_data::MoveData,
        priority: i16,
        play: Play,
    ) -> MoveProbe {
        let mut b = self.scratch.take().unwrap_or_else(|| Box::new(self.world.clone()));
        let did = self.play(&mut b, play, 0);
        let first = &*b;
        let record = first.probe;
        let state = first.move_state;
        let left: [u16; 4] = core::array::from_fn(|i| hp(first, place(i)));
        let used = first.active_move;
        let future = user == target && record.raw[index(user)] > 0;
        let crit = ONE_CRIT_IN[record.crit.min(4) as usize];
        let most = (1..11).rev().find(|&k| record.counts[k] > 0).unwrap_or(1) as u8;
        // A status move that leaves everything as it was did nothing,
        // whatever it returned (Synthesis at full HP, a stat at its lowest).
        let status = state.category.or(Some(data.category)) == Some(MoveCategory::Status);
        let mut idle = status && !changed(&self.world, first, user);
        // (Ally Switch leaves its mark on the user even with no one to swap
        // with.)
        idle |= matches!(first.active_move, Some((_, ids::ALLY_SWITCH)))
            && first.state.side(user.side).team.iter().map(|m| m.id).eq(self
                .world
                .state
                .side(user.side)
                .team
                .iter()
                .map(|m| m.id));
        let mut out = MoveProbe {
            priority,
            ty: state.ty.or(Some(data.ty)),
            category: state.category.or(Some(data.category)),
            crit: if crit == 0 { 0.0 } else { 1.0 / crit as f32 },
            user_hp: left[index(user)] as i32 - hp(&self.world, user) as i32,
            one_in: record.one_in.max(1),
            hits: ((1..11).find(|&k| record.counts[k] > 0).unwrap_or(1) as u8, most),
            works: did && !idle,
            ..MoveProbe::default()
        };
        if record.later_accuracy > 0 {
            out.hits.0 = 1;
        }
        // Critical hits, unless they are certain (then the first run had
        // them) or change nothing.
        let hurts = record.raw.iter().any(|&d| d > 0);
        let second = (hurts && crit > 1).then(|| {
            self.play(&mut b, play, BattleRng::CRIT);
            let left: [u16; 4] = core::array::from_fn(|i| hp(&b, place(i)));
            (b.probe.hits, left, b.move_state.hit.map(|h| h.crit))
        });
        // A move of several hits that ended early on a knock-out: its later
        // hits, from the lowest rolls.
        let low = (most > 1 && (record.hits.len() as u8) < most).then(|| {
            self.play(&mut b, play, 15);
            b.probe.hits
        });
        self.scratch = Some(b);
        let spread = matches!(data.target, MoveTarget::AllAdjacent | MoveTarget::AllAdjacentFoes);
        for i in 0..4 {
            let at = place(i);
            let Some(before) = self.world.state.at(at) else { continue };
            let hit = record.raw[i] > 0;
            let worked = record.worked[i] && !idle;
            let aimed = (at != user || future)
                && (at == target && aims(data.target)
                    || spread && (at.side != user.side || data.target == MoveTarget::AllAdjacent)
                    || hit
                    || worked);
            out.works |= hit || worked;
            if !aimed {
                continue;
            }
            let after = left[i];
            let mine = |all: &Hits| -> Hits {
                let mut list = *all;
                list.retain(|h| h.target as usize == i);
                list
            };
            let mut plain = mine(&record.hits);
            let mut crits = second.as_ref().map(|(hits, ..)| mine(hits)).unwrap_or_default();
            // (Dragon Darts: one hit each.)
            let split = plain.len() < record.hits.len();
            let counts = if split {
                let mut one = [0; 11];
                one[plain.len().min(10)] = 1;
                one
            } else {
                record.counts
            };
            if let Some(low) = &low {
                let more = mine(low);
                for list in [&mut plain, &mut crits] {
                    for k in list.len()..more.len() {
                        if !list.is_empty() {
                            list.push(more[k]);
                        }
                    }
                }
            }
            // A Pokémon that can't fall now can have less HP than the
            // probe's (a percentage): only at its full HP does that matter.
            let holds =
                before.volatiles.has(Volatiles::ENDURE) || matches!(used, Some((_, ids::FALSE_SWIPE | ids::HOLD_BACK)));
            let case = ko::Case {
                hits: [&plain, &crits],
                after: [after, second.as_ref().map_or(after, |(_, left, _)| left[i])],
                counts,
                later: if record.later_accuracy > 0 { record.later_accuracy as f32 / 1000.0 } else { 1.0 },
                crit: match (&second, crit) {
                    (Some((.., crit_on)), _) if crit_on[i] => 1.0 / crit as f32,
                    _ => 0.0,
                },
                hp: self.hp[i],
                max_hp: before.max_hp(),
                band: if record.may_hold >> i & 1 != 0 { 0.1 } else { 0.0 },
                substitute: before.volatiles.has(Volatiles::SUBSTITUTE).then_some(self.substitute[i]),
            };
            let c = ko::chances(&case);
            let sum = |list: &[Hit], roll: u32| -> u32 { list.iter().map(|h| h.rolls.damage(roll)).sum() };
            let fewest = (out.hits.0 as usize).min(plain.len());
            out.targets[i] = TargetProbe {
                aimed,
                works: hit || worked,
                max: sum(&plain, 0),
                min: sum(&plain[..if split { plain.len() } else { fewest }], 15),
                max_crit: if case.crit > 0.0 { sum(&crits, 0) } else { sum(&plain, 0) },
                mean: c.mean,
                lost: before.hp as i32 - after as i32,
                ko: if holds { 0.0 } else { c.ko.min(1.0) },
                breaks: c.breaks.min(1.0),
                accuracy: record.accuracy[i],
                type_mod: state.hit[i].type_mod,
                crit: match crit {
                    _ if !hit => 0.0,
                    1 => 1.0,
                    _ => case.crit,
                },
            };
        }
        out
    }

    /// What Counter, Mirror Coat, Metal Burst or Comeuppance gives back to
    /// `target`, given what each of `target`'s moves would do to its user:
    /// the least and the most it can return if one of them hits.
    pub fn answer(
        &self,
        user: Position,
        move_id: MoveId,
        target: Position,
        moves: &[Option<MoveProbe>; 4],
    ) -> TargetProbe {
        let mut t = TargetProbe { aimed: true, accuracy: 101, ..TargetProbe::default() };
        let (u, i) = (index(user), index(target));
        let alive = hp(&self.world, user) as u32;
        // Typeless damage but for Counter (Fighting) and Mirror Coat
        // (Psychic), which immune types take none of.
        let ty = self.world.format.dex.move_(move_id).ty;
        let mut asked = self.world.clone();
        if self.world.state.at(target).is_none() || !super::events::run_immunity(&mut asked, target, ty, false) {
            return t;
        }
        let (mut n, mut kos) = (0.0f32, 0.0f32);
        for m in moves.iter().flatten() {
            let hit = &m.targets[u];
            let fits = match move_id {
                ids::COUNTER => m.category == Some(MoveCategory::Physical),
                ids::MIRROR_COAT => m.category == Some(MoveCategory::Special),
                _ => true,
            };
            // It must live through the hit.
            if !fits || m.answer || hit.max == 0 || hit.min >= alive {
                continue;
            }
            let back = |d: u32| if matches!(move_id, ids::COUNTER | ids::MIRROR_COAT) { 2 * d } else { 3 * d / 2 };
            let (lo, hi) = (back(hit.min), back(hit.max.min(alive - 1)));
            t.max = t.max.max(hi);
            t.min = if t.works { t.min.min(lo) } else { lo };
            t.works = true;
            n += 1.0;
            let mean = (hit.mean as u32).clamp(hit.min, alive - 1);
            t.mean += back(mean) as f32;
            kos += if back(mean) >= self.hp[i].1 as u32 { 1.0 - hit.ko } else { 0.0 };
        }
        if n > 0.0 {
            t.mean /= n;
            t.ko = kos / n;
        }
        (t.max_crit, t.lost) = (t.max, (t.max as i32).min(hp(&self.world, target) as i32));
        t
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

    /// Plays it in `b` with damage roll `roll` (0: highest). Whether it did
    /// anything, as `useMove` says.
    fn play(&self, b: &mut Battle, play: Play, roll: u8) -> bool {
        b.reload(&self.world);
        b.rng = BattleRng::probe(roll);
        let (user, move_id, target, priority) = match play {
            Play::Move { user, move_id, target, priority } => (user, move_id, target, priority),
            Play::Lands { target, fm } => {
                b.queue.clear();
                if b.state.side(fm.source_side).position_of(fm.source_id).is_some() {
                    multiturn::future_move_hit(b, target, fm);
                }
                return true;
            }
        };
        if self.idle {
            // Payback, Bolt Beak, Analytic: who is slower acts later (with a
            // move of the usual priority).
            let mine = self.speeds[index(user)].unwrap_or(0);
            b.queue.clear();
            for i in 0..4 {
                let at = place(i);
                let Some(theirs) = self.speeds[i] else { continue };
                if at == user || priority < 0 || priority == 0 && theirs > mine {
                    continue;
                }
                let Some(id) = b.state.at(at).map(|m| m.id) else { continue };
                let kind = ActionKind::Move { slot: 0, move_id: ids::SPLASH, target_loc: 0, gimmick: None };
                b.queue.push(Action::new(kind, Some(MonRef { side: at.side, id })));
            }
        }
        b.active_move = Some((user, move_id));
        abilities::misc::begin_move_action(b, user, move_id);
        order::set_active_move(b, move_id, None, Some(priority));
        b.order.source_ignores_ability = false;
        b.move_state.active_target = Some(target);
        let data = b.format.dex.move_(move_id);
        let typed;
        let data = match moves::modify_type(b, user, move_id) {
            Some(ty) => {
                typed = pikapro_data::MoveData { ty, ..*data };
                &typed
            }
            None => data,
        };
        let queued = b.queue;
        let did = moves::use_move(b, user, move_id, data, Some(target), None);
        b.probe.queue_moved = b.queue.as_slice() != queued.as_slice();
        b.active_move = Some((user, move_id));
        did
    }
}

/// Abilities whose effect on moves reaches Pokémon other than their holder.
fn reaches_others(ability: pikapro_data::AbilityId) -> bool {
    use pikapro_data::gen9::abilities as a;
    matches!(
        ability,
        a::FAIRY_AURA
            | a::DARK_AURA
            | a::AURA_BREAK
            | a::FLOWER_GIFT
            | a::FLOWER_VEIL
            | a::BATTERY
            | a::POWER_SPOT
            | a::STEELY_SPIRIT
            | a::FRIEND_GUARD
            | a::SWEET_VEIL
            | a::AROMA_VEIL
            | a::PASTEL_VEIL
            | a::PLUS
            | a::MINUS
            | a::NEUTRALIZING_GAS
            | a::CLOUD_NINE
            | a::AIR_LOCK
            | a::LIGHTNING_ROD
            | a::STORM_DRAIN
            | a::DAZZLING
            | a::QUEENLY_MAJESTY
            | a::ARMOR_TAIL
            | a::UNNERVE
            | a::AS_ONE_GLASTRIER
            | a::AS_ONE_SPECTRIER
            | a::VICTORY_STAR
            | a::SWORD_OF_RUIN
            | a::TABLETS_OF_RUIN
            | a::VESSEL_OF_RUIN
            | a::BEADS_OF_RUIN
            | a::DAMP
            | a::MEGA_SOL
    )
}

/// HP of whoever stands (or fell) at `at`.
fn hp(battle: &Battle, at: Position) -> u16 {
    battle.state.side(at.side).team.get(at.slot as usize).map_or(0, |m| m.hp)
}

/// Whether a move of this kind is aimed at someone in particular.
fn aims(target: MoveTarget) -> bool {
    matches!(
        target,
        MoveTarget::Normal
            | MoveTarget::Any
            | MoveTarget::AdjacentFoe
            | MoveTarget::AllAdjacent
            | MoveTarget::AllAdjacentFoes
            | MoveTarget::RandomNormal
            | MoveTarget::AdjacentAlly
            | MoveTarget::AdjacentAllyOrSelf
            | MoveTarget::Scripted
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

/// Notes a hit of a probed move on `target`, before its damage is dealt.
pub(crate) fn record_hit(battle: &mut Battle, target: Position, damage: Option<u32>, on_substitute: bool) {
    let rolls = battle.probe.rolls.take();
    let Some(damage) = damage else { return };
    let i = index(target);
    let before = hp(battle, target);
    let fixed = Rolls { base: damage, fixed: true, ..Rolls::default() };
    let rolls = rolls.filter(|_| damage > 0).unwrap_or(fixed);
    battle.probe.raw[i] += damage;
    if !battle.probe.hits.is_full() {
        battle.probe.hits.push(Hit { target: i as u8, on_substitute, before, rolls });
    }
}

/// The last hit of a probed move took no HP off `target` (Disguise, Ice
/// Face).
pub(crate) fn absorbed(battle: &mut Battle, target: Position) {
    let i = index(target);
    let raw = &mut battle.probe.raw[i];
    if let Some(h) = battle.probe.hits.iter_mut().rev().find(|h| h.target as usize == i) {
        *raw = raw.saturating_sub(h.rolls.damage(0));
        h.rolls = Rolls { fixed: true, ..Rolls::default() };
    }
}

/// Whether a status move changed anything that matters between `a` and `b`.
fn changed(a: &Battle, b: &Battle, user: Position) -> bool {
    let (x, y) = (&a.state, &b.state);
    let mover = x.at(user).map(|m| (user.side, m.id));
    x.field != y.field
        || b.probe.queue_moved
        || SideId::BOTH.iter().any(|&s| {
            let (p, q) = (x.side(s), y.side(s));
            p.conditions != q.conditions
                || p.future_moves != q.future_moves
                || p.active != q.active
                || p.team.iter().zip(q.team.iter()).any(|(m, n)| {
                    let (c, d) = (&m.volatile_counters, &n.volatile_counters);
                    m.id != n.id
                        || m.hp != n.hp
                        || m.status != n.status
                        || m.boosts != n.boosts
                        || m.volatiles.bits() != n.volatiles.bits()
                        || m.item != n.item
                        || m.ability != n.ability
                        || m.types != n.types
                        || m.stats != n.stats
                        || m.species != n.species
                        || m.switch_flag != n.switch_flag
                        || m.force_switch_flag != n.force_switch_flag
                        || (c.types, c.added_type, c.stockpile_layers) != (d.types, d.added_type, d.stockpile_layers)
                        || (c.encore_move, c.disable_move, c.helping_hand) != (d.encore_move, d.disable_move, d.helping_hand)
                        // (Pressure takes more of the user's own PP.)
                        || m.moves.iter().zip(n.moves.iter()).any(|(o, r)| {
                            o.id != r.id || o.disabled != r.disabled || o.pp != r.pp && mover != Some((s, m.id))
                        })
                })
        })
}

/// Whether `target`'s substitute stands: what it has left is then worked
/// out from the rolls of each hit it takes.
#[inline]
pub(crate) fn behind_substitute(battle: &Battle, target: Position) -> bool {
    battle.state.at(target).is_some_and(|m| m.volatiles.has(Volatiles::SUBSTITUTE))
}

/// A substitute is about to take `halves`: how far off a player's guess of
/// what it has left can be grows by the damage roll.
pub(crate) fn substitute_hit(battle: &mut Battle, target: Position, halves: Option<u32>) {
    let rolls = battle.probe.rolls.take();
    let (Some(rolls), Some(halves)) = (rolls, halves) else { return };
    let Some(m) = battle.state.at(target) else { return };
    let (id, left) = (m.id as usize % MAX_TEAM, m.volatile_counters.substitute_hp_halves as u32);
    let (below, above) = &mut battle.memory.substitute[target.side.index()][id];
    let after = left.saturating_sub(halves);
    *below += (2 * rolls.damage(0)).saturating_sub(halves) as u16;
    *above += halves.saturating_sub(2 * rolls.damage(15)) as u16;
    // It still stands: it has at least half a point.
    *below = (*below).min(after.saturating_sub(1) as u16);
}

/// Notes the numbers of hits a move can have (`effects::hit_count`).
pub(crate) fn record_hit_counts(battle: &mut Battle, user: Position, data: &pikapro_data::MoveData) {
    let loaded = items::has_item(battle, user, pikapro_data::gen9::items::LOADED_DICE);
    let mut counts = [0u8; 11];
    match data.multihit {
        None => counts[1] = 1,
        // 7, 7, 3 and 3 times in 20; Loaded Dice makes 2 and 3 a 4 or a 5.
        Some((2, 5)) if loaded => (counts[4], counts[5]) = (10, 10),
        Some((2, 5)) => counts[2..6].copy_from_slice(&[7, 7, 3, 3]),
        Some((10, 10)) if loaded => counts[4..11].fill(1),
        Some((min, max)) => counts[min.min(10) as usize..=max.min(10) as usize].fill(1),
    }
    battle.probe.counts = counts;
}

/// Draws every hidden duration again, given how long it has lasted: a copy
/// played for search then doesn't know what a player can't. For the sides
/// in `hp` also what their foe can't tell of HP and substitutes: any of the
/// values that show as the true one does.
pub(crate) fn redraw_hidden(battle: &mut Battle, hp: [bool; 2]) {
    let mechanics = battle.format().mechanics;
    let active = battle.format().active_per_side();
    let one_of = |(lo, hi): (u16, u16), rng: &mut BattleRng| lo + rng.random((hi - lo) as u32 + 1) as u16;
    for side in SideId::BOTH.into_iter().filter(|s| hp[s.index()]) {
        for (i, m) in battle.state.sides[side.index()].team.iter_mut().enumerate() {
            // On the bench what is known is what it left with, and that
            // Regenerator healed a third since.
            let (old, max) = (m.hp, m.max_hp());
            let left = battle.memory.shown[side.index()].left[m.id as usize % MAX_TEAM].as_mut();
            let left = left.filter(|l| i >= active && l.hp.1 == max && (1..=old).contains(&l.hp.0));
            let since = left.as_ref().map_or(0, |l| if l.hp.0 < old && old == max { max / 3 } else { old - l.hp.0 });
            let range = super::seen::hp_range(mechanics, left.as_ref().map_or(old, |l| l.hp.0), max);
            if range.0 < range.1 {
                let hp = one_of(range, &mut battle.rng);
                m.hp = (hp + since).min(max);
                if let Some(l) = left {
                    l.hp.0 = hp;
                }
            }
            if m.volatiles.has(Volatiles::SUBSTITUTE) {
                let (below, above) = &mut battle.memory.substitute[side.index()][m.id as usize % MAX_TEAM];
                let left = &mut m.volatile_counters.substitute_hp_halves;
                let (lo, hi) = (left.saturating_sub(*below).max(1), *left + *above);
                *left = one_of((lo, hi), &mut battle.rng);
                (*below, *above) = (*left - lo, hi - *left);
            }
        }
    }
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
