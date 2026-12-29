// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use crate::ccp::board::{in_goal, HOME};
use crate::ccp::moves::legal_moves;
use crate::ccp::state::State;

pub const MAX_PLY: u32 = 240;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Ongoing,
    Win(usize),
    Draw,
}

fn goal_stats(s: &State, p: usize) -> (usize, usize) {
    // (own_in_goal, occupied_total)
    let mut own = 0;
    let mut occ = 0;
    for &g in HOME[1 - p].iter() {
        match s.cells[g as usize] {
            -1 => {}
            c if c as usize == p => {
                own += 1;
                occ += 1;
            }
            _ => occ += 1,
        }
    }
    (own, occ)
}

fn can_complete_now(s: &State, p: usize) -> bool {
    let (own, _) = goal_stats(s, p);
    own == 9
        && legal_moves(s, p)
            .iter()
            .any(|m| in_goal(p, m.to as usize) && !in_goal(p, m.from as usize))
}

/// Strict two-player rules with goal locking enforced by the move generator.
/// Repetition is referee-owned (CCP gives no move history) — not modeled here.
pub fn terminal(s: &State) -> Outcome {
    for p in 0..2 {
        let (own, occ) = goal_stats(s, p);
        let blockers = occ - own;
        if own == 10 {
            if goal_stats(s, 1 - p).0 == 10 {
                return Outcome::Draw;
            }
            if can_complete_now(s, 1 - p) {
                return Outcome::Draw;
            }
            return Outcome::Win(p);
        }
        if occ == 10 && blockers >= 1 && own >= 1 {
            return Outcome::Win(p);
        } // anti-block v2
    }
    if s.ply >= MAX_PLY {
        return Outcome::Draw;
    }
    Outcome::Ongoing
}
