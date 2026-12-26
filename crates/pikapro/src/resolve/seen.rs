//! The battle as one of its players knows it.
//!
//! A player sees its own team as it is, and of the foe's what the log has
//! shown: HP as a percentage, a disguise instead of the Zoroark under it,
//! no choice it has made, and of the six Pokémon it chose from only those
//! that came in. Both teams' sets are taken as known (the matchup is
//! given), so whoever may still wait in the back is one of the rest, as
//! they started. Nobody sees how long a sleep was drawn to last or what a
//! substitute has left.
//!
//! [`Battle::as_seen_by`] gives a battle with every such secret replaced by
//! something the log implies: two battles whose logs read the same to the
//! player give the same one. Encoders read only that.

use std::sync::Arc;

use pikapro_data::gen9::abilities as a;
use pikapro_data::gen9::items;
use pikapro_data::gen9::moves as ids;
use pikapro_data::{ItemId, MoveId, MoveTarget, Stat};

use super::queue::{Action, ActionKind, MonRef};
use super::{events, probe};
use crate::battle::Battle;
use crate::event::EventLog;
use crate::format::Mechanics;
use crate::legal::LegalActions;
use crate::rng::BattleRng;
use crate::state::{AbilityState, MAX_TEAM, MoveResult, PokemonState, Position, SideId, Status, Volatiles, Weather};
use crate::util::StackVec;

/// Both teams as they were when the battle started, before the picked
/// Pokémon went in, by stable id.
pub(crate) type Roster = [StackVec<PokemonState, MAX_TEAM>; 2];

/// How a Pokémon last looked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Look {
    /// The HP shown, in the shower's own HP and max HP.
    pub hp: (u16, u16),
    /// Its status.
    pub status: Status,
}

/// What the log has shown of one side's Pokémon, by stable id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Shown {
    /// Bit per Pokémon that has been on the field as itself.
    pub seen: u8,
    /// Bit per Pokémon that was on the field when the battle started, as
    /// the foe saw it.
    pub led: u8,
    /// The turn each was first seen, plus one; 0: never.
    pub since: [u16; MAX_TEAM],
    /// Whom each last looked like, plus one; 0: itself.
    pub face: [u8; MAX_TEAM],
    /// How each looked when a disguised teammate last left the field as it.
    pub posed: [Option<Look>; MAX_TEAM],
    /// How each looked when it last left the field undisguised, before
    /// Regenerator.
    pub left: [Option<Look>; MAX_TEAM],
    /// Bit per Pokémon a move has damaged since it came in (a disguise
    /// would have dropped).
    pub hit: u8,
    /// Bit per disguised Pokémon that gave itself away: a move its disguise
    /// doesn't have, or HP its disguise didn't have.
    pub exposed: u8,
    /// Whom each one's last chosen move was aimed at, as its `|move|` line
    /// says (relative to the user, like a choice); 0: the line doesn't.
    pub aim: [i8; MAX_TEAM],
    /// Bit per Pokémon whose action got a random target.
    pub random: u8,
    /// Bit per Pokémon whose last move had one.
    pub random_last: u8,
    /// How often each has been hit, by whom it looked like.
    pub attacked: [u8; MAX_TEAM],
    /// How often each has been hit since it came in.
    pub lately: [u8; MAX_TEAM],
    /// PP Pressure took from each one's moves without the log telling, as it
    /// didn't say whom the move was aimed at.
    pub hidden_pp: [[u8; 4]; MAX_TEAM],
    /// The item and PP each came in with.
    pub came: [(Option<ItemId>, [u8; 4]); MAX_TEAM],
    /// How likely each is to have flinched this turn, in percent: only when
    /// its turn comes does the log tell.
    pub flinch: [u8; MAX_TEAM],
}

/// How sure it is that a Pokémon is in the battle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Presence {
    /// Seen, or one's own.
    #[default]
    Sure,
    /// Not seen: that many in a thousand (all orders equally likely).
    Maybe(u16),
    /// Certainly left at home.
    Absent,
}

/// What a player knows of one Pokémon beyond its state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Known {
    /// Whether it is in the battle.
    pub presence: Presence,
    /// The fewest and most HP it can have.
    pub hp: (u16, u16),
    /// The fewest and most HP its substitute can have, in half points.
    pub substitute: (u16, u16),
    /// The turn the foe first saw it, plus one; 0: not yet.
    pub since: u16,
    /// It was on the field when the battle started.
    pub led: bool,
    /// The foe's: it can be a disguised teammate. One's own: it is
    /// disguised.
    pub maybe_illusion: bool,
    /// It is certainly disguised (or one's own disguise is seen through).
    pub surely_illusion: bool,
    /// How likely it is to have flinched, in percent, if it still has to
    /// act.
    pub flinch: u8,
}

/// What a player can count of the durations drawn in secret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Durations {
    /// Sleep.
    pub sleep: probe::KnownDuration,
    /// Confusion.
    pub confusion: probe::KnownDuration,
    /// Outrage, Petal Dance, ...
    pub locked: probe::KnownDuration,
    /// Fire Spin, Infestation, ...
    pub trapped: probe::KnownDuration,
}

/// A battle as one player knows it.
#[derive(Clone, Debug)]
pub struct Seen {
    /// To ask what-if questions of: the foe's back holds as many Pokémon as
    /// it should, the unseen ones taken in the order of its team.
    pub battle: Battle,
    /// By side: every Pokémon that is or may be there, `battle`'s first in
    /// the same order, then the other candidates, then those left at home.
    pub teams: [StackVec<PokemonState, MAX_TEAM>; 2],
    /// By side and place in `teams`.
    pub known: [[Known; MAX_TEAM]; 2],
    /// By side and place in `teams`: `battle` has the most each can last.
    pub durations: [[Durations; MAX_TEAM]; 2],
    /// Pokémon each side has left, seen or not.
    pub left: [u8; 2],
}

impl Seen {
    /// The same with another state (its teams with every Pokémon listed).
    /// For tests of what an encoder reads.
    #[doc(hidden)]
    pub fn with_state(&self, mut state: crate::state::BattleState) -> Seen {
        let mut out = self.clone();
        for (s, side) in state.sides.iter_mut().enumerate() {
            out.teams[s] = side.team;
            side.team.truncate(self.battle.state.sides[s].team.len());
        }
        out.battle.state = state;
        out
    }
}

/// The HP values a foe can't tell from `hp` (Showdown's HP Percentage Mod:
/// `getHealth().shared`).
pub fn hp_range(mechanics: Mechanics, hp: u16, max: u16) -> (u16, u16) {
    shown_range(mechanics, (hp, max), max)
}

/// The HP values out of `new_max` that show as `hp` out of `max` does.
fn shown_range(mechanics: Mechanics, (hp, max): (u16, u16), new_max: u16) -> (u16, u16) {
    if hp == 0 {
        return (0, 0);
    }
    if hp >= max {
        return (new_max, new_max);
    }
    let (h, old, m) = (hp as u32, max as u32, new_max as u32);
    let (lo, hi) = match mechanics {
        // `ceil(100 * hp / max)`, 99 while hurt.
        Mechanics::ScarletViolet => {
            let p = (100 * h).div_ceil(old).min(99);
            ((p - 1) * m / 100 + 1, if p == 99 { m - 1 } else { p * m / 100 })
        }
        // `floor(100 * hp / max)`, at least 1, with a colour that tells the
        // two halves of 20% and 50% apart.
        Mechanics::Champions => {
            let p = (100 * h / old).max(1);
            let lo = if p == 1 { 1 } else { (p * m).div_ceil(100) };
            let hi = ((p + 1) * m).div_ceil(100) - 1;
            // `hp > max / 5` and `hp > max / 2`.
            let part = match p {
                20 => 5,
                50 => 2,
                _ => 0,
            };
            if part == 0 {
                (lo, hi)
            } else if part * h > old {
                (lo.max(m / part + 1), hi)
            } else {
                (lo, m / part)
            }
        }
    };
    let lo = lo.min(m - 1);
    (lo as u16, hi.clamp(lo, m - 1) as u16)
}

fn middle((lo, hi): (u16, u16)) -> u16 {
    lo + (hi - lo) / 2
}

// ---------------------------------------------------------------------
// What the battle notes as it goes.

fn note(battle: &mut Battle, side: SideId) -> &mut Shown {
    &mut battle.memory.shown[side.index()]
}

/// The teams, as the battle starts.
pub(crate) fn start(battle: &mut Battle) {
    let mut roster: Roster = [StackVec::new(), StackVec::new()];
    for side in SideId::BOTH {
        let team = &battle.state.side(side).team;
        for id in 0..MAX_TEAM as u8 {
            if let Some(m) = team.iter().find(|m| m.id == id) {
                roster[side.index()].push(*m);
            }
        }
    }
    battle.roster = Some(Arc::new(roster));
}

/// The Pokémon at `at` leaves the field (before Regenerator and the like).
pub(crate) fn leaves(battle: &mut Battle, at: Position) {
    let Some(m) = battle.state.side(at.side).team.get(at.slot as usize) else { return };
    let (id, illusion) = (m.id as usize % MAX_TEAM, m.illusion);
    let look = Look { hp: (m.hp, m.max_hp()), status: m.status };
    let shown = note(battle, at.side);
    match illusion {
        Some(as_whom) => shown.posed[as_whom as usize % MAX_TEAM] = Some(look),
        None => shown.left[id] = Some(look),
    }
}

/// The Pokémon at `at` has come in (its disguise is on).
pub(crate) fn enters(battle: &mut Battle, at: Position) {
    let turn = battle.state.turn;
    let mechanics = battle.format.mechanics;
    let side = battle.state.side(at.side);
    let Some(m) = side.team.get(at.slot as usize) else { return };
    let (id, illusion) = (m.id, m.illusion.filter(|&x| side.team.iter().any(|t| t.id == x)));
    let look = Look { hp: (m.hp, m.max_hp()), status: m.status };
    let mut pp = [0; 4];
    pp.iter_mut().zip(m.moves.iter()).for_each(|(p, x)| *p = x.pp);
    let came = (m.item, pp);
    // Whom it looks like, as that one last looked.
    let real = illusion.and_then(|x| side.team.iter().find(|t| t.id == x)).map(|t| (t.hp, t.max_hp(), t.status));
    let shown = note(battle, at.side);
    let bit = 1u8 << id;
    shown.hit &= !bit;
    shown.exposed &= !bit;
    shown.lately[id as usize % MAX_TEAM] = 0;
    shown.flinch[id as usize % MAX_TEAM] = 0;
    shown.came[id as usize % MAX_TEAM] = came;
    let face = illusion.unwrap_or(id) as usize % MAX_TEAM;
    if turn == 0 {
        shown.led |= 1 << face;
    }
    if shown.since[face] == 0 {
        shown.since[face] = turn + 1;
    }
    shown.face[id as usize % MAX_TEAM] = illusion.map_or(0, |x| x + 1);
    match (illusion, real) {
        (Some(_), Some((hp, max, status))) => {
            let known = shown.posed[face].map_or((hp, max, status), |l| (l.hp.0, l.hp.1, l.status));
            let same = shown_range(mechanics, look.hp, 1000) == shown_range(mechanics, (known.0, known.1), 1000)
                && core::mem::discriminant(&known.2) == core::mem::discriminant(&look.status);
            if !same {
                shown.exposed |= bit;
            }
        }
        _ => {
            shown.seen |= bit;
            shown.posed[face] = None;
        }
    }
}

/// The disguise of the Pokémon at `at`, `as_whom`, drops.
pub(crate) fn unmasked(battle: &mut Battle, at: Position, as_whom: u8) {
    let turn = battle.state.turn;
    let Some(id) = battle.state.side(at.side).team.get(at.slot as usize).map(|m| m.id) else { return };
    // Whatever it set up was its own.
    for s in SideId::BOTH {
        for slot in 0..2 {
            if battle.state.side(s).future_moves[slot].is_some_and(|f| (f.source_side, f.source_id) == (at.side, id)) {
                battle.memory.future_by[s.index()][slot] = id;
            }
            if s == at.side && battle.state.side(s).conditions.slots[slot].wish.wisher_id == id {
                battle.memory.wish_by[s.index()][slot] = id;
            }
        }
    }
    let shown = note(battle, at.side);
    let other = as_whom as usize % MAX_TEAM;
    shown.seen |= 1 << id;
    if shown.since[id as usize % MAX_TEAM] == 0 {
        shown.since[id as usize % MAX_TEAM] = turn + 1;
    }
    shown.face[id as usize % MAX_TEAM] = 0;
    shown.exposed &= !(1 << id);
    // Whoever it posed as was never hurt, nor perhaps ever there.
    shown.posed[other] = None;
    let hits = core::mem::take(&mut shown.lately[id as usize % MAX_TEAM]);
    shown.attacked[other] = shown.attacked[other].saturating_sub(hits);
    shown.attacked[id as usize % MAX_TEAM] = shown.attacked[id as usize % MAX_TEAM].saturating_add(hits);
    if shown.seen >> as_whom & 1 == 0 {
        shown.since[other] = 0;
        if shown.led >> as_whom & 1 != 0 {
            shown.led = shown.led & !(1 << as_whom) | 1 << id;
        }
    }
}

/// A move damaged the Pokémon at `at` itself.
pub(crate) fn hurt(battle: &mut Battle, at: Position) {
    if let Some(id) = battle.state.side(at.side).team.get(at.slot as usize).map(|m| m.id) {
        note(battle, at.side).hit |= 1 << id;
    }
}

/// The Pokémon at `at` uses `move_id`, chosen from its own moves.
pub(crate) fn uses(battle: &mut Battle, at: Position, move_id: MoveId) {
    let side = battle.state.side(at.side);
    let Some(m) = side.active(at.slot as usize) else { return };
    let Some(as_whom) = m.illusion else { return };
    let id = m.id;
    let has = side.team.iter().find(|t| t.id == as_whom).is_none_or(|t| t.moves.iter().any(|x| x.id == move_id));
    if !has && move_id != ids::STRUGGLE {
        note(battle, at.side).exposed |= 1 << id;
    }
}

/// Whom `side`'s Pokémon `id` looks like (an id).
pub(crate) fn looks_like(memory: &probe::Memory, side: SideId, id: u8) -> u8 {
    match memory.shown[side.index()].face[id as usize % MAX_TEAM] {
        0 => id,
        face => face - 1,
    }
}

/// A hit may make the Pokémon at `at` flinch, `chance` times in a hundred.
pub(crate) fn may_flinch(battle: &mut Battle, at: Position, chance: u32) {
    let Some(m) = battle.state.at(at) else { return };
    let focused = m.volatiles.has(Volatiles::PRIORITY_CHARGE);
    let id = m.id;
    if focused || super::abilities::has_ability(battle, at, a::INNER_FOCUS) {
        return;
    }
    let p = &mut note(battle, at.side).flinch[id as usize % MAX_TEAM];
    *p = (100 - (100 - *p as u32) * (100 - chance.min(100)) / 100) as u8;
}

/// `side`'s Pokémon `id` was hit `hits` times.
pub(crate) fn attacked(memory: &mut probe::Memory, side: SideId, id: u8, hits: u8) {
    let shown = &mut memory.shown[side.index()];
    let id = id as usize % MAX_TEAM;
    let face = if shown.face[id] == 0 { id } else { shown.face[id] as usize - 1 };
    shown.lately[id] = shown.lately[id].saturating_add(hits);
    shown.attacked[face] = shown.attacked[face].saturating_add(hits);
}

/// The next move of `mon` gets a target at random.
pub(crate) fn random_aim(battle: &mut Battle, mon: MonRef) {
    note(battle, mon.side).random |= 1 << mon.id;
}

/// The Pokémon at `at` carries out the move it chose.
pub(crate) fn chosen(battle: &mut Battle, at: Position) {
    let Some(id) = battle.state.at(at).map(|m| m.id) else { return };
    let shown = note(battle, at.side);
    let bit = 1u8 << id;
    shown.random_last = shown.random_last & !bit | shown.random & bit;
    shown.random &= !bit;
    // (Until its line is written.)
    shown.aim[id as usize % MAX_TEAM] = 0;
}

/// The `|move|` line of the Pokémon at `at` names `target`. `own`: it is the
/// move it chose, not one called by another.
pub(crate) fn aims(battle: &mut Battle, at: Position, target: Option<Position>, own: bool) {
    battle.memory.line = None;
    battle.memory.extra_pp = (0, 0);
    if let Some(id) = battle.state.at(at).map(|m| m.id).filter(|_| own) {
        battle.memory.line = Some((at, id));
        note(battle, at.side).aim[id as usize % MAX_TEAM] = target.map_or(0, |t| super::targeting::loc_of(at, t));
    }
}

/// The last `|move|` line now names `target`.
pub(crate) fn retargeted(battle: &mut Battle, target: Position) {
    if let Some((at, id)) = battle.memory.line {
        note(battle, at.side).aim[id as usize % MAX_TEAM] = super::targeting::loc_of(at, target);
    }
}

/// The last move cost its user `extra` PP more for its target.
pub(crate) fn pressured(battle: &mut Battle, move_id: MoveId, extra: u8) {
    let Some((at, _)) = battle.memory.line else { return };
    let slot = battle.state.at(at).and_then(|m| m.moves.iter().position(|x| x.id == move_id));
    battle.memory.extra_pp = slot.map_or((0, 0), |i| (i as u8, extra));
}

/// The last `|move|` line loses its target.
pub(crate) fn aim_hidden(battle: &mut Battle) {
    if let Some((at, id)) = battle.memory.line {
        let (slot, extra) = core::mem::take(&mut battle.memory.extra_pp);
        let shown = note(battle, at.side);
        let id = id as usize % MAX_TEAM;
        shown.aim[id] = 0;
        shown.hidden_pp[id][slot as usize % 4] = shown.hidden_pp[id][slot as usize % 4].saturating_add(extra);
    }
}

/// How much a Pokémon left with `hp` lost, for all its foe can tell.
pub(crate) fn damage_shown(mechanics: Mechanics, hp: u16, dealt: u16, max: u16) -> u16 {
    if dealt == 0 {
        return 0;
    }
    let before = middle(hp_range(mechanics, (hp + dealt).min(max), max));
    before.saturating_sub(middle(hp_range(mechanics, hp, max))).max(1)
}

// ---------------------------------------------------------------------
// The view.

/// `mon` with every secret of either player's replaced by what a player
/// can work out; returns what its substitute can have, and what is known of
/// the durations.
fn without_draws(mon: &mut PokemonState, memory: &probe::Memory, id: u8, side: SideId) -> ((u16, u16), Durations) {
    let id = id as usize % MAX_TEAM;
    let d = &memory.draws[side.index()][id];
    let mut known = Durations::default();
    if let Status::Sleep { turns } = &mut mon.status {
        known.sleep = d.sleep.known(*turns);
        *turns = known.sleep.max_left;
    }
    // (Whether it flinched shows when its turn comes.)
    mon.volatiles.clear(Volatiles::FLINCH);
    let on = |f: u128| mon.volatiles.has(f);
    let c = &mut mon.volatile_counters;
    // Who caused an effect that is over.
    for (flag, by) in [
        (Volatiles::PARTIALLY_TRAPPED, &mut c.partially_trapped_by),
        (Volatiles::TRAPPED, &mut c.trapped_by),
        (Volatiles::ATTRACT, &mut c.attract_by),
        (Volatiles::SYRUP_BOMB, &mut c.syrup_bomb_by),
        (Volatiles::OCTOLOCK, &mut c.octolock_by),
    ] {
        if !on(flag) {
            *by = (SideId::P1, 0);
        }
    }
    if on(Volatiles::CONFUSION) {
        known.confusion = d.confusion.known(c.confusion);
        c.confusion = known.confusion.max_left;
    } else {
        c.confusion = 0;
    }
    if on(Volatiles::LOCKED_MOVE) {
        known.locked = d.locked.known(c.locked_true_duration);
        c.locked_true_duration = known.locked.max_left;
    } else {
        c.locked_true_duration = 0;
    }
    if on(Volatiles::PARTIALLY_TRAPPED) {
        known.trapped = d.trapped.known(c.partially_trapped);
        c.partially_trapped = known.trapped.max_left;
    } else {
        // (What an effect that ended had left would tell how long it was
        // drawn to last.)
        c.partially_trapped = 0;
    }
    if !on(Volatiles::SUBSTITUTE) {
        c.substitute_hp_halves = 0;
        return ((0, 0), known);
    }
    let (below, above) = memory.substitute[side.index()][id];
    let hp = c.substitute_hp_halves;
    let range = (hp.saturating_sub(below).max(1), hp + above);
    c.substitute_hp_halves = middle(range);
    (range, known)
}

/// Writes `ids[id]` for `id` wherever others refer to a Pokémon of `side`.
fn relabel(battle: &mut Battle, side: SideId, ids: &[u8; MAX_TEAM]) {
    let new = |id: u8| ids[id as usize % MAX_TEAM];
    let same = |r: &mut (SideId, u8)| {
        if r.0 == side {
            r.1 = new(r.1);
        }
    };
    for s in battle.state.sides.iter_mut() {
        for m in s.team.iter_mut() {
            let c = &mut m.volatile_counters;
            for r in [
                &mut c.partially_trapped_by,
                &mut c.trapped_by,
                &mut c.attract_by,
                &mut c.syrup_bomb_by,
                &mut c.octolock_by,
            ] {
                same(r);
            }
            for r in [&mut c.destiny_bond_ko_by, &mut c.lock_on].into_iter().flatten() {
                same(r);
            }
            let bit = |id: u8| super::power::attacker_bit(side, id);
            let by = m.volatile_counters.damaged_by;
            m.volatile_counters.damaged_by = (0..MAX_TEAM as u8)
                .filter(|&id| by & bit(id) != 0)
                .fold(by & !(0..MAX_TEAM as u8).fold(0, |all, id| all | bit(id)), |all, id| all | bit(new(id)));
        }
    }
}

/// `under` as it looks: `face` with everything that shows on it.
fn disguised(under: &PokemonState, face: &PokemonState, came: (Option<ItemId>, [u8; 4])) -> PokemonState {
    let mut m = *face;
    m.status = under.status;
    m.sleep_source_ally = under.sleep_source_ally;
    m.boosts = under.boosts;
    m.volatile_counters = under.volatile_counters;
    m.volatile_counters.ability_state = Default::default();
    m.record.damaged_by = under.record.damaged_by;
    m.record.hit_targets = under.record.hit_targets;
    m.record.used_moves = 0;
    m.protect_counter = under.protect_counter;
    m.stall_turns = under.stall_turns;
    m.active_turns = under.active_turns;
    m.last_move = under.last_move;
    m.last_move_target = under.last_move_target;
    m.last_move_target_loc = under.last_move_target_loc;
    m.active_move_actions = under.active_move_actions;
    m.switch_flag = under.switch_flag;
    m.force_switch_flag = under.force_switch_flag;
    m.prankster_boosted = under.prankster_boosted;
    if under.terastallized {
        m.terastallized = true;
        m.tera_type = under.tera_type;
    }
    if let Some(types) = under.volatile_counters.types {
        m.types = types;
    }
    // What it lost or got since it came in.
    if under.item != came.0 {
        m.item = under.item;
        m.last_item = under.last_item;
    }
    // What an item or ability does in silence goes by what it seems to have.
    let silent = Volatiles::METRONOME | Volatiles::CHOICE_LOCK | Volatiles::UNBURDEN;
    m.volatiles = Volatiles::default();
    if m.item == Some(items::METRONOME) {
        m.volatiles.set(Volatiles::METRONOME);
    }
    under.volatiles.in_order().filter(|v| v & silent == 0).for_each(|v| m.volatiles.set(v));
    let choice = matches!(m.item, Some(items::CHOICE_BAND | items::CHOICE_SCARF | items::CHOICE_SPECS));
    if let Some(last) = under.last_move.filter(|_| choice) {
        m.volatiles.set(Volatiles::CHOICE_LOCK);
        m.volatile_counters.choice_lock = last;
    }
    if m.ability == a::UNBURDEN && came.0.is_some() && under.item.is_none() {
        m.volatiles.set(Volatiles::UNBURDEN);
    }
    (m.volatile_counters.metronome_move, m.volatile_counters.metronome_count) = (None, 0);
    for x in m.moves.iter_mut() {
        if let Some((own, had)) = under.moves.iter().zip(came.1).find(|(o, _)| o.id == x.id) {
            x.pp = x.pp.saturating_sub(had.saturating_sub(own.pp));
        }
    }
    m.illusion = None;
    m
}

impl Battle {
    /// The battle as `viewer` knows it: see [`resolve::seen`](self).
    pub fn as_seen_by(&self, viewer: SideId) -> Seen {
        let mechanics = self.format.mechanics;
        let mut b = Battle {
            format: self.format.clone(),
            rng: BattleRng::probe(0),
            log: EventLog::new(false),
            roster: self.roster.clone(),
            ..*self
        };
        b.masks_memo = events::MasksMemo::EMPTY;
        b.masks_cached = events::Cached::No;
        b.fresh_speeds = 0;
        b.pending = [None; 2];
        let foe = viewer.foe();
        let mut known = [[Known::default(); MAX_TEAM]; 2];
        let mut durations = [[Durations::default(); MAX_TEAM]; 2];
        let mut others: [StackVec<PokemonState, MAX_TEAM>; 2] = [StackVec::new(), StackVec::new()];
        let active = self.format.active_per_side();

        // Whoever is under a disguise, under the disguise's id.
        let ids = self.shown_ids(foe, active);
        if ids != [0, 1, 2, 3, 4, 5] {
            relabel(&mut b, foe, &ids);
        }
        // Who set up what is on its way, as it looked then. (Who made the
        // weather counts only for the kinds an ability holds up.)
        for (s, side) in b.state.sides.iter_mut().enumerate() {
            for (slot, f) in side.future_moves.iter_mut().enumerate() {
                if let Some(f) = f.as_mut().filter(|f| f.source_side == foe) {
                    f.source_id = self.memory.future_by[s][slot % 2];
                }
            }
            if s == foe.index() {
                for (slot, w) in side.conditions.slots.iter_mut().map(|x| &mut x.wish).enumerate() {
                    if w.hp > 0 {
                        w.wisher_id = self.memory.wish_by[s][slot % 2];
                        let who = self.roster.as_ref().and_then(|r| r[s].iter().find(|m| m.id == w.wisher_id));
                        w.hp = who.map_or(w.hp, |m| (m.max_hp() / 2).max(1));
                    }
                }
            }
        }
        b.state.field.magic_room_source = None;
        if !matches!(b.state.field.weather, Some(Weather::HarshSun | Weather::HeavyRain | Weather::StrongWinds)) {
            b.state.field.weather_source = None;
        }
        // Where moves were aimed: the foe's as their lines say; one's own
        // too if the target was drawn.
        for side in SideId::BOTH {
            let shown = &self.memory.shown[side.index()];
            for m in b.state.side_mut(side).team.iter_mut() {
                // (Moves like Outrage draw a target each time.)
                let drawn = shown.random_last >> m.id & 1 != 0
                    || m.last_move.is_some_and(|x| self.format.dex.move_(x).target == MoveTarget::RandomNormal);
                if side == foe || drawn {
                    m.last_move_target_loc = shown.aim[m.id as usize % MAX_TEAM];
                }
                if side == foe {
                    // (The most it can have.)
                    for (x, p) in m.moves.iter_mut().zip(shown.hidden_pp[m.id as usize % MAX_TEAM]) {
                        x.pp = x.pp.saturating_add(p).min(x.max_pp);
                    }
                    // A move that failed without its line saying whom it was
                    // aimed at may count as done all the same (a status move
                    // at a substitute): only Stomping Tantrum asks.
                    let c = &mut m.volatile_counters;
                    let hidden = m.last_move.is_some() && shown.aim[m.id as usize % MAX_TEAM] == 0;
                    let last = match c.move_this_turn {
                        MoveResult::Undefined => &mut c.move_last_turn,
                        _ => &mut c.move_this_turn,
                    };
                    if hidden && *last == MoveResult::Succeeded && !m.volatiles.has(Volatiles::CHARGING) {
                        *last = MoveResult::Failed;
                    }
                    m.record.times_attacked = shown.attacked[m.id as usize % MAX_TEAM];
                    // Curse's target type tells whom it was aimed at.
                    if m.last_move_target == Some(MoveTarget::RandomNormal) && m.last_move == Some(ids::CURSE) {
                        m.last_move_target = Some(MoveTarget::Normal);
                    }
                }
                // Who hit it before this turn changes nothing any more, but
                // could name one that has disguised itself since.
                m.record.damaged_by.retain(|d| d.this_turn);
                if side != foe {
                    let mut by = 0;
                    for d in m.record.damaged_by.iter_mut() {
                        d.id = d.looked;
                        by |= if d.damage > 0 { super::power::attacker_bit(foe, d.id) } else { 0 };
                    }
                    let foes = (0..MAX_TEAM as u8).fold(0, |all, id| all | super::power::attacker_bit(foe, id));
                    m.volatile_counters.damaged_by = m.volatile_counters.damaged_by & !foes | by;
                }
                m.volatile_counters.attacked_by = 0;
                let c = &mut m.volatile_counters;
                if c.charge_target_loc != 0 && (side == foe || drawn || m.last_move != Some(c.charge_move)) {
                    c.charge_target_loc = if m.last_move == Some(c.charge_move) { m.last_move_target_loc } else { 0 };
                }
            }
        }

        // Per Pokémon of `b`, by place: the HP it can have.
        let mut hp = [[(0u16, 0u16); MAX_TEAM]; 2];
        for (i, m) in b.state.side(viewer).team.iter().enumerate() {
            hp[viewer.index()][i] = (m.hp, m.hp);
        }
        if let Some(roster) = &self.roster {
            self.hide_back(&mut b, roster, foe, active, &ids, &mut hp[foe.index()], &mut others, &mut known);
        } else {
            for (i, m) in b.state.side(foe).team.iter().enumerate() {
                hp[foe.index()][i] = hp_range(mechanics, m.hp, m.max_hp());
            }
            // Team preview: everyone may come.
            let len = b.state.side(foe).team.len();
            let brought = self.format.team_preview.brought(len);
            for side in SideId::BOTH {
                for k in known[side.index()].iter_mut().take(b.state.side(side).team.len()) {
                    if brought < len {
                        k.presence = Presence::Maybe((1000 * brought / len) as u16);
                    }
                }
            }
        }

        // What nobody sees, and the foe's HP.
        for side in SideId::BOTH {
            let s = side.index();
            for i in 0..b.state.sides[s].team.len() {
                // (What was drawn for a Pokémon in disguise is under its own
                // id; the field keeps its places.)
                let id = if i < active { self.state.sides[s].team[i].id } else { b.state.sides[s].team[i].id };
                let m = &mut b.state.sides[s].team[i];
                let (substitute, lasting) = without_draws(m, &self.memory, id, side);
                durations[s][i] = lasting;
                known[s][i].hp = hp[s][i];
                known[s][i].substitute = substitute;
                m.hp = middle(hp[s][i]);
                if side == foe {
                    let max = self.state.sides[s].team.iter().find(|x| x.id == id).map_or(1, |x| x.max_hp());
                    hide_amounts(mechanics, m, max);
                }
            }
        }

        // The foe's choices: only that someone still has to act.
        self.hide_queue(&mut b, foe, &ids);

        // The rest of what was noted, by whom it shows.
        for side in SideId::BOTH {
            let s = side.index();
            let shown = &self.memory.shown[s];
            let own = side == viewer;
            let len = b.state.sides[s].team.len();
            #[allow(clippy::needless_range_loop)] // (a place in several lists)
            for i in 0..MAX_TEAM {
                let Some(id) =
                    b.state.sides[s].team.get(i).or_else(|| others[s].get(i.wrapping_sub(len))).map(|m| m.id)
                else {
                    continue;
                };
                let k = &mut known[s][i];
                // (Two that look the same: both as that one.)
                let real = self.state.sides[s].team.get(i).filter(|_| i < active && !own);
                let id = match real.map(|m| shown.face[m.id as usize % MAX_TEAM]) {
                    Some(0) => real.map_or(id, |m| m.id),
                    Some(face) => face - 1,
                    None => id,
                };
                k.since = shown.since[id as usize % MAX_TEAM];
                k.led = shown.led >> id & 1 != 0;
                if let Some(m) = self.state.sides[s].team.get(i).filter(|_| i < active) {
                    let r = MonRef { side, id: m.id };
                    if self
                        .queue
                        .as_slice()
                        .iter()
                        .any(|x| x.mon == Some(r) && matches!(x.kind, ActionKind::Move { .. }))
                    {
                        k.flinch = shown.flinch[m.id as usize % MAX_TEAM];
                    }
                }
                if own && i < active {
                    k.maybe_illusion = b.state.sides[s].team[i].illusion.is_some();
                    k.surely_illusion = k.maybe_illusion && shown.exposed >> id & 1 != 0;
                }
            }
        }
        let teams = [0, 1].map(|s: usize| {
            let mut team = b.state.sides[s].team;
            others[s].iter().for_each(|m| team.push(*m));
            team
        });
        self.suspect(&teams[foe.index()], foe, active, &mut known[foe.index()]);
        // Whether the foe's are trapped, and the speed they last sorted by,
        // as they would be if they are who they look like.
        #[allow(clippy::needless_range_loop)] // (`b` changes on the way)
        for slot in 0..active.min(b.state.side(foe).team.len()) {
            let at = Position::new(foe, slot as u8);
            if b.state.at(at).is_none() {
                continue;
            }
            super::conditions::trap_pokemon_event(&mut b, at);
            if self.memory.shown[foe.index()].face[self.state.side(foe).team[slot].id as usize % MAX_TEAM] != 0
                && let Some(m) = b.state.at_mut(at)
            {
                let gluttony = m.ability == a::GLUTTONY;
                m.volatile_counters.ability_state = AbilityState { gluttony, ..Default::default() };
            }
            if known[foe.index()][slot].maybe_illusion {
                super::volatiles::disable_moves(&mut b, at);
                let m = MonRef { side: foe, id: b.state.side(foe).team[slot].id };
                super::update_speed_of(&mut b, m);
            }
        }
        // Of the order abilities started in only who was first counts (whose
        // Storm Drain draws a move, their speeds being equal), and of the
        // items' nothing any more; the numbers count hidden items too.
        let orders: [u16; 4] = core::array::from_fn(|i| {
            let at = Position::new(SideId::BOTH[i / 2], (i % 2) as u8);
            b.state.at(at).map_or(0, |m| m.volatile_counters.ability_order)
        });
        for side in SideId::BOTH {
            for (i, m) in b.state.side_mut(side).team.iter_mut().enumerate() {
                let own = orders[side.index() * 2 + i.min(1)];
                let rank = 1 + orders.iter().filter(|&&o| o != 0 && o < own).count() as u16;
                m.volatile_counters.ability_order = if i < active.min(2) && own != 0 { rank } else { 0 };
                m.volatile_counters.item_order = 0;
            }
        }
        // Legal actions with that bench (the foe's hidden one differs).
        if self.result.is_none() {
            for side in SideId::BOTH {
                let mut legal = LegalActions::default();
                crate::legal::fill_legal_actions(&b, side, &mut legal);
                b.legal[side.index()] = legal;
            }
        }

        let left = SideId::BOTH.map(|side| {
            // (A foe's fainted Pokémon under a disguise counts once.)
            let gone = self.state.side(side).team.iter().filter(|m| m.is_fainted()).count();
            (self.state.side(side).team.len() - gone) as u8
        });
        let teams = [0, 1].map(|s: usize| {
            let mut team = b.state.sides[s].team;
            others[s].iter().for_each(|m| team.push(*m));
            team
        });
        Seen { battle: b, teams, known, durations, left }
    }

    /// Puts what `side`'s foe knows of its Pokémon in the place of its team.
    #[expect(clippy::too_many_arguments, reason = "one step of `as_seen_by`, on its parts")]
    fn hide_back(
        &self,
        b: &mut Battle,
        roster: &Roster,
        side: SideId,
        active: usize,
        ids: &[u8; MAX_TEAM],
        hp: &mut [(u16, u16); MAX_TEAM],
        others: &mut [StackVec<PokemonState, MAX_TEAM>; 2],
        known: &mut [[Known; MAX_TEAM]; 2],
    ) {
        let mechanics = self.format.mechanics;
        let s = side.index();
        let shown = &self.memory.shown[s];
        let team = b.state.side(side).team;
        let mut out: StackVec<PokemonState, MAX_TEAM> = StackVec::new();
        // On the field (or fallen there).
        let mut listed = 0u8;
        for m in team.iter().take(active) {
            let face = shown.face[m.id as usize % MAX_TEAM];
            let range = if face == 0 {
                out.push(PokemonState { id: ids[m.id as usize % MAX_TEAM], ..*m });
                hp_range(mechanics, m.hp, m.max_hp())
            } else {
                let x = face - 1;
                let real = team.iter().find(|t| t.id == x).filter(|_| shown.seen >> x & 1 != 0);
                let fresh = roster[s].iter().find(|t| t.id == x);
                let Some(face) = real.or(fresh) else { continue };
                let mut look = disguised(m, face, shown.came[m.id as usize % MAX_TEAM]);
                look.id = ids[m.id as usize % MAX_TEAM];
                look.record.times_attacked = shown.attacked[x as usize % MAX_TEAM];
                out.push(look);
                shown_range(mechanics, (m.hp, m.max_hp()), face.max_hp())
            };
            hp[out.len() - 1] = range;
            listed |= 1 << out[out.len() - 1].id;
        }
        // Seen before, by id.
        for id in 0..MAX_TEAM as u8 {
            let i = id as usize;
            if listed >> id & 1 != 0 {
                continue;
            }
            let true_mon = team.iter().find(|t| t.id == id);
            let seen = shown.seen >> id & 1 != 0;
            let fresh = roster[s].iter().find(|t| t.id == id);
            if let (Some(look), Some(base)) = (shown.posed[i], true_mon.filter(|_| seen).or(fresh)) {
                // Someone left the field looking like it.
                let range = shown_range(mechanics, look.hp, base.max_hp());
                hp[out.len()] = range;
                let mut m = *base;
                m.status = look.status;
                out.push(m);
                listed |= 1 << id;
            } else if let (true, Some(m)) = (seen, true_mon) {
                let mut m = *m;
                let max = m.max_hp();
                hp[out.len()] = match shown.left[i] {
                    // Disguised when it was last out: as it left before.
                    Some(l) if shown.face[i] != 0 => {
                        m.status = l.status;
                        hp_range(mechanics, l.hp.0, l.hp.1)
                    }
                    // Healed as it left (Regenerator).
                    Some(l) if l.hp.0 > 0 && m.hp > l.hp.0 => {
                        let (lo, hi) = hp_range(mechanics, l.hp.0, l.hp.1);
                        let up = if m.hp == max { max / 3 } else { m.hp - l.hp.0 };
                        ((lo + up).min(max), (hi + up).min(max))
                    }
                    _ => hp_range(mechanics, m.hp, max),
                };
                m.illusion = None;
                out.push(m);
                listed |= 1 << id;
            }
        }
        // Not seen: one of the rest, as it started.
        let sure = out.len();
        let rest = roster[s].iter().filter(|m| listed >> m.id & 1 == 0).count();
        let missing = team.len().saturating_sub(sure).min(rest);
        for m in roster[s].iter().filter(|m| listed >> m.id & 1 == 0) {
            let place = out.len() + others[s].len();
            known[s][place].presence = match missing {
                0 => Presence::Absent,
                n if n == rest => Presence::Sure,
                n => Presence::Maybe((1000 * n / rest) as u16),
            };
            if out.len() < sure + missing {
                hp[out.len()] = (m.hp, m.hp);
                out.push(*m);
            } else {
                known[s][place].hp = (m.hp, m.hp);
                others[s].push(*m);
            }
        }
        // One's own Pokémon left at home.
        let own = side.foe();
        let o = own.index();
        let mine = &self.state.side(own).team;
        for m in roster[o].iter().filter(|m| !mine.iter().any(|x| x.id == m.id)) {
            let place = mine.len() + others[o].len();
            known[o][place].presence = Presence::Absent;
            known[o][place].hp = (m.hp, m.hp);
            others[o].push(*m);
        }
        // Once one of a side has Mega Evolved, none of the others can.
        for x in [side, own] {
            if self.state.side(x).gimmicks_used.contains(crate::format::Gimmick::MegaEvolve) {
                let here = if x == side { out.iter_mut() } else { [].iter_mut() };
                here.chain(others[x.index()].iter_mut()).for_each(|m| m.can_mega_evo = None);
            }
        }
        b.state.side_mut(side).team = out;
    }

    /// Which of the foe's Pokémon on the field can be a disguised one.
    fn suspect(&self, team: &[PokemonState], foe: SideId, active: usize, known: &mut [Known; MAX_TEAM]) {
        let s = foe.index();
        let shown = &self.memory.shown[s];
        let up = |i: usize| self.state.sides[s].active.get(i).is_some_and(|x| x.is_some());
        let Some(roster) = &self.roster else { return };
        let Some(holder) = roster[s].iter().find(|m| m.ability == a::ILLUSION).map(|m| m.id) else { return };
        let under = |i: usize| self.state.side(foe).team[i].id;
        let face = |i: usize| match shown.face[under(i) as usize % MAX_TEAM] {
            0 => under(i),
            f => f - 1,
        };
        // Two that look the same: one of them is.
        if active == 2 && team.len() > 1 && up(0) && up(1) && face(0) == face(1) {
            let hit = |i: usize| shown.hit >> under(i) & 1 != 0;
            let gave = |i: usize| shown.exposed >> under(i) & 1 != 0;
            for (i, k) in known.iter_mut().enumerate().take(2) {
                k.surely_illusion = gave(i) || hit(1 - i);
                k.maybe_illusion = !hit(i) && !gave(1 - i);
            }
            return;
        }
        // Not if it is known to be elsewhere: on the field as itself, fallen
        // or left at home.
        let Some(place) = team.iter().position(|m| m.id == holder) else { return };
        if place < active && up(place) || known[place].hp.1 == 0 || known[place].presence == Presence::Absent {
            return;
        }
        for i in (0..active.min(team.len())).filter(|&i| up(i) && i != place) {
            // (By place: a disguise and its wearer share it.)
            let id = under(i);
            known[i].maybe_illusion = shown.hit >> id & 1 == 0;
            known[i].surely_illusion = shown.face[id as usize % MAX_TEAM] != 0 && shown.exposed >> id & 1 != 0;
        }
    }

    /// The id each of `side`'s Pokémon goes by for its foe: its disguise's.
    /// Two on the field that look the same get theirs by place, which says
    /// nothing of who is who.
    fn shown_ids(&self, side: SideId, active: usize) -> [u8; MAX_TEAM] {
        let mut ids = [0, 1, 2, 3, 4, 5];
        let shown = &self.memory.shown[side.index()];
        let team = &self.state.side(side).team;
        for m in team.iter().take(active) {
            let face = shown.face[m.id as usize % MAX_TEAM];
            if face == 0 {
                continue;
            }
            let as_whom = face - 1;
            ids[m.id as usize % MAX_TEAM] = as_whom;
            // Its double is there too: the first in order keeps the id.
            if let Some(other) = team.iter().take(active).find(|x| x.id == as_whom && x.id != m.id) {
                let first = if team[0].id == m.id { (m.id, other.id) } else { (other.id, m.id) };
                ids[first.0 as usize % MAX_TEAM] = as_whom;
                ids[first.1 as usize % MAX_TEAM] = m.id;
            }
        }
        ids
    }

    /// The queue without what the foe chose: `viewer`'s own actions, then
    /// one for each of the foe's Pokémon that still has to act.
    fn hide_queue(&self, b: &mut Battle, foe: SideId, ids: &[u8; MAX_TEAM]) {
        b.queue.retain(|x| x.mon.is_some_and(|m| m.side != foe));
        // (Nobody knows a target drawn at random before the move is made.)
        let random = self.memory.shown[foe.foe().index()].random;
        for x in b.queue.as_mut_slice() {
            if let (ActionKind::Move { target_loc, .. }, Some(m)) = (&mut x.kind, x.mon)
                && random >> m.id & 1 != 0
            {
                *target_loc = 0;
            }
        }
        for m in self.state.side(foe).team.iter().take(self.format.active_per_side()) {
            let acts = |x: &&Action| {
                x.mon == Some(MonRef { side: foe, id: m.id })
                    && matches!(x.kind, ActionKind::Move { .. } | ActionKind::Switch { .. })
            };
            if self.queue.as_slice().iter().any(|x| acts(&x)) {
                let id = ids[m.id as usize % MAX_TEAM];
                let kind = ActionKind::Move { slot: 0, move_id: ids::SPLASH, target_loc: 0, gimmick: None };
                b.queue.push(Action::new(kind, Some(MonRef { side: foe, id })));
            }
        }
    }
}

/// Amounts of damage a foe took, which tell its exact HP: as the
/// percentages before and after imply. `max`: the max HP they were taken
/// from (a disguise's is another).
fn hide_amounts(mechanics: Mechanics, m: &mut PokemonState, max: u16) {
    let own = m.stats[Stat::Hp];
    let scaled = |d: u16| (d as u32 * own as u32 / max.max(1) as u32) as u16;
    let by = |slot: Option<Position>, m: &PokemonState| {
        m.record.damaged_by.iter().rev().find(|d| d.slot == slot).map_or(0, |d| 2 * scaled(d.shown))
    };
    let c = &m.volatile_counters;
    let counter = if c.counter_damage == 0 { 0 } else { by(c.counter_slot, m) };
    let mirror = if c.mirror_coat_damage == 0 { 0 } else { by(c.mirror_coat_slot, m) };
    for d in m.record.damaged_by.iter_mut() {
        d.damage = scaled(d.shown);
    }
    let c = &mut m.volatile_counters;
    (c.counter_damage, c.mirror_coat_damage) = (counter, mirror);
    c.hurt_hp = scaled(middle(hp_range(mechanics, c.hurt_hp, max)));
}
