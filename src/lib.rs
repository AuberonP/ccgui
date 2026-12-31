// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! CCAI Chinese Checkers — shared library.
//!
//! Opponents: any engine speaking the CCP stdin/stdout protocol
//! (`ccp` / `isready` / `position cells …` / `go movetime N` / `bestmove`).
//!
//! Binaries: `ccgui` (desktop window) and `ccmatch` (headless batch matches).

pub mod ccp;
pub mod engine;
pub mod game;
pub mod presets;
