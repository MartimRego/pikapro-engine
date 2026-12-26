//! obs3: what obs2 leaves out, in arrays of its own next to obs2's (which
//! stay as they are, so nets trained on them are unaffected).
//!
//! * What each active Pokémon's moves would do now, to each target, by the
//!   engine's own move code (`pikapro::probe`), and again as if everyone who
//!   can Mega Evolve had. Speeds and who moves before whom, likewise.
//! * Where the turn stands: who decides, what is legal, the partner's queued
//!   action, who still has to act (the foe's choice stays hidden).
//! * What a player knows about durations drawn in secret, and which Pokémon
//!   have been on the field.
//!
//! Move rows are the four active Pokémon's moves only: own slot 0, own slot
//! 1, foe slot 0, foe slot 1 (obs2 move tokens 0..8 and 24..32). Targets are
//! relative to the user: its partner, foe slot 0, foe slot 1.

use std::sync::OnceLock;

use numpy::{PyArray1, PyArrayMethods};
use pikapro::format::Gimmick;
use pikapro::probe::{KnownDuration, MoveProbe, Prober};
use pikapro::{Battle, Position, Request, SideId, SlotAction, Status, Target};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::python::PyBattle;

const WORLDS: [&str; 2] = ["now", "mega"];
const TARGETS: [&str; 3] = ["ally", "foe0", "foe1"];
const PER_TARGET: [&str; 10] =
    ["aimed", "works", "max", "min", "lost", "ko_max", "ko_min", "accuracy", "sure", "effect"];
const LOCS: [&str; 5] = ["none", "foe0", "foe1", "own0", "own1"];
const PER_DRAW: [&str; 5] = ["on", "elapsed", "min_left", "max_left", "ends_next"];

const P_FLAGS: [&str; 17] = [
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
    "world_mega_differs",
    "level",
];
const P_DRAWS: usize = P_FLAGS.len();
const P_LOC: usize = P_DRAWS + 4 * PER_DRAW.len();
const P_WORLD: usize = P_LOC + LOCS.len();
/// Speed, then "moves before" the partner, foe 0 and foe 1.
const P_PER_WORLD: usize = 5;
const P_NUM: usize = P_WORLD + 2 * P_PER_WORLD;
/// `queued_move`: a move id + 1.
const P_CAT: usize = 1;

const M_LEGAL: usize = 1;
const M_WORLD: usize = M_LEGAL + LOCS.len() + 1;
const M_PER_WORLD: usize = 5 + 3 * PER_TARGET.len();
const M_NUM: usize = M_WORLD + 2 * M_PER_WORLD;
/// Type and category (+ 1) when used, by world.
const M_CAT: usize = 4;
const M_ROWS: usize = 16;

const F_NAMES: [&str; 9] = [
    "phase_preview",
    "phase_turn_start",
    "phase_mid_turn",
    "phase_end_of_turn",
    "own_decides",
    "foe_decides",
    "own_left_to_act",
    "foe_left_to_act",
    "over",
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
    v.push("legal_mega".into());
    for w in WORLDS {
        v.extend(["probed", "priority", "crit", "crit_sure", "user_hp"].iter().map(|c| format!("{w}_{c}")));
        for t in TARGETS {
            v.extend(PER_TARGET.iter().map(|c| format!("{w}_{t}_{c}")));
        }
    }
    v
}

/// What both sides' encodings share, by absolute side and slot.
struct Shared {
    /// By world, user (`2 * side + slot`), move slot.
    probes: [[[Option<MoveProbe>; 4]; 4]; 2],
    /// By world and user.
    speeds: [[Option<i32>; 4]; 2],
    /// By world and user: max HP (a Mega Evolution keeps it).
    max_hp: [f32; 4],
    mega: bool,
}

fn at(i: usize) -> Position {
    Position::new(SideId::BOTH[i / 2], (i % 2) as u8)
}

/// The move's answer for every target it can be aimed at: one probe if it
/// is a spread move, else one per target.
fn probe_all(p: &mut Prober, user: usize, slot: usize) -> Option<MoveProbe> {
    let mut out: Option<MoveProbe> = None;
    for t in [2 * (1 - user / 2), 2 * (1 - user / 2) + 1, user ^ 1] {
        if out.is_some_and(|o| o.targets[t].aimed) {
            continue;
        }
        let Some(one) = p.probe(at(user), slot, at(t)) else { continue };
        match &mut out {
            None => out = Some(one),
            Some(o) => {
                for (a, b) in o.targets.iter_mut().zip(one.targets) {
                    if !a.aimed {
                        *a = b;
                    }
                }
                o.crit = o.crit.max(one.crit);
                o.user_hp = o.user_hp.min(one.user_hp);
            }
        }
    }
    out
}

fn fill_world(p: &mut Prober, w: usize, users: &[usize], s: &mut Shared) {
    for &user in users {
        let n = match p.battle().state().at(at(user)) {
            Some(m) if !m.is_fainted() => m.moves.len().min(4),
            _ => continue,
        };
        s.speeds[w][user] = p.speed(at(user));
        for slot in 0..n {
            s.probes[w][user][slot] = probe_all(p, user, slot);
        }
    }
}

impl Shared {
    fn new(battle: &Battle) -> Shared {
        let mut s = Shared { probes: [[[None; 4]; 4]; 2], speeds: [[None; 4]; 2], max_hp: [1.0; 4], mega: false };
        let preview = SideId::BOTH.iter().any(|&x| matches!(battle.issued_request(x), Request::TeamPreview { .. }));
        if preview || battle.result().is_some() {
            return s;
        }
        for i in 0..4 {
            if let Some(m) = battle.state().at(at(i)) {
                s.max_hp[i] = m.max_hp().max(1) as f32;
            }
        }
        fill_world(&mut Prober::new(battle), 0, &[0, 1, 2, 3], &mut s);
        // Its side Mega Evolves the user if it can (two can only when both
        // active Pokémon hold their stones).
        let who: [_; 4] = std::array::from_fn(|i| Prober::mega_users(battle, Some(at(i))));
        for i in 0..4 {
            if who[..i].contains(&who[i]) {
                continue;
            }
            let users: Vec<usize> = (i..4).filter(|&u| who[u] == who[i]).collect();
            if let Some(mut p) = Prober::mega_evolved(battle, who[i]) {
                s.mega = true;
                fill_world(&mut p, 1, &users, &mut s);
            }
        }
        if !s.mega {
            s.probes[1] = s.probes[0];
            s.speeds[1] = s.speeds[0];
        }
        s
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

fn encode(battle: &Battle, sh: &Shared, side: usize, v: View<'_>) {
    let state = battle.state();
    let own = SideId::BOTH[side];
    let queue = battle.queued();
    let memory = battle.memory();
    let dex = battle.format().dex;
    let col = |name: &str| P_FLAGS.iter().position(|n| *n == name).expect("a column's name");
    let [
        seen,
        weight,
        tera,
        stale,
        must,
        trapped,
        in0,
        coming,
        still,
        qswitch,
        qmove,
        qmega,
        qtera,
        qfirst,
        differs,
        level,
    ] = cols(&col);
    for rel in 0..2 {
        let who = SideId::BOTH[side ^ rel];
        let st = state.side(who);
        let legal = pikapro::legal::issued_actions(battle, who);
        let request = battle.issued_request(who);
        for (row, mon) in st.team.iter().enumerate().take(6) {
            let base = (rel * 6 + row) * P_NUM;
            let n = &mut v.p_num[base..base + P_NUM];
            let id = mon.id;
            n[seen] = (memory.seen[who.index()] >> id & 1) as f32;
            n[weight] = (1.0 + dex.species(mon.species).weight_hg as f32).ln() / 10.0;
            n[tera] = mon.volatile_counters.tera_apparent as u8 as f32;
            n[stale] = mon.volatile_counters.apparent_type_stale as u8 as f32;
            n[level] = mon.level as f32 / 100.0;
            // Durations drawn in secret, as a player can count them.
            let d = &memory.draws[who.index()][id as usize % 6];
            let c = &mon.volatile_counters;
            let on = |f: u128| mon.volatiles.has(f);
            use pikapro::state::Volatiles as V;
            put_draw(
                n,
                0,
                match mon.status {
                    Status::Sleep { turns } => Some(d.sleep.known(turns)),
                    _ => None,
                },
            );
            put_draw(n, 1, on(V::CONFUSION).then(|| d.confusion.known(c.confusion)));
            put_draw(n, 2, on(V::LOCKED_MOVE).then(|| d.locked.known(c.locked_true_duration)));
            put_draw(n, 3, on(V::PARTIALLY_TRAPPED).then(|| d.trapped.known(c.partially_trapped)));
            for slot in 0..2 {
                n[in0 + slot] = legal.slot(slot).contains(&SlotAction::Switch(row as u8)) as u8 as f32;
            }
            // The turn being played.
            for (k, q) in queue.iter().enumerate() {
                if who == own && q.side == who && q.switch_to == Some(id) {
                    n[coming] = 1.0;
                }
                if q.side != who || q.id != id {
                    continue;
                }
                n[still] = 1.0;
                if who != own {
                    continue;
                }
                n[qfirst] = (k == 0) as u8 as f32;
                n[qswitch] = q.switch_to.is_some() as u8 as f32;
                if let Some((mv, loc)) = q.mv {
                    n[qmove] = 1.0;
                    n[qmega] = (q.gimmick == Some(Gimmick::MegaEvolve)) as u8 as f32;
                    n[qtera] = (q.gimmick == Some(Gimmick::Terastallize)) as u8 as f32;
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
            n[must] = match request {
                Request::Move => !matches!(legal.slot(row), [] | [SlotAction::Pass]) as u8 as f32,
                Request::ForceSwitch { slots } => slots[row] as u8 as f32,
                _ => 0.0,
            };
            n[trapped] = (request == Request::Move
                && legal.bench() > 0
                && !legal.slot(row).iter().any(|a| matches!(a, SlotAction::Switch(_)))) as u8
                as f32;
            n[differs] = sh.mega as u8 as f32;
            for w in 0..2 {
                let Some(speed) = sh.speeds[w][i] else { continue };
                let c = P_WORLD + w * P_PER_WORLD;
                n[c] = (1.0 + speed.unsigned_abs() as f32).ln() / 7.0;
                n[c + 1] = (speed < 0) as u8 as f32;
                for (k, o) in [i ^ 1, 2 * (1 - i / 2), 2 * (1 - i / 2) + 1].into_iter().enumerate() {
                    if let Some(x) = sh.speeds[w][o] {
                        n[c + 2 + k] = (speed - x).signum() as f32;
                    }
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
                        n[M_LEGAL + loc_col(target)] = 1.0;
                        if gimmick == Some(Gimmick::MegaEvolve) {
                            n[M_WORLD - 1] = 1.0;
                        }
                    }
                }
                for w in 0..2 {
                    let Some(p) = &sh.probes[w][i][slot] else { continue };
                    let b = M_WORLD + w * M_PER_WORLD;
                    c[2 * w] = p.ty.map_or(0, |t| t as i32 + 1);
                    c[2 * w + 1] = p.category.map_or(0, |t| t as i32 + 1);
                    n[b] = 1.0;
                    n[b + 1] = p.priority as f32 / 50.0;
                    n[b + 2] = p.crit.min(4) as f32 / 4.0;
                    n[b + 3] = (p.crit >= 4) as u8 as f32;
                    n[b + 4] = (p.user_hp as f32 / sh.max_hp[i]).clamp(-1.0, 1.0);
                    for (k, o) in [i ^ 1, 2 * (1 - i / 2), 2 * (1 - i / 2) + 1].into_iter().enumerate() {
                        let t = &p.targets[o];
                        if !t.aimed {
                            continue;
                        }
                        let q = &mut n[b + 5 + k * PER_TARGET.len()..][..PER_TARGET.len()];
                        let hp = sh.max_hp[o];
                        q[0] = 1.0;
                        q[1] = t.works as u8 as f32;
                        q[2] = (t.max as f32 / hp).min(2.0);
                        q[3] = (t.min as f32 / hp).min(2.0);
                        q[4] = t.lost as f32 / hp;
                        q[5] = t.ko_max as u8 as f32;
                        q[6] = t.ko_min as u8 as f32;
                        q[7] = t.accuracy.min(100) as f32 / 100.0;
                        q[8] = (t.accuracy > 100) as u8 as f32;
                        q[9] = t.type_mod as f32 / 3.0;
                    }
                }
            }
        }
        let decides = request != Request::Wait;
        v.f_num[4 + rel] = decides as u8 as f32;
        v.f_num[6 + rel] = queue.iter().filter(|q| q.side == who).count() as f32 / 2.0;
    }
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

fn cols(col: &dyn Fn(&str) -> usize) -> [usize; 16] {
    static C: OnceLock<[usize; 16]> = OnceLock::new();
    *C.get_or_init(|| {
        [
            "seen",
            "weight",
            "tera_apparent",
            "apparent_type_stale",
            "must_act",
            "trapped",
            "can_come_in_slot0",
            "coming_in",
            "still_to_act",
            "queued_switch",
            "queued_move",
            "queued_mega",
            "queued_tera",
            "queued_first",
            "world_mega_differs",
            "level",
        ]
        .map(col)
    })
}

struct Arrays {
    p_num: Vec<f32>,
    p_cat: Vec<i32>,
    m_num: Vec<f32>,
    m_cat: Vec<i32>,
    f_num: Vec<f32>,
    f_cat: Vec<i32>,
}

impl Arrays {
    fn new(n: usize) -> Arrays {
        Arrays {
            p_num: vec![0.0; n * 12 * P_NUM],
            p_cat: vec![0; n * 12 * P_CAT],
            m_num: vec![0.0; n * M_ROWS * M_NUM],
            m_cat: vec![0; n * M_ROWS * M_CAT],
            f_num: vec![0.0; n * F_NUM],
            f_cat: vec![0; n * F_CAT],
        }
    }

    /// One view per row.
    fn rows(&mut self) -> Vec<View<'_>> {
        self.p_num
            .chunks_mut(12 * P_NUM)
            .zip(self.p_cat.chunks_mut(12 * P_CAT))
            .zip(self.m_num.chunks_mut(M_ROWS * M_NUM).zip(self.m_cat.chunks_mut(M_ROWS * M_CAT)))
            .zip(self.f_num.chunks_mut(F_NUM).zip(self.f_cat.chunks_mut(F_CAT)))
            .map(|(((p_num, p_cat), (m_num, m_cat)), (f_num, f_cat))| View { p_num, p_cat, m_num, m_cat, f_num, f_cat })
            .collect()
    }
}

/// Encodes `jobs` (battle, side) into the views, in order.
fn encode_jobs(jobs: &[(&Battle, usize)], views: Vec<View<'_>>) {
    // Both sides of a battle are usually asked for in a row.
    let mut last: Option<(*const Battle, Shared)> = None;
    for (&(b, side), v) in jobs.iter().zip(views) {
        if last.as_ref().is_none_or(|(p, _)| !std::ptr::eq(*p, b)) {
            last = Some((b, Shared::new(b)));
        }
        encode(b, &last.as_ref().expect("just set").1, side, v);
    }
}

fn encode_all(jobs: &[(&Battle, usize)], threads: usize) -> Arrays {
    let mut a = Arrays::new(jobs.len());
    let mut views = a.rows();
    if threads <= 1 || jobs.len() < 64 {
        encode_jobs(jobs, views);
        return a;
    }
    std::thread::scope(|s| {
        for part in jobs.chunks(jobs.len().div_ceil(threads.min(64))) {
            let rest = views.split_off(part.len());
            let mine = std::mem::replace(&mut views, rest);
            s.spawn(move || encode_jobs(part, mine));
        }
    });
    a
}

fn to_dict<'py>(py: Python<'py>, a: Arrays, n: usize) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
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
    d.set_item("cat_xm", ["now_type", "now_category", "mega_type", "mega_category"])?;
    d.set_item("num_xf", F_NAMES)?;
    d.set_item("cat_xf", ["last_move"])?;
    Ok(d)
}

/// The obs3 arrays of `(battle, side)` pairs, with a leading batch axis, on
/// `threads` threads with the GIL released.
#[pyfunction]
#[pyo3(signature = (battles, sides, threads=1))]
pub(crate) fn obs3_encode_batch<'py>(
    py: Python<'py>,
    battles: &Bound<'py, PyList>,
    sides: Vec<usize>,
    threads: usize,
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
    let a = py.detach(|| encode_all(&jobs, threads));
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
        let mut parts: Vec<Vec<(usize, usize, View<'_>)>> = bounds.iter().map(|_| Vec::new()).collect();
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
                encode_jobs(&jobs, views);
                Ok(())
            },
            |_| {},
        )
    });
    res.map_err(pyo3::exceptions::PyRuntimeError::new_err)?;
    to_dict(py, out, n)
}

/// What `slot`'s move of the active Pokémon `user` (`2 * side + slot`) would
/// do now to `target` (likewise), as the encoder sees it. For tests.
#[pyfunction]
#[pyo3(signature = (battle, user, slot, target, mega=false))]
pub(crate) fn probe_move<'py>(
    py: Python<'py>,
    battle: PyRef<'_, PyBattle>,
    user: usize,
    slot: usize,
    target: usize,
    mega: bool,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    if user > 3 || target > 3 {
        return Err(PyValueError::new_err("user and target must be 0 to 3"));
    }
    let b = &battle.game.battle;
    let Some(mut p) =
        (if mega { Prober::mega_evolved(b, Prober::mega_users(b, Some(at(user)))) } else { Some(Prober::new(b)) })
    else {
        return Ok(None);
    };
    let Some(m) = p.probe(at(user), slot, at(target)) else { return Ok(None) };
    let d = PyDict::new(py);
    d.set_item("priority", m.priority as f32 / 10.0)?;
    d.set_item("type", m.ty.map(|t| t.name()))?;
    d.set_item("crit", m.crit)?;
    d.set_item("user_hp", m.user_hp)?;
    let ts = PyList::empty(py);
    for t in m.targets {
        let e = PyDict::new(py);
        e.set_item("aimed", t.aimed)?;
        e.set_item("works", t.works)?;
        e.set_item("max", t.max)?;
        e.set_item("min", t.min)?;
        e.set_item("lost", t.lost)?;
        e.set_item("ko_max", t.ko_max)?;
        e.set_item("ko_min", t.ko_min)?;
        e.set_item("accuracy", t.accuracy)?;
        e.set_item("type_mod", t.type_mod)?;
        ts.append(e)?;
    }
    d.set_item("targets", ts)?;
    Ok(Some(d))
}

/// Draws a battle's hidden durations again, given how long each has lasted.
#[pyfunction]
pub(crate) fn redraw_hidden(mut battle: PyRefMut<'_, PyBattle>) {
    battle.game.battle.redraw_hidden();
}
