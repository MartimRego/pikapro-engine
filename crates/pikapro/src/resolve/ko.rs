//! The damage of a probed move as chances: how likely it knocks its target
//! out, over the 16 damage rolls, critical hits, the number of hits, a
//! Sitrus Berry eaten half way and HP known only as a percentage.
//!
//! For encoders: mechanics never read any of it (hence the floats).
#![allow(clippy::float_arithmetic)]

use crate::stats::modify;
use crate::util::StackVec;

/// One hit's damage up to the damage roll and what is done to it after:
/// enough to tell all 16 rolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rolls {
    /// Before the roll; the damage itself if `fixed`.
    pub base: u32,
    /// STAB, in 4096ths.
    pub stab: u32,
    /// The final modifier (Life Orb, screens, berries, ...), in 4096ths.
    pub last: u32,
    /// Type effectiveness exponent.
    pub type_mod: i8,
    /// Halved by a burn.
    pub burned: bool,
    /// Quartered by a protection it goes through.
    pub quarter: bool,
    /// Cut to 16 bits.
    pub overflow: bool,
    /// No roll (Night Shade, Super Fang, ...).
    pub fixed: bool,
}

impl Default for Rolls {
    fn default() -> Rolls {
        Rolls {
            base: 0,
            stab: 4096,
            last: 4096,
            type_mod: 0,
            burned: false,
            quarter: false,
            overflow: false,
            fixed: false,
        }
    }
}

impl Rolls {
    /// The damage with roll `roll` (0: highest, 15: lowest).
    pub fn damage(&self, roll: u32) -> u32 {
        if self.fixed {
            return self.base;
        }
        let mut d = modify(self.base * (100 - roll) / 100, self.stab);
        d = if self.type_mod >= 0 { d << self.type_mod } else { d >> -self.type_mod };
        if self.burned {
            d = modify(d, 2048);
        }
        d = modify(d, self.last);
        if self.quarter {
            d = modify(d, 1024);
        }
        if d == 0 {
            1
        } else if self.overflow {
            d % 65536
        } else {
            d
        }
    }
}

/// A hit as a probe saw it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Hit {
    /// Its target, `2 * side + slot`.
    pub target: u8,
    /// Taken by a substitute.
    pub on_substitute: bool,
    /// The target's HP before it.
    pub before: u16,
    /// Its damage.
    pub rolls: Rolls,
}

/// Every hit of a probed move, in order.
pub type Hits = StackVec<Hit, 12>;

/// What [`chances`] needs to know.
pub(crate) struct Case<'a> {
    /// The hits on this target, as many as the move can have, without and
    /// with critical hits.
    pub hits: [&'a [Hit]; 2],
    /// The target's HP after them all.
    pub after: [u16; 2],
    /// Weight of each number of hits.
    pub counts: [u8; 11],
    /// Chance that each hit after the first lands.
    pub later: f32,
    /// Chance of a critical hit.
    pub crit: f32,
    /// The fewest and most HP it can have.
    pub hp: (u16, u16),
    /// Its max HP.
    pub max_hp: u16,
    /// Chance to hold on at 1 HP (Focus Band).
    pub band: f32,
    /// The fewest and most HP its substitute can have, in half points.
    pub substitute: Option<(u16, u16)>,
}

/// What a move that hits does, as chances.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Chances {
    /// Knocks the target out.
    pub ko: f32,
    /// Breaks its substitute.
    pub breaks: f32,
    /// Average damage, not capped by its HP.
    pub mean: f32,
}

/// The share of the HP values `lo..=hi` that `damage` takes away whole.
fn share(damage: u32, (lo, hi): (u16, u16)) -> f32 {
    let (lo, hi) = (lo as u32, hi as u32);
    if damage < lo {
        0.0
    } else if damage >= hi {
        1.0
    } else {
        (damage - lo + 1) as f32 / (hi - lo + 1) as f32
    }
}

/// A berry eaten between two hits: eaten at or below the first number, it
/// heals the second.
fn berry(hits: &[Hit], after: u16, max_hp: u16) -> Option<(u16, u16)> {
    for (k, h) in hits.iter().enumerate() {
        let next = hits.get(k + 1).map_or(after, |n| n.before);
        let left = h.before.checked_sub(h.rolls.damage(0).min(u16::MAX as u32) as u16);
        if let Some(left) = left
            && !h.on_substitute
            && left > 0
            && next > left
        {
            let heal = next - left;
            // Sitrus and Oran Berry at half HP, the Figy kind at a quarter.
            let at = if heal == max_hp / 3 { max_hp / 4 } else { max_hp / 2 };
            return Some((at.max(left), heal));
        }
    }
    None
}

/// See [`Chances`].
pub(crate) fn chances(c: &Case<'_>) -> Chances {
    let n = c.hits[0].len();
    if n == 0 {
        return Chances::default();
    }
    let most = (1..11).rev().find(|&k| c.counts[k] > 0).unwrap_or(1);
    let total: f32 = c.counts.iter().map(|&w| w as f32).sum::<f32>().max(1.0);
    let hit = |crit: usize, k: usize| -> &Hit {
        let list = if c.hits[crit].is_empty() { c.hits[0] } else { c.hits[crit] };
        &list[k.min(list.len() - 1)]
    };
    let weights = [1.0 - c.crit, c.crit];
    // Chance that hit number k + 1 happens.
    let happens = |k: usize| -> f32 {
        let enough: f32 = (k + 1..11).map(|m| c.counts[m] as f32).sum();
        enough / total * c.later.powi(k as i32)
    };
    let mut out = Chances::default();
    for k in 0..most {
        for (crit, w) in weights.iter().enumerate().filter(|(_, w)| **w > 0.0) {
            let sum: u32 = (0..16).map(|r| hit(crit, k).rolls.damage(r)).sum();
            out.mean += happens(k) * w * sum as f32 / 16.0;
        }
    }
    if most == 1 && c.substitute.is_none() {
        for (crit, w) in weights.iter().enumerate().filter(|(_, w)| **w > 0.0) {
            // It should have fallen but stands (Focus Sash, Sturdy, Endure,
            // False Swipe).
            let h = hit(crit, 0);
            let mid = h.before;
            let stands = c.after[crit] > 0 && h.rolls.damage(0) >= mid as u32;
            if !stands {
                out.ko += w * (0..16).map(|r| share(h.rolls.damage(r), c.hp)).sum::<f32>() / 16.0;
            }
        }
        out.ko *= 1.0 - c.band;
        return out;
    }
    if most == 1 {
        let sub = c.substitute.unwrap_or_default();
        for (crit, w) in weights.iter().enumerate().filter(|(_, w)| **w > 0.0) {
            let h = hit(crit, 0);
            if h.on_substitute {
                out.breaks += w * (0..16).map(|r| share(2 * h.rolls.damage(r), sub)).sum::<f32>() / 16.0;
            } else {
                out.ko += w * (0..16).map(|r| share(h.rolls.damage(r), c.hp)).sum::<f32>() / 16.0;
            }
        }
        out.ko *= 1.0 - c.band;
        return out;
    }
    // Several hits: the chance of each HP left, hit by hit. A lone Sash or
    // Sturdy only holds the first.
    let top = c.hp.1 as usize;
    let eaten = berry(c.hits[0], c.after[0], c.max_hp);
    let spread = 1.0 / (c.hp.1 - c.hp.0 + 1) as f32;
    let fresh: Vec<f32> = (0..=top).map(|h| if h >= c.hp.0 as usize { spread } else { 0.0 }).collect();
    let room = top + eaten.map_or(0, |(_, heal)| heal as usize) + 1;
    // [berry not eaten, eaten]
    let mut hp = [vec![0.0f32; room], vec![0.0f32; room]];
    let mut sub: Vec<f32> = Vec::new();
    match c.substitute {
        Some((lo, hi)) => {
            sub = vec![0.0; hi as usize + 1];
            sub[lo as usize..].fill(1.0 / (hi - lo + 1) as f32);
        }
        None => hp[0][..=top].copy_from_slice(&fresh),
    }
    let sash = c.hits[0].len() > 1 && c.hits[0][1].before == 1 && c.hp.0 == c.max_hp;
    let (mut down, mut broken) = (0.0f32, 0.0f32);
    for k in 0..most {
        // This hit's damages and their chances.
        let mut damages: StackVec<(u16, f32), 32> = StackVec::new();
        for (crit, w) in weights.iter().enumerate().filter(|(_, w)| **w > 0.0) {
            for r in 0..16 {
                let d = hit(crit, k).rolls.damage(r).min(u16::MAX as u32 / 2) as u16;
                match damages.iter_mut().find(|x| x.0 == d) {
                    Some(x) => x.1 += w / 16.0,
                    None => damages.push((d, w / 16.0)),
                }
            }
        }
        let mut next = [vec![0.0f32; room], vec![0.0f32; room]];
        let mut sub_next = vec![0.0f32; sub.len()];
        for (e, from) in hp.iter().enumerate() {
            for (h, &p) in from.iter().enumerate().filter(|(_, p)| **p > 0.0) {
                for &(d, w) in damages.iter() {
                    let d = d as usize;
                    if d >= h {
                        if sash && k == 0 {
                            next[e][1] += p * w;
                        } else {
                            down += p * w * (1.0 - c.band);
                            next[e][1] += p * w * c.band;
                        }
                        continue;
                    }
                    match eaten {
                        Some((at, heal)) if e == 0 && h - d <= at as usize => {
                            next[1][(h - d + heal as usize).min(room - 1)] += p * w;
                        }
                        _ => next[e][h - d] += p * w,
                    }
                }
            }
        }
        for (s, &p) in sub.iter().enumerate().filter(|(_, p)| **p > 0.0) {
            for &(d, w) in damages.iter() {
                let d = 2 * d as usize;
                if d >= s {
                    broken += p * w;
                    for (h, q) in fresh.iter().enumerate() {
                        next[0][h] += p * w * q;
                    }
                } else {
                    sub_next[s - d] += p * w;
                }
            }
        }
        (hp, sub) = (next, sub_next);
        // The move ends after hit k + 1 with this chance.
        let ends = happens(k) - if k + 1 < most { happens(k + 1) } else { 0.0 };
        out.ko += ends * down;
        out.breaks += ends * broken;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case<'a>(hits: [&'a [Hit]; 2], counts: [u8; 11], crit: f32, hp: (u16, u16)) -> Case<'a> {
        let after = hits.map(|h| hp.1.saturating_sub(h.iter().map(|h| h.rolls.damage(0) as u16).sum()));
        Case { hits, after, counts, later: 1.0, crit, hp, max_hp: 200, band: 0.0, substitute: None }
    }

    fn hits(base: u32, n: usize, hp: u16) -> Vec<Hit> {
        let rolls = Rolls { base, ..Rolls::default() };
        let high = rolls.damage(0) as u16;
        (0..n).map(|k| Hit { before: hp.saturating_sub(high * k as u16), rolls, ..Hit::default() }).collect()
    }

    /// Every way the dice can fall, one by one: hits, crits, rolls, HP.
    fn count(c: &Case<'_>) -> (f32, f32) {
        fn go(c: &Case<'_>, k: usize, n: usize, left: i32, p: f32, out: &mut (f32, f32)) {
            if k == n || left <= 0 {
                out.0 += if left <= 0 { p } else { 0.0 };
                return;
            }
            for (crit, w) in [(0, 1.0 - c.crit), (1, c.crit)] {
                for r in 0..16 {
                    let d = c.hits[crit][k].rolls.damage(r);
                    go(c, k + 1, n, left - d as i32, p * w / 16.0, out);
                }
            }
        }
        let total: u32 = c.counts.iter().map(|&w| w as u32).sum();
        let mut out = (0.0, 0.0);
        for n in (1..11).filter(|&n| c.counts[n] > 0) {
            let w = c.counts[n] as f32 / total as f32;
            for hp in c.hp.0..=c.hp.1 {
                go(c, 0, n, hp as i32, w / (c.hp.1 - c.hp.0 + 1) as f32, &mut out);
            }
            // (The average doesn't stop at a knock-out.)
            for k in 0..n {
                for (crit, q) in [(0, 1.0 - c.crit), (1, c.crit)] {
                    out.1 += (0..16).map(|r| w * q * c.hits[crit][k].rolls.damage(r) as f32 / 16.0).sum::<f32>();
                }
            }
        }
        out
    }

    #[test]
    fn chances_are_those_of_every_roll() {
        for (n, hp) in [(1, (57, 57)), (1, (50, 63)), (2, (115, 115)), (2, (110, 121)), (3, (150, 151))] {
            for low in [1, n] {
                let mut counts = [0; 11];
                (counts[low], counts[n]) = (2, 3);
                let (plain, crits) = (hits(60, n, hp.1), hits(90, n, hp.1));
                let c = case([&plain, &crits], counts, 1.0 / 24.0, hp);
                let (ko, mean) = count(&c);
                let got = chances(&c);
                assert!((got.ko - ko).abs() < 1e-3, "{n} hits, {hp:?}: {} not {ko}", got.ko);
                assert!((got.mean - mean).abs() < 0.05, "{n} hits: {} not {mean}", got.mean);
            }
        }
    }

    #[test]
    fn a_substitute_breaks_by_its_own_hp() {
        let list = hits(60, 1, 150).iter().map(|h| Hit { on_substitute: true, ..*h }).collect::<Vec<_>>();
        // 51 to 60 damage against 55 HP left (110 half points).
        let c = Case {
            substitute: Some((110, 110)),
            ..case([&list, &list], [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0], 0.0, (150, 150))
        };
        let want = (0..16).filter(|&r| list[0].rolls.damage(r) >= 55).count() as f32 / 16.0;
        let got = chances(&c);
        assert_eq!((got.breaks, got.ko), (want, 0.0));
        assert!(want > 0.0 && want < 1.0);
    }
}
