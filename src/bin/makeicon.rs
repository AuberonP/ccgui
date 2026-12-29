// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! makeicon — renders the app icon: a startpos chinese checkers star on a
//! dark rounded tile, using the CCP COORD tables. Writes
//! `assets/icon-256.rgba` (raw RGBA for egui IconData) and `assets/app.ico`
//! (BMP-DIB entries at 256/48/32/16 for the exe resource).
//!
//! Run from the repo root: `cargo run --release --bin makeicon`

use ccgui::ccp::board::{COORD_Q, COORD_R, HOME};
use std::path::Path;

fn board_uv() -> Vec<[f32; 2]> {
    // rotate +45 degrees so the two marble homes point straight up/down and
    // the hexagram reads as a classic chinese checkers star at icon scale
    let raw: Vec<[f32; 2]> = (0..121)
        .map(|i| {
            let q = COORD_Q[i] as f32;
            let r = COORD_R[i] as f32;
            [3f32.sqrt() * (q + r / 2.0), 1.5 * r]
        })
        .collect();
    let cx = raw.iter().map(|p| p[0]).sum::<f32>() / 121.0;
    let cy = raw.iter().map(|p| p[1]).sum::<f32>() / 121.0;
    let (cs, sn) = (45f32.to_radians().cos(), 45f32.to_radians().sin());
    let raw: Vec<[f32; 2]> = raw
        .iter()
        .map(|p| {
            let (x, y) = (p[0] - cx, p[1] - cy);
            [x * cs - y * sn, x * sn + y * cs]
        })
        .collect();
    let minx = raw.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
    let maxx = raw.iter().map(|p| p[0]).fold(f32::MIN, f32::max);
    let miny = raw.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
    let maxy = raw.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
    let pad = 0.05f32;
    raw.iter()
        .map(|p| {
            let nx = (p[0] - minx) / (maxx - minx);
            let ny = (p[1] - miny) / (maxy - miny);
            [pad + nx * (1.0 - 2.0 * pad), pad + ny * (1.0 - 2.0 * pad)]
        })
        .collect()
}

/// rounded-rect signed distance, <0 inside
fn sd_round_rect(x: f32, y: f32, lo: f32, hi: f32, rad: f32) -> f32 {
    let half = (hi - lo) * 0.5;
    let c = (hi + lo) * 0.5;
    let qx = (x - c).abs() - half + rad;
    let qy = (y - c).abs() - half + rad;
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    outside + qx.max(qy).min(0.0) - rad
}

#[cfg(test)]
mod tests {
    use super::sd_round_rect;

    #[test]
    fn rounded_rect_contains_center_and_excludes_corners() {
        assert!(sd_round_rect(0.5, 0.5, 0.02, 0.98, 0.18) < 0.0);
        assert!(sd_round_rect(0.02, 0.02, 0.02, 0.98, 0.18) > 0.0);
        assert!(sd_round_rect(0.5, 0.02, 0.02, 0.98, 0.18).abs() < 1e-6);
    }
}

fn sample(u: f32, v: f32, pts: &[[f32; 2]], red: &[bool; 121], blue: &[bool; 121]) -> [f32; 4] {
    // tile background
    if sd_round_rect(u, v, 0.02, 0.98, 0.18) > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let mut acc = [30.0f32, 33.0, 40.0, 255.0];
    // subtle inner border
    let d_tile = sd_round_rect(u, v, 0.02, 0.98, 0.18);
    if d_tile > -0.012 {
        acc = [64.0, 69.0, 82.0, 255.0];
    }
    // board mapping: board uv -> canvas
    let (m, s) = (0.07f32, 0.86f32);
    let spacing = s * 0.0676;
    let hole_r = spacing * 0.50;
    let marble_r = spacing * 0.44;
    let mut best = (f32::MAX, 0usize);
    for (i, p) in pts.iter().enumerate() {
        let du = u - (m + s * p[0]);
        let dv = v - (m + s * p[1]);
        let d = du * du + dv * dv;
        if d < best.0 {
            best = (d, i);
        }
    }
    let d = best.0.sqrt();
    if d < marble_r {
        let is_red = red[best.1];
        let is_blue = blue[best.1];
        if is_red || is_blue {
            let p = pts[best.1];
            let hu = u - (m + s * p[0] + 0.30 * spacing);
            let hv = v - (m + s * p[1] - 0.34 * spacing);
            let lit = (hu * hu + hv * hv).sqrt() < marble_r * 0.45;
            acc = if is_red {
                if lit {
                    [246.0, 168.0, 150.0, 255.0]
                } else {
                    [224.0, 108.0, 90.0, 255.0]
                }
            } else {
                if lit {
                    [168.0, 232.0, 246.0, 255.0]
                } else {
                    [90.0, 200.0, 224.0, 255.0]
                }
            };
        }
    } else if d < hole_r {
        acc = [52.0, 56.0, 66.0, 255.0];
    }
    acc
}

fn render(size: usize, pts: &[[f32; 2]], red: &[bool; 121], blue: &[bool; 121]) -> Vec<u8> {
    let ss = 3usize;
    let mut out = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0.0f64; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let u = (x as f32 + (sx as f32 + 0.5) / ss as f32) / size as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / ss as f32) / size as f32;
                    let c = sample(u, v, pts, red, blue);
                    for k in 0..4 {
                        acc[k] += c[k] as f64;
                    }
                }
            }
            let n = (ss * ss) as f64;
            // premultiplied-style average so transparent corners blur cleanly
            for k in 0..4 {
                let idx = (y * size + x) * 4 + k;
                out[idx] = (acc[k] / n).clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn downsample(src: &[u8], s: usize, d: usize) -> Vec<u8> {
    let mut out = vec![0u8; d * d * 4];
    let f = s / d;
    for y in 0..d {
        for x in 0..d {
            let mut acc = [0u32; 4];
            for sy in 0..f {
                for sx in 0..f {
                    let i = ((y * f + sy) * s + x * f + sx) * 4;
                    for k in 0..4 {
                        acc[k] += src[i + k] as u32;
                    }
                }
            }
            let n = (f * f) as u32;
            let o = (y * d + x) * 4;
            for k in 0..4 {
                out[o + k] = (acc[k] / n) as u8;
            }
        }
    }
    out
}

fn ico_entry(rgba: &[u8], size: usize) -> Vec<u8> {
    // BITMAPINFOHEADER + BGRA bottom-up + AND mask (all zero), no PNG
    let mut b = Vec::new();
    let w = size as u32;
    b.extend_from_slice(&40u32.to_le_bytes()); // header size
    b.extend_from_slice(&w.to_le_bytes()); // width
    b.extend_from_slice(&(w * 2).to_le_bytes()); // height = XOR + AND
    b.extend_from_slice(&1u16.to_le_bytes()); // planes
    b.extend_from_slice(&32u16.to_le_bytes()); // bpp
    b.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    b.extend_from_slice(&(w * w * 4).to_le_bytes()); // image size (unused)
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..size).rev() {
        for x in 0..size {
            let i = (y * size + x) * 4;
            b.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    let mask_row = (size as u32 + 31) / 32 * 4;
    b.extend_from_slice(&vec![0u8; (mask_row as usize) * size]);
    b
}

fn main() {
    let pts = board_uv();
    let mut red = [false; 121];
    let mut blue = [false; 121];
    for &c in HOME[0].iter() {
        red[c as usize] = true;
    }
    for &c in HOME[1].iter() {
        blue[c as usize] = true;
    }

    let hi = 512usize;
    let big = render(hi, &pts, &red, &blue);
    let i256 = downsample(&big, hi, 256);

    std::fs::create_dir_all("assets").unwrap();
    std::fs::write("assets/icon-256.rgba", &i256).unwrap();

    let mut images: Vec<(usize, Vec<u8>)> = Vec::new();
    images.push((256, i256.clone()));
    for &d in &[64usize, 48, 32, 16] {
        images.push((d, downsample(&i256, 256, d)));
    }

    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes()); // icon
    ico.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    let mut body = Vec::new();
    for (size, img) in &images {
        let entry = ico_entry(img, *size);
        let b = (*size).min(256) as u8;
        ico.push(if *size == 256 { 0 } else { b as u8 }); // width (0 = 256)
        ico.push(if *size == 256 { 0 } else { b });
        ico.push(0); // colors
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += entry.len();
        body.extend_from_slice(&entry);
    }
    ico.extend_from_slice(&body);
    let p = Path::new("assets/app.ico");
    std::fs::write(p, &ico).unwrap();
    println!("wrote assets/icon-256.rgba and {}", p.display());
}
