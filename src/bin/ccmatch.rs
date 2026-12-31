// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! ccmatch — headless engine-vs-engine batch matches (complete auto).
//!
//! Uses the same CCP client and in-process referee as the GUI. Bad or illegal
//! replies forfeit. Colors swap every game by default for fair head-to-heads.
//! Sides are raw engine command lines. Appends one JSON line per game to --out
//! (default ccmatch.jsonl).

use std::io::Write;
use std::time::{Duration, Instant};

use ccgui::ccp::rules::Outcome;
use ccgui::ccp::state::State;
use ccgui::engine::{CcpEngine, SearchMode};
use ccgui::game::{match_clocks, player_label, ClockState, SideCfg, SideKind};

type SideOpt = SideCfg;

fn usage() -> ! {
    eprintln!(
        "usage: ccmatch --p0 SPEC --p1 SPEC [options]\n\
         \x20 options:\n\
         \x20   --games N        number of games (default 2)\n\
         \x20   --movetime MS    per-move budget for both sides (default 200)\n\
         \x20   --p0-movetime MS / --p1-movetime MS   per-side overrides\n\
         \x20   --threads N      engine threads for both sides (default 1; 0 disables option)\n\
         \x20   --nodes N        use go nodes N instead of movetime\n\
         \x20   --depth N        use go depth N instead of movetime\n\
         \x20   --clock MS       use match clocks with MS initial time per side\n\
         \x20   --protocol       negotiate and require protocol ccp 1\n\
         \x20   --gpu VALUE      send setoption name GPU value VALUE\n\
         \x20   --startpos       send position startpos at game start\n\
         \x20   --out FILE       JSONL game log (default ccmatch.jsonl)\n\
         \x20   --noswap         A always plays P1 (default: colors swap each game)\n\
         \x20 SPEC = any engine command line\n\
         \x20 CCP player IDs and JSON fields remain zero-based (p0/p1)."
    );
    std::process::exit(2);
}

fn resolve(spec: &str, movetime: u64, threads: usize) -> Result<SideOpt, String> {
    if spec.trim().is_empty() {
        return Err("empty engine command line".into());
    }
    let first = spec.split_whitespace().next().unwrap_or(spec).to_string();
    Ok(SideOpt {
        kind: SideKind::Engine,
        cmd: spec.to_string(),
        env: Vec::new(),
        cwd: None,
        movetime_ms: movetime,
        threads,
        search: SearchMode::MovetimeMs(movetime),
        label: first,
        ..Default::default()
    })
}

struct GameLog {
    game: usize,
    p0: String,
    p1: String,
    winner: Option<usize>, // player index in this game
    reason: String,
    ply: u32,
    ms: [u64; 2],
    moves: Vec<String>,
    secs: f64,
    clocks: Option<[u64; 2]>,
}

fn play_game(
    a: &SideOpt,
    b: &SideOpt,
    a_is_p0: bool,
    game_no: usize,
    maxply: u32,
    opening: &[String],
) -> GameLog {
    let sides: [&SideOpt; 2] = if a_is_p0 { [a, b] } else { [b, a] };
    let mut engines: [Option<CcpEngine>; 2] = [None, None];
    let mut state = State::initial();
    let mut moves: Vec<String> = Vec::new();
    let mut ms = [0u64; 2];
    let t0 = Instant::now();
    let mut winner: Option<usize> = None;
    let mut reason = String::new();
    let mut clocks = match_clocks(sides[0], sides[1]).map(ClockState::new);

    // Scripted opening for side A: consume A's moves (log notation
    // "p.from-...-to") in order. Opponent (B) still thinks live each ply, so
    // server-side adapters stay in sync. Illegal script moves fall back to
    // A's engine.
    let a_seat: usize = if a_is_p0 { 0 } else { 1 };
    let script: Vec<(u8, u8)> = opening
        .iter()
        .filter_map(|mv| {
            let (p, rest) = mv.split_once('.')?;
            if p.parse::<usize>().ok()? != a_seat {
                return None;
            }
            let parts: Vec<u8> = rest.split('-').filter_map(|s| s.parse().ok()).collect();
            if parts.len() < 2 {
                return None;
            }
            Some((parts[0], parts[parts.len() - 1]))
        })
        .collect();
    let mut scripted_used = 0usize;
    let outcome = loop {
        let p = state.player;
        if let Some(clock) = &mut clocks {
            if clock.expired(p) {
                clock.settle(p, Instant::now());
                winner = Some(1 - p);
                reason = "timeout".into();
                break None;
            }
        }
        if maxply > 0 && state.ply >= maxply {
            if let Some(clock) = &mut clocks {
                clock.settle(p, Instant::now());
            }
            reason = "maxply".into();
            break None;
        }
        if engines[p].is_none() {
            match CcpEngine::launch(&sides[p].cmd, &sides[p].env, sides[p].cwd.as_deref()) {
                Ok(mut e) => {
                    let handshake_timeout = clocks
                        .as_ref()
                        .map(|clock| clock.remaining_duration(p))
                        .unwrap_or(Duration::from_secs(125));
                    match e.handshake_with_timeout(&sides[p].handshake(), handshake_timeout) {
                        Ok(()) => {
                            if clocks
                                .as_ref()
                                .map(|clock| clock.expired(p))
                                .unwrap_or(false)
                            {
                                if let Some(clock) = &mut clocks {
                                    clock.settle(p, Instant::now());
                                }
                                winner = Some(1 - p);
                                reason = "timeout".into();
                                e.kill();
                                break None;
                            }
                            engines[p] = Some(e);
                        }
                        Err(err) => {
                            let timed_out = clocks
                                .as_ref()
                                .map(|clock| clock.expired(p))
                                .unwrap_or(false);
                            if let Some(clock) = &mut clocks {
                                clock.settle(p, Instant::now());
                            }
                            winner = Some(1 - p);
                            reason = if timed_out {
                                "timeout".into()
                            } else {
                                format!("{} handshake forfeit: {err}", player_label(p))
                            };
                            break None;
                        }
                    }
                }
                Err(err) => {
                    let timed_out = clocks
                        .as_ref()
                        .map(|clock| clock.expired(p))
                        .unwrap_or(false);
                    if let Some(clock) = &mut clocks {
                        clock.settle(p, Instant::now());
                    }
                    winner = Some(1 - p);
                    reason = if timed_out {
                        "timeout".into()
                    } else {
                        format!("{} launch forfeit: {err}", player_label(p))
                    };
                    break None;
                }
            }
        }
        let live = clocks.as_ref().map(|clock| clock.remaining_pair(true));
        if clocks
            .as_ref()
            .map(|clock| clock.expired(p))
            .unwrap_or(false)
        {
            if let Some(clock) = &mut clocks {
                clock.settle(p, Instant::now());
            }
            winner = Some(1 - p);
            reason = "timeout".into();
            break None;
        }
        let mode = sides[p].search_mode(live);
        let timeout = match mode {
            SearchMode::Clock { .. } => clocks
                .as_ref()
                .map(|clock| clock.remaining_duration(p) + Duration::from_secs(2))
                .unwrap_or_else(|| mode.response_timeout(p)),
            _ => mode.response_timeout(p),
        };
        let t = Instant::now();
        let scripted = if p == a_seat && scripted_used < script.len() {
            let (f, tt) = script[scripted_used];
            ccgui::ccp::moves::legal_moves_deduped(&state, p)
                .iter()
                .any(|m| m.from == f && m.to == tt)
                .then(|| {
                    scripted_used += 1;
                    vec![f, tt]
                })
        } else {
            None
        };
        let result = match scripted {
            Some(path) => Ok(path),
            None => engines[p].as_mut().unwrap().think_with_timeout(
                &state.to_compact(),
                p,
                state.ply,
                &mode,
                timeout,
            ),
        };
        ms[p] += t.elapsed().as_millis() as u64;
        let remaining = clocks.as_mut().map(|clock| clock.settle(p, Instant::now()));
        if remaining
            .map(|remaining| remaining.is_zero())
            .unwrap_or(false)
        {
            winner = Some(1 - p);
            reason = "timeout".into();
            break None;
        }
        let path = match result {
            Ok(path) => path,
            Err(err) => {
                winner = Some(1 - p);
                reason = format!("{} forfeit: {err}", player_label(p));
                break None;
            }
        };
        let path = match ccgui::ccp::moves::validate_engine_path(&state, p, &path) {
            Ok(path) => path,
            Err(err) => {
                winner = Some(1 - p);
                reason = format!("{} forfeit: {err}", player_label(p));
                break None;
            }
        };
        let (from, to) = (path[0], path[path.len() - 1]);
        state.apply_raw(from as usize, to as usize);
        moves.push(format!(
            "{}.{}-{}",
            p,
            from,
            path.iter()
                .skip(1)
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join("-")
        ));
        match ccgui::ccp::rules::terminal(&state) {
            Outcome::Ongoing => {
                if let Some(clock) = &mut clocks {
                    clock.start_turn(state.player, Instant::now());
                }
            }
            Outcome::Win(w) => break Some((Some(w), "goal".to_string())),
            Outcome::Draw => {
                let r = if state.ply >= ccgui::ccp::rules::MAX_PLY {
                    "max_ply draw"
                } else {
                    "draw"
                };
                break Some((None, r.to_string()));
            }
        }
    };
    if let Some((w, r)) = outcome {
        winner = w;
        reason = r;
    } else if reason.is_empty() {
        reason = "unfinished".into();
    }
    for e in engines.iter_mut().flatten() {
        e.kill();
    }
    GameLog {
        game: game_no,
        p0: sides[0].label.clone(),
        p1: sides[1].label.clone(),
        winner,
        reason,
        ply: state.ply,
        ms,
        moves,
        secs: t0.elapsed().as_secs_f64(),
        clocks: clocks.as_ref().map(|clock| clock.remaining_pair(false)),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut spec0 = None;
    let mut spec1 = None;
    let mut games = 2usize;
    let mut mt0 = 200u64;
    let mut mt1 = 200u64;
    let mut threads = 1usize;
    let mut out = "ccmatch.jsonl".to_string();
    let mut swap = true;
    let mut maxply: u32 = 0;
    let mut opening_file: Option<String> = None;
    let mut nodes = None;
    let mut depth = None;
    let mut clock = None;
    let mut protocol = false;
    let mut gpu = None;
    let mut startpos = false;

    let mut it = argv.into_iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next().unwrap_or_else(|| {
                eprintln!("missing value for {name}");
                std::process::exit(2);
            })
        };
        match a.as_str() {
            "--p0" => spec0 = Some(val("--p0")),
            "--p1" => spec1 = Some(val("--p1")),
            "--games" => games = val("--games").parse().unwrap_or_else(|_| usage()),
            "--movetime" => {
                mt0 = val("--movetime").parse().unwrap_or_else(|_| usage());
                mt1 = mt0;
            }
            "--maxply" => maxply = val("--maxply").parse().unwrap_or_else(|_| usage()),
            "--p0-movetime" => mt0 = val("--p0-movetime").parse().unwrap_or_else(|_| usage()),
            "--p1-movetime" => mt1 = val("--p1-movetime").parse().unwrap_or_else(|_| usage()),
            "--threads" => threads = val("--threads").parse().unwrap_or_else(|_| usage()),
            "--nodes" => nodes = Some(val("--nodes").parse().unwrap_or_else(|_| usage())),
            "--depth" => depth = Some(val("--depth").parse().unwrap_or_else(|_| usage())),
            "--clock" => clock = Some(val("--clock").parse().unwrap_or_else(|_| usage())),
            "--protocol" => protocol = true,
            "--gpu" => gpu = Some(val("--gpu")),
            "--startpos" => startpos = true,
            "--out" => out = val("--out"),
            "--noswap" => swap = false,
            "--opening" => opening_file = Some(val("--opening")),
            "-h" | "--help" => usage(),
            _ => {
                eprintln!("unknown arg {a:?}");
                usage();
            }
        }
    }
    let (spec0, spec1) = match (spec0, spec1) {
        (Some(a), Some(b)) => (a, b),
        _ => usage(),
    };
    let opening: Vec<String> = match &opening_file {
        Some(f) => std::fs::read_to_string(f)
            .unwrap_or_else(|e| {
                eprintln!("opening file: {e}");
                std::process::exit(2);
            })
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        None => Vec::new(),
    };
    let mut a = match resolve(&spec0, mt0, threads) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    a.movetime_ms = mt0;
    let mut b = match resolve(&spec1, mt1, threads) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    b.movetime_ms = mt1;
    let selected = [nodes, depth, clock]
        .into_iter()
        .filter(|value| value.is_some())
        .count();
    if selected > 1 {
        eprintln!("--nodes, --depth, and --clock are mutually exclusive");
        usage();
    }
    if nodes == Some(0) || depth == Some(0) || clock == Some(0) {
        eprintln!("--nodes, --depth, and --clock values must be greater than zero");
        usage();
    }
    let depth = depth.map(|depth| {
        u32::try_from(depth).unwrap_or_else(|_| {
            eprintln!("--depth must fit in an unsigned 32-bit integer");
            usage()
        })
    });
    for side in [&mut a, &mut b] {
        side.negotiate_protocol = protocol;
        side.gpu = gpu.clone();
        side.startpos = startpos;
        side.search = if let Some(nodes) = nodes {
            SearchMode::Nodes(nodes)
        } else if let Some(depth) = depth {
            SearchMode::Depth(depth)
        } else if let Some(clock) = clock {
            SearchMode::Clock {
                wtime_ms: clock,
                btime_ms: clock,
            }
        } else {
            SearchMode::MovetimeMs(side.movetime_ms)
        };
    }

    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&out)
        .unwrap_or_else(|e| {
            eprintln!("cannot open {out}: {e}");
            std::process::exit(1);
        });

    println!(
        "match: {} [{:?}]  vs  {} [{:?}]  ·  {games} games, swap={} threads={threads}",
        a.label,
        a.search,
        b.label,
        b.search,
        if swap { "on" } else { "off" }
    );

    // tally per config (W-L-D), plus per-color splits for A
    let mut tally = (0u32, 0u32, 0u32); // a wins, b wins, draws
    let mut a_color = [(0u32, 0u32, 0u32); 2]; // A's WLD as p0 / as p1

    for g in 1..=games {
        let a_is_p0 = !swap || g % 2 == 1;
        let gl = play_game(&a, &b, a_is_p0, g, maxply, &opening);
        let (mut a_w, mut b_w) = (false, false);
        match gl.winner {
            Some(w) => {
                let winner_is_a = (w == 0) == a_is_p0;
                if winner_is_a {
                    a_w = true;
                } else {
                    b_w = true;
                }
            }
            None => tally.2 += 1,
        }
        if a_w {
            tally.0 += 1;
            a_color[if a_is_p0 { 0 } else { 1 }].0 += 1;
        } else if b_w {
            tally.1 += 1;
            a_color[if a_is_p0 { 0 } else { 1 }].1 += 1;
        } else {
            a_color[if a_is_p0 { 0 } else { 1 }].2 += 1;
        }

        let mut record = serde_json::json!({
            "game": gl.game,
            "p0": gl.p0,
            "p1": gl.p1,
            "winner": gl.winner,
            "reason": gl.reason,
            "ply": gl.ply,
            "ms": gl.ms,
            "secs": (gl.secs * 100.0).round() / 100.0,
            "moves": gl.moves,
        });
        if let Some(clocks) = gl.clocks {
            record["clocks"] = serde_json::json!(clocks);
        }
        let _ = writeln!(log, "{record}");
        let _ = log.flush();

        let verdict = match gl.winner {
            Some(w) => {
                let lbl = if (w == 0) == a_is_p0 {
                    &a.label
                } else {
                    &b.label
                };
                format!("{} wins ({})", lbl, gl.reason)
            }
            None => format!("draw ({})", gl.reason),
        };
        println!(
            "[{g}/{games}] P1={} P2={} · ply {} · {verdict} · {:.1}s · A: {}-{}-{}",
            gl.p0, gl.p1, gl.ply, gl.secs, tally.0, tally.1, tally.2
        );
    }

    let sc = |t: (u32, u32, u32)| format!("{}-{}-{}", t.0, t.1, t.2);
    println!(
        "\nFINAL  {} : {}  draws {}   [score {}, B score {}]",
        a.label,
        b.label,
        tally.2,
        sc(tally),
        {
            let (w, l, d) = tally;
            format!("{l}-{w}-{d}")
        }
    );
    println!(
        "  A as P1: {}   A as P2: {}",
        sc(a_color[0]),
        sc(a_color[1])
    );
    println!("  log: {out}");
}
