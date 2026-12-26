//! Whether the obs3 encoding is blind to anything a player can see: every
//! field of the player's view is changed in turn, and the changes that leave
//! the encoding as it was are listed. For tests.
//!
//! The what-if answers are left out of it: a field must show by itself, not
//! by chance through a damage number. The field lists are complete by
//! construction (`parts!` names every field or doesn't compile).

use pikapro::data::{
    AbilityId, BoostId, ItemId, MoveId, MoveTarget, Nature, SpeciesId, StatBoosts, Stats, Type, TypeSet,
};
use pikapro::probe::{Durations, Known, KnownDuration, Presence};
use pikapro::state::*;
use pikapro::util::StackVec;
use pikapro::{BattleState, Gender, Gimmicks};

/// A value with other values one part away from it.
pub(crate) trait Parts: Copy {
    /// Calls `f` with the name and result of each change of one part.
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self));
}

macro_rules! numbers {
    ($($t:ty)*) => {$(
        impl Parts for $t {
            fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
                f(name, if *self == <$t>::MAX { 0 } else { self + 1 });
            }
        }
    )*};
}
numbers!(u8 u16 u32 i32);

/// (Places go from -2 to 2.)
impl Parts for i8 {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        f(name, if *self >= 2 { self - 1 } else { self + 1 });
    }
}

macro_rules! ids {
    ($($t:ident)*) => {$(
        impl Parts for $t {
            fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
                f(name, $t(if self.0 > 5 { self.0 - 1 } else { self.0 + 1 }));
            }
        }
    )*};
}
ids!(MoveId ItemId AbilityId SpeciesId);

/// One of a list: the next, and none twice.
macro_rules! one_of {
    ($($t:ident: $list:expr;)*) => {$(
        impl Parts for $t {
            fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
                let list = $list;
                let i = list.iter().position(|x| x == self).unwrap_or(0);
                f(name, list[(i + 1) % list.len()]);
            }
        }
    )*};
}
one_of! {
    bool: [false, true];
    SideId: SideId::BOTH;
    Type: [Type::Normal, Type::Fire, Type::Water, Type::Dark, Type::Fairy];
    Nature: Nature::ALL;
    Gender: [Gender::Male, Gender::Female, Gender::Genderless];
    MoveTarget: MoveTarget::ALL;
    BoostId: BoostId::ALL;
    MoveResult: [MoveResult::Undefined, MoveResult::Null, MoveResult::Failed, MoveResult::Succeeded];
    SideCondition: SideCondition::ALL;
    SlotCondition: [SlotCondition::Wish, SlotCondition::HealingWish, SlotCondition::LunarDance,
        SlotCondition::RevivalBlessing, SlotCondition::FutureMove];
    Weather: [Weather::Sun, Weather::Rain, Weather::Sand, Weather::Snow, Weather::HarshSun, Weather::HeavyRain,
        Weather::StrongWinds];
    Terrain: [Terrain::Electric, Terrain::Grassy, Terrain::Misty, Terrain::Psychic];
    PseudoWeather: [PseudoWeather::TrickRoom, PseudoWeather::Gravity, PseudoWeather::MagicRoom,
        PseudoWeather::WonderRoom, PseudoWeather::FairyLock, PseudoWeather::EchoedVoice];
}

impl Parts for Status {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        match *self {
            Status::Freeze { turns } => f(&format!("{name}.freeze"), Status::Freeze { turns: turns + 1 }),
            Status::Toxic { counter } => f(&format!("{name}.toxic"), Status::Toxic { counter: (counter + 1) % 16 }),
            Status::Sleep { turns } => f(&format!("{name}.sleep"), Status::Sleep { turns: turns + 1 }),
            _ => {}
        }
        for s in [
            Status::None,
            Status::Burn,
            Status::Paralysis,
            Status::Poison,
            Status::Freeze { turns: 2 },
            Status::Toxic { counter: 1 },
            Status::Sleep { turns: 2 },
        ] {
            if core::mem::discriminant(&s) != core::mem::discriminant(self) {
                f(name, s);
            }
        }
    }
}

impl Parts for SwitchFlag {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        for s in [SwitchFlag::None, SwitchFlag::True, SwitchFlag::Fainted, SwitchFlag::Move(MoveId(3))] {
            if s != *self {
                f(name, s);
            }
        }
    }
}

impl Parts for Volatiles {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        let mut all = Volatiles::default();
        all.set(!0);
        for bit in (0..128).filter(|b| all.has(1 << b)) {
            let mut v = *self;
            if v.has(1 << bit) {
                v.clear(1 << bit)
            } else {
                v.set(1 << bit)
            }
            f(&format!("{name}.bit{bit}"), v);
        }
        // The first becomes the last.
        let first = self.in_order().next();
        if let Some(first) = first.filter(|_| self.in_order().count() > 1) {
            let mut v = *self;
            v.clear(first);
            v.set(first);
            f(&format!("{name}.order"), v);
        }
    }
}

impl Parts for Gimmicks {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        f(&format!("{name}.tera"), Gimmicks(self.0 ^ pikapro::Gimmick::Terastallize as u8));
        f(&format!("{name}.mega"), Gimmicks(self.0 ^ pikapro::Gimmick::MegaEvolve as u8));
    }
}

impl Parts for EndlessState {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        f(&format!("{name}.set"), EndlessState::of_set(!self.set_berry(), self.set_cycle()));
    }
}

impl<T: Parts> Parts for Stats<T> {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        self.0.changes(name, &mut |n, v| f(n, Stats(v)));
    }
}

impl<T: Parts, const N: usize> Parts for [T; N] {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        for i in 0..N {
            self[i].changes(&format!("{name}[{i}]"), &mut |n, v| {
                let mut all = *self;
                all[i] = v;
                f(n, all);
            });
        }
    }
}

impl<T: Parts + Default + PartialEq, const N: usize> Parts for StackVec<T, N> {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        for i in 0..self.len() {
            self[i].changes(&format!("{name}[{i}]"), &mut |n, v| {
                let mut all = *self;
                all[i] = v;
                f(n, all);
            });
        }
        if self.len() > 1 && self[0] != self[1] {
            let mut all = *self;
            (all[0], all[1]) = (self[1], self[0]);
            f(&format!("{name}.order"), all);
        }
        if self.len() < N {
            let mut all = *self;
            all.push(T::default());
            f(&format!("{name}.more"), all);
        }
    }
}

/// Something to turn a `None` into.
trait Some_ {
    fn some() -> Self;
}
macro_rules! some {
    ($($t:ty: $v:expr;)*) => {$( impl Some_ for $t { fn some() -> Self { $v } } )*};
}
some! {
    u8: 1; bool: true; MoveId: MoveId(5); ItemId: ItemId(5); SpeciesId: SpeciesId(5); Type: Type::Water;
    TypeSet: TypeSet::mono(Type::Water); Position: Position::new(SideId::P2, 1); Weather: Weather::Rain;
    Terrain: Terrain::Grassy; MoveTarget: MoveTarget::Any; StatBoosts: StatBoosts::new([1; 7]);
    FutureMove: FutureMove { move_id: MoveId(5), ..Default::default() };
    TransformBase: TransformBase {
        species: SpeciesId(5), own_species: SpeciesId(5), moves: StackVec::new(), stats: Stats::splat(50),
        types: TypeSet::mono(Type::Water), base_types: TypeSet::mono(Type::Water),
    };
}
impl<A: Some_, B: Some_> Some_ for (A, B) {
    fn some() -> Self {
        (A::some(), B::some())
    }
}
impl Some_ for SideId {
    fn some() -> Self {
        SideId::P2
    }
}

impl<T: Parts + Some_> Parts for Option<T> {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        match self {
            None => f(name, Some(T::some())),
            Some(x) => {
                f(name, None);
                x.changes(name, &mut |n, v| f(n, Some(v)));
            }
        }
    }
}

impl<A: Parts, B: Parts> Parts for (A, B) {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        self.0.changes(&format!("{name}.0"), &mut |n, v| f(n, (v, self.1)));
        self.1.changes(&format!("{name}.1"), &mut |n, v| f(n, (self.0, v)));
    }
}

macro_rules! parts {
    ($t:ident { $($field:ident),* $(,)? }) => {
        impl Parts for $t {
            fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
                let $t { $($field: _),* } = self;
                $(self.$field.changes(&format!("{name}.{}", stringify!($field)), &mut |n, v| {
                    f(n, $t { $field: v, ..*self })
                });)*
            }
        }
    };
}
parts!(TypeSet { primary, secondary });
parts!(StatBoosts { stages, order });
parts!(Position { side, slot });
parts!(Boosts { atk, def, spa, spd, spe, accuracy, evasion });
parts!(AbilityState {
    ending,
    unnerved,
    fallen,
    busted,
    seek,
    embodied,
    resisted,
    slow_start,
    choice_lock,
    checked,
    type_changed,
    opportunist,
    gluttony,
    berry_weaken,
    cud_chew_berry,
    cud_chew_counter,
});
parts!(ItemState {
    umbrella_inactive,
    white_herb,
    eject,
    mirror_herb_ready,
    mirror_herb_boosts,
    mirror_herb_keys,
    booster_started,
});
parts!(TransformBase { species, own_species, moves, stats, types, base_types });
parts!(DamagedBy { side, id, slot, damage, shown, looked, this_turn });
parts!(MoveRecord { times_attacked, damaged_by, hit_targets, used_moves, base_used_moves });
parts!(FutureMove { move_id, source_side, source_id, ending_turn });
parts!(MoveSlot { id, pp, max_pp, disabled, target });
parts!(VolatileCounters {
    confusion,
    must_recharge,
    taunt,
    encore,
    encore_move,
    disable,
    disable_move,
    fury_cutter,
    fury_cutter_duration,
    hurt_this_turn,
    stats_lowered_this_turn,
    damaged_by,
    settled,
    move_this_turn,
    move_last_turn,
    times_attacked,
    two_turn,
    charge_move,
    charging,
    charge_target_loc,
    locked_move,
    locked_true_duration,
    locked_move_id,
    uproar,
    rollout,
    rollout_hits,
    priority_charge,
    lost_focus,
    counter_slot,
    counter_damage,
    mirror_coat_slot,
    mirror_coat_damage,
    substitute_hp_halves,
    partially_trapped,
    partially_trapped_move,
    partially_trapped_by,
    trapped_by,
    leech_seed_slot,
    yawn,
    yawn_source,
    perish_song,
    attract_by,
    syrup_bomb,
    syrup_bomb_by,
    octolock_by,
    throat_chop,
    heal_block,
    magnet_rise,
    destiny_bond_ko_by,
    types,
    added_type,
    apparent_types,
    type_unknown,
    attacked_by,
    last_move_used,
    stockpile_layers,
    stockpile_def,
    stockpile_spd,
    dragon_cheer_dragon,
    lock_on,
    lock_on_turns,
    sparkling_aria,
    stats_raised_this_turn,
    helping_hand,
    redirect_order,
    ally_switch,
    ally_switch_counter,
    transform,
    mimic_slot,
    mimic_original,
    apparent_type_stale,
    tera_apparent,
    ability_order,
    item_order,
    choice_lock,
    ability_state,
    item_state,
    hurt_hp,
    bound_divisor,
    metronome_move,
    metronome_count,
    paradox_stat,
    paradox_booster,
    commanded_by,
    micle_berry,
    gem,
});
parts!(PokemonState {
    id,
    species,
    level,
    base_types,
    species_types,
    types,
    tera_type,
    terastallized,
    stellar_boosted,
    tera_blocked,
    ability,
    item,
    stats,
    set_stats,
    evs,
    ivs,
    nature,
    hp,
    status,
    sleep_source_ally,
    boosts,
    moves,
    volatiles,
    volatile_counters,
    record,
    protect_counter,
    stall_turns,
    active_turns,
    last_move,
    last_move_target,
    last_move_target_loc,
    active_move_actions,
    speed,
    switch_flag,
    force_switch_flag,
    skip_before_switch_out,
    base_species,
    base_ability,
    last_item,
    used_item_this_turn,
    ate_berry,
    trapped,
    trap_released,
    effect_disabled,
    sword_boost,
    shield_boost,
    syrup_triggered,
    show_cure,
    hero_message_displayed,
    bond_triggered,
    illusion,
    illusion_apparent,
    being_called_back,
    set_species,
    set_ability,
    forme_regression,
    prankster_boosted,
    can_mega_evo,
    endless,
    gender,
});
parts!(Wish { starting_turn, hp, wisher, wisher_id });
parts!(SlotConditions { wish, order, targeted });
parts!(SideConditions {
    tailwind,
    reflect,
    light_screen,
    aurora_veil,
    safeguard,
    mist,
    wide_guard,
    quick_guard,
    stealth_rock,
    spikes,
    toxic_spikes,
    sticky_web,
    fire_pledge,
    grass_pledge,
    water_pledge,
    order,
    slots,
    pledge_combo,
});
parts!(SideState {
    team,
    active,
    conditions,
    gimmicks_used,
    total_fainted,
    fainted_this_turn,
    fainted_last_turn,
    future_moves,
});
parts!(FieldState {
    weather,
    weather_turns,
    terrain,
    terrain_turns,
    trick_room_turns,
    echoed_voice_turns,
    echoed_voice_multiplier,
    last_successful_move,
    fairy_lock_turns,
    gravity_turns,
    magic_room_turns,
    wonder_room_turns,
    magic_room_source,
    pseudo_order,
    weather_source,
    pseudo_targeted,
    illusion_level_hint,
});
parts!(BattleState { turn, sides, field });
parts!(Known { presence, hp, substitute, since, led, maybe_illusion, surely_illusion, flinch });
parts!(Durations { sleep, confusion, locked, trapped });
parts!(KnownDuration { elapsed, min_left, max_left, ends_next });

impl Parts for Presence {
    fn changes(&self, name: &str, f: &mut dyn FnMut(&str, Self)) {
        for p in [Presence::Sure, Presence::Maybe(500), Presence::Maybe(667), Presence::Absent] {
            if p != *self {
                f(name, p);
            }
        }
    }
}
