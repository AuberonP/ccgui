// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use ccgui::ccp::state::State;

#[test]
fn initial_compact_roundtrip() {
    let s = State::initial();
    assert_eq!(s.cells[0], 0);
    assert_eq!(s.cells[9], 0);
    assert_eq!(s.cells[10], -1);
    assert_eq!(s.cells[110], -1);
    assert_eq!(s.cells[111], 1);
    assert_eq!(s.cells[120], 1);
    assert_eq!(s.to_compact(),
        "0000000000.....................................................................................................1111111111");
}

#[test]
fn parses_constructed_position() {
    let cells = "0000.00000.....0.......................................................................................1........111111111";
    let s = State::from_compact(cells, 0, 2).unwrap();
    assert_eq!(s.to_compact(), cells);
    assert_eq!(s.ply, 2);
}

#[test]
fn rejects_bad_input() {
    assert!(State::from_compact("short", 0, 0).is_none());
    assert!(State::from_compact(&"x".repeat(121), 0, 0).is_none());
}

#[test]
fn apply_undo_restores_everything_and_hash_matches_recompute() {
    let s0 = State::initial();
    let mut s = s0.clone();
    // Raw codec mechanics only; endpoint legality is covered in tests/moves.rs.
    s.apply_raw(9, 20);
    s.apply_raw(111, 101);
    let mut r = s.clone();
    r.recompute_hash();
    assert_eq!(s.hash, r.hash, "incremental hash drifted");
    s.undo_raw(111, 101);
    s.undo_raw(9, 20);
    assert_eq!(s, s0);
}
