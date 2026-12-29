// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use ccgui::ccp::rules::{terminal, Outcome, MAX_PLY};
use ccgui::ccp::state::State;

fn blank(player: usize, ply: u32) -> State {
    State::from_compact(&".".repeat(121), player, ply).unwrap()
}

#[test]
fn all_in_goal_is_win_or_equal_turn_draw() {
    // P0 fills its goal (cells 111..120); P1 pieces parked OUTSIDE P1's goal
    // (0..9 is P1's goal, so parking there would be "both complete") -> P0 wins.
    let mut s = blank(1, 30); // P1 to move (P0 just completed)
    for c in 111..121 { s.cells[c] = 0; }
    for c in 40..50 { s.cells[c] = 1; }
    s.recompute_hash();
    assert_eq!(terminal(&s), Outcome::Win(0));

    // both complete -> draw
    let mut s2 = s.clone();
    for c in 0..10 { s2.cells[c] = 1; }
    for c in 40..50 { s2.cells[c] = -1; }
    s2.recompute_hash();
    assert_eq!(terminal(&s2), Outcome::Draw);
}

#[test]
fn equal_turn_reply_draws() {
    // P0 just completed; P1 has 9 in P1 goal (0..9, cell 9 empty) and its 10th
    // piece on cell 17, which steps directly into empty goal cell 9
    // (NEIGHBORS[9] contains 17). P1 has an immediate completing reply -> draw.
    let mut s = blank(1, 31);
    for c in 111..121 { s.cells[c] = 0; }          // P0 complete
    for c in 0..9 { s.cells[c] = 1; }              // 9 P1 in goal, cell 9 empty
    s.cells[17] = 1;                               // 10th piece one step from cell 9
    s.recompute_hash();
    assert_eq!(terminal(&s), Outcome::Draw, "opponent has an immediate completing reply");
}

#[test]
fn anti_block_v2() {
    // P0 goal (111..120) fully occupied: 8 own + 2 P1 blockers, at least one own -> P0 wins.
    let mut s = blank(1, 60);
    for c in 111..119 { s.cells[c] = 0; }
    for c in 119..121 { s.cells[c] = 1; }
    s.recompute_hash();
    assert_eq!(terminal(&s), Outcome::Win(0));
}

#[test]
fn max_ply_is_draw() {
    assert_eq!(terminal(&blank(0, MAX_PLY)), Outcome::Draw);
}
