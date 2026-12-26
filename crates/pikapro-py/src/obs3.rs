//! obs3: a battle as one of its players knows it, for a net.
//!
//! Everything here is read off [`Battle::as_seen_by`], never off the battle:
//! two battles whose logs read the same to the player encode the same. The
//! arrays are obs2's twelve over that view (`cat_vp`, ...; obs2 itself
//! stays as it is, so nets trained on it are unaffected) and six of its own:
//!
//! * What each active Pokémon's moves would do now, to each target, by the
//!   engine's own move code (`pikapro::probe`): damage, the chance of a
//!   knock-out, whether it works at all. And the same if its side, the
//!   other side or both had Mega Evolved or Terastallized. Speeds and who
//!   moves before whom, likewise.
//! * Where the turn stands: who decides, what is legal, the partner's queued
//!   action, who still has to act.
//! * What is known of each Pokémon: whether it is in the battle at all, the
//!   HP it can have, since when it has been seen, whether it can be a
//!   disguised Zoroark, durations drawn in secret, Future Sight on its way.
//!
//! Pokémon rows are the player's six, then the foe's: those on the field,
//! those on the bench, those that may wait there unseen, those left at home.
//! Move rows are the four active Pokémon's moves only: own slot 0, own slot
//! 1, foe slot 0, foe slot 1 (obs2 move tokens 0..8 and 24..32). Targets are
//! relative to the user: its partner, foe slot 0, foe slot 1.

use std::sync::OnceLock;

use numpy::{PyArray1, PyArrayMethods};
use pikapro::data::gen9::moves as ids;
use pikapro::data::{MoveFlags, MoveTarget};
use pikapro::format::Gimmick;
use pikapro::probe::{Known, KnownDuration, MoveProbe, Presence, Prober, Seen, TargetProbe};
use pikapro::{Battle, BattleState, Position, Request, SideId, SlotAction, Status, Target};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::obs2::{ObsArrays, ObsView, encode_into};
use crate::python::PyBattle;

/// Whose gimmick has been used: nobody's, the user's side's, the other
/// side's, both.
const WORLDS: [&str; 4] = ["now", "own", "foe", "both"];
const TARGETS: [&str; 3] = ["ally", "foe0", "foe1"];
const PER_TARGET: [&str; 15] = [
    "aimed",
    "works",
    "max",
    "min",
    "max_crit",
    "mean",
    "lost",
    "ko",
    "ko_and_hit",
    "can_ko",
    "surely_ko",
    "breaks",
    "accuracy",
    "sure",
    "effect",
];
const GENERAL: [&str; 9] =
    ["probed", "works", "chance", "priority", "crit", "user_hp", "hits_min", "hits_max", "answer"];
const LOCS: [&str; 5] = ["none", "foe0", "foe1", "own0", "own1"];
const PER_DRAW: [&str; 5] = ["on", "elapsed", "min_left", "max_left", "ends_next"];

const P_FLAGS: [&str; 42] = [
    "seen",
    "weight",
    "tera_apparent",
    "apparent_type_stale",
    "must_act",
    "trapped",
    "can_come_in_slot0",
    "can_come_in_slot1",
    "coming_in",
    "still_to_act",
    "queued_switch",
    "queued_move",
    "queued_mega",
    "queued_tera",
    "queued_first",
    "can_mega",
    "can_tera",
    "level",
    "here",
    "maybe_here",
    "left_at_home",
    "hp_min",
    "hp_max",
    "hp_points",
    "substitute_min",
    "substitute_max",
    "first_seen",
    "seen_for",
    "led",
    "maybe_illusion",
    "surely_illusion",
    "incoming",
    "incoming_works",
    "incoming_max",
    "incoming_min",
    "incoming_mean",
    "incoming_ko",
    "incoming_accuracy",
    "incoming_sure",
    "last_move_target_known",
    "speed_known",
    "flinch_chance",
];
const P_DRAWS: usize = P_FLAGS.len();
const P_LOC: usize = P_DRAWS + 4 * PER_DRAW.len();
const P_WORLD: usize = P_LOC + LOCS.len();
/// Speed, then "moves before" the partner, foe 0 and foe 1.
const P_PER_WORLD: usize = 5;
const P_NUM: usize = P_WORLD + WORLDS.len() * P_PER_WORLD;
/// `queued_move`: a move id + 1.
const P_CAT: usize = 1;

const M_WORLD: usize = 1 + LOCS.len() + 2;
const M_PER_WORLD: usize = GENERAL.len() + TARGETS.len() * PER_TARGET.len();
const M_NUM: usize = M_WORLD + WORLDS.len() * M_PER_WORLD;
/// Type and category (+ 1) when used, by world.
const M_CAT: usize = 2 * WORLDS.len();
const M_ROWS: usize = 16;

const F_NAMES: [&str; 12] = [
    "phase_preview",
    "phase_turn_start",
    "phase_mid_turn",
    "phase_end_of_turn",
    "own_decides",
    "foe_decides",
    "own_left_to_act",
    "foe_left_to_act",
    "over",
    "own_standing",
    "foe_standing",
    "foe_unseen",
];
const F_NUM: usize = F_NAMES.len();
/// The last move used by anyone (Copycat), + 1.
const F_CAT: usize = 1;

fn p_names() -> Vec<String> {
    let mut v: Vec<String> = P_FLAGS.iter().map(|s| s.to_string()).collect();
    for d in ["sleep", "confusion", "locked", "trap"] {
        v.extend(PER_DRAW.iter().map(|c| format!("{d}_{c}")));
    }
    v.extend(LOCS.iter().map(|l| format!("queued_target_{l}")));
    for w in WORLDS {
        v.push(format!("{w}_speed"));
        v.push(format!("{w}_reversed"));
        v.extend(TARGETS.iter().map(|t| format!("{w}_before_{t}")));
    }
    v
}

fn m_names() -> Vec<String> {
    let mut v = vec!["legal".to_string()];
    v.extend(LOCS.iter().map(|l| format!("legal_{l}")));
    v.extend(["legal_mega".into(), "legal_tera".into()]);
    for w in WORLDS {
        v.extend(GENERAL.iter().map(|c| format!("{w}_{c}")));
        for t in TARGETS {
            v.extend(PER_TARGET.iter().map(|c| format!("{w}_{t}_{c}")));
        }
    }
    v
}

fn m_cat_names() -> Vec<String> {
    WORLDS.iter().flat_map(|w| [format!("{w}_type"), format!("{w}_category")]).collect()
}

fn at(i: usize) -> Position {
    Position::new(SideId::BOTH[i / 2], (i % 2) as u8)
}

/// The others, as a Pokémon counts its targets: partner, foe 0, foe 1.
fn others(i: usize) -> [usize; 3] {
    [i ^ 1, 2 * (1 - i / 2), 2 * (1 - i / 2) + 1]
}

/// Everything one player's encoding is written from.
struct Sheet {
    seen: Seen,
    /// The view's state with every listed Pokémon, for obs2.
    rows: BattleState,
    gimmicks: [Option<Gimmick>; 4],
    /// By world, user (`2 * side + slot`), move slot.
    probes: [[[Option<MoveProbe>; 4]; 4]; 4],
    /// By world and user.
    speeds: [[Option<i32>; 4]; 4],
    /// By world and user: 1 if it moves before its partner, foe 0 and foe 1
    /// with moves of the same priority, -1 if after them, 0: a tie or no one.
    faster: [[[i8; 3]; 4]; 4],
    incoming: [Option<TargetProbe>; 4],
    max_hp: [f32; 4],
}

/// The worlds asked so far, by who has used a gimmick on each side.
struct Worlds {
    list: Vec<([Option<usize>; 2], Prober, [bool; 4])>,
    gimmicks: [Option<Gimmick>; 4],
}

impl Worlds {
    /// Who uses a gimmick in world `w`, for what `user` does to `target`:
    /// themselves if they can, else their partner.
    fn who(&self, w: usize, user: usize, target: usize) -> [Option<usize>; 2] {
        let first = |a: usize| [a, a ^ 1].into_iter().find(|&i| self.gimmicks[i].is_some());
        let foe = if target / 2 == user / 2 { 2 * (1 - user / 2) } else { target };
        let mut who = [None; 2];
        if w & 1 != 0 {
            who[user / 2] = first(user);
        }
        if w & 2 != 0 {
            who[foe / 2] = first(foe);
        }
        who
    }

    fn at(&mut self, who: [Option<usize>; 2]) -> usize {
        if let Some(i) = self.list.iter().position(|(k, ..)| *k == who) {
            return i;
        }
        let base = &self.list[0].1;
        let p = base.after_gimmicks(who.map(|x| x.and_then(|i| Some((at(i), self.gimmicks[i]?)))));
        // Those it changed, or everyone if it reaches beyond them.
        let mut changed = [false; 4];
        who.into_iter().flatten().for_each(|i| changed[i] = true);
        if !p.same_but(base, changed) {
            changed = [true; 4];
        }
        self.list.push((who, p, changed));
        self.list.len() - 1
    }
}

/// `m`'s answer for `t` only, put in `out`.
fn merge(out: &mut Option<MoveProbe>, m: &MoveProbe, t: usize) {
    match out {
        None => {
            let mut first = *m;
            for (i, x) in first.targets.iter_mut().enumerate() {
                if i != t {
                    *x = TargetProbe::default();
                }
            }
            *out = Some(first);
        }
        Some(o) => {
            if !o.works {
                // (One that takes nothing from it may not show how often it
                // would hit, or as what.)
                *o = MoveProbe { targets: o.targets, user_hp: o.user_hp, ..*m };
            }
            o.targets[t] = m.targets[t];
            o.works |= m.works;
            o.user_hp = o.user_hp.min(m.user_hp);
        }
    }
}

impl Sheet {
    /// `previews`: also what each move would do.
    fn new(battle: &Battle, side: usize, previews: bool) -> Sheet {
        let mut s = Sheet::plain(battle.as_seen_by(SideId::BOTH[side]));
        s.ask(previews);
        s
    }

    /// Without the what-if answers.
    fn plain(seen: Seen) -> Sheet {
        let mut rows = *seen.battle.state();
        for (s, team) in rows.sides.iter_mut().zip(&seen.teams) {
            s.team = *team;
        }
        Sheet {
            seen,
            rows,
            gimmicks: [None; 4],
            probes: [[[None; 4]; 4]; 4],
            speeds: [[None; 4]; 4],
            faster: [[[0; 3]; 4]; 4],
            incoming: [None; 4],
            max_hp: [1.0; 4],
        }
    }

    fn ask(&mut self, previews: bool) {
        let b = &self.seen.battle;
        let preview = SideId::BOTH.iter().any(|&x| matches!(b.issued_request(x), Request::TeamPreview { .. }));
        if preview || b.result().is_some() {
            return;
        }
        for i in 0..4 {
            if let Some(m) = b.state().at(at(i)) {
                self.max_hp[i] = m.max_hp().max(1) as f32;
            }
        }
        self.gimmicks = Prober::gimmicks(b);
        self.fill(previews);
    }

    fn fill(&mut self, previews: bool) {
        let mut base = Prober::of_seen(&self.seen);
        let up: [bool; 4] = std::array::from_fn(|i| base.speed(at(i)).is_some());
        self.incoming = std::array::from_fn(|i| base.incoming(at(i)));
        let dex = self.seen.battle.format().dex;
        let mut ws = Worlds { list: Vec::with_capacity(9), gimmicks: self.gimmicks };
        ws.list.push(([None; 2], base, [false; 4]));
        // As things stand: by user, move slot, target.
        let mut now = [[[None::<MoveProbe>; 4]; 4]; 4];
        for w in 0..4 {
            for u in (0..4).filter(|&u| up[u]) {
                let list = others(u);
                for (k, o) in list.into_iter().enumerate() {
                    let who = ws.who(w, u, o);
                    let i = ws.at(who);
                    let p = &ws.list[i].1;
                    if let (Some(mine), Some(theirs)) = (p.speed(at(u)), p.speed(at(o))) {
                        self.faster[w][u][k] = (mine - theirs).signum() as i8;
                    }
                    if k < 2 {
                        self.speeds[w][u] = p.speed(at(u));
                    }
                }
                if !previews {
                    continue;
                }
                let moves = self.seen.battle.state().at(at(u)).map(|m| m.moves).unwrap_or_default();
                for (slot, mv) in moves.iter().enumerate().take(4) {
                    let kind = dex.move_(mv.id).target;
                    let (aimed, targets): (bool, &[usize]) = match kind {
                        MoveTarget::User
                        | MoveTarget::Allies
                        | MoveTarget::AllySide
                        | MoveTarget::FoeSide
                        | MoveTarget::All
                        | MoveTarget::AllyTeam => (false, &[u]),
                        MoveTarget::AdjacentAlly => (true, &list[..1]),
                        MoveTarget::AdjacentAllyOrSelf => (true, &[u, u ^ 1]),
                        MoveTarget::AllAdjacentFoes | MoveTarget::AdjacentFoe => (true, &list[1..]),
                        _ => (true, &list),
                    };
                    let mut out = None;
                    // The spread move's one answer, by world.
                    let mut spread: Option<(usize, MoveProbe)> = None;
                    for &t in targets {
                        if !up[t] {
                            continue;
                        }
                        let who = ws.who(w, u, t);
                        let i = ws.at(who);
                        let (_, p, changed) = &mut ws.list[i];
                        // Nothing between these two has changed.
                        if w != 0 && (i == 0 || !changed[u] && !changed[t] && aimed && t != u) {
                            if let Some(m) = &now[u][slot][t] {
                                if aimed && t != u { merge(&mut out, m, t) } else { out = Some(*m) }
                            }
                            continue;
                        }
                        let m = match spread {
                            Some((j, m)) if j == i => Some(m),
                            _ => p.probe(at(u), slot, at(t)),
                        };
                        if w == 0 {
                            now[u][slot][t] = m;
                        }
                        let Some(m) = m else { continue };
                        if matches!(kind, MoveTarget::AllAdjacentFoes | MoveTarget::AllAdjacent) {
                            spread = Some((i, m));
                        }
                        if aimed && t != u { merge(&mut out, &m, t) } else { out = Some(m) }
                    }
                    self.probes[w][u][slot] = out;
                }
            }
        }
        for w in (0..4).filter(|_| previews) {
            for u in (0..4).filter(|&u| up[u]) {
                self.answers(&mut ws, w, u, up);
                self.sleep_talk(w, u);
            }
        }
    }

    /// Counter and its kind, from what the target's moves would do.
    fn answers(&mut self, ws: &mut Worlds, w: usize, u: usize, up: [bool; 4]) {
        // The same world from the other side.
        let back = (w & 1) << 1 | w >> 1;
        for slot in 0..4 {
            let Some(mut m) = self.probes[w][u][slot].filter(|m| m.answer) else { continue };
            let Some(move_id) = self.seen.battle.state().at(at(u)).and_then(|x| x.moves.get(slot)).map(|x| x.id) else {
                continue;
            };
            m.works = false;
            for t in others(u).into_iter().skip(1).filter(|&t| up[t]) {
                let who = ws.who(w, u, t);
                let i = ws.at(who);
                m.targets[t] = ws.list[i].1.answer(at(u), move_id, at(t), &self.probes[back][t]);
                m.works |= m.targets[t].works;
            }
            self.probes[w][u][slot] = Some(m);
        }
    }

    /// Sleep Talk: any of the user's other moves, at random.
    fn sleep_talk(&mut self, w: usize, u: usize) {
        let Some(mon) = self.seen.battle.state().at(at(u)) else { return };
        let dex = self.seen.battle.format().dex;
        let Some(slot) = mon.moves.iter().position(|m| m.id == ids::SLEEP_TALK) else { return };
        let mut out = MoveProbe { one_in: 1, ..MoveProbe::default() };
        let asleep =
            matches!(mon.status, Status::Sleep { .. }) || mon.ability == pikapro::data::gen9::abilities::COMATOSE;
        let can = |i: usize| {
            i != slot && mon.moves.get(i).is_some_and(|m| !dex.move_(m.id).flags.contains(MoveFlags::NO_SLEEP_TALK))
        };
        let n = (0..4).filter(|&i| can(i)).count() as f32;
        if asleep {
            for m in (0..4).filter(|&i| can(i)).filter_map(|i| self.probes[w][u][i]) {
                out.works |= m.works;
                out.user_hp = out.user_hp.min(m.user_hp);
                for (a, b) in out.targets.iter_mut().zip(m.targets).filter(|(_, b)| b.aimed) {
                    let hit = b.accuracy.min(100) as f32 / 100.0;
                    a.accuracy = 101;
                    a.min = if a.aimed { a.min.min(b.min) } else { b.min };
                    (a.aimed, a.works) = (true, a.works | b.works);
                    (a.max, a.max_crit) = (a.max.max(b.max), a.max_crit.max(b.max_crit));
                    a.lost = a.lost.max(b.lost);
                    a.crit = a.crit.max(b.crit);
                    a.mean += b.mean * hit / n;
                    a.ko += b.ko * hit / n;
                    a.breaks += b.breaks * hit / n;
                }
            }
        }
        self.probes[w][u][slot] = Some(out);
    }
}

struct View<'a> {
    p_num: &'a mut [f32],
    p_cat: &'a mut [i32],
    m_num: &'a mut [f32],
    m_cat: &'a mut [i32],
    f_num: &'a mut [f32],
    f_cat: &'a mut [i32],
}

/// The column of a target seen from `side`: none, foe 0, foe 1, own 0, own 1.
fn loc_col(target: Option<Target>) -> usize {
    match target {
        None => 0,
        Some(Target::Foe(n)) => 1 + (n as usize & 1),
        Some(Target::Ally(n)) => 3 + (n as usize & 1),
    }
}

fn put_draw(n: &mut [f32], k: usize, d: Option<KnownDuration>) {
    if let Some(d) = d {
        let c = P_DRAWS + k * PER_DRAW.len();
        n[c] = 1.0;
        n[c + 1] = d.elapsed as f32 / 5.0;
        n[c + 2] = d.min_left as f32 / 5.0;
        n[c + 3] = d.max_left as f32 / 5.0;
        n[c + 4] = d.ends_next as f32 / 100.0;
    }
}

fn put_target(q: &mut [f32], t: &TargetProbe, hp: f32) {
    let hits = t.accuracy.min(100) as f32 / 100.0;
    let share = |d: u32| (d as f32 / hp).min(2.0);
    q[0] = 1.0;
    q[1] = t.works as u8 as f32;
    q[2] = share(t.max);
    q[3] = share(t.min);
    q[4] = share(t.max_crit);
    q[5] = (t.mean / hp).min(2.0);
    q[6] = t.lost as f32 / hp;
    q[7] = t.ko;
    q[8] = t.ko * hits;
    q[9] = (t.ko > 0.0) as u8 as f32;
    q[10] = (t.ko > 0.9999) as u8 as f32;
    q[11] = t.breaks;
    q[12] = hits;
    q[13] = (t.accuracy > 100) as u8 as f32;
    q[14] = t.type_mod as f32 / 3.0;
}

/// A column's place in `P_FLAGS`, found once.
macro_rules! col {
    ($name:literal) => {{
        static C: OnceLock<usize> = OnceLock::new();
        *C.get_or_init(|| P_FLAGS.iter().position(|n| *n == $name).expect("a column's name"))
    }};
}

fn flag(on: bool) -> f32 {
    on as u8 as f32
}

fn encode(sh: &Sheet, side: usize, v: View<'_>) {
    let battle = &sh.seen.battle;
    let state = battle.state();
    let own = SideId::BOTH[side];
    let queue = battle.queued();
    let dex = battle.format().dex;
    for rel in 0..2 {
        let who = SideId::BOTH[side ^ rel];
        let st = state.side(who);
        let legal = battle.legal_actions(who);
        let request = battle.issued_request(who);
        // A candidate for the foe's back that isn't in `battle` (which has
        // only as many as fit) can come in where those that are can.
        let bench_open: [bool; 2] = std::array::from_fn(|slot| {
            legal.slot(slot).iter().any(|a| {
                matches!(a, SlotAction::Switch(i)
                    if matches!(sh.seen.known[who.index()][*i as usize].presence, Presence::Maybe(_)))
            })
        });
        for (row, mon) in sh.seen.teams[who.index()].iter().enumerate().take(6) {
            let k: &Known = &sh.seen.known[who.index()][row];
            let base = (rel * 6 + row) * P_NUM;
            let n = &mut v.p_num[base..base + P_NUM];
            let id = mon.id;
            let max = mon.max_hp().max(1) as f32;
            n[col!("seen")] = flag(k.since > 0);
            n[col!("weight")] = (1.0 + dex.species(mon.species).weight_hg as f32).ln() / 10.0;
            n[col!("tera_apparent")] = flag(mon.volatile_counters.tera_apparent);
            n[col!("apparent_type_stale")] = flag(mon.volatile_counters.apparent_type_stale);
            n[col!("level")] = mon.level as f32 / 100.0;
            match k.presence {
                Presence::Sure => n[col!("here")] = 1.0,
                Presence::Maybe(p) => {
                    n[col!("here")] = p as f32 / 1000.0;
                    n[col!("maybe_here")] = 1.0;
                }
                Presence::Absent => n[col!("left_at_home")] = 1.0,
            }
            n[col!("hp_min")] = k.hp.0 as f32 / max;
            n[col!("hp_max")] = k.hp.1 as f32 / max;
            n[col!("hp_points")] = (k.hp.0 + k.hp.1) as f32 / 1024.0;
            n[col!("substitute_min")] = k.substitute.0 as f32 / 2.0 / max;
            n[col!("substitute_max")] = k.substitute.1 as f32 / 2.0 / max;
            if k.since > 0 {
                n[col!("first_seen")] = k.since as f32 / 20.0;
                n[col!("seen_for")] = (state.turn + 1).saturating_sub(k.since) as f32 / 10.0;
            }
            n[col!("led")] = flag(k.led);
            n[col!("flinch_chance")] = k.flinch as f32 / 100.0;
            n[col!("maybe_illusion")] = flag(k.maybe_illusion);
            n[col!("surely_illusion")] = flag(k.surely_illusion);
            // Durations drawn in secret, as a player can count them. (The
            // view holds the longest each can be; the count is the same.)
            let on = |f: u128| mon.volatiles.has(f);
            use pikapro::state::Volatiles as V;
            let d = &sh.seen.durations[who.index()][row];
            let asleep = matches!(mon.status, Status::Sleep { .. });
            put_draw(n, 0, asleep.then_some(d.sleep));
            put_draw(n, 1, on(V::CONFUSION).then_some(d.confusion));
            put_draw(n, 2, on(V::LOCKED_MOVE).then_some(d.locked));
            put_draw(n, 3, on(V::PARTIALLY_TRAPPED).then_some(d.trapped));
            for slot in 0..2 {
                n[col!("can_come_in_slot0") + slot] = flag(
                    legal.slot(slot).contains(&SlotAction::Switch(row as u8)) && row < st.team.len()
                        || bench_open[slot] && matches!(k.presence, Presence::Maybe(_)),
                );
            }
            // The turn being played.
            for (k, q) in queue.iter().enumerate() {
                if who == own && q.side == who && q.switch_to == Some(id) {
                    n[col!("coming_in")] = 1.0;
                }
                if q.side != who || q.id != id {
                    continue;
                }
                n[col!("still_to_act")] = 1.0;
                if who != own {
                    continue;
                }
                n[col!("queued_first")] = flag(k == 0);
                n[col!("queued_switch")] = flag(q.switch_to.is_some());
                if let Some((mv, loc)) = q.mv {
                    n[col!("queued_move")] = 1.0;
                    n[col!("queued_mega")] = flag(q.gimmick == Some(Gimmick::MegaEvolve));
                    n[col!("queued_tera")] = flag(q.gimmick == Some(Gimmick::Terastallize));
                    let l = match loc {
                        1 => 1,
                        2 => 2,
                        -1 => 3,
                        -2 => 4,
                        _ => 0,
                    };
                    n[P_LOC + l] = 1.0;
                    v.p_cat[(rel * 6 + row) * P_CAT] = mv.0 as i32 + 1;
                }
            }
            if row >= 2 || st.active(row).is_none() {
                continue;
            }
            // In a slot.
            let i = 2 * who.index() + row;
            n[col!("must_act")] = match request {
                Request::Move => flag(!matches!(legal.slot(row), [] | [SlotAction::Pass])),
                Request::ForceSwitch { slots } => flag(slots[row]),
                _ => 0.0,
            };
            n[col!("trapped")] = flag(
                request == Request::Move
                    && legal.bench() > 0
                    && !legal.slot(row).iter().any(|a| matches!(a, SlotAction::Switch(_))),
            );
            n[col!("can_mega")] = flag(sh.gimmicks[i] == Some(Gimmick::MegaEvolve));
            n[col!("can_tera")] = flag(sh.gimmicks[i] == Some(Gimmick::Terastallize));
            if let Some(t) = &sh.incoming[i] {
                let a = col!("incoming");
                n[a] = 1.0;
                n[a + 1] = flag(t.works);
                n[a + 2] = (t.max as f32 / max).min(2.0);
                n[a + 3] = (t.min as f32 / max).min(2.0);
                n[a + 4] = (t.mean / max).min(2.0);
                n[a + 5] = t.ko;
                n[a + 6] = t.accuracy.min(100) as f32 / 100.0;
                n[a + 7] = flag(t.accuracy > 100);
            }
            n[col!("last_move_target_known")] = flag(mon.last_move_target.is_some());
            for w in 0..WORLDS.len() {
                let Some(speed) = sh.speeds[w][i] else { continue };
                n[col!("speed_known")] = 1.0;
                let c = P_WORLD + w * P_PER_WORLD;
                n[c] = (1.0 + speed.unsigned_abs() as f32).ln() / 7.0;
                n[c + 1] = flag(speed < 0);
                for k in 0..3 {
                    n[c + 2 + k] = sh.faster[w][i][k] as f32;
                }
            }
            for slot in 0..mon.moves.len().min(4) {
                let r = (rel * 2 + row) * 4 + slot;
                let n = &mut v.m_num[r * M_NUM..(r + 1) * M_NUM];
                let c = &mut v.m_cat[r * M_CAT..(r + 1) * M_CAT];
                for a in legal.slot(row) {
                    if let SlotAction::Move { index, target, gimmick } = *a
                        && index as usize == slot
                    {
                        n[0] = 1.0;
                        n[1 + loc_col(target)] = 1.0;
                        match gimmick {
                            Some(Gimmick::MegaEvolve) => n[1 + LOCS.len()] = 1.0,
                            Some(Gimmick::Terastallize) => n[2 + LOCS.len()] = 1.0,
                            _ => {}
                        }
                    }
                }
                for w in 0..WORLDS.len() {
                    let Some(p) = &sh.probes[w][i][slot] else { continue };
                    let n = &mut n[M_WORLD + w * M_PER_WORLD..][..M_PER_WORLD];
                    c[2 * w] = p.ty.map_or(0, |t| t as i32 + 1);
                    c[2 * w + 1] = p.category.map_or(0, |t| t as i32 + 1);
                    n[0] = 1.0;
                    n[1] = flag(p.works);
                    n[2] = 1.0 / p.one_in.max(1) as f32;
                    n[3] = p.priority as f32 / 50.0;
                    n[4] = p.crit_chance();
                    n[5] = (p.user_hp as f32 / sh.max_hp[i]).clamp(-1.0, 1.0);
                    n[6] = p.hits.0 as f32 / 10.0;
                    n[7] = p.hits.1 as f32 / 10.0;
                    n[8] = flag(p.answer);
                    for (k, o) in others(i).into_iter().enumerate() {
                        let t = &p.targets[o];
                        if t.aimed {
                            let q = &mut n[GENERAL.len() + k * PER_TARGET.len()..][..PER_TARGET.len()];
                            put_target(q, t, sh.max_hp[o]);
                        }
                    }
                }
            }
        }
        let decides = request != Request::Wait;
        v.f_num[4 + rel] = flag(decides);
        v.f_num[6 + rel] = queue.iter().filter(|q| q.side == who).count() as f32 / 2.0;
        v.f_num[9 + rel] = sh.seen.left[who.index()] as f32 / 6.0;
    }
    let foe = own.foe().index();
    let here = state.sides[foe].team.len();
    v.f_num[11] = sh.seen.known[foe][..here].iter().filter(|k| k.since == 0).count() as f32 / 6.0;
    let requests = SideId::BOTH.map(|s| battle.issued_request(s));
    let phase = if battle.result().is_some() {
        8
    } else if requests.iter().any(|r| matches!(r, Request::TeamPreview { .. })) {
        0
    } else if requests.contains(&Request::Move) {
        1
    } else if battle.is_mid_turn() && !queue.is_empty() {
        2
    } else {
        3
    };
    v.f_num[phase] = 1.0;
    v.f_cat[0] = battle.last_move().map_or(0, |m| m.0 as i32 + 1);
}

struct Arrays {
    seen: ObsArrays,
    p_num: Vec<f32>,
    p_cat: Vec<i32>,
    m_num: Vec<f32>,
    m_cat: Vec<i32>,
    f_num: Vec<f32>,
    f_cat: Vec<i32>,
}

type Row<'a> = (ObsView<'a>, View<'a>);

impl Arrays {
    fn new(n: usize) -> Arrays {
        Arrays {
            seen: ObsArrays::new_batch(n),
            p_num: vec![0.0; n * 12 * P_NUM],
            p_cat: vec![0; n * 12 * P_CAT],
            m_num: vec![0.0; n * M_ROWS * M_NUM],
            m_cat: vec![0; n * M_ROWS * M_CAT],
            f_num: vec![0.0; n * F_NUM],
            f_cat: vec![0; n * F_CAT],
        }
    }

    /// All of it, to compare.
    fn bits(&self) -> Vec<u32> {
        let mut v = self.seen.bits();
        v.extend([&self.p_num, &self.m_num, &self.f_num].into_iter().flatten().map(|x| x.to_bits()));
        v.extend([&self.p_cat, &self.m_cat, &self.f_cat].into_iter().flatten().map(|&x| x as u32));
        v
    }

    /// One view per row.
    fn rows(&mut self) -> Vec<Row<'_>> {
        let own = self
            .p_num
            .chunks_mut(12 * P_NUM)
            .zip(self.p_cat.chunks_mut(12 * P_CAT))
            .zip(self.m_num.chunks_mut(M_ROWS * M_NUM).zip(self.m_cat.chunks_mut(M_ROWS * M_CAT)))
            .zip(self.f_num.chunks_mut(F_NUM).zip(self.f_cat.chunks_mut(F_CAT)))
            .map(|(((p_num, p_cat), (m_num, m_cat)), (f_num, f_cat))| View {
                p_num,
                p_cat,
                m_num,
                m_cat,
                f_num,
                f_cat,
            });
        self.seen.rows().into_iter().zip(own).collect()
    }
}

/// Encodes `jobs` (battle, side) into the views, in order.
fn encode_jobs(jobs: &[(&Battle, usize)], views: Vec<Row<'_>>, previews: bool) {
    for (&(b, side), (obs2, v)) in jobs.iter().zip(views) {
        let sheet = Sheet::new(b, side, previews);
        encode_into(&sheet.rows, side, obs2, true);
        encode(&sheet, side, v);
    }
}

fn encode_all(jobs: &[(&Battle, usize)], threads: usize, previews: bool) -> Arrays {
    let mut a = Arrays::new(jobs.len());
    let mut views = a.rows();
    if threads <= 1 || jobs.len() < 16 {
        encode_jobs(jobs, views, previews);
        return a;
    }
    std::thread::scope(|s| {
        for part in jobs.chunks(jobs.len().div_ceil(threads.min(64))) {
            let rest = views.split_off(part.len());
            let mine = std::mem::replace(&mut views, rest);
            s.spawn(move || encode_jobs(part, mine, previews));
        }
    });
    a
}

fn to_dict<'py>(py: Python<'py>, a: Arrays, n: usize) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    for (k, v) in a.seen.to_dict(py, Some(n))?.iter() {
        // `cat_p` as the player sees it: `cat_vp`.
        d.set_item(k.extract::<String>()?.replacen('_', "_v", 1), v)?;
    }
    d.set_item("num_xp", PyArray1::from_vec(py, a.p_num).reshape([n, 12, P_NUM])?)?;
    d.set_item("cat_xp", PyArray1::from_vec(py, a.p_cat).reshape([n, 12, P_CAT])?)?;
    d.set_item("num_xm", PyArray1::from_vec(py, a.m_num).reshape([n, M_ROWS, M_NUM])?)?;
    d.set_item("cat_xm", PyArray1::from_vec(py, a.m_cat).reshape([n, M_ROWS, M_CAT])?)?;
    d.set_item("num_xf", PyArray1::from_vec(py, a.f_num).reshape([n, F_NUM])?)?;
    d.set_item("cat_xf", PyArray1::from_vec(py, a.f_cat).reshape([n, F_CAT])?)?;
    Ok(d)
}

/// The obs3 arrays' column names: `num_xp`, `cat_xp`, `num_xm`, `cat_xm`,
/// `num_xf`, `cat_xf`.
#[pyfunction]
pub(crate) fn obs3_columns(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("num_xp", p_names())?;
    d.set_item("cat_xp", ["queued_move"])?;
    d.set_item("num_xm", m_names())?;
    d.set_item("cat_xm", m_cat_names())?;
    d.set_item("num_xf", F_NAMES)?;
    d.set_item("cat_xf", ["last_move"])?;
    Ok(d)
}

/// The obs3 arrays of `(battle, side)` pairs, each as that side knows the
/// battle, with a leading batch axis, on
/// `threads` threads with the GIL released. Without `previews` the moves'
/// `num_xm` say what is legal and nothing of what they would do (`now_probed`
/// and all after it is 0): many times faster, for positions that only need a
/// value.
#[pyfunction]
#[pyo3(signature = (battles, sides, threads=1, previews=true))]
pub(crate) fn obs3_encode_batch<'py>(
    py: Python<'py>,
    battles: &Bound<'py, PyList>,
    sides: Vec<usize>,
    threads: usize,
    previews: bool,
) -> PyResult<Bound<'py, PyDict>> {
    let n = battles.len();
    if sides.len() != n {
        return Err(PyValueError::new_err("battles and sides must have the same length"));
    }
    if sides.iter().any(|&s| s > 1) {
        return Err(PyValueError::new_err("side must be 0 or 1"));
    }
    let items: Vec<Bound<'py, PyBattle>> =
        battles.iter().map(|b| b.cast_into::<PyBattle>().map_err(PyErr::from)).collect::<PyResult<_>>()?;
    let refs: Vec<PyRef<'py, PyBattle>> = items.iter().map(|b| b.try_borrow()).collect::<Result<_, _>>()?;
    let jobs: Vec<(&Battle, usize)> = refs.iter().zip(sides).map(|(r, s)| (&r.game.battle, s)).collect();
    let a = py.detach(|| encode_all(&jobs, threads, previews));
    to_dict(py, a, n)
}

/// The obs3 arrays of a pool's `(battle index, side)` pairs, encoded on its
/// threads with the GIL released.
pub(crate) fn obs3_encode_pool<'py>(
    py: Python<'py>,
    pool: &pikapro_rl::pool::Pool,
    pairs: Vec<(usize, usize)>,
) -> PyResult<Bound<'py, PyDict>> {
    let n = pairs.len();
    let mut out = Arrays::new(n);
    let res = py.detach(|| {
        let bounds = pool.shard_bounds();
        let mut parts: Vec<Vec<(usize, usize, Row<'_>)>> = bounds.iter().map(|_| Vec::new()).collect();
        for (&(b, side), v) in pairs.iter().zip(out.rows()) {
            parts[bounds.partition_point(|&(start, _)| start <= b) - 1].push((b, side, v));
        }
        pool.run_parts(
            parts,
            |start, envs, _out, _config, part| {
                let mut jobs = Vec::with_capacity(part.len());
                let mut views = Vec::with_capacity(part.len());
                for (b, side, v) in part.drain(..) {
                    let env = &envs[b - start];
                    if env.is_poisoned() {
                        return Err(format!("battle {b} has failed"));
                    }
                    jobs.push((&env.battle, side));
                    views.push(v);
                }
                encode_jobs(&jobs, views, true);
                Ok(())
            },
            |_| {},
        )
    });
    res.map_err(pyo3::exceptions::PyRuntimeError::new_err)?;
    to_dict(py, out, n)
}

/// What `slot`'s move of the active Pokémon `user` (`2 * side + slot`) would
/// do now, as `side` sees it: to everyone it can be aimed at. `world`: 0 as
/// things stand, 1 once `user`'s side has used its gimmick, 2 the other
/// side, 3 both. For tests.
#[pyfunction]
#[pyo3(signature = (battle, side, user, slot, world=0))]
pub(crate) fn probe_move<'py>(
    py: Python<'py>,
    battle: PyRef<'_, PyBattle>,
    side: usize,
    user: usize,
    slot: usize,
    world: usize,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    if side > 1 || user > 3 || slot > 3 || world > 3 {
        return Err(PyValueError::new_err("side is 0 or 1; user, slot and world are 0 to 3"));
    }
    let sheet = Sheet::new(&battle.game.battle, side, true);
    let Some(m) = sheet.probes[world][user][slot] else { return Ok(None) };
    let d = PyDict::new(py);
    d.set_item("priority", m.priority as f32 / 10.0)?;
    d.set_item("type", m.ty.map(|t| t.name()))?;
    d.set_item("crit", m.crit_chance())?;
    d.set_item("user_hp", m.user_hp)?;
    d.set_item("works", m.works)?;
    d.set_item("one_in", m.one_in)?;
    d.set_item("hits", m.hits)?;
    d.set_item("answer", m.answer)?;
    let ts = PyList::empty(py);
    for t in m.targets {
        let e = PyDict::new(py);
        e.set_item("aimed", t.aimed)?;
        e.set_item("works", t.works)?;
        e.set_item("max", t.max)?;
        e.set_item("min", t.min)?;
        e.set_item("max_crit", t.max_crit)?;
        e.set_item("mean", t.mean)?;
        e.set_item("lost", t.lost)?;
        e.set_item("ko", t.ko)?;
        e.set_item("breaks", t.breaks)?;
        e.set_item("accuracy", t.accuracy)?;
        e.set_item("type_mod", t.type_mod)?;
        ts.append(e)?;
    }
    d.set_item("targets", ts)?;
    Ok(Some(d))
}

/// The battle as `side` knows it, which is all the encoder reads: `state`
/// (a `BattleState` with every Pokémon that is or may be there), `known`
/// (per side and Pokémon), `left`. For tests.
#[pyfunction]
pub(crate) fn seen_by<'py>(py: Python<'py>, battle: PyRef<'_, PyBattle>, side: usize) -> PyResult<Bound<'py, PyDict>> {
    if side > 1 {
        return Err(PyValueError::new_err("side must be 0 or 1"));
    }
    let sheet = Sheet::new(&battle.game.battle, side, true);
    let dex = battle.game.battle.format().dex;
    let d = PyDict::new(py);
    d.set_item("state", crate::python::typed(py, &sheet.rows, dex)?)?;
    let known: Vec<Vec<Known>> = (0..2).map(|s| sheet.seen.known[s][..sheet.seen.teams[s].len()].to_vec()).collect();
    d.set_item("known", crate::python::typed(py, &known, dex)?)?;
    d.set_item("left", sheet.seen.left)?;
    Ok(d)
}

/// Draws a battle's hidden durations again, given how long each has lasted;
/// for the sides in `hp` also their exact HP (and what their substitutes
/// have left), among the values their foe can't tell apart.
#[pyfunction]
#[pyo3(signature = (battle, hp = vec![]))]
pub(crate) fn redraw_hidden(mut battle: PyRefMut<'_, PyBattle>, hp: Vec<usize>) {
    battle.game.battle.redraw_hidden([hp.contains(&0), hp.contains(&1)]);
}

/// Every change of one part of what `side` sees, and whether the encoding
/// (without the what-if answers) shows it: `{part: seen}`. `full`: with
/// every volatile condition on, a Wish everywhere and all asleep, so that what belongs to one counts. For tests.
#[pyfunction]
pub(crate) fn obs3_blind<'py>(
    py: Python<'py>,
    battle: PyRef<'_, PyBattle>,
    side: usize,
    full: bool,
) -> PyResult<Bound<'py, PyDict>> {
    use crate::blind::Parts;
    use std::collections::BTreeMap;
    if side > 1 {
        return Err(PyValueError::new_err("side must be 0 or 1"));
    }
    let sheet = Sheet::plain(battle.game.battle.as_seen_by(SideId::BOTH[side]));
    let mut state = sheet.rows;
    if full {
        for m in state.sides.iter_mut().flat_map(|s| s.team.iter_mut()) {
            m.volatiles.set(!0);
            m.status = Status::Sleep { turns: 1 };
            m.last_move.get_or_insert(ids::PROTECT);
        }
        for slot in state.sides.iter_mut().flat_map(|s| s.conditions.slots.iter_mut()) {
            slot.order.clear();
            slot.order.push(pikapro::state::SlotCondition::Wish);
        }
    }
    let seen = sheet.seen.with_state(state);
    let read = |sheet: &Sheet| {
        let mut a = Arrays::new(1);
        let (obs2, v) = a.rows().pop().expect("one row");
        encode_into(&sheet.rows, side, obs2, true);
        encode(sheet, side, v);
        a.bits()
    };
    let base = read(&Sheet::plain(seen.clone()));
    let mut out: BTreeMap<String, bool> = BTreeMap::new();
    let mut tell = |name: &str, s: Seen| {
        let shows = read(&Sheet::plain(s)) != base;
        *out.entry(name.to_string()).or_default() |= shows;
    };
    state.changes("state", &mut |n, v| tell(n, seen.with_state(v)));
    seen.known.changes("known", &mut |n, v| tell(n, Seen { known: v, ..seen.clone() }));
    seen.durations.changes("durations", &mut |n, v| tell(n, Seen { durations: v, ..seen.clone() }));
    seen.left.changes("left", &mut |n, v| tell(n, Seen { left: v, ..seen.clone() }));
    let d = PyDict::new(py);
    for (k, v) in out {
        d.set_item(k, v)?;
    }
    Ok(d)
}
