// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

include!("board_table.rs");

pub const CELLS: usize = 121;
pub const EMPTY: i8 = -1;

/// True if `id` is inside `player`'s goal triangle (GOAL_MASK is u8; 0 = not goal).
pub fn in_goal(player: usize, id: usize) -> bool {
    GOAL_MASK[player][id] != 0
}
