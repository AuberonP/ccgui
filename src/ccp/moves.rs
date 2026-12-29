// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use crate::ccp::board::{in_goal, CELLS, EMPTY, JUMP_LAND, NEIGHBORS};
use crate::ccp::state::State;

pub const MAX_PATH: usize = CELLS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub from: u8,
    pub to: u8,
    pub len: u8,
    pub cells: [u8; MAX_PATH],
}

impl Move {
    pub fn witness(&self) -> &[u8] {
        &self.cells[..self.len as usize]
    }

    pub fn new_path(path: &[u8]) -> Move {
        assert!(
            !path.is_empty() && path.len() <= MAX_PATH,
            "bad witness length"
        );
        let mut cells = [0; MAX_PATH];
        cells[..path.len()].copy_from_slice(path);
        Move {
            from: path[0],
            to: path[path.len() - 1],
            len: path.len() as u8,
            cells,
        }
    }
}

fn occupied_during_hop(s: &State, from: usize, at: usize, cell: usize) -> bool {
    if cell == from && at != from {
        false
    } else if cell == at {
        true
    } else {
        s.cells[cell] != EMPTY
    }
}

#[allow(clippy::too_many_arguments)]
fn dfs_hops(
    s: &State,
    player: usize,
    from: usize,
    at: usize,
    locked: bool,
    visited: &mut [bool; CELLS],
    emitted: &mut [bool; CELLS],
    path: &mut [u8; MAX_PATH],
    len: &mut usize,
    out: &mut Vec<Move>,
    canonical: bool,
) {
    for direction in 0..6 {
        let mid = NEIGHBORS[at][direction];
        let landing = JUMP_LAND[at][direction];
        if mid < 0 || landing < 0 {
            continue;
        }
        let (mid, landing) = (mid as usize, landing as usize);
        if !occupied_during_hop(s, from, at, mid) || s.cells[landing] != EMPTY || visited[landing] {
            continue;
        }
        let landing_locked = in_goal(player, landing);
        if locked && !landing_locked || *len >= MAX_PATH {
            continue;
        }

        visited[landing] = true;
        path[*len] = landing as u8;
        *len += 1;
        if !canonical || !emitted[landing] {
            emitted[landing] = true;
            out.push(Move::new_path(&path[..*len]));
        }
        dfs_hops(
            s,
            player,
            from,
            landing,
            locked || landing_locked,
            visited,
            emitted,
            path,
            len,
            out,
            canonical,
        );
        *len -= 1;
        visited[landing] = false;
    }
}

fn legal_moves_impl(s: &State, player: usize, canonical: bool) -> Vec<Move> {
    let mut out = Vec::new();
    let mut path = [0; MAX_PATH];
    for from in 0..CELLS {
        if s.cells[from] != player as i8 {
            continue;
        }
        let locked = in_goal(player, from);
        for &neighbor in &NEIGHBORS[from] {
            if neighbor >= 0 {
                let neighbor = neighbor as usize;
                if s.cells[neighbor] == EMPTY && (!locked || in_goal(player, neighbor)) {
                    out.push(Move::new_path(&[from as u8, neighbor as u8]));
                }
            }
        }

        let mut visited = [false; CELLS];
        let mut emitted = [false; CELLS];
        visited[from] = true;
        path[0] = from as u8;
        let mut len = 1;
        dfs_hops(
            s,
            player,
            from,
            from,
            locked,
            &mut visited,
            &mut emitted,
            &mut path,
            &mut len,
            &mut out,
            canonical,
        );
    }
    out.sort_by(|a, b| {
        a.from
            .cmp(&b.from)
            .then(a.to.cmp(&b.to))
            .then(a.len.cmp(&b.len))
            .then(a.witness().cmp(b.witness()))
    });
    out
}

pub fn legal_moves(s: &State, player: usize) -> Vec<Move> {
    legal_moves_impl(s, player, false)
}

pub fn legal_moves_deduped(s: &State, player: usize) -> Vec<Move> {
    legal_moves_impl(s, player, true)
}

pub fn validate_engine_path(s: &State, player: usize, path: &[u8]) -> Result<Vec<u8>, String> {
    if path.len() < 2 || path.len() > MAX_PATH || path.iter().any(|&cell| cell as usize >= CELLS) {
        return Err("bad move path".into());
    }
    let legal = legal_moves(s, player);
    if let Some(mv) = legal.iter().find(|mv| mv.witness() == path) {
        return Ok(mv.witness().to_vec());
    }

    let from = path[0];
    let to = path[path.len() - 1];
    let canonical = legal_moves_deduped(s, player);
    let mut endpoints = canonical.iter().filter(|mv| mv.from == from && mv.to == to);
    let first = endpoints
        .next()
        .ok_or_else(|| format!("illegal move {from}->{to}"))?;
    if endpoints.next().is_some() {
        return Err(format!("ambiguous move endpoint {from}->{to}"));
    }
    Ok(first.witness().to_vec())
}

#[cfg(test)]
mod tests {
    use super::validate_engine_path;
    use crate::ccp::state::State;

    fn position(pieces: &[(usize, i8)], player: usize) -> State {
        let mut state = State::from_compact(&".".repeat(121), player, 40).unwrap();
        for &(cell, owner) in pieces {
            state.cells[cell] = owner;
        }
        state.recompute_hash();
        state
    }

    #[test]
    fn accepts_exact_routes_and_canonical_endpoint_fallback() {
        let state = position(&[(60, 1), (70, 0), (92, 0), (69, 0), (91, 0)], 1);
        for path in [&[60, 81, 104][..], &[60, 79, 104][..]] {
            assert_eq!(validate_engine_path(&state, 1, path).unwrap(), path);
        }
        let canonical = super::legal_moves_deduped(&state, 1);
        let expected = canonical
            .iter()
            .find(|mv| mv.from == 60 && mv.to == 104)
            .unwrap();
        assert_eq!(
            validate_engine_path(&state, 1, &[60, 104]).unwrap(),
            expected.witness()
        );
    }

    #[test]
    fn rejects_invalid_paths_and_canonicalizes_endpoint_fallback() {
        let cells = "0000.00000.....0.......................................................................................1........111111111";
        let state = State::from_compact(cells, 0, 2).unwrap();
        assert!(validate_engine_path(&state, 0, &[3, 121, 14]).is_err());
        assert_eq!(
            validate_engine_path(&state, 0, &[3, 15, 14]).unwrap(),
            [3, 16, 14]
        );
        assert!(validate_engine_path(&state, 0, &[0, 120]).is_err());
        assert_eq!(validate_engine_path(&state, 0, &[3, 14]).unwrap(), [3, 14]);
        assert_eq!(
            validate_engine_path(&state, 0, &[5, 14]).unwrap(),
            [5, 16, 14]
        );
        assert_eq!(validate_engine_path(&state, 0, &[5, 16]).unwrap(), [5, 16]);
    }

    #[test]
    fn origin_cannot_be_revisited() {
        let state = position(&[(0, 0), (2, 1)], 0);
        assert!(validate_engine_path(&state, 0, &[0, 5]).is_ok());
        assert!(validate_engine_path(&state, 0, &[0, 5, 0]).is_err());
    }
}
