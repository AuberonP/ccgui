// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

use ccgui::ccp::moves::{legal_moves, validate_engine_path};
use ccgui::ccp::state::State;

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    let pattern = format!("\"{key}\":\"");
    let start = line.find(&pattern).unwrap() + pattern.len();
    let rest = &line[start..];
    &rest[..rest.find('"').unwrap()]
}

fn number(line: &str, key: &str) -> usize {
    let pattern = format!("\"{key}\":");
    let start = line.find(&pattern).unwrap() + pattern.len();
    let rest = &line[start..];
    let end = rest.find([',', '}']).unwrap();
    rest[..end].parse().unwrap()
}

fn paths(line: &str) -> Vec<String> {
    let start = line.find("\"paths\":[").unwrap() + "\"paths\":[".len();
    let end = line[start..].find("]}").unwrap() + start;
    line[start..end]
        .split(',')
        .map(|path| path.trim_matches('"').to_string())
        .collect()
}

#[test]
fn compare_independent_corpus() {
    let data = include_str!("data/legal_paths.jsonl");
    let mut positions = 0;
    let mut expected_paths = 0;
    for line in data.lines() {
        let cells = field(line, "cells");
        let player = number(line, "player");
        let ply = number(line, "ply") as u32;
        let state = State::from_compact(cells, player, ply).unwrap();
        let expected = paths(line);
        let mut expected_endpoints: Vec<(u8, u8)> = expected
            .iter()
            .map(|path| {
                let mut cells = path.split('-').map(|cell| cell.parse::<u8>().unwrap());
                let from = cells.next().unwrap();
                let to = cells.last().unwrap();
                (from, to)
            })
            .collect();
        expected_endpoints.sort();
        expected_endpoints.dedup();
        let mut actual_endpoints: Vec<(u8, u8)> = legal_moves(&state, player)
            .iter()
            .map(|mv| (mv.from, mv.to))
            .collect();
        actual_endpoints.sort();
        actual_endpoints.dedup();
        assert_eq!(
            actual_endpoints, expected_endpoints,
            "position {} ply {}",
            cells, ply
        );
        for path in &expected {
            let path: Vec<u8> = path.split('-').map(|cell| cell.parse().unwrap()).collect();
            assert_eq!(
                validate_engine_path(&state, player, &path).unwrap(),
                path,
                "position {} ply {} path {:?}",
                cells,
                ply,
                path
            );
        }
        positions += 1;
        expected_paths += expected.len();
    }
    assert_eq!(positions, 1110);
    assert_eq!(expected_paths, 49821);
}
