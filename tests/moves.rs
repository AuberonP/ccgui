// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use std::collections::HashSet;

use ccgui::ccp::board::{in_goal, HOME};
use ccgui::ccp::moves::{legal_moves, legal_moves_deduped};
use ccgui::ccp::state::State;

#[test]
fn start_position_has_14_moves() {
    let state = State::initial();
    assert_eq!(legal_moves(&state, 0).len(), 14);
}

#[test]
fn piece_inside_goal_cannot_step_out() {
    let mut state = State::from_compact(&".".repeat(121), 0, 40).unwrap();
    let goal = HOME[1][0] as usize;
    state.cells[goal] = 0;
    for &cell in &HOME[1][1..] {
        state.cells[cell as usize] = 1;
    }
    state.recompute_hash();
    let moves = legal_moves(&state, 0);
    assert!(moves.iter().all(|mv| in_goal(0, mv.to as usize)));
}

#[test]
fn one_canonical_witness_per_endpoint() {
    let cells = "0000.00000.....0.......................................................................................1........111111111";
    let state = State::from_compact(cells, 0, 2).unwrap();
    let moves = legal_moves_deduped(&state, 0);
    let endpoints: HashSet<(u8, u8)> = moves.iter().map(|mv| (mv.from, mv.to)).collect();
    assert_eq!(endpoints.len(), moves.len());

    let direct = moves.iter().find(|mv| mv.from == 3 && mv.to == 4).unwrap();
    assert_eq!(direct.witness(), [3, 4]);
    let hop = moves.iter().find(|mv| mv.from == 5 && mv.to == 14).unwrap();
    assert_eq!(hop.witness(), [5, 16, 14]);
    let multi_route = moves.iter().find(|mv| mv.from == 3 && mv.to == 14).unwrap();
    assert_eq!(multi_route.witness(), [3, 16, 14]);
}

#[test]
fn every_path_has_unique_landings_and_valid_endpoints() {
    let cells = "0000.00000.....0.......................................................................................1........111111111";
    let state = State::from_compact(cells, 0, 2).unwrap();
    for mv in legal_moves(&state, 0) {
        let path = mv.witness();
        assert_eq!(path[0], mv.from);
        assert_eq!(path[path.len() - 1], mv.to);
        let landings = &path[1..];
        let unique: HashSet<u8> = landings.iter().copied().collect();
        assert_eq!(unique.len(), landings.len());
        assert!(!landings.contains(&mv.from));
    }
}
