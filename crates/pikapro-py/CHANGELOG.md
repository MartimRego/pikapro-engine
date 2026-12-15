# Changelog

Changes to the `pikapro` Python package. Before 1.0, a minor version may
break the API, and breaking changes are listed under "Changed (breaking)",
with what to do. The Rust
crates have their own [changelog](../../CHANGELOG.md).

## Unreleased

### Added

- `pikapro.move_data(format="gen9vgc")`: per-move static data as a dict of
  numpy arrays indexed by move ID (the move columns of `Battle.arrays()` and
  `names("moves")`): base power, accuracy (-1: never misses), type ID,
  category, priority, target, max PP, contact/protect/sound/multi-hit/spread
  flags, hit range, and drain/recoil fractions. `MOVE_CATEGORY_CODES` and
  `MOVE_TARGET_CODES` name its category and target codes.
- `pikapro.type_chart()`: the Gen 6+ type chart as a float64 `(18, 18)`
  attack-by-defense multiplier array, indexed by the type IDs of the
  `type1`/`type2` columns.

### Changed (breaking)

- `validate` rejects 24 Pokémon in Reg M-C (`gen9championsvgc2026regmc`
  and the other Reg M-C ids) besides its twelve items, as Showdown now
  does, and `regulations()` lists them in Reg M-C's `banned`: Cobalion,
  Cryogonal, Dondozo, Flamigo, Flygon, Grafaiai, Greninja-Bond,
  Grumpig, Heatran, Kecleon, Latias, Latios, Porygon-Z, Regice,
  Regidrago, Regieleki, Regigigas, Regirock, Registeel, Seviper,
  Tatsugiri, Terrakion, Virizion and Zangoose.

### Changed

- Checked against Pokémon Showdown's master at commit `7aa073f`
  (2026-12-05), up from `fa76963`. Champions battles follow Showdown's
  changes: Flash Fire's boost lasts until its holder leaves the field
  (with a `-start` line, and Baton Pass no longer passes it), a
  commanding Tatsugiri is no move's target (spread moves and Pressure
  included), and Order Up no longer boosts once its Tatsugiri has
  fainted.
- `RandomTeams(mode="sets")`'s teams for a seed differ from 0.3.0's
  outside the random battles: the sets follow Showdown's (Champions' for
  Reg M-D). In `gen9randombattle`, seeds that draw a Tatsugiri give
  other teams: the generator now draws its forme.
- `validate` in Champions: Greninja-Bond and Tatsugiri-Stretchy use
  their base species' learnsets, and Greninja-Bond is no longer
  event-only, so a team with either may validate differently.

## 0.3.0 (2026-12-02)

### Changed (breaking)

- `championsvgc` and `championsbss` are the current Champions
  regulation, Reg M-D, up from Reg M-C: `validate` checks teams as Reg
  M-D, and the battle header names it.
- Reg M-B (`gen9championsvgc2026regmb`, its best-of-3, and VGC Arena's
  suffixed ladders such as `…regmbots`) is refused: `ChannelSession`,
  `ChannelSeries`, `Battle`, `validate`, `TeamPool`, `RandomTeams` and
  `VecEnv` raise `ValueError` saying it runs on Showdown's frozen
  `championsregmb` mod, which pikapro doesn't model (0.2.0 read it as
  championsvgc, Reg M-C). BSS Reg M-B, gone from Showdown, isn't read
  either.
- A Champions format's `format` (`Battle`, `BattlePool`, `RandomTeams`,
  `TeamPool`, `VecEnv` and its `config`, `ChannelSession`,
  `ChannelSeries`, a view's `format`, `BattleView.format`) is an id that
  reads back as the same regulation: `championsvgc` and `championsbss`
  in the current regulation, the regulation's Showdown id in another
  (`gen9championsvgc2026regmc`). So `VecEnv(**env.config)` and
  `pikapro.rl.replay(env.format, record)` keep a Reg M-C environment's
  regulation. `VecEnv.format` is this id, not the string given. To tell
  regulations apart, read `regulation` (on `Battle`, `TeamPool`,
  `RandomTeams` and the sessions) rather than comparing `format` with
  `"championsvgc"`.
- A `TeamPool` or `RandomTeams` of one Champions regulation is refused
  in an environment or `BattlePool` of another (a pool validated for
  Reg M-D may hold what Reg M-C bans); the message names both
  regulations.
- `pikapro.compat.poke_env`'s Showdown id for `championsvgc` and
  `championsbss` is `gen9championsvgc2026regmd` / `gen9championsbssregmd`
  (was `…regmc`). To play Reg M-C through poke-env, pass its Showdown id.
- `validate` checks `gen9ou` teams with Roaring Moon in the Uber tier
  again, as Showdown does: a `gen9ou` team with Roaring Moon fails.

### Added

- `pikapro.regulations()`: Pokémon Champions' regulations (M-C and M-D),
  each with its Showdown format ids, its bans and whether it is the
  current one. A regulation's VGC and BSS ids are format ids everywhere
  (`pikapro.validate(team, "gen9championsvgc2026regmc")` checks Reg
  M-C's banlist); `validate` checks a best-of-3 id's team as its VGC
  format.
- `regulation` on `Battle`, `TeamPool`, `RandomTeams`, `ChannelSession`
  and `ChannelSeries`: the format's Champions regulation (`"M-D"`),
  `None` outside Champions. A series' sessions must be in its
  regulation.

### Changed

- Dex IDs are append-only across Showdown versions: an existing ID never
  changes meaning, and new entries get the next ID of their table
  (Special Order is ability 318). `names()` tables only grow.
- Checked against Pokémon Showdown's master at commit `fa76963`
  (2026-12-02), up from `5b88c47`. Battles follow Showdown's changes:
  - Ghost types' immunity to trapping is checked by the trapping moves:
    Block and Mean Look say `-immune`, Jaw Lock traps neither Pokémon if
    either is a Ghost type or already trapped, and No Retreat gives a
    Ghost type the `trapped` volatile without keeping it in.
  - Champions' December 2026 balance changes: Flash Fire also boosts a
    Mega and survives Mega Evolution, silently; Stalwart goes through a
    substitute; Toxic Boost doubles physical moves; five moves' accuracy
    and Rock Slide's flinch chance change.
  - Champions: moves aimed at a commanding Tatsugiri are redirected;
    Greninja-Bond Mega Evolves; Tatsugiri's Megas have Special Order.
- Champions data follows v1.3.0: 32 more legal species (among them
  Heatran, Latias, Latios and Tatsugiri with their Megas), ten moves and
  twelve items; the generated teams follow.

### Fixed

- A view's item no longer shows as an eaten Leppa Berry after Cud Chew
  ate one again that a Fling had fed it: the held item stays what it
  was.

## 0.2.0 (2026-11-19)

### Changed

- Checked against Pokémon Showdown's master at commit `5b88c47`
  (2026-11-18), up from `a5df827`. Battles follow Showdown's changes
  since then, among them:
  - A Pokémon about to switch out after U-turn, Volt Switch, Eject Button
    or Emergency Exit gets Showdown's pre-switch update when the switch
    request is made, which can draw on a speed tie, and a fainted Pokémon
    keeps its status when its side has nothing left to switch in (issue
    #2).
  - In doubles, a switch during the turn can't bring in the Pokémon the
    partner's switch already chose; the legal actions follow.
  - No Retreat traps with a `trapped` volatile and, if the Pokémon is
    already trapped or a Ghost type, doesn't stop it being used again
    (in Champions it does, silently).
  - Struggle recoils off a hit that dealt no damage; Future Sight no
    longer removes Endure; Baneful Bunker's poison counts as its move's
    (Poison Puppeteer confuses); Emergency Exit doesn't activate when
    recoil knocks its holder out.
  - Champions: Sheer Force no longer stops Eject Button, Red Card,
    Pickpocket, Berserk, Anger Shell, Color Change or Emergency Exit;
    Last Resort is disabled until the other moves were used; a Mega Sol
    Electro Shot charges in rain; Encore and Curse follow Showdown's
    fixes.
  - Rule lines and validation messages say "Pokemon".
- `validate` follows Showdown's validator: `gen9ou` reports OHKO Clause
  and Sleep Moves Clause moves as banned moves, and chainbreeding goes
  through up to three fathers.
- The random-battle sets follow Showdown's October balance patch, and
  the team pools for Champions and Gen 9 doubles are drawn again, so
  generated teams for a seed differ from 0.1.0's.
- A `VecEnv` step is about 7% faster and battles simulate a few percent
  faster (2–6% measured); the speed-ups change no results, only the
  Showdown changes above do. The `basic` observation is about a quarter
  cheaper to encode, with the same output for the same battle.

### Fixed

- A Pokémon able to both Terastallize and Mega Evolve in doubles (Power
  Construct Zygarde holding Zygardite, once Zygarde-Complete) no longer
  stops the battle with a `RuntimeError` (`StackVec capacity 32
  exceeded`) when its legal actions are listed.
- `python -m pikapro.showdown --log-json` no longer drops the "challenge
  interrupted", "challenge too soon" and "from_user ignored" records
  (their `user` field clashed with the record's own). The other player
  is now `opponent` in the two challenge records and `from_user` in the
  third.

## 0.1.0 (2026-11-10)

The first release, checked against Pokémon Showdown's master at commit
`a5df827`. Formats: `championsvgc`, `championsbss`, `gen9vgc`,
`gen9ou` (Smogon's `[Gen 9] OU`), `gen9randombattle`, `gen9randomdoublesbattle`, `gen9singles` and `gen9doubles`. Modules: `pikapro`, `pikapro.rl`,
`pikapro.showdown` and `pikapro.compat.poke_env`. Wheels for CPython 3.10
and later (abi3) on Linux, macOS and Windows; an sdist that builds with
Rust 1.88 or later. `ACTION_SPACE_VERSION` is 1.

### Known limitations

- No free-threaded (3.13t, 3.14t) wheels.
- The poke-env bridge follows one poke-env minor version (0.16).
