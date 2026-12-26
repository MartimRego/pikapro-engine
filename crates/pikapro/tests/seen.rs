//! What a player can know ([`Battle::as_seen_by`]) and the what-if answers
//! ([`pikapro::probe::Prober`]).

mod common;

use common::{mon, move_1, move_action, singles, turn};
use pikapro::data::gen9::{abilities as a, items as i, moves as m, species as s};
use pikapro::probe::Prober;
use pikapro::state::Status;
use pikapro::{Battle, Choice, Position, Request, SideId};

const ME: Position = Position::new(SideId::P1, 0);
const FOE: Position = Position::new(SideId::P2, 0);

/// What `side` can know, to compare.
fn view(battle: &Battle, side: SideId) -> String {
    let seen = battle.as_seen_by(side);
    format!("{:?} {:?} {:?} {:?} {:?}", seen.battle.state(), seen.teams, seen.known, seen.durations, seen.left)
}

fn log(battle: &Battle, side: SideId) -> Vec<(u8, u16)> {
    // (Enough here: what each Pokémon's HP shows as.)
    let team = &battle.state().side(side.foe()).team;
    team.iter().map(|p| ((100 * p.hp as u32).div_ceil(p.max_hp() as u32) as u8, p.max_hp())).collect()
}

#[test]
fn hp_is_known_as_the_percentage_shown() {
    // Rough: Seismic Toss takes 50 or 51 of Blissey's many HP.
    let play = |level: u8| {
        let mut b =
            singles(vec![mon(s::BLISSEY, level, &[m::SEISMIC_TOSS])], vec![mon(s::BLISSEY, 100, &[m::GROWL])], 1);
        turn(&mut b, move_1(), move_1());
        b
    };
    let (x, y) = (play(50), play(51));
    let hp = |b: &Battle| b.state().at(FOE).unwrap().hp;
    assert_eq!(hp(&x), hp(&y) + 1);
    assert_eq!(log(&x, SideId::P1), log(&y, SideId::P1), "the same percentage");
    let (p, q) = (x.as_seen_by(SideId::P1), y.as_seen_by(SideId::P1));
    assert_eq!(p.known[1][0].hp, q.known[1][0].hp);
    assert!((p.known[1][0].hp.0..=p.known[1][0].hp.1).contains(&hp(&x)));
    assert_eq!(p.battle.state().at(FOE).unwrap().hp, q.battle.state().at(FOE).unwrap().hp);
    // Its own player knows it.
    assert_ne!(view(&x, SideId::P2), view(&y, SideId::P2));
}

#[test]
fn sleep_drawn_in_secret_stays_secret() {
    let asleep = |seed| {
        let mut b = singles(vec![mon(s::BLISSEY, 50, &[m::SPORE])], vec![mon(s::BLISSEY, 50, &[m::GROWL])], seed);
        turn(&mut b, move_1(), move_1());
        b
    };
    let drawn = |b: &Battle| match b.state().at(FOE).unwrap().status {
        Status::Sleep { turns } => turns,
        _ => panic!("not asleep"),
    };
    let first = asleep(1);
    let other = (2..60).map(asleep).find(|b| drawn(b) != drawn(&first)).expect("durations differ");
    for side in SideId::BOTH {
        assert_eq!(view(&first, side), view(&other, side));
    }
}

#[test]
fn what_the_foe_chose_stays_secret_mid_turn() {
    // U-turn asks for a switch before the foe has moved.
    let play = |pick: u8| {
        let mut b = singles(
            vec![mon(s::JOLTEON, 100, &[m::U_TURN]), mon(s::SNORLAX, 100, &[m::TACKLE])],
            vec![mon(s::SNORLAX, 50, &[m::TACKLE, m::GROWL])],
            1,
        );
        turn(&mut b, move_1(), Choice::single(move_action(pick)));
        assert!(matches!(b.request(SideId::P1), Request::ForceSwitch { .. }));
        b
    };
    let (x, y) = (play(0), play(1));
    assert_eq!(view(&x, SideId::P1), view(&y, SideId::P1));
    let queued = |b: &Battle, side| format!("{:?}", b.as_seen_by(side).battle.queued());
    assert_eq!(queued(&x, SideId::P1), queued(&y, SideId::P1));
    assert_ne!(queued(&x, SideId::P2), queued(&y, SideId::P2), "its own choice it knows");
}

#[test]
fn a_probe_never_touches_the_battle() {
    let b = singles(
        vec![mon(s::GARCHOMP, 50, &[m::EARTHQUAKE, m::SWORDS_DANCE, m::OUTRAGE, m::PROTECT])],
        vec![mon(s::BLISSEY, 50, &[m::GROWL])],
        1,
    );
    let before = format!("{:?}", b.state());
    let mut p = Prober::new(&b);
    let first: Vec<_> = (0..4).map(|k| p.probe(ME, k, FOE)).collect();
    let again: Vec<_> = (0..4).map(|k| p.probe(ME, k, FOE)).collect();
    assert_eq!(first, again, "nor itself");
    assert_eq!(before, format!("{:?}", b.state()));
}

#[test]
fn several_hits_critical_hits_and_immunity() {
    let b = singles(
        vec![mon(s::GARCHOMP, 50, &[m::ROCK_BLAST, m::EARTHQUAKE, m::FISSURE, m::SCALE_SHOT])],
        vec![mon(s::CHARIZARD, 50, &[m::GROWL])],
        1,
    );
    let mut p = Prober::new(&b);
    let at = |x: pikapro::probe::MoveProbe| x.targets[2];
    let blast = p.probe(ME, 0, FOE).unwrap();
    assert_eq!(blast.hits, (2, 5));
    let hp = b.state().at(FOE).unwrap().hp as u32;
    assert!(at(blast).max >= hp && at(blast).max_crit > at(blast).max);
    // Two hits leave it standing (7 times in 20) unless one is critical;
    // three do not.
    assert!(2 * at(blast).max / 3 < hp && at(blast).min * 3 / 2 >= hp);
    assert!((0.65..0.69).contains(&at(blast).ko));
    let quake = p.probe(ME, 1, FOE).unwrap();
    assert!(!at(quake).works && at(quake).max == 0, "it flies");

    // Shell Armor and Battle Armor take no critical hits.
    let shell = vec![mon(s::BLASTOISE, 50, &[m::GROWL]).with_ability(a::SHELL_ARMOR)];
    let b = singles(vec![mon(s::GARCHOMP, 50, &[m::ROCK_BLAST])], shell, 1);
    let blast = Prober::new(&b).probe(ME, 0, FOE).unwrap();
    assert_eq!((at(blast).max, blast.crit_chance()), (at(blast).max_crit, 0.0));
}

#[test]
fn a_focus_sash_holds_at_full_hp_only() {
    let foe = || vec![mon(s::PIKACHU, 50, &[m::GROWL]).with_item(i::FOCUS_SASH)];
    let mut b = singles(vec![mon(s::GARCHOMP, 100, &[m::EARTHQUAKE])], foe(), 1);
    let ko = |b: &Battle| Prober::of_seen(&b.as_seen_by(SideId::P1)).probe(ME, 0, FOE).unwrap().targets[2];
    let held = ko(&b);
    assert_eq!(held.ko, 0.0);
    assert!(held.max > held.lost as u32);
    turn(&mut b, move_1(), move_1());
    assert_eq!(ko(&b).ko, 1.0);
}
