//! Native port of MUBot's complete obs2 encoder (step 6b).
//!
//! Produces exactly the arrays of `mubot.obs2.encode` / `encode_pair` from
//! the engine's `BattleState` without the Debug-parse/Record round trip.
//! Column layout constants live in `obs2_layout.rs`, generated from
//! `mubot.obs2`.  Categorical ids are exact; numeric values are float32
//! (matching the Python encoder's float32 arrays).
//!
//! Functions: `obs2_encode(battle, side)` -> dict of 12 numpy arrays for one
//! side-relative view; `obs2_encode_batch(battles, sides)` -> the same dict
//! with a leading batch axis (all battles/sides in one call).

use std::sync::OnceLock;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use pikapro::state::*;
use pikapro::{Format, Gender};
use pikapro_data::{Effectiveness, MoveFlags, MoveTarget, Stat, Type, TypeSet, champions};

use crate::obs2_layout::*;
use crate::python::PyBattle;

// ---------------------------------------------------------------------------
// Static move tables (champions dex, matching obs2._MOVE_DATA).

struct MoveInfo {
    static_vals: [f32; 13],
    ty: u8,
    cat: i32,
    target: i32,
}

struct ObsTables {
    moves: Vec<MoveInfo>,
}

static TABLES: OnceLock<ObsTables> = OnceLock::new();

#[inline]
fn b2f(b: bool) -> f32 {
    if b { 1.0 } else { 0.0 }
}

fn tables() -> &'static ObsTables {
    TABLES.get_or_init(|| {
        let dex = Format::by_id("championsvgc").map(|f| f.dex).unwrap_or(&champions::DEX);
        let moves = dex
            .moves
            .iter()
            .map(|m| {
                let (acc, always_hit) = match m.accuracy {
                    Some(a) => (a as f32 / 100.0, 0.0),
                    None => (0.0, 1.0),
                };
                let (min_hits, max_hits) = m.multihit.unwrap_or((0, 0));
                let is_spread = matches!(m.target, MoveTarget::AllAdjacentFoes | MoveTarget::AllAdjacent);
                let frac = |f: Option<pikapro_data::Fraction>| match f {
                    Some(f) => f.numerator as f32 / f.denominator as f32,
                    None => 0.0,
                };
                let static_vals = [
                    m.base_power as f32 / 250.0,
                    acc,
                    always_hit,
                    m.priority as f32 / 8.0,
                    b2f(m.flags.contains(MoveFlags::CONTACT)),
                    b2f(m.flags.contains(MoveFlags::PROTECT)),
                    b2f(m.flags.contains(MoveFlags::SOUND)),
                    b2f(m.multihit.is_some()),
                    b2f(is_spread),
                    min_hits as f32 / 10.0,
                    max_hits as f32 / 10.0,
                    frac(m.drain),
                    frac(m.recoil),
                ];
                MoveInfo { static_vals, ty: m.ty as u8, cat: m.category as i32 + 1, target: m.target as i32 + 1 }
            })
            .collect();
        ObsTables { moves }
    })
}

// ---------------------------------------------------------------------------
// Output buffers.

const P_CAT_LEN: usize = N_POKEMON_TOKENS * PCAT_COUNT;
const P_NUM_LEN: usize = N_POKEMON_TOKENS * PNUM_COUNT;
const M_CAT_LEN: usize = N_MOVE_TOKENS * MCAT_COUNT;
const M_NUM_LEN: usize = N_MOVE_TOKENS * MNUM_COUNT;
const S_CAT_LEN: usize = N_SIDE_TOKENS * SCAT_COUNT;
const S_NUM_LEN: usize = N_SIDE_TOKENS * SNUM_COUNT;
const F_CAT_LEN: usize = N_FIELD_TOKENS * FCAT_COUNT;
const F_NUM_LEN: usize = N_FIELD_TOKENS * FNUM_COUNT;

pub(crate) struct ObsArrays {
    cat_p: Vec<i32>,
    num_p: Vec<f32>,
    mask_p: Vec<bool>,
    cat_m: Vec<i32>,
    num_m: Vec<f32>,
    mask_m: Vec<bool>,
    cat_s: Vec<i32>,
    num_s: Vec<f32>,
    mask_s: Vec<bool>,
    cat_f: Vec<i32>,
    num_f: Vec<f32>,
    mask_f: Vec<bool>,
}

/// One state's slice of the output arrays (single or one batch row).
pub(crate) struct ObsView<'a> {
    cat_p: &'a mut [i32],
    num_p: &'a mut [f32],
    mask_p: &'a mut [bool],
    cat_m: &'a mut [i32],
    num_m: &'a mut [f32],
    mask_m: &'a mut [bool],
    cat_s: &'a mut [i32],
    num_s: &'a mut [f32],
    mask_s: &'a mut [bool],
    cat_f: &'a mut [i32],
    num_f: &'a mut [f32],
    mask_f: &'a mut [bool],
}

/// A shard's contiguous rows of a batch `ObsArrays` (safe disjoint slices
/// split from the output before the pool threads write them).
struct ObsChunk<'a> {
    cat_p: &'a mut [i32],
    num_p: &'a mut [f32],
    mask_p: &'a mut [bool],
    cat_m: &'a mut [i32],
    num_m: &'a mut [f32],
    mask_m: &'a mut [bool],
    cat_s: &'a mut [i32],
    num_s: &'a mut [f32],
    mask_s: &'a mut [bool],
    cat_f: &'a mut [i32],
    num_f: &'a mut [f32],
    mask_f: &'a mut [bool],
}

impl<'a> ObsChunk<'a> {
    pub(crate) fn view_at(&mut self, i: usize) -> ObsView<'_> {
        ObsView {
            cat_p: &mut self.cat_p[i * P_CAT_LEN..(i + 1) * P_CAT_LEN],
            num_p: &mut self.num_p[i * P_NUM_LEN..(i + 1) * P_NUM_LEN],
            mask_p: &mut self.mask_p[i * N_POKEMON_TOKENS..(i + 1) * N_POKEMON_TOKENS],
            cat_m: &mut self.cat_m[i * M_CAT_LEN..(i + 1) * M_CAT_LEN],
            num_m: &mut self.num_m[i * M_NUM_LEN..(i + 1) * M_NUM_LEN],
            mask_m: &mut self.mask_m[i * N_MOVE_TOKENS..(i + 1) * N_MOVE_TOKENS],
            cat_s: &mut self.cat_s[i * S_CAT_LEN..(i + 1) * S_CAT_LEN],
            num_s: &mut self.num_s[i * S_NUM_LEN..(i + 1) * S_NUM_LEN],
            mask_s: &mut self.mask_s[i * N_SIDE_TOKENS..(i + 1) * N_SIDE_TOKENS],
            cat_f: &mut self.cat_f[i * F_CAT_LEN..(i + 1) * F_CAT_LEN],
            num_f: &mut self.num_f[i * F_NUM_LEN..(i + 1) * F_NUM_LEN],
            mask_f: &mut self.mask_f[i * N_FIELD_TOKENS..(i + 1) * N_FIELD_TOKENS],
        }
    }
}

impl ObsArrays {
    pub(crate) fn view_at(&mut self, i: usize) -> ObsView<'_> {
        ObsView {
            cat_p: &mut self.cat_p[i * P_CAT_LEN..(i + 1) * P_CAT_LEN],
            num_p: &mut self.num_p[i * P_NUM_LEN..(i + 1) * P_NUM_LEN],
            mask_p: &mut self.mask_p[i * N_POKEMON_TOKENS..(i + 1) * N_POKEMON_TOKENS],
            cat_m: &mut self.cat_m[i * M_CAT_LEN..(i + 1) * M_CAT_LEN],
            num_m: &mut self.num_m[i * M_NUM_LEN..(i + 1) * M_NUM_LEN],
            mask_m: &mut self.mask_m[i * N_MOVE_TOKENS..(i + 1) * N_MOVE_TOKENS],
            cat_s: &mut self.cat_s[i * S_CAT_LEN..(i + 1) * S_CAT_LEN],
            num_s: &mut self.num_s[i * S_NUM_LEN..(i + 1) * S_NUM_LEN],
            mask_s: &mut self.mask_s[i * N_SIDE_TOKENS..(i + 1) * N_SIDE_TOKENS],
            cat_f: &mut self.cat_f[i * F_CAT_LEN..(i + 1) * F_CAT_LEN],
            num_f: &mut self.num_f[i * F_NUM_LEN..(i + 1) * F_NUM_LEN],
            mask_f: &mut self.mask_f[i * N_FIELD_TOKENS..(i + 1) * N_FIELD_TOKENS],
        }
    }

    fn new() -> Self {
        ObsArrays {
            cat_p: vec![0; P_CAT_LEN],
            num_p: vec![0.0; P_NUM_LEN],
            mask_p: vec![false; N_POKEMON_TOKENS],
            cat_m: vec![0; M_CAT_LEN],
            num_m: vec![0.0; M_NUM_LEN],
            mask_m: vec![false; N_MOVE_TOKENS],
            cat_s: vec![0; S_CAT_LEN],
            num_s: vec![0.0; S_NUM_LEN],
            mask_s: vec![false; N_SIDE_TOKENS],
            cat_f: vec![0; F_CAT_LEN],
            num_f: vec![0.0; F_NUM_LEN],
            mask_f: vec![false; N_FIELD_TOKENS],
        }
    }

    /// One view per row.
    pub(crate) fn rows(&mut self) -> Vec<ObsView<'_>> {
        let n = self.mask_f.len() / N_FIELD_TOKENS;
        let mut cat_p = self.cat_p.chunks_mut(P_CAT_LEN);
        let mut num_p = self.num_p.chunks_mut(P_NUM_LEN);
        let mut mask_p = self.mask_p.chunks_mut(N_POKEMON_TOKENS);
        let mut cat_m = self.cat_m.chunks_mut(M_CAT_LEN);
        let mut num_m = self.num_m.chunks_mut(M_NUM_LEN);
        let mut mask_m = self.mask_m.chunks_mut(N_MOVE_TOKENS);
        let mut cat_s = self.cat_s.chunks_mut(S_CAT_LEN);
        let mut num_s = self.num_s.chunks_mut(S_NUM_LEN);
        let mut mask_s = self.mask_s.chunks_mut(N_SIDE_TOKENS);
        let mut cat_f = self.cat_f.chunks_mut(F_CAT_LEN);
        let mut num_f = self.num_f.chunks_mut(F_NUM_LEN);
        let mut mask_f = self.mask_f.chunks_mut(N_FIELD_TOKENS);
        const ROW: &str = "every array has the same rows";
        (0..n)
            .map(|_| ObsView {
                cat_p: cat_p.next().expect(ROW),
                num_p: num_p.next().expect(ROW),
                mask_p: mask_p.next().expect(ROW),
                cat_m: cat_m.next().expect(ROW),
                num_m: num_m.next().expect(ROW),
                mask_m: mask_m.next().expect(ROW),
                cat_s: cat_s.next().expect(ROW),
                num_s: num_s.next().expect(ROW),
                mask_s: mask_s.next().expect(ROW),
                cat_f: cat_f.next().expect(ROW),
                num_f: num_f.next().expect(ROW),
                mask_f: mask_f.next().expect(ROW),
            })
            .collect()
    }

    pub(crate) fn new_batch(n: usize) -> Self {
        ObsArrays {
            cat_p: vec![0; n * P_CAT_LEN],
            num_p: vec![0.0; n * P_NUM_LEN],
            mask_p: vec![false; n * N_POKEMON_TOKENS],
            cat_m: vec![0; n * M_CAT_LEN],
            num_m: vec![0.0; n * M_NUM_LEN],
            mask_m: vec![false; n * N_MOVE_TOKENS],
            cat_s: vec![0; n * S_CAT_LEN],
            num_s: vec![0.0; n * S_NUM_LEN],
            mask_s: vec![false; n * N_SIDE_TOKENS],
            cat_f: vec![0; n * F_CAT_LEN],
            num_f: vec![0.0; n * F_NUM_LEN],
            mask_f: vec![false; n * N_FIELD_TOKENS],
        }
    }

    /// All of it, to compare.
    pub(crate) fn bits(&self) -> Vec<u32> {
        let nums = [&self.num_p, &self.num_m, &self.num_s, &self.num_f];
        let cats = [&self.cat_p, &self.cat_m, &self.cat_s, &self.cat_f];
        let masks = [&self.mask_p, &self.mask_m, &self.mask_s, &self.mask_f];
        let mut v: Vec<u32> = nums.into_iter().flatten().map(|x| x.to_bits()).collect();
        v.extend(cats.into_iter().flatten().map(|&x| x as u32));
        v.extend(masks.into_iter().flatten().map(|&x| x as u32));
        v
    }

    /// Copies element `src_i` of a batch `src` into element `dst_i` of this
    /// (batch) `ObsArrays`.
    fn copy_slice(&mut self, dst_i: usize, src: &ObsArrays, src_i: usize) {
        macro_rules! cp {
            ($field:ident, $len:expr) => {
                self.$field[dst_i * $len..(dst_i + 1) * $len]
                    .copy_from_slice(&src.$field[src_i * $len..(src_i + 1) * $len]);
            };
        }
        cp!(cat_p, P_CAT_LEN);
        cp!(num_p, P_NUM_LEN);
        cp!(mask_p, N_POKEMON_TOKENS);
        cp!(cat_m, M_CAT_LEN);
        cp!(num_m, M_NUM_LEN);
        cp!(mask_m, N_MOVE_TOKENS);
        cp!(cat_s, S_CAT_LEN);
        cp!(num_s, S_NUM_LEN);
        cp!(mask_s, N_SIDE_TOKENS);
        cp!(cat_f, F_CAT_LEN);
        cp!(num_f, F_NUM_LEN);
        cp!(mask_f, N_FIELD_TOKENS);
    }

    pub(crate) fn to_dict<'py>(mut self, py: Python<'py>, batch: Option<usize>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        macro_rules! put {
            ($name:literal, $field:ident, $shape:expr) => {
                let mut shape: Vec<usize> = $shape.to_vec();
                if let Some(b) = batch {
                    shape = vec![b, shape[0], shape[1]];
                }
                let v: Vec<_> = std::mem::take(&mut self.$field);
                d.set_item($name, crate::rl::array(py, v, shape)?)?;
            };
        }
        macro_rules! put1 {
            ($name:literal, $field:ident, $len:expr) => {
                let mut shape = vec![$len];
                if let Some(b) = batch {
                    shape = vec![b, $len];
                }
                let v: Vec<_> = std::mem::take(&mut self.$field);
                d.set_item($name, crate::rl::array(py, v, shape)?)?;
            };
        }
        put!("cat_p", cat_p, [N_POKEMON_TOKENS, PCAT_COUNT]);
        put!("num_p", num_p, [N_POKEMON_TOKENS, PNUM_COUNT]);
        put1!("mask_p", mask_p, N_POKEMON_TOKENS);
        put!("cat_m", cat_m, [N_MOVE_TOKENS, MCAT_COUNT]);
        put!("num_m", num_m, [N_MOVE_TOKENS, MNUM_COUNT]);
        put1!("mask_m", mask_m, N_MOVE_TOKENS);
        put!("cat_s", cat_s, [N_SIDE_TOKENS, SCAT_COUNT]);
        put!("num_s", num_s, [N_SIDE_TOKENS, SNUM_COUNT]);
        put1!("mask_s", mask_s, N_SIDE_TOKENS);
        put!("cat_f", cat_f, [N_FIELD_TOKENS, FCAT_COUNT]);
        put!("num_f", num_f, [N_FIELD_TOKENS, FNUM_COUNT]);
        put1!("mask_f", mask_f, N_FIELD_TOKENS);
        Ok(d)
    }
}

// ---------------------------------------------------------------------------
// Scalar conversions matching the Python encoder's string lookups.

#[inline]
fn species_id(x: pikapro_data::SpeciesId) -> i32 {
    x.0 as i32 + 1
}

#[inline]
fn ability_id(x: pikapro_data::AbilityId) -> i32 {
    x.0 as i32 + 1
}

#[inline]
fn item_id(x: pikapro_data::ItemId) -> i32 {
    x.0 as i32 + 1
}

#[inline]
fn move_id(x: pikapro_data::MoveId) -> i32 {
    x.0 as i32 + 1
}

#[inline]
fn type_id(t: Type) -> i32 {
    t as i32 + 1
}

#[inline]
fn type_pair(ts: TypeSet) -> (i32, i32) {
    (type_id(ts.primary), ts.secondary.map_or(0, type_id))
}

#[inline]
fn move_result_id(r: MoveResult) -> i32 {
    match r {
        MoveResult::Undefined => 0,
        MoveResult::Null => 1,
        MoveResult::Failed => 2,
        MoveResult::Succeeded => 3,
    }
}

#[inline]
fn gender_id(g: Gender) -> i32 {
    match g {
        Gender::Genderless => 1,
        Gender::Male => 2,
        Gender::Female => 3,
    }
}

#[inline]
fn fill_bits(num: &mut [f32], base: usize, value: u128, n_bits: usize) {
    if value == 0 {
        return;
    }
    for i in 0..n_bits {
        if (value >> i) & 1 != 0 {
            num[base + i] = 1.0;
        }
    }
}

fn set_slot_loc(num: &mut [f32], cols: [usize; 5], loc: i8) {
    let key = if loc > 0 {
        if loc == 1 { 0 } else { 1 }
    } else if loc < 0 {
        if loc == -1 { 3 } else { 4 }
    } else {
        2
    };
    num[cols[key]] = 1.0;
}

fn set_ref_pair(num: &mut [f32], cols: [usize; 3], side: SideId, pid: u8, own_side: usize) {
    if side.index() == own_side {
        num[cols[0]] = 1.0;
    } else {
        num[cols[1]] = 1.0;
    }
    num[cols[2]] = (pid as f32 + 1.0) / 8.0;
}

fn set_position(num: &mut [f32], cols: [usize; 4], pos: Position, own_side: usize) {
    if pos.side.index() == own_side {
        num[cols[0]] = 1.0;
    } else {
        num[cols[1]] = 1.0;
    }
    if pos.slot == 0 {
        num[cols[2]] = 1.0;
    } else if pos.slot == 1 {
        num[cols[3]] = 1.0;
    }
}

/// Current defending type discriminants (0..17) of the two active slots,
/// mirroring Python `_side_active_types`.
fn active_types(side_state: &SideState) -> [Vec<u8>; 2] {
    let mut out: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    for (slot, out_slot) in out.iter_mut().enumerate() {
        let Some(idx) = side_state.active[slot] else { continue };
        let idx = idx as usize;
        if idx >= side_state.team.len() {
            continue;
        }
        let mon = &side_state.team[idx];
        let mut types = Vec::with_capacity(3);
        types.push(mon.types.primary);
        if let Some(sec) = mon.types.secondary {
            types.push(sec);
        }
        if !mon.terastallized {
            if let Some(a) = mon.volatile_counters.added_type {
                types.push(a);
            }
        }
        for t in types {
            let d = t as u8;
            if d < 18 {
                out_slot.push(d);
            }
        }
    }
    out
}

/// `_eff_log2` against a defender's current types (empty = no active defender).
fn eff_log2(att: Type, defs: &[u8]) -> f32 {
    if defs.is_empty() {
        return 0.0;
    }
    let mut exp = 0i32;
    for &d in defs {
        match att.against(Type::ALL[d as usize]) {
            Effectiveness::Immune => return -3.0,
            Effectiveness::Exp(n) => exp += n as i32,
        }
    }
    exp as f32
}

// ---------------------------------------------------------------------------
// Encoder.

/// `targets`: fill in the target columns this encoder has always left at 0
/// (see `last_move_target` below), for nets not trained without them.
pub(crate) fn encode_into(state: &BattleState, side: usize, out: ObsView<'_>, targets: bool) {
    let target_id = |t: Option<MoveTarget>| match t {
        Some(t) if targets => t as i32 + 1,
        _ => 0,
    };
    let ObsView { cat_p, num_p, mask_p, cat_m, num_m, mask_m, cat_s, num_s, mask_s, cat_f, num_f, mask_f } = out;
    mask_s[0] = true;
    mask_s[1] = true;
    mask_f[0] = true;

    let sides = &state.sides;
    let own_side = side;
    let rel_sides: [&SideState; 2] = [&sides[side], &sides[1 - side]];
    let active_types_by_rel = [active_types(rel_sides[0]), active_types(rel_sides[1])];

    // Side-column helper tables.
    let slot_order_wish = [SNUM_SLOT0_ORDER_WISH, SNUM_SLOT1_ORDER_WISH];
    let slot_targeted = [SNUM_SLOT0_TARGETED_BIT0, SNUM_SLOT1_TARGETED_BIT0];
    let slot_wish_start = [SNUM_SLOT0_WISH_STARTING_TURN, SNUM_SLOT1_WISH_STARTING_TURN];
    let slot_wish_hp = [SNUM_SLOT0_WISH_HP, SNUM_SLOT1_WISH_HP];
    let slot_wish_wisher_id = [SNUM_SLOT0_WISH_WISHER_ID, SNUM_SLOT1_WISH_WISHER_ID];
    let slot_future_present = [SNUM_FUTURE_MOVE_SLOT0_PRESENT, SNUM_FUTURE_MOVE_SLOT1_PRESENT];
    let slot_future_own = [SNUM_FUTURE_MOVE_SLOT0_SOURCE_OWN, SNUM_FUTURE_MOVE_SLOT1_SOURCE_OWN];
    let slot_future_foe = [SNUM_FUTURE_MOVE_SLOT0_SOURCE_FOE, SNUM_FUTURE_MOVE_SLOT1_SOURCE_FOE];
    let slot_future_id = [SNUM_FUTURE_MOVE_SLOT0_SOURCE_ID, SNUM_FUTURE_MOVE_SLOT1_SOURCE_ID];
    let slot_future_end = [SNUM_FUTURE_MOVE_SLOT0_ENDING_TURN, SNUM_FUTURE_MOVE_SLOT1_ENDING_TURN];
    let scat_wish = [SCAT_WISH_WISHER_SLOT0, SCAT_WISH_WISHER_SLOT1];
    let scat_future = [SCAT_FUTURE_MOVE_MOVE_ID_SLOT0, SCAT_FUTURE_MOVE_MOVE_ID_SLOT1];
    let boosts = [
        PNUM_BOOST_ATK,
        PNUM_BOOST_DEF,
        PNUM_BOOST_SPA,
        PNUM_BOOST_SPD,
        PNUM_BOOST_SPE,
        PNUM_BOOST_ACCURACY,
        PNUM_BOOST_EVASION,
    ];
    let mhb_stage = [
        PNUM_MHB_STAGE_ATK,
        PNUM_MHB_STAGE_DEF,
        PNUM_MHB_STAGE_SPA,
        PNUM_MHB_STAGE_SPD,
        PNUM_MHB_STAGE_SPE,
        PNUM_MHB_STAGE_ACCURACY,
        PNUM_MHB_STAGE_EVASION,
    ];
    let mhb_order = [
        PNUM_MHB_ORDER_ATK,
        PNUM_MHB_ORDER_DEF,
        PNUM_MHB_ORDER_SPA,
        PNUM_MHB_ORDER_SPD,
        PNUM_MHB_ORDER_SPE,
        PNUM_MHB_ORDER_ACCURACY,
        PNUM_MHB_ORDER_EVASION,
    ];
    let opp_stage = [
        PNUM_OPP_STAGE_ATK,
        PNUM_OPP_STAGE_DEF,
        PNUM_OPP_STAGE_SPA,
        PNUM_OPP_STAGE_SPD,
        PNUM_OPP_STAGE_SPE,
        PNUM_OPP_STAGE_ACCURACY,
        PNUM_OPP_STAGE_EVASION,
    ];
    let opp_order = [
        PNUM_OPP_ORDER_ATK,
        PNUM_OPP_ORDER_DEF,
        PNUM_OPP_ORDER_SPA,
        PNUM_OPP_ORDER_SPD,
        PNUM_OPP_ORDER_SPE,
        PNUM_OPP_ORDER_ACCURACY,
        PNUM_OPP_ORDER_EVASION,
    ];
    let mhk_cols =
        [PNUM_MHK_ATK, PNUM_MHK_DEF, PNUM_MHK_SPA, PNUM_MHK_SPD, PNUM_MHK_SPE, PNUM_MHK_ACCURACY, PNUM_MHK_EVASION];
    let wh_cols = [PNUM_WH_ATK, PNUM_WH_DEF, PNUM_WH_SPA, PNUM_WH_SPD, PNUM_WH_SPE, PNUM_WH_ACCURACY, PNUM_WH_EVASION];
    let _ = mhk_cols;
    let _ = wh_cols;
    let ev_cols = [PNUM_EV_HP, PNUM_EV_ATK, PNUM_EV_DEF, PNUM_EV_SPA, PNUM_EV_SPD, PNUM_EV_SPE];
    let iv_cols = [PNUM_IV_HP, PNUM_IV_ATK, PNUM_IV_DEF, PNUM_IV_SPA, PNUM_IV_SPD, PNUM_IV_SPE];
    let set_stat_cols = [
        PNUM_SET_STAT_HP,
        PNUM_SET_STAT_ATK,
        PNUM_SET_STAT_DEF,
        PNUM_SET_STAT_SPA,
        PNUM_SET_STAT_SPD,
        PNUM_SET_STAT_SPE,
    ];
    let charge_loc_cols = [
        PNUM_CHARGE_TARGET_LOC_FOE0,
        PNUM_CHARGE_TARGET_LOC_FOE1,
        PNUM_CHARGE_TARGET_LOC_NONE,
        PNUM_CHARGE_TARGET_LOC_OWN0,
        PNUM_CHARGE_TARGET_LOC_OWN1,
    ];
    let last_loc_cols = [
        PNUM_LAST_MOVE_TARGET_LOC_FOE0,
        PNUM_LAST_MOVE_TARGET_LOC_FOE1,
        PNUM_LAST_MOVE_TARGET_LOC_NONE,
        PNUM_LAST_MOVE_TARGET_LOC_OWN0,
        PNUM_LAST_MOVE_TARGET_LOC_OWN1,
    ];

    for rel in 0..2 {
        let st = rel_sides[rel];
        let team = &st.team;
        let nteam = team.len();
        for row in 0..6 {
            if row >= nteam {
                continue;
            }
            let prow = rel * 6 + row;
            let mon = &team[row];
            mask_p[prow] = true;
            let cb = prow * PCAT_COUNT;
            let nb = prow * PNUM_COUNT;
            let c = &mut cat_p[cb..cb + PCAT_COUNT];
            let n = &mut num_p[nb..nb + PNUM_COUNT];

            // --- categorical basic fields ---
            c[PCAT_SPECIES] = species_id(mon.species);
            c[PCAT_BASE_SPECIES] = species_id(mon.base_species);
            c[PCAT_SET_SPECIES] = species_id(mon.set_species);
            c[PCAT_FORME_REGRESSION] = mon.forme_regression.map_or(0, species_id);
            c[PCAT_CAN_MEGA_EVO] = mon.can_mega_evo.map_or(0, species_id);
            c[PCAT_ABILITY] = ability_id(mon.ability);
            c[PCAT_BASE_ABILITY] = ability_id(mon.base_ability);
            c[PCAT_SET_ABILITY] = ability_id(mon.set_ability);
            c[PCAT_ITEM] = mon.item.map_or(0, item_id);
            c[PCAT_LAST_ITEM] = mon.last_item.map_or(0, item_id);
            c[PCAT_NATURE] = mon.nature as i32 + 1;
            c[PCAT_GENDER] = gender_id(mon.gender);

            let (status_id, status_turns, status_counter, is_sleep) = match mon.status {
                Status::None => (0, 0.0f32, 0.0f32, false),
                Status::Burn => (1, 0.0, 0.0, false),
                Status::Freeze { turns } => (2, turns as f32, 0.0, false),
                Status::Paralysis => (3, 0.0, 0.0, false),
                Status::Poison => (4, 0.0, 0.0, false),
                Status::Toxic { counter } => (5, 0.0, counter as f32, false),
                Status::Sleep { turns } => (6, turns as f32, 0.0, true),
            };
            c[PCAT_STATUS] = status_id;

            let (t1, t2) = type_pair(mon.base_types);
            c[PCAT_BASE_TYPE1] = t1;
            c[PCAT_BASE_TYPE2] = t2;
            let (t1, t2) = type_pair(mon.species_types);
            c[PCAT_SPECIES_TYPE1] = t1;
            c[PCAT_SPECIES_TYPE2] = t2;
            let (t1, t2) = type_pair(mon.types);
            c[PCAT_TYPE1] = t1;
            c[PCAT_TYPE2] = t2;
            c[PCAT_TERA_TYPE] = type_id(mon.tera_type);

            let vc = &mon.volatile_counters;
            let ast = &vc.ability_state;
            let ist = &vc.item_state;
            let rec = &mon.record;
            let bits = mon.volatiles.bits();
            let has = |mask: u128| (bits & mask) != 0;

            if let Some(vt) = vc.types {
                let (t1, t2) = type_pair(vt);
                c[PCAT_VOLATILE_TYPE1] = t1;
                c[PCAT_VOLATILE_TYPE2] = t2;
            }
            c[PCAT_ADDED_TYPE] = vc.added_type.map_or(0, type_id);
            if let Some(vt) = vc.apparent_types {
                let (t1, t2) = type_pair(vt);
                c[PCAT_APPARENT_TYPE1] = t1;
                c[PCAT_APPARENT_TYPE2] = t2;
            }
            if let Some(vt) = mon.illusion_apparent {
                let (t1, t2) = type_pair(vt);
                c[PCAT_ILLUSION_APPARENT_TYPE1] = t1;
                c[PCAT_ILLUSION_APPARENT_TYPE2] = t2;
            }

            if let Some(lm) = mon.last_move {
                c[PCAT_LAST_MOVE] = move_id(lm);
            }
            // Python's `_MOVE_TARGET_ID` keys are Showdown's lowercase target
            // codes while the state's MoveTarget strings are Rust Debug variant
            // names (capitalised), so that lookup always yields 0. Mirror it.
            c[PCAT_LAST_MOVE_TARGET] = target_id(mon.last_move_target);
            if let Some((lm_id, lm_ty)) = vc.last_move_used {
                c[PCAT_LAST_MOVE_USED_MOVE] = move_id(lm_id);
                c[PCAT_LAST_MOVE_USED_TYPE] = type_id(lm_ty);
            }

            if has(Volatiles::ENCORE) {
                c[PCAT_ENCORE_MOVE] = move_id(vc.encore_move);
            }
            if has(Volatiles::DISABLE) {
                c[PCAT_DISABLE_MOVE] = move_id(vc.disable_move);
            }
            if has(Volatiles::CHOICE_LOCK) {
                c[PCAT_CHOICE_LOCK] = move_id(vc.choice_lock);
            }
            if has(Volatiles::LOCKED_MOVE) {
                c[PCAT_LOCKED_MOVE_ID] = move_id(vc.locked_move_id);
            }
            if has(Volatiles::TWO_TURN_MOVE) {
                c[PCAT_CHARGE_MOVE] = move_id(vc.charge_move);
            }
            if has(Volatiles::PRIORITY_CHARGE) {
                c[PCAT_PRIORITY_CHARGE] = move_id(vc.priority_charge);
            }
            if has(Volatiles::PARTIALLY_TRAPPED) {
                c[PCAT_PARTIALLY_TRAPPED_MOVE] = move_id(vc.partially_trapped_move);
            }
            if has(Volatiles::METRONOME) {
                if let Some(mm) = vc.metronome_move {
                    c[PCAT_METRONOME_MOVE] = move_id(mm);
                }
            }
            if let Some(ab_choice) = ast.choice_lock {
                c[PCAT_ABILITY_CHOICE_LOCK] = move_id(ab_choice);
            }
            if let Some(cud) = ast.cud_chew_berry {
                c[PCAT_CUD_CHEW_BERRY] = item_id(cud);
            }
            let mimic_on = has(Volatiles::MIMIC);
            if mimic_on {
                c[PCAT_MIMIC_MOVE_ID] = move_id(vc.mimic_original.id);
                c[PCAT_MIMIC_TARGET] = target_id(vc.mimic_original.target);
            }

            match mon.switch_flag {
                SwitchFlag::None => c[PCAT_SWITCH_FLAG] = 0,
                SwitchFlag::Fainted => c[PCAT_SWITCH_FLAG] = 1,
                SwitchFlag::True => c[PCAT_SWITCH_FLAG] = 2,
                SwitchFlag::Move(id) => {
                    c[PCAT_SWITCH_FLAG] = 3;
                    c[PCAT_SWITCH_FLAG_MOVE] = move_id(id);
                }
            }
            c[PCAT_MOVE_THIS_TURN] = move_result_id(vc.move_this_turn);
            c[PCAT_MOVE_LAST_TURN] = move_result_id(vc.move_last_turn);
            if has(Volatiles::PROTOSYNTHESIS) || has(Volatiles::QUARK_DRIVE) {
                c[PCAT_PARADOX_STAT] = vc.paradox_stat as i32 + 1;
            }

            if let Some(tr) = vc.transform {
                c[PCAT_TRANSFORM_SPECIES] = species_id(tr.species);
                c[PCAT_TRANSFORM_OWN_SPECIES] = species_id(tr.own_species);
                let (t1, t2) = type_pair(tr.types);
                c[PCAT_TRANSFORM_TYPE1] = t1;
                c[PCAT_TRANSFORM_TYPE2] = t2;
                let (t1, t2) = type_pair(tr.base_types);
                c[PCAT_TRANSFORM_BASE_TYPE1] = t1;
                c[PCAT_TRANSFORM_BASE_TYPE2] = t2;
                for mi in 0..4 {
                    if let Some(tm) = tr.moves.get(mi) {
                        c[PCAT_TRANSFORM_MOVE0_ID + mi] = move_id(tm.id);
                        c[PCAT_TRANSFORM_MOVE0_TARGET + mi] = target_id(tm.target);
                    }
                }
            }

            // --- numeric basic fields ---
            let stats = &mon.stats;
            let max_hp = stats[Stat::Hp] as f32;
            let hp = mon.hp as f32;
            n[PNUM_HP_FRAC] = if max_hp > 0.0 { hp / max_hp } else { 0.0 };
            n[PNUM_MAX_HP] = max_hp / 512.0;
            let stat_cols = [PNUM_STAT_ATK, PNUM_STAT_DEF, PNUM_STAT_SPA, PNUM_STAT_SPD, PNUM_STAT_SPE];
            for (k, col) in stat_cols.iter().enumerate() {
                n[*col] = stats[Stat::ALL[k + 1]] as f32 / 255.0;
            }
            let set_stats = &mon.set_stats;
            n[PNUM_SET_STAT_HP] = set_stats[Stat::Hp] as f32 / 512.0;
            for (k, col) in set_stat_cols.iter().enumerate().skip(1) {
                n[*col] = set_stats[Stat::ALL[k]] as f32 / 255.0;
            }
            for (k, col) in ev_cols.iter().enumerate() {
                n[*col] = mon.evs[Stat::ALL[k]] as f32 / 252.0;
            }
            for (k, col) in iv_cols.iter().enumerate() {
                n[*col] = mon.ivs[Stat::ALL[k]] as f32 / 31.0;
            }
            n[PNUM_LEVEL] = mon.level as f32 / 100.0;
            n[PNUM_SPEED] = mon.speed as f32 / 512.0;
            n[PNUM_IDENTITY_ID] = (mon.id as f32 + 1.0) / 8.0;
            if let Some(ill) = mon.illusion {
                n[PNUM_ILLUSION_ID] = (ill as f32 + 1.0) / 8.0;
            }
            if has(Volatiles::COMMANDED) {
                if let Some(cmd) = vc.commanded_by {
                    n[PNUM_COMMANDED_BY_ID] = (cmd as f32 + 1.0) / 8.0;
                }
            }
            let bo = &mon.boosts;
            let boost_vals = [bo.atk, bo.def, bo.spa, bo.spd, bo.spe, bo.accuracy, bo.evasion];
            for (k, col) in boosts.iter().enumerate() {
                n[*col] = boost_vals[k] as f32 / 6.0;
            }
            for slot in 0..2 {
                let is_act = st.active.get(slot).and_then(|x| *x) == Some(row as u8);
                n[[PNUM_ACTIVE_SLOT0, PNUM_ACTIVE_SLOT1][slot]] = b2f(is_act);
            }
            n[PNUM_ACTIVE_TURNS] = mon.active_turns as f32 / 16.0;
            n[PNUM_PROTECT_COUNTER] = mon.protect_counter as f32 / 16.0;
            n[PNUM_STALL_TURNS] = mon.stall_turns as f32 / 2.0;
            n[PNUM_ACTIVE_MOVE_ACTIONS] = mon.active_move_actions as f32 / 16.0;

            n[PNUM_STATUS_SLEEP_SOURCE_ALLY] = b2f(is_sleep && mon.sleep_source_ally);
            n[PNUM_STATUS_TURNS] = status_turns / 8.0;
            n[PNUM_STATUS_COUNTER] = status_counter / 16.0;

            let bools = [
                (PNUM_FORCE_SWITCH_FLAG, mon.force_switch_flag),
                (PNUM_SKIP_BEFORE_SWITCH_OUT, mon.skip_before_switch_out),
                (PNUM_USED_ITEM_THIS_TURN, mon.used_item_this_turn),
                (PNUM_ATE_BERRY, mon.ate_berry),
                (PNUM_TRAPPED, mon.trapped),
                (PNUM_TRAP_RELEASED, mon.trap_released),
                (PNUM_SWORD_BOOST, mon.sword_boost),
                (PNUM_SHIELD_BOOST, mon.shield_boost),
                (PNUM_SYRUP_TRIGGERED, mon.syrup_triggered),
                (PNUM_BOND_TRIGGERED, mon.bond_triggered),
                (PNUM_BEING_CALLED_BACK, mon.being_called_back),
                (PNUM_PRANKSTER_BOOSTED, mon.prankster_boosted),
                (PNUM_TERASTALLIZED, mon.terastallized),
                (PNUM_TERA_BLOCKED, mon.tera_blocked),
                (PNUM_TYPE_UNKNOWN, vc.type_unknown),
                (PNUM_SPARKLING_ARIA, vc.sparkling_aria),
                (PNUM_DRAGON_CHEER_DRAGON, vc.dragon_cheer_dragon),
                (PNUM_STATS_RAISED_THIS_TURN, vc.stats_raised_this_turn),
                (PNUM_STATS_LOWERED_THIS_TURN, vc.stats_lowered_this_turn),
                (PNUM_HURT_THIS_TURN, vc.hurt_this_turn),
                (PNUM_SETTLED, vc.settled),
                (PNUM_LOST_FOCUS, vc.lost_focus),
                (PNUM_PARADOX_BOOSTER, vc.paradox_booster),
                (PNUM_AB_ENDING, ast.ending),
                (PNUM_AB_UNNERVED, ast.unnerved),
                (PNUM_AB_BUSTED, ast.busted),
                (PNUM_AB_SEEK, ast.seek),
                (PNUM_AB_EMBODIED, ast.embodied),
                (PNUM_AB_RESISTED, ast.resisted),
                (PNUM_AB_TYPE_CHANGED, ast.type_changed),
                (PNUM_AB_GLUTTONY, ast.gluttony),
                (PNUM_AB_BERRY_WEAKEN, ast.berry_weaken),
                (PNUM_IT_UMBRELLA_INACTIVE, ist.umbrella_inactive),
                (PNUM_IT_EJECT, ist.eject),
                (PNUM_IT_MIRROR_HERB_READY, ist.mirror_herb_ready),
                (PNUM_IT_BOOSTER_STARTED, ist.booster_started),
            ];
            for (col, val) in bools {
                n[col] = b2f(val);
            }
            match ast.checked {
                Some(true) => n[PNUM_AB_CHECKED_TRUE] = 1.0,
                Some(false) => n[PNUM_AB_CHECKED_FALSE] = 1.0,
                None => {}
            }
            n[PNUM_AB_SLOW_START] = ast.slow_start as f32 / 8.0;
            n[PNUM_AB_FALLEN] = ast.fallen as f32 / 8.0;
            n[PNUM_AB_CUD_CHEW_COUNTER] = ast.cud_chew_counter as f32 / 8.0;

            let mhb = &ist.mirror_herb_boosts;
            for (k, col) in mhb_stage.iter().enumerate() {
                n[*col] = mhb.stages[k] as f32 / 6.0;
            }
            for (rank, &bid) in mhb.order.iter().enumerate() {
                let bi = bid as usize;
                n[mhb_order[bi]] = (rank as f32 + 1.0) / 7.0;
            }
            fill_bits(n, PNUM_MHK_ATK, ist.mirror_herb_keys as u128, 7);
            fill_bits(n, PNUM_WH_ATK, ist.white_herb as u128, 7);

            if let Some(opp) = ast.opportunist {
                for (k, col) in opp_stage.iter().enumerate() {
                    n[*col] = opp.stages[k] as f32 / 6.0;
                }
                for (rank, &bid) in opp.order.iter().enumerate() {
                    let bi = bid as usize;
                    n[opp_order[bi]] = (rank as f32 + 1.0) / 7.0;
                }
            }

            // Volatile bits and order ranks.
            for bit in 0..128usize {
                let col = VOL_BIT_COL[bit];
                if col >= 0 {
                    n[col as usize] = b2f((bits >> bit) & 1 != 0);
                }
            }
            for (rank, mask) in mon.volatiles.in_order().enumerate() {
                let bit = mask.trailing_zeros() as usize;
                if bit < 128 {
                    let col = VOL_ORDER_COL[bit];
                    if col >= 0 {
                        n[col as usize] = (rank as f32 + 1.0) / 79.0;
                    }
                }
            }

            n[PNUM_CONFUSION] = vc.confusion as f32 / 8.0;
            n[PNUM_MUST_RECHARGE] = vc.must_recharge as f32 / 8.0;
            n[PNUM_TAUNT] = vc.taunt as f32 / 8.0;
            n[PNUM_ENCORE] = vc.encore as f32 / 8.0;
            n[PNUM_DISABLE] = vc.disable as f32 / 8.0;
            n[PNUM_FURY_CUTTER] = vc.fury_cutter as f32 / 8.0;
            n[PNUM_FURY_CUTTER_DURATION] = vc.fury_cutter_duration as f32 / 8.0;
            n[PNUM_TIMES_ATTACKED] = vc.times_attacked as f32 / 16.0;
            n[PNUM_TWO_TURN] = vc.two_turn as f32 / 8.0;
            n[PNUM_CHARGING] = vc.charging as f32 / 8.0;
            n[PNUM_LOCKED_MOVE] = vc.locked_move as f32 / 8.0;
            n[PNUM_LOCKED_TRUE_DURATION] = vc.locked_true_duration as f32 / 8.0;
            n[PNUM_UPROAR] = vc.uproar as f32 / 8.0;
            n[PNUM_ROLLOUT] = vc.rollout as f32 / 8.0;
            n[PNUM_ROLLOUT_HITS] = vc.rollout_hits as f32 / 8.0;
            n[PNUM_COUNTER_DAMAGE] = vc.counter_damage as f32 / 512.0;
            n[PNUM_MIRROR_COAT_DAMAGE] = vc.mirror_coat_damage as f32 / 512.0;
            n[PNUM_SUBSTITUTE_HP_HALVES] = vc.substitute_hp_halves as f32 / 512.0;
            n[PNUM_PARTIALLY_TRAPPED] = vc.partially_trapped as f32 / 8.0;
            n[PNUM_YAWN] = vc.yawn as f32 / 8.0;
            n[PNUM_PERISH_SONG] = vc.perish_song as f32 / 8.0;
            n[PNUM_SYRUP_BOMB] = vc.syrup_bomb as f32 / 8.0;
            n[PNUM_THROAT_CHOP] = vc.throat_chop as f32 / 8.0;
            n[PNUM_HEAL_BLOCK] = vc.heal_block as f32 / 8.0;
            n[PNUM_MAGNET_RISE] = vc.magnet_rise as f32 / 8.0;
            n[PNUM_LOCK_ON_TURNS] = vc.lock_on_turns as f32 / 8.0;
            n[PNUM_ALLY_SWITCH] = vc.ally_switch as f32 / 8.0;
            n[PNUM_ALLY_SWITCH_COUNTER] = vc.ally_switch_counter as f32 / 16.0;
            n[PNUM_BOUND_DIVISOR] = vc.bound_divisor as f32 / 16.0;
            n[PNUM_METRONOME_COUNT] = vc.metronome_count as f32 / 8.0;
            n[PNUM_MICLE_BERRY] = vc.micle_berry as f32 / 8.0;
            n[PNUM_GEM] = vc.gem as f32 / 8.0;
            n[PNUM_STOCKPILE_LAYERS] = vc.stockpile_layers as f32 / 3.0;
            n[PNUM_STOCKPILE_DEF] = vc.stockpile_def as f32 / 6.0;
            n[PNUM_STOCKPILE_SPD] = vc.stockpile_spd as f32 / 6.0;
            n[PNUM_HELPING_HAND] = vc.helping_hand as f32 / 4.0;
            n[PNUM_REDIRECT_ORDER] = vc.redirect_order as f32 / 8.0;
            n[PNUM_HURT_HP] = vc.hurt_hp as f32 / 512.0;
            n[PNUM_ABILITY_ORDER] = vc.ability_order as f32 / 64.0;
            n[PNUM_ITEM_ORDER] = vc.item_order as f32 / 64.0;

            if has(Volatiles::TWO_TURN_MOVE) {
                set_slot_loc(n, charge_loc_cols, vc.charge_target_loc);
            }
            if mon.last_move.is_some() {
                set_slot_loc(n, last_loc_cols, mon.last_move_target_loc);
            }

            if mimic_on {
                for i in 0..4usize {
                    let col = [PNUM_MIMIC_SLOT0, PNUM_MIMIC_SLOT1, PNUM_MIMIC_SLOT2, PNUM_MIMIC_SLOT3][i];
                    n[col] = b2f(vc.mimic_slot as usize == i);
                }
                let mo = &vc.mimic_original;
                let max_pp = mo.max_pp as f32;
                let pp = mo.pp as f32;
                n[PNUM_MIMIC_PP_FRAC] = if max_pp > 0.0 { pp / max_pp } else { 0.0 };
                n[PNUM_MIMIC_PP_SCALED] = pp / 32.0;
                n[PNUM_MIMIC_MAX_PP_SCALED] = max_pp / 32.0;
                n[PNUM_MIMIC_DISABLED] = b2f(mo.disabled);
            }

            fill_bits(n, PNUM_VC_DAMAGED_BY_BIT0, vc.damaged_by as u128, 16);
            fill_bits(n, PNUM_ATTACKED_BY_BIT0, vc.attacked_by as u128, 16);
            fill_bits(n, PNUM_STELLAR_BOOSTED_BIT0, mon.stellar_boosted as u128, 20);
            fill_bits(n, PNUM_EFFECT_DISABLED_BIT0, mon.effect_disabled as u128, 8);
            fill_bits(n, PNUM_ENDLESS_BIT0, mon.endless.value() as u128, 8);

            // Gated volatile / side position references.
            if has(Volatiles::PARTIALLY_TRAPPED) {
                let (s, id) = vc.partially_trapped_by;
                set_ref_pair(
                    n,
                    [PNUM_PARTIALLY_TRAPPED_BY_OWN, PNUM_PARTIALLY_TRAPPED_BY_FOE, PNUM_PARTIALLY_TRAPPED_BY_ID],
                    s,
                    id,
                    own_side,
                );
            }
            if has(Volatiles::TRAPPED) {
                let (s, id) = vc.trapped_by;
                set_ref_pair(n, [PNUM_TRAPPED_BY_OWN, PNUM_TRAPPED_BY_FOE, PNUM_TRAPPED_BY_ID], s, id, own_side);
            }
            if has(Volatiles::ATTRACT) {
                let (s, id) = vc.attract_by;
                set_ref_pair(n, [PNUM_ATTRACT_BY_OWN, PNUM_ATTRACT_BY_FOE, PNUM_ATTRACT_BY_ID], s, id, own_side);
            }
            if has(Volatiles::SYRUP_BOMB) {
                let (s, id) = vc.syrup_bomb_by;
                set_ref_pair(
                    n,
                    [PNUM_SYRUP_BOMB_BY_OWN, PNUM_SYRUP_BOMB_BY_FOE, PNUM_SYRUP_BOMB_BY_ID],
                    s,
                    id,
                    own_side,
                );
            }
            if has(Volatiles::OCTOLOCK) {
                let (s, id) = vc.octolock_by;
                set_ref_pair(n, [PNUM_OCTOLOCK_BY_OWN, PNUM_OCTOLOCK_BY_FOE, PNUM_OCTOLOCK_BY_ID], s, id, own_side);
            }
            if has(Volatiles::LEECH_SEED) {
                set_position(
                    n,
                    [
                        PNUM_LEECH_SEED_SLOT_OWN,
                        PNUM_LEECH_SEED_SLOT_FOE,
                        PNUM_LEECH_SEED_SLOT_SLOT0,
                        PNUM_LEECH_SEED_SLOT_SLOT1,
                    ],
                    vc.leech_seed_slot,
                    own_side,
                );
            }
            if has(Volatiles::YAWN) {
                set_position(
                    n,
                    [PNUM_YAWN_SOURCE_OWN, PNUM_YAWN_SOURCE_FOE, PNUM_YAWN_SOURCE_SLOT0, PNUM_YAWN_SOURCE_SLOT1],
                    vc.yawn_source,
                    own_side,
                );
            }
            if has(Volatiles::COUNTER) {
                if let Some(pos) = vc.counter_slot {
                    set_position(
                        n,
                        [
                            PNUM_COUNTER_SLOT_OWN,
                            PNUM_COUNTER_SLOT_FOE,
                            PNUM_COUNTER_SLOT_SLOT0,
                            PNUM_COUNTER_SLOT_SLOT1,
                        ],
                        pos,
                        own_side,
                    );
                }
            }
            if has(Volatiles::MIRROR_COAT) {
                if let Some(pos) = vc.mirror_coat_slot {
                    set_position(
                        n,
                        [
                            PNUM_MIRROR_COAT_SLOT_OWN,
                            PNUM_MIRROR_COAT_SLOT_FOE,
                            PNUM_MIRROR_COAT_SLOT_SLOT0,
                            PNUM_MIRROR_COAT_SLOT_SLOT1,
                        ],
                        pos,
                        own_side,
                    );
                }
            }
            if has(Volatiles::LOCK_ON) {
                if let Some((s, id)) = vc.lock_on {
                    set_ref_pair(n, [PNUM_LOCK_ON_OWN, PNUM_LOCK_ON_FOE, PNUM_LOCK_ON_ID], s, id, own_side);
                }
            }
            if let Some((s, id)) = vc.destiny_bond_ko_by {
                set_ref_pair(
                    n,
                    [PNUM_DESTINY_BOND_KO_BY_OWN, PNUM_DESTINY_BOND_KO_BY_FOE, PNUM_DESTINY_BOND_KO_BY_ID],
                    s,
                    id,
                    own_side,
                );
            }

            if let Some(tr) = vc.transform {
                n[PNUM_TRANSFORM_PRESENT] = 1.0;
                let tstats = &tr.stats;
                n[PNUM_TRANSFORM_STAT_HP] = tstats[Stat::Hp] as f32 / 512.0;
                let tstat_cols = [
                    PNUM_TRANSFORM_STAT_ATK,
                    PNUM_TRANSFORM_STAT_DEF,
                    PNUM_TRANSFORM_STAT_SPA,
                    PNUM_TRANSFORM_STAT_SPD,
                    PNUM_TRANSFORM_STAT_SPE,
                ];
                for (k, col) in tstat_cols.iter().enumerate() {
                    n[*col] = tstats[Stat::ALL[k + 1]] as f32 / 255.0;
                }
                let tm_bases = [
                    (
                        PNUM_TRANSFORM_MOVE0_PP_FRAC,
                        PNUM_TRANSFORM_MOVE0_PP_SCALED,
                        PNUM_TRANSFORM_MOVE0_MAX_PP_SCALED,
                        PNUM_TRANSFORM_MOVE0_DISABLED,
                    ),
                    (
                        PNUM_TRANSFORM_MOVE1_PP_FRAC,
                        PNUM_TRANSFORM_MOVE1_PP_SCALED,
                        PNUM_TRANSFORM_MOVE1_MAX_PP_SCALED,
                        PNUM_TRANSFORM_MOVE1_DISABLED,
                    ),
                    (
                        PNUM_TRANSFORM_MOVE2_PP_FRAC,
                        PNUM_TRANSFORM_MOVE2_PP_SCALED,
                        PNUM_TRANSFORM_MOVE2_MAX_PP_SCALED,
                        PNUM_TRANSFORM_MOVE2_DISABLED,
                    ),
                    (
                        PNUM_TRANSFORM_MOVE3_PP_FRAC,
                        PNUM_TRANSFORM_MOVE3_PP_SCALED,
                        PNUM_TRANSFORM_MOVE3_MAX_PP_SCALED,
                        PNUM_TRANSFORM_MOVE3_DISABLED,
                    ),
                ];
                for mi in 0..4 {
                    if let Some(tm) = tr.moves.get(mi) {
                        let max_pp = tm.max_pp as f32;
                        let pp = tm.pp as f32;
                        let cols = tm_bases[mi];
                        n[cols.0] = if max_pp > 0.0 { pp / max_pp } else { 0.0 };
                        n[cols.1] = pp / 32.0;
                        n[cols.2] = max_pp / 32.0;
                        n[cols.3] = b2f(tm.disabled);
                    }
                }
            }

            // Move record.
            n[PNUM_REC_TIMES_ATTACKED] = rec.times_attacked as f32 / 16.0;
            if let Some(ht) = rec.hit_targets {
                n[PNUM_REC_HIT_TARGETS_PRESENT] = 1.0;
                fill_bits(n, PNUM_REC_HIT_TARGETS_BIT0, ht as u128, 8);
            }
            fill_bits(n, PNUM_REC_USED_MOVES_BIT0, rec.used_moves as u128, 4);
            fill_bits(n, PNUM_REC_BASE_USED_MOVES_BIT0, rec.base_used_moves as u128, 4);
            for (di, entry) in rec.damaged_by.iter().enumerate() {
                if di >= 6 {
                    break;
                }
                let p = |name: &str| -> usize { damaged_by_col(di, name) };
                n[p("present")] = 1.0;
                if entry.side.index() == own_side {
                    n[p("side_own")] = 1.0;
                } else {
                    n[p("side_foe")] = 1.0;
                }
                n[p("id")] = (entry.id as f32 + 1.0) / 8.0;
                if let Some(slot) = entry.slot {
                    n[p("slot_present")] = 1.0;
                    if slot.side.index() == own_side {
                        n[p("slot_side_own")] = 1.0;
                    } else {
                        n[p("slot_side_foe")] = 1.0;
                    }
                    if slot.slot == 0 {
                        n[p("slot_slot0")] = 1.0;
                    } else if slot.slot == 1 {
                        n[p("slot_slot1")] = 1.0;
                    }
                }
                n[p("damage")] = entry.damage as f32 / 512.0;
                n[p("this_turn")] = b2f(entry.this_turn);
            }

            // --- move tokens of this Pokémon ---
            let mut owner_present = [false; 20];
            let add_ts = |ts: TypeSet, arr: &mut [bool; 20]| {
                arr[ts.primary as usize] = true;
                if let Some(sec) = ts.secondary {
                    arr[sec as usize] = true;
                }
            };
            add_ts(mon.types, &mut owner_present);
            if !mon.terastallized {
                if let Some(a) = vc.added_type {
                    owner_present[a as usize] = true;
                }
            } else {
                add_ts(vc.types.unwrap_or(mon.base_types), &mut owner_present);
                if let Some(a) = vc.added_type {
                    owner_present[a as usize] = true;
                }
            }
            let opp_types = &active_types_by_rel[1 - rel];
            let moves = &mon.moves;
            let tbl = tables();
            for mi in 0..4 {
                let Some(mtok) = moves.get(mi) else { break };
                let midx = mtok.id.0 as usize;
                let mrow = prow * 4 + mi;
                mask_m[mrow] = true;
                let cmb = mrow * MCAT_COUNT;
                let nmb = mrow * MNUM_COUNT;
                let cm = &mut cat_m[cmb..cmb + MCAT_COUNT];
                let nm = &mut num_m[nmb..nmb + MNUM_COUNT];
                cm[MCAT_MOVE_ID] = midx as i32 + 1;
                let info = &tbl.moves[midx];
                cm[MCAT_MOVE_TYPE] = info.ty as i32 + 1;
                cm[MCAT_CATEGORY] = info.cat;
                cm[MCAT_TARGET] = info.target;
                // Python maps the slot's MoveTarget via lowercase codes; the
                // state string is capitalised, so it always encodes 0.
                cm[MCAT_SLOT_TARGET] = target_id(mtok.target);
                let s0 = MNUM_BASE_POWER;
                nm[s0..s0 + 13].copy_from_slice(&info.static_vals);
                let max_pp = mtok.max_pp as f32;
                let pp = mtok.pp as f32;
                nm[MNUM_PP_FRAC] = if max_pp > 0.0 { pp / max_pp } else { 0.0 };
                nm[MNUM_PP_SCALED] = pp / 32.0;
                nm[MNUM_MAX_PP_SCALED] = max_pp / 32.0;
                nm[MNUM_DISABLED] = b2f(mtok.disabled);
                nm[MNUM_OWNER_ROW] = prow as f32 / 11.0;
                let att_ty = Type::ALL.get(info.ty as usize).copied().unwrap_or(Type::Normal);
                let eff0 = if info.ty < 18 { eff_log2(att_ty, &opp_types[0]) } else { 0.0 };
                let eff1 = if info.ty < 18 { eff_log2(att_ty, &opp_types[1]) } else { 0.0 };
                nm[MNUM_EFF_LOG2_VS_FOE0] = eff0;
                nm[MNUM_EFF_LOG2_VS_FOE1] = eff1;
                nm[MNUM_STAB] = b2f(owner_present[info.ty as usize]);
            }
        }

        // --- side token (one per relative side) ---
        let cs = &mut cat_s[rel * SCAT_COUNT..(rel + 1) * SCAT_COUNT];
        let ns = &mut num_s[rel * SNUM_COUNT..(rel + 1) * SNUM_COUNT];
        let conds = &st.conditions;
        ns[SNUM_TAILWIND] = conds.tailwind as f32 / 8.0;
        ns[SNUM_REFLECT] = conds.reflect as f32 / 8.0;
        ns[SNUM_LIGHT_SCREEN] = conds.light_screen as f32 / 8.0;
        ns[SNUM_AURORA_VEIL] = conds.aurora_veil as f32 / 8.0;
        ns[SNUM_SAFEGUARD] = conds.safeguard as f32 / 8.0;
        ns[SNUM_MIST] = conds.mist as f32 / 8.0;
        ns[SNUM_WIDE_GUARD] = conds.wide_guard as f32 / 8.0;
        ns[SNUM_QUICK_GUARD] = conds.quick_guard as f32 / 8.0;
        ns[SNUM_STEALTH_ROCK] = conds.stealth_rock as f32 / 8.0;
        ns[SNUM_SPIKES] = conds.spikes as f32 / 3.0;
        ns[SNUM_TOXIC_SPIKES] = conds.toxic_spikes as f32 / 2.0;
        ns[SNUM_STICKY_WEB] = conds.sticky_web as f32 / 8.0;
        ns[SNUM_FIRE_PLEDGE] = conds.fire_pledge as f32 / 8.0;
        ns[SNUM_GRASS_PLEDGE] = conds.grass_pledge as f32 / 8.0;
        ns[SNUM_WATER_PLEDGE] = conds.water_pledge as f32 / 8.0;
        for (rank, &cond) in conds.order.iter().enumerate() {
            let col = match cond {
                SideCondition::Tailwind => SNUM_COND_ORDER_TAILWIND,
                SideCondition::Reflect => SNUM_COND_ORDER_REFLECT,
                SideCondition::LightScreen => SNUM_COND_ORDER_LIGHT_SCREEN,
                SideCondition::AuroraVeil => SNUM_COND_ORDER_AURORA_VEIL,
                SideCondition::Safeguard => SNUM_COND_ORDER_SAFEGUARD,
                SideCondition::Mist => SNUM_COND_ORDER_MIST,
                SideCondition::WideGuard => SNUM_COND_ORDER_WIDE_GUARD,
                SideCondition::QuickGuard => SNUM_COND_ORDER_QUICK_GUARD,
                SideCondition::StealthRock => SNUM_COND_ORDER_STEALTH_ROCK,
                SideCondition::Spikes => SNUM_COND_ORDER_SPIKES,
                SideCondition::ToxicSpikes => SNUM_COND_ORDER_TOXIC_SPIKES,
                SideCondition::StickyWeb => SNUM_COND_ORDER_STICKY_WEB,
                SideCondition::FirePledge => SNUM_COND_ORDER_FIRE_PLEDGE,
                SideCondition::GrassPledge => SNUM_COND_ORDER_GRASS_PLEDGE,
                SideCondition::WaterPledge => SNUM_COND_ORDER_WATER_PLEDGE,
            };
            ns[col] = (rank as f32 + 1.0) / 15.0;
        }
        for slot in 0..2usize {
            let sc = &conds.slots[slot];
            for (rank, &cond) in sc.order.iter().enumerate() {
                let off = match cond {
                    SlotCondition::Wish => 0,
                    SlotCondition::HealingWish => 1,
                    SlotCondition::LunarDance => 2,
                    SlotCondition::RevivalBlessing => 3,
                    SlotCondition::FutureMove => 4,
                };
                ns[slot_order_wish[slot] + off] = (rank as f32 + 1.0) / 5.0;
            }
            fill_bits(ns, slot_targeted[slot], sc.targeted as u128, 8);
            if sc.has(SlotCondition::Wish) {
                let wish = &sc.wish;
                ns[slot_wish_start[slot]] = wish.starting_turn as f32 / 100.0;
                ns[slot_wish_hp[slot]] = wish.hp as f32 / 512.0;
                ns[slot_wish_wisher_id[slot]] = (wish.wisher_id as f32 + 1.0) / 8.0;
                cs[scat_wish[slot]] = species_id(wish.wisher);
            }
            if let Some(fm) = st.future_moves[slot] {
                ns[slot_future_present[slot]] = 1.0;
                if fm.source_side.index() == own_side {
                    ns[slot_future_own[slot]] = 1.0;
                } else {
                    ns[slot_future_foe[slot]] = 1.0;
                }
                ns[slot_future_id[slot]] = (fm.source_id as f32 + 1.0) / 8.0;
                ns[slot_future_end[slot]] = fm.ending_turn as f32 / 100.0;
                cs[scat_future[slot]] = move_id(fm.move_id);
            }
        }
        if let Some((gid_pid, gid_move)) = conds.pledge_combo {
            ns[SNUM_PLEDGE_COMBO_PRESENT] = 1.0;
            ns[SNUM_PLEDGE_COMBO_ID] = (gid_pid as f32 + 1.0) / 8.0;
            cs[SCAT_PLEDGE_COMBO_MOVE] = move_id(gid_move);
        }
        fill_bits(ns, SNUM_GIMMICKS_USED_BIT0, st.gimmicks_used.0 as u128, 4);
        ns[SNUM_TOTAL_FAINTED] = st.total_fainted as f32 / 6.0;
        ns[SNUM_FAINTED_THIS_TURN] = b2f(st.fainted_this_turn);
        ns[SNUM_FAINTED_LAST_TURN] = b2f(st.fainted_last_turn);
    }

    // --- field token ---
    let f = &state.field;
    cat_f[FCAT_WEATHER] = match f.weather {
        None => 0,
        Some(Weather::Sun) => 1,
        Some(Weather::Rain) => 2,
        Some(Weather::Sand) => 3,
        Some(Weather::Snow) => 4,
        Some(Weather::HarshSun) => 5,
        Some(Weather::HeavyRain) => 6,
        Some(Weather::StrongWinds) => 7,
    };
    cat_f[FCAT_TERRAIN] = match f.terrain {
        None => 0,
        Some(Terrain::Electric) => 1,
        Some(Terrain::Grassy) => 2,
        Some(Terrain::Misty) => 3,
        Some(Terrain::Psychic) => 4,
    };
    if let Some(lsm) = f.last_successful_move {
        cat_f[FCAT_LAST_SUCCESSFUL_MOVE] = move_id(lsm);
    }
    num_f[FNUM_TURN] = state.turn as f32 / 100.0;
    num_f[FNUM_WEATHER_TURNS] = f.weather_turns as f32 / 8.0;
    num_f[FNUM_TERRAIN_TURNS] = f.terrain_turns as f32 / 8.0;
    num_f[FNUM_TRICK_ROOM_TURNS] = f.trick_room_turns as f32 / 8.0;
    num_f[FNUM_ECHOED_VOICE_TURNS] = f.echoed_voice_turns as f32 / 8.0;
    num_f[FNUM_ECHOED_VOICE_MULTIPLIER] = f.echoed_voice_multiplier as f32 / 8.0;
    num_f[FNUM_FAIRY_LOCK_TURNS] = f.fairy_lock_turns as f32 / 8.0;
    num_f[FNUM_GRAVITY_TURNS] = f.gravity_turns as f32 / 8.0;
    num_f[FNUM_MAGIC_ROOM_TURNS] = f.magic_room_turns as f32 / 8.0;
    num_f[FNUM_WONDER_ROOM_TURNS] = f.wonder_room_turns as f32 / 8.0;
    for (rank, &pw) in f.pseudo_order.iter().enumerate() {
        let col = match pw {
            PseudoWeather::TrickRoom => FNUM_PSEUDO_ORDER_TRICK_ROOM,
            PseudoWeather::Gravity => FNUM_PSEUDO_ORDER_GRAVITY,
            PseudoWeather::MagicRoom => FNUM_PSEUDO_ORDER_MAGIC_ROOM,
            PseudoWeather::WonderRoom => FNUM_PSEUDO_ORDER_WONDER_ROOM,
            PseudoWeather::FairyLock => FNUM_PSEUDO_ORDER_FAIRY_LOCK,
            PseudoWeather::EchoedVoice => FNUM_PSEUDO_ORDER_ECHOED_VOICE,
        };
        num_f[col] = (rank as f32 + 1.0) / 6.0;
    }
    fill_bits(num_f, FNUM_PSEUDO_TARGETED_BIT0, f.pseudo_targeted as u128, 8);
    if let Some((ws_side, ws_id)) = f.weather_source {
        if ws_side.index() == own_side {
            num_f[FNUM_WEATHER_SOURCE_OWN] = 1.0;
        } else {
            num_f[FNUM_WEATHER_SOURCE_FOE] = 1.0;
        }
        num_f[FNUM_WEATHER_SOURCE_ID] = (ws_id as f32 + 1.0) / 8.0;
    }
    if f.magic_room_turns > 0 {
        if let Some((ms_side, ms_id)) = f.magic_room_source {
            if ms_side.index() == own_side {
                num_f[FNUM_MAGIC_ROOM_SOURCE_OWN] = 1.0;
            } else {
                num_f[FNUM_MAGIC_ROOM_SOURCE_FOE] = 1.0;
            }
            num_f[FNUM_MAGIC_ROOM_SOURCE_ID] = (ms_id as f32 + 1.0) / 8.0;
        }
    }
}

/// Column index of a `damaged_by{di}_{suffix}` numeric feature (generated).
fn damaged_by_col(di: usize, suffix: &str) -> usize {
    macro_rules! pick {
        ($($s:literal => $col:expr),* $(,)?) => {
            match suffix {
                $($s => $col,)*
                _ => unreachable!(),
            }
        };
    }
    let col = match di {
        0 => pick!("present" => PNUM_DAMAGED_BY0_PRESENT,
                   "side_own" => PNUM_DAMAGED_BY0_SIDE_OWN,
                   "side_foe" => PNUM_DAMAGED_BY0_SIDE_FOE,
                   "id" => PNUM_DAMAGED_BY0_ID,
                   "slot_present" => PNUM_DAMAGED_BY0_SLOT_PRESENT,
                   "slot_side_own" => PNUM_DAMAGED_BY0_SLOT_SIDE_OWN,
                   "slot_side_foe" => PNUM_DAMAGED_BY0_SLOT_SIDE_FOE,
                   "slot_slot0" => PNUM_DAMAGED_BY0_SLOT_SLOT0,
                   "slot_slot1" => PNUM_DAMAGED_BY0_SLOT_SLOT1,
                   "damage" => PNUM_DAMAGED_BY0_DAMAGE,
                   "this_turn" => PNUM_DAMAGED_BY0_THIS_TURN),
        1 => pick!("present" => PNUM_DAMAGED_BY1_PRESENT,
                   "side_own" => PNUM_DAMAGED_BY1_SIDE_OWN,
                   "side_foe" => PNUM_DAMAGED_BY1_SIDE_FOE,
                   "id" => PNUM_DAMAGED_BY1_ID,
                   "slot_present" => PNUM_DAMAGED_BY1_SLOT_PRESENT,
                   "slot_side_own" => PNUM_DAMAGED_BY1_SLOT_SIDE_OWN,
                   "slot_side_foe" => PNUM_DAMAGED_BY1_SLOT_SIDE_FOE,
                   "slot_slot0" => PNUM_DAMAGED_BY1_SLOT_SLOT0,
                   "slot_slot1" => PNUM_DAMAGED_BY1_SLOT_SLOT1,
                   "damage" => PNUM_DAMAGED_BY1_DAMAGE,
                   "this_turn" => PNUM_DAMAGED_BY1_THIS_TURN),
        2 => pick!("present" => PNUM_DAMAGED_BY2_PRESENT,
                   "side_own" => PNUM_DAMAGED_BY2_SIDE_OWN,
                   "side_foe" => PNUM_DAMAGED_BY2_SIDE_FOE,
                   "id" => PNUM_DAMAGED_BY2_ID,
                   "slot_present" => PNUM_DAMAGED_BY2_SLOT_PRESENT,
                   "slot_side_own" => PNUM_DAMAGED_BY2_SLOT_SIDE_OWN,
                   "slot_side_foe" => PNUM_DAMAGED_BY2_SLOT_SIDE_FOE,
                   "slot_slot0" => PNUM_DAMAGED_BY2_SLOT_SLOT0,
                   "slot_slot1" => PNUM_DAMAGED_BY2_SLOT_SLOT1,
                   "damage" => PNUM_DAMAGED_BY2_DAMAGE,
                   "this_turn" => PNUM_DAMAGED_BY2_THIS_TURN),
        3 => pick!("present" => PNUM_DAMAGED_BY3_PRESENT,
                   "side_own" => PNUM_DAMAGED_BY3_SIDE_OWN,
                   "side_foe" => PNUM_DAMAGED_BY3_SIDE_FOE,
                   "id" => PNUM_DAMAGED_BY3_ID,
                   "slot_present" => PNUM_DAMAGED_BY3_SLOT_PRESENT,
                   "slot_side_own" => PNUM_DAMAGED_BY3_SLOT_SIDE_OWN,
                   "slot_side_foe" => PNUM_DAMAGED_BY3_SLOT_SIDE_FOE,
                   "slot_slot0" => PNUM_DAMAGED_BY3_SLOT_SLOT0,
                   "slot_slot1" => PNUM_DAMAGED_BY3_SLOT_SLOT1,
                   "damage" => PNUM_DAMAGED_BY3_DAMAGE,
                   "this_turn" => PNUM_DAMAGED_BY3_THIS_TURN),
        4 => pick!("present" => PNUM_DAMAGED_BY4_PRESENT,
                   "side_own" => PNUM_DAMAGED_BY4_SIDE_OWN,
                   "side_foe" => PNUM_DAMAGED_BY4_SIDE_FOE,
                   "id" => PNUM_DAMAGED_BY4_ID,
                   "slot_present" => PNUM_DAMAGED_BY4_SLOT_PRESENT,
                   "slot_side_own" => PNUM_DAMAGED_BY4_SLOT_SIDE_OWN,
                   "slot_side_foe" => PNUM_DAMAGED_BY4_SLOT_SIDE_FOE,
                   "slot_slot0" => PNUM_DAMAGED_BY4_SLOT_SLOT0,
                   "slot_slot1" => PNUM_DAMAGED_BY4_SLOT_SLOT1,
                   "damage" => PNUM_DAMAGED_BY4_DAMAGE,
                   "this_turn" => PNUM_DAMAGED_BY4_THIS_TURN),
        _ => pick!("present" => PNUM_DAMAGED_BY5_PRESENT,
                   "side_own" => PNUM_DAMAGED_BY5_SIDE_OWN,
                   "side_foe" => PNUM_DAMAGED_BY5_SIDE_FOE,
                   "id" => PNUM_DAMAGED_BY5_ID,
                   "slot_present" => PNUM_DAMAGED_BY5_SLOT_PRESENT,
                   "slot_side_own" => PNUM_DAMAGED_BY5_SLOT_SIDE_OWN,
                   "slot_side_foe" => PNUM_DAMAGED_BY5_SLOT_SIDE_FOE,
                   "slot_slot0" => PNUM_DAMAGED_BY5_SLOT_SLOT0,
                   "slot_slot1" => PNUM_DAMAGED_BY5_SLOT_SLOT1,
                   "damage" => PNUM_DAMAGED_BY5_DAMAGE,
                   "this_turn" => PNUM_DAMAGED_BY5_THIS_TURN),
    };
    col
}

// ---------------------------------------------------------------------------
// Python entry points.

#[pyfunction]
pub(crate) fn obs2_encode<'py>(
    py: Python<'py>,
    battle: PyRef<'_, PyBattle>,
    side: usize,
) -> PyResult<Bound<'py, PyDict>> {
    if side > 1 {
        return Err(PyValueError::new_err("side must be 0 or 1"));
    }
    let mut out = ObsArrays::new();
    encode_into(battle.game.battle.state(), side, out.view_at(0), false);
    out.to_dict(py, None)
}

#[pyfunction]
pub(crate) fn obs2_encode_batch<'py>(
    py: Python<'py>,
    battles: &Bound<'py, PyList>,
    sides: &Bound<'py, PyList>,
) -> PyResult<Bound<'py, PyDict>> {
    let n = battles.len();
    let side_vec: Vec<usize> = sides.extract()?;
    if side_vec.len() != n {
        return Err(PyValueError::new_err("battles and sides must have the same length"));
    }
    let mut big = ObsArrays::new_batch(n);
    for i in 0..n {
        let item = battles.get_item(i)?;
        let b: PyRef<'_, PyBattle> = item.extract()?;
        let side = side_vec[i];
        if side > 1 {
            return Err(PyValueError::new_err("side must be 0 or 1"));
        }
        encode_into(b.game.battle.state(), side, big.view_at(i), false);
    }
    big.to_dict(py, Some(n))
}

/// Native obs2 encode over a [`Pool`]: `pairs` is a list of `(battle index,
/// side)` in output order; returns the 12 obs2 arrays with leading batch
/// axis `(pairs.len(), ...)`, encoded on the pool's threads with the GIL
/// released. Failed (poisoned) battles are an error.
pub(crate) fn obs2_encode_pool<'py>(
    py: Python<'py>,
    pool: &pikapro_rl::pool::Pool,
    pairs: Vec<(usize, usize)>,
) -> PyResult<Bound<'py, PyDict>> {
    use pyo3::exceptions::PyRuntimeError;

    let bounds = pool.shard_bounds();
    let n_pairs = pairs.len();
    let n_shards = bounds.len();
    // Sort the requests by battle index so every shard's rows are contiguous
    // in the output batch (the actor's pair list is already sorted; an
    // unsorted list is reordered once after encoding).
    let mut order: Vec<(usize, usize, usize)> = Vec::with_capacity(n_pairs);
    for (out_pos, &(b, side)) in pairs.iter().enumerate() {
        let k = bounds.partition_point(|&(start, _len)| start <= b);
        if k == 0 || b >= bounds[k - 1].0 + bounds[k - 1].1 {
            return Err(pyo3::exceptions::PyIndexError::new_err(format!(
                "battle {b} is out of range (0 to {})",
                pool.len().saturating_sub(1)
            )));
        }
        if side > 1 {
            return Err(PyValueError::new_err("side must be 0 or 1"));
        }
        order.push((out_pos, b, side));
    }
    let sorted_input = order.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1);
    if sorted_input {
        // Already sorted by battle index: rows are in request order.
    } else {
        order.sort_by_key(|&(out_pos, b, _)| (b, out_pos));
    }
    // Per-shard row ranges in the sorted output (shards are contiguous).
    let mut ranges = Vec::with_capacity(n_shards);
    let mut counts = Vec::with_capacity(n_shards);
    let mut pos = 0usize;
    for &(start, len) in &bounds {
        let lo = pos;
        while pos < n_pairs && order[pos].1 < start + len {
            debug_assert!(order[pos].1 >= start);
            pos += 1;
        }
        ranges.push((lo, pos));
        counts.push(pos - lo);
    }
    debug_assert_eq!(pos, n_pairs);
    let mut big = ObsArrays::new_batch(n_pairs);
    let res = py.detach(|| {
        let ObsArrays { cat_p, num_p, mask_p, cat_m, num_m, mask_m, cat_s, num_s, mask_s, cat_f, num_f, mask_f } =
            &mut big;
        let mut r_cat_p: &mut [i32] = cat_p.as_mut_slice();
        let mut r_num_p: &mut [f32] = num_p.as_mut_slice();
        let mut r_mask_p: &mut [bool] = mask_p.as_mut_slice();
        let mut r_cat_m: &mut [i32] = cat_m.as_mut_slice();
        let mut r_num_m: &mut [f32] = num_m.as_mut_slice();
        let mut r_mask_m: &mut [bool] = mask_m.as_mut_slice();
        let mut r_cat_s: &mut [i32] = cat_s.as_mut_slice();
        let mut r_num_s: &mut [f32] = num_s.as_mut_slice();
        let mut r_mask_s: &mut [bool] = mask_s.as_mut_slice();
        let mut r_cat_f: &mut [i32] = cat_f.as_mut_slice();
        let mut r_num_f: &mut [f32] = num_f.as_mut_slice();
        let mut r_mask_f: &mut [bool] = mask_f.as_mut_slice();
        let mut chunks: Vec<ObsChunk<'_>> = Vec::with_capacity(n_shards);
        for &cnt in &counts {
            let (cp, rest) = r_cat_p.split_at_mut(cnt * P_CAT_LEN);
            r_cat_p = rest;
            let (np, rest) = r_num_p.split_at_mut(cnt * P_NUM_LEN);
            r_num_p = rest;
            let (mp, rest) = r_mask_p.split_at_mut(cnt * N_POKEMON_TOKENS);
            r_mask_p = rest;
            let (cm, rest) = r_cat_m.split_at_mut(cnt * M_CAT_LEN);
            r_cat_m = rest;
            let (nm, rest) = r_num_m.split_at_mut(cnt * M_NUM_LEN);
            r_num_m = rest;
            let (mm, rest) = r_mask_m.split_at_mut(cnt * N_MOVE_TOKENS);
            r_mask_m = rest;
            let (cs, rest) = r_cat_s.split_at_mut(cnt * S_CAT_LEN);
            r_cat_s = rest;
            let (ns, rest) = r_num_s.split_at_mut(cnt * S_NUM_LEN);
            r_num_s = rest;
            let (ms, rest) = r_mask_s.split_at_mut(cnt * N_SIDE_TOKENS);
            r_mask_s = rest;
            let (cf, rest) = r_cat_f.split_at_mut(cnt * F_CAT_LEN);
            r_cat_f = rest;
            let (nf, rest) = r_num_f.split_at_mut(cnt * F_NUM_LEN);
            r_num_f = rest;
            let (mf, rest) = r_mask_f.split_at_mut(cnt * N_FIELD_TOKENS);
            r_mask_f = rest;
            chunks.push(ObsChunk {
                cat_p: cp,
                num_p: np,
                mask_p: mp,
                cat_m: cm,
                num_m: nm,
                mask_m: mm,
                cat_s: cs,
                num_s: ns,
                mask_s: ms,
                cat_f: cf,
                num_f: nf,
                mask_f: mf,
            });
        }
        pool.run_parts(
            chunks,
            |start, envs, _out, _config, part| {
                let k = bounds
                    .iter()
                    .position(|&(s, _)| s == start)
                    .ok_or_else(|| format!("unknown shard start {start}"))?;
                let (lo, hi) = ranges[k];
                for (local, row) in (lo..hi).enumerate() {
                    let (_out_pos, b, side) = order[row];
                    let env = &envs[b - start];
                    if env.is_poisoned() {
                        return Err(format!("battle {b} has failed"));
                    }
                    encode_into(env.battle.state(), side, part.view_at(local), false);
                }
                Ok(())
            },
            |_| {},
        )
    });
    res.map_err(PyRuntimeError::new_err)?;
    if sorted_input {
        big.to_dict(py, Some(n_pairs))
    } else {
        let mut out = ObsArrays::new_batch(n_pairs);
        for (row, &(out_pos, _b, _side)) in order.iter().enumerate() {
            out.copy_slice(out_pos, &big, row);
        }
        out.to_dict(py, Some(n_pairs))
    }
}
