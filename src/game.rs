// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! Game session: in-process rules referee plus engine orchestration on a
//! worker thread.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::ccp::moves::Move;
use crate::ccp::rules::Outcome;
use crate::ccp::state::State;

use crate::engine::CcpEngine;

#[derive(Clone, PartialEq, Eq)]
pub enum SideKind {
    Human,
    Engine,
}

pub fn player_label(player: usize) -> &'static str {
    if player == 0 {
        "P1"
    } else {
        "P2"
    }
}

#[derive(Clone)]
pub struct SideCfg {
    pub kind: SideKind,
    pub cmd: String,
    pub movetime_ms: u64,
    pub threads: usize,
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
    pub label: String,
}

impl Default for SideCfg {
    fn default() -> Self {
        SideCfg {
            kind: SideKind::Human,
            cmd: String::new(),
            movetime_ms: 500,
            threads: 1,
            env: Vec::new(),
            cwd: None,
            label: "Human".into(),
        }
    }
}

#[derive(Clone)]
pub struct MoveRec {
    pub ply: u32,
    pub player: usize,
    pub from: u8,
    pub to: u8,
    pub path: Vec<u8>,
    pub san: String,
    pub ms: Option<u64>,
    pub source: String,
}

#[derive(Clone, PartialEq)]
pub enum Status {
    Ongoing,
    Over {
        winner: Option<usize>,
        reason: String,
    },
}

/// Movetime and thread count do not change dropdown selection identity.
pub fn same_engine(a: &SideCfg, b: &SideCfg) -> bool {
    a.kind == b.kind && a.cmd == b.cmd && a.label == b.label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_identity_ignores_movetime_and_threads() {
        let a = SideCfg {
            kind: SideKind::Engine,
            cmd: "engine --ccp".into(),
            label: "Engine".into(),
            ..Default::default()
        };
        let mut b = a.clone();
        b.movetime_ms = 2_000;
        b.threads = 4;
        assert!(same_engine(&a, &b));
        b.label = "Another engine".into();
        assert!(!same_engine(&a, &b));
    }

    #[test]
    fn player_labels_are_one_based() {
        assert_eq!(player_label(0), "P1");
        assert_eq!(player_label(1), "P2");
    }
}

struct Inner {
    state: State,
    sides: [SideCfg; 2],
    status: Status,
    history: Vec<MoveRec>,
    thinking: Option<usize>,
    gen: u64,
    engine_names: [String; 2],
    engine_logs: [Vec<String>; 2],
    events: Vec<String>,
}

pub struct Game {
    inner: Arc<Mutex<Inner>>,
    engines: Arc<Mutex<[Option<CcpEngine>; 2]>>,
    worker_busy: Arc<AtomicBool>,
    restart: Arc<AtomicBool>,
    kick_seq: Arc<AtomicU64>,
}

fn check_terminal(inner: &mut Inner) {
    if inner.status != Status::Ongoing {
        return;
    }
    let s = &inner.state;
    match crate::ccp::rules::terminal(s) {
        Outcome::Ongoing => {}
        Outcome::Win(p) => {
            inner.status = Status::Over {
                winner: Some(p),
                reason: "goal".into(),
            };
            inner.thinking = None;
            inner
                .events
                .push(format!("{} wins (ply {})", player_label(p), s.ply));
        }
        Outcome::Draw => {
            let reason = if s.ply >= crate::ccp::rules::MAX_PLY {
                "max_ply draw"
            } else {
                "draw"
            };
            inner.status = Status::Over {
                winner: None,
                reason: reason.into(),
            };
            inner.thinking = None;
            inner
                .events
                .push(format!("draw at ply {} ({reason})", s.ply));
        }
    }
}

fn san_of(m: &Move) -> String {
    m.witness()
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join("-")
}

/// One witness per (from,to) endpoint, shortest first.
fn legal_map(inner: &Inner) -> HashMap<u8, Vec<Move>> {
    let mut map: HashMap<u8, Vec<Move>> = HashMap::new();
    if inner.status != Status::Ongoing {
        return map;
    }
    let p = inner.state.player;
    for m in crate::ccp::moves::legal_moves(&inner.state, p) {
        map.entry(m.from).or_default().push(m);
    }
    for mv in map.values_mut() {
        mv.sort_by(|a, b| a.to.cmp(&b.to).then(a.len.cmp(&b.len)));
        mv.dedup_by_key(|m| m.to);
    }
    map
}

impl Default for Inner {
    fn default() -> Inner {
        Inner {
            state: State::initial(),
            sides: Default::default(),
            status: Status::Ongoing,
            history: Vec::new(),
            thinking: None,
            gen: 0,
            engine_names: Default::default(),
            engine_logs: Default::default(),
            events: Vec::new(),
        }
    }
}

impl Game {
    pub fn new() -> Game {
        Game {
            inner: Arc::new(Mutex::new(Inner {
                status: Status::Ongoing,
                ..Default::default()
            })),
            engines: Arc::new(Mutex::new([None, None])),
            worker_busy: Arc::new(AtomicBool::new(false)),
            restart: Arc::new(AtomicBool::new(false)),
            kick_seq: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn new_game(&self, first: SideCfg, second: SideCfg) {
        self.kill_engines();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.state = State::initial();
            inner.sides = [first, second];
            inner.status = Status::Ongoing;
            inner.history.clear();
            inner.thinking = None;
            inner.engine_names = Default::default();
            inner.engine_logs = Default::default();
            inner.gen += 1;
            inner.events.push("new game".into());
        }
        self.kick();
    }

    fn kill_engines(&self) {
        // Never block the UI on a worker mid-think: set the flag (the worker
        // kills engines at its engine-lock checkpoints) and kill opportunistically
        // if the lock happens to be free.
        self.restart.store(true, Ordering::SeqCst);
        if let Ok(mut slots) = self.engines.try_lock() {
            for slot in slots.iter_mut() {
                if let Some(mut e) = slot.take() {
                    e.kill();
                }
            }
            self.restart.store(false, Ordering::SeqCst);
        }
    }

    pub fn undo(&self) {
        let kick = {
            let mut inner = self.inner.lock().unwrap();
            match inner.history.pop() {
                None => false,
                Some(m) => {
                    inner.state.undo_raw(m.from as usize, m.to as usize);
                    inner.status = Status::Ongoing;
                    inner.thinking = None;
                    inner.gen += 1;
                    inner.events.push(format!("undo {}", m.san));
                    true
                }
            }
        };
        if kick {
            self.kill_engines();
            self.kick();
        }
    }

    pub fn resign(&self, player: usize) {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != Status::Ongoing {
            return;
        }
        inner.status = Status::Over {
            winner: Some(1 - player),
            reason: "resign".into(),
        };
        inner.thinking = None;
        inner.gen += 1;
        inner
            .events
            .push(format!("{} resigns", player_label(player)));
    }

    pub fn human_move(&self, from: u8, to: u8) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != Status::Ongoing {
            return Err("game is over".into());
        }
        if inner.thinking.is_some() {
            return Err("engine is thinking".into());
        }
        let p = inner.state.player;
        if inner.sides[p].kind != SideKind::Human {
            return Err("not a human turn".into());
        }
        let mv = crate::ccp::moves::legal_moves(&inner.state, p)
            .into_iter()
            .find(|m| m.from == from && m.to == to)
            .ok_or_else(|| format!("illegal move {from}->{to}"))?;
        let san = san_of(&mv);
        inner.state.apply_raw(from as usize, to as usize);
        let ply = inner.state.ply - 1;
        inner.history.push(MoveRec {
            ply,
            player: p,
            from,
            to,
            path: mv.witness().to_vec(),
            san: san.clone(),
            ms: None,
            source: "human".into(),
        });
        inner.events.push(format!("{} {san}", player_label(p)));
        check_terminal(&mut inner);
        drop(inner);
        self.kick();
        Ok(())
    }

    /// Start the thinking worker if it's an engine's turn.
    pub fn kick(&self) {
        self.kick_seq.fetch_add(1, Ordering::SeqCst);
        if self.worker_busy.swap(true, Ordering::SeqCst) {
            return; // live worker re-reads state each loop
        }
        let inner = self.inner.clone();
        let engines = self.engines.clone();
        let busy = self.worker_busy.clone();
        let restart = self.restart.clone();
        let kick_seq = self.kick_seq.clone();
        std::thread::spawn(move || worker(inner, engines, busy, restart, kick_seq));
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.inner.lock().unwrap();
        Snapshot {
            cells: inner.state.to_compact(),
            player: inner.state.player,
            ply: inner.state.ply,
            status: inner.status.clone(),
            thinking: inner.thinking,
            history: inner.history.clone(),
            events: inner.events.iter().rev().take(60).cloned().collect(),
            sides: inner.sides.clone(),
            engine_names: inner.engine_names.clone(),
            engine_logs: [
                inner.engine_logs[0]
                    .iter()
                    .rev()
                    .take(200)
                    .cloned()
                    .collect(),
                inner.engine_logs[1]
                    .iter()
                    .rev()
                    .take(200)
                    .cloned()
                    .collect(),
            ],
            legal: legal_map(&inner),
            human_turn: inner.status == Status::Ongoing
                && inner.thinking.is_none()
                && inner.sides[inner.state.player].kind == SideKind::Human,
            gen: inner.gen,
        }
    }
}

pub struct Snapshot {
    pub cells: String,
    pub player: usize,
    pub ply: u32,
    pub status: Status,
    pub thinking: Option<usize>,
    pub history: Vec<MoveRec>,
    pub events: Vec<String>,
    pub sides: [SideCfg; 2],
    pub engine_names: [String; 2],
    pub engine_logs: [Vec<String>; 2],
    pub legal: HashMap<u8, Vec<Move>>,
    pub human_turn: bool,
    pub gen: u64,
}

fn worker(
    inner: Arc<Mutex<Inner>>,
    engines: Arc<Mutex<[Option<CcpEngine>; 2]>>,
    busy: Arc<AtomicBool>,
    restart: Arc<AtomicBool>,
    kick_seq: Arc<AtomicU64>,
) {
    let mut served_seq = kick_seq.load(Ordering::SeqCst);
    loop {
        // 1. decide whose turn / snapshot the request
        let (gen, player, cells, ply, cfg) = {
            let mut g = inner.lock().unwrap();
            if g.status != Status::Ongoing {
                break;
            }
            let p = g.state.player;
            // any prior thinking flag is stale past a completed apply
            g.thinking = None;
            if g.sides[p].kind != SideKind::Engine {
                break;
            }
            (
                g.gen,
                p,
                g.state.to_compact(),
                g.state.ply,
                g.sides[p].clone(),
            )
        };
        {
            let mut g = inner.lock().unwrap();
            g.thinking = Some(player);
        }

        // 2. get/launch the engine and think (engine slot lock held: one pipe, one driver)
        let mut result: Result<(Vec<u8>, u64), String> = Err("not attempted".into());
        {
            let mut slots = engines.lock().unwrap();
            if restart.swap(false, Ordering::SeqCst) {
                // a new/undo landed while we were between locks
                for slot in slots.iter_mut() {
                    if let Some(mut e) = slot.take() {
                        e.kill();
                    }
                }
            }
            if slots[player].is_none() {
                match CcpEngine::launch(&cfg.cmd, &cfg.env, cfg.cwd.as_deref()) {
                    Ok(mut e) => {
                        let hs = e.handshake(cfg.threads);
                        {
                            let mut g = inner.lock().unwrap();
                            if g.gen != gen {
                                continue; // canceled while launching
                            }
                            g.engine_names[player] = e.name.clone();
                        }
                        match hs {
                            Ok(()) => slots[player] = Some(e),
                            Err(err) => result = Err(format!("handshake: {err}")),
                        }
                    }
                    Err(err) => result = Err(err),
                }
            }
            if result.is_err() && slots[player].is_some() {
                let t0 = Instant::now();
                let r = slots[player]
                    .as_mut()
                    .unwrap()
                    .think(&cells, player, ply, cfg.movetime_ms);
                result = r.map(|path| (path, t0.elapsed().as_millis() as u64));
            }
            // copy transcript out for the console panel
            if let Some(e) = slots[player].as_ref() {
                let mut g = inner.lock().unwrap();
                g.engine_logs[player] = e.log.clone();
            }
        }

        // 3. apply or forfeit under the state lock
        let mut g = inner.lock().unwrap();
        if g.gen != gen {
            continue; // canceled by undo/new-game: loop re-reads fresh state
        }
        let (requested_path, ms) = match result {
            Ok(v) => v,
            Err(err) => {
                g.status = Status::Over {
                    winner: Some(1 - player),
                    reason: format!("engine forfeit: {err}"),
                };
                g.thinking = None;
                g.events
                    .push(format!("{} forfeit: {err}", player_label(player)));
                break;
            }
        };
        let path = match crate::ccp::moves::validate_engine_path(&g.state, player, &requested_path)
        {
            Ok(path) => path,
            Err(err) => {
                g.status = Status::Over {
                    winner: Some(1 - player),
                    reason: format!("engine forfeit: {err}"),
                };
                g.thinking = None;
                g.events
                    .push(format!("{} forfeit: {err}", player_label(player)));
                break;
            }
        };
        let from = path[0];
        let to = path[path.len() - 1];
        g.state.apply_raw(from as usize, to as usize);
        let ply = g.state.ply - 1;
        let san = path
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join("-");
        g.history.push(MoveRec {
            ply,
            player,
            from,
            to,
            path: path.clone(),
            san: san.clone(),
            ms: Some(ms),
            source: "engine".into(),
        });
        g.events
            .push(format!("{} {san} ({}ms)", player_label(player), ms));
        check_terminal(&mut g);
        drop(g);
        served_seq = kick_seq.load(Ordering::SeqCst);
        // loop continues for the next turn; if next is human, top of loop exits
    }

    loop {
        busy.store(false, Ordering::SeqCst);
        if kick_seq.load(Ordering::SeqCst) == served_seq {
            break;
        }
        if busy.swap(true, Ordering::SeqCst) {
            break;
        }
        served_seq = kick_seq.load(Ordering::SeqCst);
        if kick_seq.load(Ordering::SeqCst) == served_seq {
            busy.store(false, Ordering::SeqCst);
            break;
        }
        let inner = inner.clone();
        let engines = engines.clone();
        let busy = busy.clone();
        let restart = restart.clone();
        let kick_seq = kick_seq.clone();
        std::thread::spawn(move || worker(inner, engines, busy, restart, kick_seq));
        break;
    }
}
