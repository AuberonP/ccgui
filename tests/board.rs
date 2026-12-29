// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use ccgui::ccp::board::*;

/// Look up a cell id by axial coordinate (COORD_Q/COORD_R are i8, ids are usize).
fn id_at(q: i8, r: i8) -> Option<usize> {
    (0..CELLS).find(|&i| COORD_Q[i] == q && COORD_R[i] == r)
}

#[test]
fn adjacency_is_symmetric_and_bounded() {
    for a in 0..CELLS {
        assert!(NEIGHBORS[a].iter().filter(|&&n| n >= 0).count() >= 2);
        for &n in NEIGHBORS[a].iter() {
            if n >= 0 {
                assert!(
                    NEIGHBORS[n as usize].contains(&(a as i8)),
                    "asym at {a}->{n}"
                );
            }
        }
    }
}

#[test]
fn jump_tables_agree_with_adjacency() {
    // No JUMP_MID table: the midpoint is NEIGHBORS[a][d] itself. Verify that
    // JUMP_LAND[a][d] >= 0 iff the cell two steps from `a` along that edge exists
    // in COORD_Q/COORD_R, and equals id_at(coord[a] + 2 * step). The step vector
    // is derived from the table itself (the generator's direction ordering is
    // authoritative), and must be a globally consistent unit hex direction.
    const HEX: [(i8, i8); 6] = [(1, 0), (1, -1), (0, -1), (-1, 0), (-1, 1), (0, 1)];
    let mut step_vec: [Option<(i8, i8)>; 6] = [None; 6];
    for a in 0..CELLS {
        for d in 0..6 {
            let nb = NEIGHBORS[a][d];
            if nb < 0 {
                assert_eq!(JUMP_LAND[a][d], -1, "land without mid at {a}/{d}");
                continue;
            }
            let v = (
                COORD_Q[nb as usize] - COORD_Q[a],
                COORD_R[nb as usize] - COORD_R[a],
            );
            match step_vec[d] {
                Some(w) => assert_eq!(w, v, "direction {d} not a translation at {a}"),
                None => {
                    assert!(HEX.contains(&v), "direction {d} is not a unit hex step");
                    step_vec[d] = Some(v);
                }
            }
            let (dq, dr) = step_vec[d].unwrap();
            let two_steps = id_at(COORD_Q[a] + 2 * dq, COORD_R[a] + 2 * dr);
            let land = JUMP_LAND[a][d];
            assert_eq!(
                land >= 0,
                two_steps.is_some(),
                "jump-land presence at {a}/{d}"
            );
            if let Some(id) = two_steps {
                assert_eq!(land as usize, id, "jump-land id at {a}/{d}");
            }
        }
    }
    assert!(
        step_vec.iter().all(|s| s.is_some()),
        "some direction never seen"
    );
    let seen: Vec<(i8, i8)> = step_vec.iter().map(|s| s.unwrap()).collect();
    for i in 0..6 {
        for j in i + 1..6 {
            assert_ne!(seen[i], seen[j], "duplicate direction vector");
        }
    }
}

#[test]
fn home_goal_are_star_points() {
    let expect0: [u8; 10] = (0..10u8).collect::<Vec<u8>>().try_into().unwrap();
    let expect1: [u8; 10] = (111..121u8).collect::<Vec<u8>>().try_into().unwrap();
    assert_eq!(HOME[0], expect0);
    assert_eq!(HOME[1], expect1);
    assert_eq!(GOAL_MASK[0].iter().filter(|&&g| g != 0).count(), 10);
    assert_eq!(GOAL_MASK[1].iter().filter(|&&g| g != 0).count(), 10);
    // Far home corner: cell 0 sits at axial (0,0); the nearest P0-goal cell (111)
    // sits at (5,8), so hex distance = max(5, 8, |5+8|) = 13.
    assert_eq!(GOAL_DIST[0][0] as usize, 13);
    assert!(in_goal(0, 111) && !in_goal(0, 0));
    assert!(in_goal(1, 0) && !in_goal(1, 111));
}

#[test]
fn start_position_goal_distance_is_110() {
    let d: usize = (0..10).map(|i| GOAL_DIST[0][i] as usize).sum();
    assert_eq!(d, 110, "geometric p0 goal distance at start = 110");
    let d1: usize = (111..121).map(|i| GOAL_DIST[1][i] as usize).sum();
    assert_eq!(d1, 110, "geometric p1 goal distance at start = 110");
}
