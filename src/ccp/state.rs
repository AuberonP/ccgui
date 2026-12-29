// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use crate::ccp::board::{EMPTY, CELLS};
use crate::ccp::moves::Move;

const fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}
const ZOB: [[u64; 2]; CELLS] = {
    let mut t = [[0u64; 2]; CELLS];
    let mut i = 0;
    while i < CELLS {
        t[i][0] = splitmix((i as u64) * 4 + 1);
        t[i][1] = splitmix((i as u64) * 4 + 2);
        i += 1;
    }
    t
};
const TURN: u64 = splitmix(0xC0FFEE);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub cells: [i8; CELLS],
    pub player: usize,
    pub ply: u32,
    pub hash: u64,
}

impl State {
    pub fn initial() -> Self {
        Self::from_compact(
            "0000000000.....................................................................................................1111111111",
            0, 0,
        ).unwrap()
    }
    pub fn from_compact(s: &str, player: usize, ply: u32) -> Option<State> {
        if s.len() != CELLS || player > 1 { return None; }
        let mut cells = [EMPTY; CELLS];
        for (i, ch) in s.chars().enumerate() {
            cells[i] = match ch { '.' => EMPTY, '0' => 0, '1' => 1, _ => return None };
        }
        let mut st = State { cells, player, ply, hash: 0 };
        st.recompute_hash();
        Some(st)
    }
    pub fn to_compact(&self) -> String {
        self.cells.iter().map(|&c| match c { 0 => '0', 1 => '1', _ => '.' }).collect()
    }
    pub fn recompute_hash(&mut self) {
        let mut h = if self.player == 1 { TURN } else { 0 };
        for i in 0..CELLS {
            if self.cells[i] >= 0 { h ^= ZOB[i][self.cells[i] as usize]; }
        }
        self.hash = h;
    }
    pub fn pieces(&self, player: usize) -> impl Iterator<Item = usize> + '_ {
        (0..CELLS).filter(move |&i| self.cells[i] == player as i8)
    }
    pub fn apply_raw(&mut self, from: usize, to: usize) {
        let pc = self.cells[from] as usize;
        self.hash ^= ZOB[from][pc] ^ ZOB[to][pc] ^ TURN;
        self.cells[from] = EMPTY;
        self.cells[to] = pc as i8;
        self.player ^= 1;
        self.ply += 1;
    }
    pub fn undo_raw(&mut self, from: usize, to: usize) {
        let pc = self.cells[to] as usize;
        self.hash ^= ZOB[to][pc] ^ ZOB[from][pc] ^ TURN;
        self.cells[to] = EMPTY;
        self.cells[from] = pc as i8;
        self.player ^= 1;
        self.ply -= 1;
    }
    pub fn apply(&mut self, m: &Move) { self.apply_raw(m.from as usize, m.to as usize); }
    pub fn undo(&mut self, m: &Move) { self.undo_raw(m.from as usize, m.to as usize); }
}
