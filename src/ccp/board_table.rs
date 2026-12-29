// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.

const DIRECTIONS: [(i8, i8); 6] = [(1, 0), (1, -1), (0, -1), (-1, 0), (-1, 1), (0, 1)];

const fn add(a: (i8, i8), b: (i8, i8)) -> (i8, i8) {
    (a.0 + b.0, a.1 + b.1)
}

const fn sub(a: (i8, i8), b: (i8, i8)) -> (i8, i8) {
    (a.0 - b.0, a.1 - b.1)
}

const fn rotate60(v: (i8, i8)) -> (i8, i8) {
    (-v.1, v.0 + v.1)
}

const fn push(cells: &mut [(i8, i8); 121], len: &mut usize, cell: (i8, i8)) {
    let mut i = 0;
    while i < *len {
        if cells[i].0 == cell.0 && cells[i].1 == cell.1 {
            return;
        }
        i += 1;
    }
    assert!(*len < 121);
    cells[*len] = cell;
    *len += 1;
}

// A side-four hexagon plus six equilateral side-four triangles. Cell IDs are
// assigned by diagonal (q + r), then q, preserving the established CCP mapping.
const fn build_cells() -> [(i8, i8); 121] {
    let mut cells = [(0, 0); 121];
    let mut len = 0;
    let mut q: i8 = -4;
    while q <= 4 {
        let mut r: i8 = -4;
        while r <= 4 {
            if (q + r).abs() <= 4 {
                push(&mut cells, &mut len, (q, r));
            }
            r += 1;
        }
        q += 1;
    }

    let vertices = [(4, 0), (4, -4), (0, -4), (-4, 0), (-4, 4), (0, 4)];
    let mut side = 0;
    while side < 6 {
        let a = vertices[side];
        let b = vertices[(side + 1) % 6];
        let edge = sub(b, a);
        let tip = add(a, rotate60(edge));
        let mut u: i8 = 0;
        while u <= 4 {
            let mut v: i8 = 0;
            while u + v <= 4 {
                let x = 4 * a.0 + u * edge.0 + v * (tip.0 - a.0);
                let y = 4 * a.1 + u * edge.1 + v * (tip.1 - a.1);
                push(&mut cells, &mut len, (x / 4, y / 4));
                v += 1;
            }
            u += 1;
        }
        side += 1;
    }
    assert!(len == 121);

    let mut i = 0;
    while i < 121 {
        let mut best = i;
        let mut j = i + 1;
        while j < 121 {
            let a = cells[j];
            let b = cells[best];
            if a.0 + a.1 < b.0 + b.1 || (a.0 + a.1 == b.0 + b.1 && a.0 < b.0) {
                best = j;
            }
            j += 1;
        }
        let selected = cells[best];
        cells[best] = cells[i];
        cells[i] = selected;
        i += 1;
    }

    i = 0;
    while i < 121 {
        cells[i] = (cells[i].0 + 4, cells[i].1 + 4);
        i += 1;
    }
    cells
}

static COORDS: [(i8, i8); 121] = build_cells();

const fn cell_id(cell: (i8, i8)) -> i8 {
    let mut i = 0;
    while i < 121 {
        if COORDS[i].0 == cell.0 && COORDS[i].1 == cell.1 {
            return i as i8;
        }
        i += 1;
    }
    -1
}

const fn build_neighbors() -> [[i8; 6]; 121] {
    let mut result = [[-1; 6]; 121];
    let mut i = 0;
    while i < 121 {
        let mut d = 0;
        while d < 6 {
            result[i][d] = cell_id(add(COORDS[i], DIRECTIONS[d]));
            d += 1;
        }
        i += 1;
    }
    result
}

pub static NEIGHBORS: [[i8; 6]; 121] = build_neighbors();

const fn build_jump_land() -> [[i8; 6]; 121] {
    let mut result = [[-1; 6]; 121];
    let mut i = 0;
    while i < 121 {
        let mut d = 0;
        while d < 6 {
            let mid = add(COORDS[i], DIRECTIONS[d]);
            if cell_id(mid) >= 0 {
                result[i][d] = cell_id(add(mid, DIRECTIONS[d]));
            }
            d += 1;
        }
        i += 1;
    }
    result
}

pub static JUMP_LAND: [[i8; 6]; 121] = build_jump_land();

pub static COORD_Q: [i8; 121] = {
    let mut result = [0; 121];
    let mut i = 0;
    while i < 121 {
        result[i] = COORDS[i].0;
        i += 1;
    }
    result
};

pub static COORD_R: [i8; 121] = {
    let mut result = [0; 121];
    let mut i = 0;
    while i < 121 {
        result[i] = COORDS[i].1;
        i += 1;
    }
    result
};

const fn build_home(player: usize) -> [u8; 10] {
    let mut result = [0; 10];
    let mut len = 0;
    let mut i = 0;
    while i < 121 {
        let diagonal = COORDS[i].0 + COORDS[i].1;
        if (player == 0 && diagonal <= 3) || (player == 1 && diagonal >= 13) {
            assert!(len < 10);
            result[len] = i as u8;
            len += 1;
        }
        i += 1;
    }
    assert!(len == 10);
    result
}

pub static HOME: [[u8; 10]; 2] = [build_home(0), build_home(1)];

pub static GOAL_MASK: [[u8; 121]; 2] = {
    let mut result = [[0; 121]; 2];
    let mut player = 0;
    while player < 2 {
        let mut i = 0;
        while i < 10 {
            result[player][HOME[1 - player][i] as usize] = 1;
            i += 1;
        }
        player += 1;
    }
    result
};

const fn abs(v: i8) -> u8 {
    if v < 0 {
        (-v) as u8
    } else {
        v as u8
    }
}

const fn axial_distance(a: (i8, i8), b: (i8, i8)) -> u8 {
    let d = sub(a, b);
    let aq = abs(d.0);
    let ar = abs(d.1);
    let as_ = abs(-d.0 - d.1);
    if aq >= ar && aq >= as_ {
        aq
    } else if ar >= as_ {
        ar
    } else {
        as_
    }
}

pub static GOAL_DIST: [[u8; 121]; 2] = {
    let mut result = [[0; 121]; 2];
    let mut player = 0;
    while player < 2 {
        let mut i = 0;
        while i < 121 {
            let mut best = u8::MAX;
            let mut j = 0;
            while j < 10 {
                let distance = axial_distance(COORDS[i], COORDS[HOME[1 - player][j] as usize]);
                if distance < best {
                    best = distance;
                }
                j += 1;
            }
            result[player][i] = best;
            i += 1;
        }
        player += 1;
    }
    result
};
