"""`move_data` and `type_chart`: static move and type tables."""

import numpy as np
import pytest

import pikapro


def test_move_data_matches_names_and_the_dex():
    for fmt in ("gen9vgc", "championsvgc"):
        names = pikapro.names("moves", fmt)
        data = pikapro.move_data(fmt)
        n = len(names)
        assert set(data) == {
            "base_power", "accuracy", "type", "category", "priority",
            "target", "pp", "contact", "protect", "sound", "multi_hit",
            "is_spread", "min_hits", "max_hits", "drain", "recoil",
        }
        for key, arr in data.items():
            assert isinstance(arr, np.ndarray), key
            assert arr.shape == (n,), (key, arr.shape)
        # Every type id is one of the 18 chart types.
        assert data["type"].min() >= 0 and data["type"].max() < 18
        assert data["category"].min() >= 0 and data["category"].max() < len(pikapro.MOVE_CATEGORY_CODES)
        assert data["target"].min() >= 0 and data["target"].max() < len(pikapro.MOVE_TARGET_CODES)
        # Representative moves.
        i = names.index("Tackle")
        assert data["type"][i] == pikapro.names("types").index("Normal")
        assert data["category"][i] == pikapro.MOVE_CATEGORY_CODES.index("physical")
        assert data["base_power"][i] == 40
        assert data["accuracy"][i] == 100
        assert data["target"][i] == pikapro.MOVE_TARGET_CODES.index("normal")
        assert data["contact"][i] and data["protect"][i]
        assert not data["is_spread"][i]
        i = names.index("Protect")
        assert data["category"][i] == pikapro.MOVE_CATEGORY_CODES.index("status")
        assert data["base_power"][i] == 0
        assert data["priority"][i] == 4
        assert data["target"][i] == pikapro.MOVE_TARGET_CODES.index("self")
        assert not data["contact"][i]
        i = names.index("Earthquake")
        assert data["base_power"][i] == 100
        assert data["is_spread"][i]
        assert data["target"][i] == pikapro.MOVE_TARGET_CODES.index("allAdjacent")
        i = names.index("Flamethrower")
        assert data["category"][i] == pikapro.MOVE_CATEGORY_CODES.index("special")
        assert data["accuracy"][i] == 100
        i = names.index("Hurricane")
        assert data["target"][i] == pikapro.MOVE_TARGET_CODES.index("any")
        i = names.index("Aerial Ace")
        assert data["accuracy"][i] == -1  # never misses
        i = names.index("Double-Edge")
        assert data["recoil"][i] == pytest.approx(0.33)  # Showdown's 33/100
        assert data["drain"][i] == 0.0
        i = names.index("Giga Drain")
        assert data["drain"][i] == pytest.approx(0.5)
        i = names.index("Rock Blast")
        assert data["multi_hit"][i]
        assert (int(data["min_hits"][i]), int(data["max_hits"][i])) == (2, 5)
        i = names.index("Bug Buzz")
        assert data["sound"][i]
        i = names.index("Heat Wave")
        assert data["is_spread"][i]
        assert data["target"][i] == pikapro.MOVE_TARGET_CODES.index("allAdjacentFoes")


def test_move_data_max_pp_follows_format_mechanics():
    gen9 = pikapro.move_data("gen9vgc")
    champs = pikapro.move_data("championsvgc")
    i = pikapro.names("moves", "gen9vgc").index("Protect")
    j = pikapro.names("moves", "championsvgc").index("Protect")
    # Showdown's PP formulas differ per format (Gen 9: 8/5 with every PP Up;
    # Champions: its mod's base PP and boost formula).
    assert gen9["pp"][i] == 16
    assert champs["pp"][j] == 8
    assert not np.array_equal(gen9["pp"], champs["pp"])


def test_type_chart():
    chart = pikapro.type_chart()
    assert chart.shape == (18, 18)
    assert chart.dtype == np.float64
    types = pikapro.names("types")
    fire = types.index("Fire")
    water = types.index("Water")
    grass = types.index("Grass")
    ghost = types.index("Ghost")
    normal = types.index("Normal")
    assert chart[fire, grass] == 2.0
    assert chart[fire, water] == 0.5
    assert chart[fire, fire] == 0.5
    assert chart[water, fire] == 2.0
    assert chart[normal, ghost] == 0.0
    assert chart[normal, normal] == 1.0
    ground = types.index("Ground")
    flying = types.index("Flying")
    assert chart[ground, flying] == 0.0
    # Only 0, 0.25, 0.5, 1, 2, 4 occur; exactly 8 immunities.
    assert set(np.unique(chart)) <= {0.0, 0.25, 0.5, 1.0, 2.0, 4.0}
    assert int((chart == 0.0).sum()) == 8
