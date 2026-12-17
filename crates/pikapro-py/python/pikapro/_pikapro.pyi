"""Type stubs for the `pikapro._pikapro` extension module (docs/python/api.md).

The extension's classes can't be subclassed (``@final``). Everything
public is re-exported by ``pikapro`` and ``pikapro.rl``: import it from there.
"""

from typing import Any, Literal, NoReturn, Optional, Sequence, TypedDict, Union, final

import numpy as np
import numpy.typing as npt

from .rl.view import BattleView

Side = Union[int, Literal["p1", "p2"]]
Perspective = Union[int, Literal["omniscient", "p1", "p2", "spectator"]]
Seed = Union[int, tuple[int, int, int, int], bytes]
TeamText = str
ChoiceLike = Union[int, Sequence[int], str, "Choice"]
# A regulation as `regulations()` gives it (a plain dict at run time).
_Regulation = TypedDict(
    "_Regulation",
    {"name": str, "current": bool, "vgc": str, "vgc_bo3": str, "bss": str, "banned": list[str]},
)

#: The columns of the Pokémon rows of the raw state arrays
#: (:meth:`Battle.arrays`, :meth:`BattlePool.state`).
POKEMON_COLUMNS: list[str]
#: The columns of the side rows of the raw state arrays.
SIDE_COLUMNS: list[str]
#: The columns of the field row of the raw state arrays.
FIELD_COLUMNS: list[str]
#: The ``status`` column's codes, by value.
STATUS_CODES: list[str]
#: The ``category`` codes of :func:`move_data`, by value.
MOVE_CATEGORY_CODES: list[str]
#: The ``target`` codes of :func:`move_data`, by value.
MOVE_TARGET_CODES: list[str]
#: The ``weather`` column's codes, by value (-1: none).
WEATHER_CODES: list[str]
#: The ``terrain`` column's codes, by value (-1: none).
TERRAIN_CODES: list[str]
#: The codes of :meth:`BattlePool.requests`, by value.
REQUEST_CODES: list[str]
#: The name of each of the 128 volatile bits (``""`` for an unused one).
VOLATILE_NAMES: list[str]

@final
class Record:
    """A typed engine value: a struct or an enum variant with fields.

    Fields are attributes and items, and always win: the record's own
    members start with an underscore. ``_variant`` is the Rust type or
    variant name. IDs are names, unit variants are strings (an enum's own
    ``None`` variant is ``"None"``), ``Option`` is the value or ``None``; a
    variant with unnamed fields has ``value`` or ``values``.
    """

    _variant: str
    def __getattr__(self, name: str) -> Any: ...
    def __getitem__(self, name: str, /) -> Any: ...
    def __contains__(self, name: str, /) -> bool: ...
    def _keys(self) -> list[str]: ...
    def _to_dict(self) -> dict[str, Any]: ...

@final
class SlotAction:
    """One active slot's action: ``SlotAction("move", 0, target=1,
    gimmick="terastallize")``, ``SlotAction("switch", 2)``,
    ``SlotAction("pass")``. ``target``: Showdown's location (1, 2 foes;
    -1, -2 the user's side). ``index``: move slot or team position,
    0-based."""

    def __init__(
        self,
        kind: Literal["move", "switch", "pass"],
        index: Optional[int] = None,
        target: Optional[int] = None,
        gimmick: Optional[Literal["terastallize", "mega"]] = None,
    ) -> None: ...
    @property
    def kind(self) -> Literal["move", "switch", "pass"]: ...
    @property
    def index(self) -> Optional[int]: ...
    @property
    def target(self) -> Optional[int]: ...
    @property
    def gimmick(self) -> Optional[str]: ...

@final
class Choice:
    """A side's choice; ``str(choice)`` is the Showdown choice string."""

    @staticmethod
    def team(order: Sequence[int]) -> Choice: ...
    @staticmethod
    def from_actions(actions: Sequence[SlotAction]) -> Choice: ...
    @property
    def kind(self) -> Literal["actions", "team"]: ...
    @property
    def actions(self) -> list[SlotAction]: ...
    @property
    def order(self) -> list[int]: ...

@final
class ActionSpace:
    """A format's stable action indexing (docs/python/simulator.md)."""

    def __init__(self, format: str) -> None: ...
    active: int
    targets: int
    gimmicks: list[str]
    slot_size: int
    joint_size: int
    bring: int
    preview_size: int
    size: int
    switch_base: int
    pass_index: int
    def decode(self, index: int) -> Choice: ...
    def encode(self, choice: Choice) -> int: ...
    def decode_slot(self, index: int) -> SlotAction: ...
    def encode_slot(self, action: SlotAction) -> int: ...
    def joint_index(self, slots: Sequence[int]) -> int: ...
    def split(self, index: int) -> list[int]: ...
    def preview_order(self, k: int) -> list[int]: ...
    def describe(self, index: int) -> str: ...
    def pair_legal(self, slot_masks: Sequence[bool], min_switches: int, a0: int, a1: int) -> bool: ...
    def pair_mask(self, masks: npt.ArrayLike, min_switches: npt.ArrayLike, a0: npt.ArrayLike) -> npt.NDArray[np.bool_]: ...

@final
class Battle:
    """One battle, created from a format id, two teams (Showdown export or
    packed text) and a seed (an int for the fast RNG, four 16-bit ints for
    Showdown's Gen 5 PRNG, or 32 bytes for its default sodium PRNG)."""

    def __init__(
        self,
        format: str,
        teams: Sequence[TeamText],
        seed: Optional[Seed] = None,
        *,
        log: bool = True,
        players: Optional[Sequence[str]] = None,
    ) -> None: ...
    format: str
    regulation: Optional[str]
    players: list[str]
    space: ActionSpace
    seed: Seed
    turn: int
    over: bool
    winner: Optional[int]
    result: Optional[Record]
    event_count: int
    def request_kind(self, side: Side) -> Literal["wait", "team_preview", "move", "force_switch"]: ...
    def request(self, side: Side) -> Record: ...
    def request_json(self, side: Side) -> str: ...
    def legal_actions(self, side: Side) -> list[int]: ...
    def legal_choices(self, side: Side) -> list[Choice]: ...
    def slot_actions(self, side: Side) -> list[list[int]]: ...
    def action_mask(self, side: Side) -> npt.NDArray[np.bool_]: ...
    def slot_mask(self, side: Side) -> npt.NDArray[np.bool_]: ...
    def submit(self, side: Side, choice: ChoiceLike) -> bool: ...
    def parse_choice(self, side: Side, choice: str) -> Choice: ...
    def choice_index(self, side: Side, choice: ChoiceLike) -> int: ...
    def forfeit(self, side: Side) -> None: ...
    def fork(self, seed: Optional[Seed] = None) -> Battle: ...
    def __copy__(self) -> Battle: ...
    def __deepcopy__(self, memo: Any, /) -> Battle: ...
    def events(self, start: int = 0) -> list[Any]: ...
    def log(self, perspective: Optional[Perspective] = None, start: int = 0) -> list[str]: ...
    def raw_log(self, start: int = 0) -> list[str]: ...
    def teams(self, packed: bool = False) -> list[str]: ...
    def header(self) -> list[str]: ...
    def state(self) -> Record: ...
    def arrays(self) -> tuple[npt.NDArray[np.int32], npt.NDArray[np.int32], npt.NDArray[np.int32]]: ...
    def open_team_sheets(self) -> list[str]: ...
    def view(self, side: Side) -> BattleView: ...
    def _view(self, side: Side) -> dict[str, Any]: ...

@final
class RandomPolicy:
    """Uniformly random legal choices (``pikapro play --seed S`` uses
    ``RandomPolicy(S ^ 0x5EED)``)."""

    def __init__(self, seed: int) -> None: ...
    def choose(self, battle: Battle, side: Side) -> Optional[Choice]: ...

@final
class RandomTeams:
    """Random teams from pikapro-teams, for one preset and mode; pass it as
    a BattlePool's ``teams`` for fresh teams every episode. Teams pass
    Showdown's validator except for ``mode="sets"`` in ``gen9randombattle``
    and ``gen9randomdoublesbattle``: that is Showdown's random-battle team
    generator, exactly (``team(seed)`` is Showdown's team for the seed
    ``gen5,<seed in 16 hex digits>``), and nothing validates its teams."""

    def __init__(
        self,
        format: str,
        mode: Literal["uniform", "sets"] = "uniform",
        *,
        level: Optional[int] = None,
        team_size: Optional[int] = None,
        spreads: Literal["competitive", "showdown"] = "competitive",
        species: Optional[Sequence[str]] = None,
        moves: Optional[Sequence[str]] = None,
        abilities: Optional[Sequence[str]] = None,
        items: Optional[Sequence[str]] = None,
    ) -> None: ...
    format: str
    regulation: Optional[str]
    mode: str
    def team(self, seed: int, packed: bool = False) -> str: ...
    def pair(self, seed: int, packed: bool = False) -> list[str]: ...

@final
class BattlePool:
    """``n`` battles stepped per call on Rust threads, GIL released."""

    def __init__(
        self,
        format: str,
        teams: Union[
            Literal["sets", "uniform", "random"], Sequence[TeamText], Sequence[Sequence[TeamText]], RandomTeams
        ],
        n: int,
        seed: int = 0,
        threads: Optional[int] = None,
        *,
        log: bool = False,
        autoreset: Optional[Literal["same_step", "next_step", "off"]] = "next_step",
        spin_us: int = 100,
    ) -> None: ...
    n: int
    threads: int
    autoreset: Optional[str]
    format: str
    space: ActionSpace
    def __len__(self) -> int: ...
    def step(
        self, actions: npt.ArrayLike
    ) -> tuple[npt.NDArray[np.int8], npt.NDArray[np.bool_], npt.NDArray[np.int8], npt.NDArray[np.uint8]]: ...
    def final_state(self) -> dict[str, npt.NDArray[Any]]: ...
    def masks(self, kind: Literal["choice", "slots", "preview"] = "choice") -> npt.NDArray[np.bool_]: ...
    def requests(self) -> npt.NDArray[np.int8]: ...
    def sample_random(self, mode: Literal["choice", "slots"] = "choice") -> npt.NDArray[np.int64]: ...
    def play_random(self, battles: int) -> dict[str, float]: ...
    def state(self) -> tuple[npt.NDArray[np.int32], npt.NDArray[np.int32], npt.NDArray[np.int32]]: ...
    def reset(self, indices: Optional[Sequence[int]] = None) -> None: ...
    def take_errors(self) -> list[tuple[int, int, str]]: ...
    def battle(self, i: int) -> Battle: ...
    def episodes(self) -> npt.NDArray[np.uint64]: ...
    def seeds(self) -> npt.NDArray[np.uint64]: ...
    def finished(self) -> dict[str, int]: ...

def formats() -> list[str]: ...
def regulations() -> list[_Regulation]: ...
def sample_team(format: str) -> str: ...
def pack(team: str, format: str) -> str: ...
def export(team: str, format: str) -> str: ...
def validate(team: str, format: str) -> list[str]: ...
def names(table: Literal["species", "moves", "abilities", "items", "types"], format: str = "gen9vgc") -> list[str]: ...
def move_data(format: str = "gen9vgc") -> dict[str, npt.NDArray[Any]]: ...
def obs2_encode(battle: Battle, side: int) -> dict[str, npt.NDArray[Any]]: ...
def obs2_encode_batch(battles: list[Battle], sides: list[int]) -> dict[str, npt.NDArray[Any]]: ...
def type_chart() -> npt.NDArray[np.float64]: ...
def to_id(text: str) -> str: ...
def _wilson(wins: int, losses: int, ties: int, z: float = 1.96) -> tuple[float, float]: ...
def _panic(message: str) -> NoReturn: ...

# -- pikapro.rl (wrapped by python/pikapro/rl) ------------------------------------------

@final
class TeamPool:
    """A validated team pool for one format (see ``pikapro.rl.teams``)."""

    def __init__(self, texts: Sequence[str], format: str, labels: Optional[Sequence[str]] = None) -> None: ...
    format: str
    regulation: Optional[str]
    labels: list[str]
    rejected: list[tuple[int, str, list[str]]]
    def __len__(self) -> int: ...
    def team(self, i: int, packed: bool = False) -> str: ...
    def teams(self, packed: bool = False) -> list[str]: ...

@final
class _ChannelSession:
    """The session behind ``pikapro.rl.ChannelSession``."""

    def __init__(
        self,
        format_id: str,
        *,
        observation: str = "basic",
        masks: str = "factored",
        switch_by: str = "row",
        username: Optional[str] = None,
        hp: str = "percent",
        team: Optional[str] = None,
        series: Optional[_ChannelSeries] = None,
    ) -> None: ...
    def feed(self, line: str) -> None: ...
    def feed_many(self, lines: list[str]) -> None: ...
    needs_action: bool
    request_kind: str
    finished: bool
    winner: Optional[str]
    winner_side: Optional[str]
    side: Optional[str]
    format: str
    regulation: Optional[str]
    turn: int
    unknown_lines: list[str]
    unknown_count: int
    unknown_names: int
    error: Optional[str]
    observation: dict[str, Any]
    mask_width: int
    actions_per_player: int
    min_switches: int
    series_row: Optional[tuple[int, int, int, int]]
    def obs(self) -> npt.NDArray[np.float32]: ...
    def _view(self) -> dict[str, Any]: ...
    def mask(self) -> npt.NDArray[np.bool_]: ...
    def choice(self, actions: Sequence[int]) -> str: ...
    def choose_builtin(self, name: str, seed: int) -> str: ...
    def settle_series(self, winner: Optional[str] = None, tie: bool = False) -> None: ...

@final
class _ChannelSeries:
    """The series behind ``pikapro.rl.ChannelSeries``."""

    def __init__(self, format_id: str, best_of: Optional[int] = None) -> None: ...
    best_of: int
    game: int
    wins: tuple[int, int]
    ties: int
    result: Optional[str]
    over: bool
    recorded: int
    format: str
    regulation: Optional[str]
    def record(self, session: _ChannelSession, winner: Optional[str] = None, tie: bool = False) -> None: ...
    def settle(self, winner: Optional[str] = None, tie: bool = False) -> None: ...

@final
class _VecEnv:
    """The vector environment behind ``pikapro.rl.VecEnv``."""

    def __init__(
        self,
        format: str,
        n: int,
        teams: Any,
        *,
        threads: Optional[int] = None,
        seed: int = 0,
        opponent: Any = None,
        reward: str = "terminal",
        ko_weight: float = 0.1,
        max_turns: Optional[int] = None,
        observation: str = "basic",
        masks: str = "factored",
        switch_by: str = "row",
        autoreset: str = "next_step",
        ots: float = 0.0,
        ots_view: str = "both",
        randomize_sides: bool = False,
        series: Optional[int] = None,
        observe_builtin: bool = False,
        preview: str = "learned",
        hp: str = "percent",
        record: bool = False,
        shards_per_thread: int = 8,
        spin_us: int = 50,
    ) -> None: ...
    n: int
    threads: int
    format: str
    space: ActionSpace
    actions_per_player: int
    mask_width: int
    observation: dict[str, Any]
    config: dict[str, Any]
    def buffer_specs(self) -> list[tuple[str, list[int], str]]: ...
    def buffers(self) -> dict[str, npt.NDArray[Any]]: ...
    def bind(self, name: str, array: npt.NDArray[Any]) -> None: ...
    def reset(self, seed: Optional[int] = None) -> None: ...
    def step(self, actions: npt.NDArray[np.int64]) -> None: ...
    def set_opponent(self, opponent: Any, which: Optional[Sequence[int]] = None) -> None: ...
    def set_pairs(self, positions: Sequence[int], pairs: Sequence[tuple[str, str]]) -> None: ...
    def record(self, i: int, previous: bool = False) -> Optional[dict[str, Any]]: ...
    def battle(self, i: int) -> Battle: ...
    def _view(self, i: int, player: int) -> dict[str, Any]: ...
    def side_of(self, i: int, player: int) -> int: ...
    def decode(self, i: int, player: int, actions: Sequence[int]) -> Choice: ...
    def set_profile(self, on: bool) -> None: ...
    def take_profile(self) -> dict[str, int]: ...
    def take_errors(self) -> list[tuple[int, int, str]]: ...

def _type_multiplier(attack: str, types: Sequence[str]) -> float: ...
def _action_table(format: str) -> dict[str, Any]: ...
def relative_target(slot: int, target: int) -> int: ...
def _cross_evaluate(
    policies: Sequence[str],
    format: str,
    teams: Any,
    episodes: int,
    seed: int = 0,
    threads: Optional[int] = None,
    hp: str = "percent",
    batch: int = 0,
) -> list[list[Optional[tuple[int, int, int, int, int]]]]: ...
def _episode_teams(teams: Any, format: str, episodes: int, seed: int) -> list[list[str]]: ...
def _named_teams(format: str, name: str) -> RandomTeams: ...
def _showdown_preset(format_id: str) -> Optional[str]: ...
