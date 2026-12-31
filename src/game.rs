// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! Game session: in-process rules referee plus generation-scoped engine workers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ccp::moves::Move;
use crate::ccp::rules::Outcome;
use crate::ccp::state::State;
use crate::engine::{
    AnalysisResult, AnalysisSession, CcpEngine, EngineControl, EngineInfo, EngineOption,
    EngineSetting, HandshakeConfig, SearchMode,
};

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideCfg {
    pub kind: SideKind,
    pub cmd: String,
    pub movetime_ms: u64,
    pub threads: usize,
    pub search: SearchMode,
    pub negotiate_protocol: bool,
    pub gpu: Option<String>,
    pub startpos: bool,
    pub options: Vec<EngineSetting>,
    pub supports_stop: bool,
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
    pub label: String,
}

impl Default for SideCfg {
    fn default() -> Self {
        Self {
            kind: SideKind::Human,
            cmd: String::new(),
            movetime_ms: 500,
            threads: 1,
            search: SearchMode::MovetimeMs(500),
            negotiate_protocol: false,
            gpu: None,
            startpos: false,
            options: Vec::new(),
            supports_stop: false,
            env: Vec::new(),
            cwd: None,
            label: "Human".into(),
        }
    }
}

impl SideCfg {
    pub fn handshake(&self) -> HandshakeConfig {
        HandshakeConfig {
            threads: self.threads,
            negotiate_protocol: self.negotiate_protocol,
            gpu: self.gpu.clone(),
            startpos: self.startpos,
            options: self.options.clone(),
        }
    }

    pub fn search_mode(&self, clocks: Option<[u64; 2]>) -> SearchMode {
        match (&self.search, clocks) {
            (SearchMode::MovetimeMs(_), _) => SearchMode::MovetimeMs(self.movetime_ms),
            (SearchMode::Clock { .. }, Some(clocks)) => SearchMode::Clock {
                wtime_ms: clocks[0],
                btime_ms: clocks[1],
            },
            (SearchMode::Clock { wtime_ms, btime_ms }, None) => SearchMode::Clock {
                wtime_ms: *wtime_ms,
                btime_ms: *btime_ms,
            },
            (mode, _) => mode.clone(),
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

pub fn same_engine(a: &SideCfg, b: &SideCfg) -> bool {
    a.kind == b.kind && a.cmd == b.cmd && a.label == b.label
}

#[derive(Clone, Default)]
pub struct EngineMetadata {
    pub name: String,
    pub author: String,
    pub protocol: Option<String>,
    pub options: Vec<EngineOption>,
    pub info: EngineInfo,
}

#[derive(Clone)]
pub struct ClockState {
    pub initial_ms: [u64; 2],
    remaining: [Duration; 2],
    running: Option<(usize, Instant)>,
}

impl ClockState {
    pub fn new(initial_ms: [u64; 2]) -> Self {
        Self::stopped(initial_ms).started(Instant::now())
    }

    pub fn stopped(initial_ms: [u64; 2]) -> Self {
        Self {
            initial_ms,
            remaining: initial_ms.map(|ms| Duration::from_millis(ms)),
            running: None,
        }
    }

    pub fn started(mut self, now: Instant) -> Self {
        self.start_turn(0, now);
        self
    }

    fn resume(&mut self, player: usize) {
        self.start_turn(player, Instant::now());
    }

    fn duration(&self, player: usize, ongoing: bool) -> Duration {
        let elapsed = match self.running {
            Some((active, started)) if ongoing && player == active => started.elapsed(),
            _ => Duration::ZERO,
        };
        self.remaining[player].saturating_sub(elapsed)
    }

    fn millis(duration: Duration) -> u64 {
        if duration.is_zero() {
            return 0;
        }
        duration
            .as_millis()
            .saturating_add(u128::from(duration.subsec_nanos() % 1_000_000 != 0))
            .min(u64::MAX as u128) as u64
    }

    pub fn remaining_duration(&self, player: usize) -> Duration {
        self.duration(player, true)
    }

    pub fn remaining_ms(&self) -> [u64; 2] {
        self.remaining_pair(false)
    }

    pub fn remaining(&self, player: usize, ongoing: bool) -> u64 {
        Self::millis(self.duration(player, ongoing))
    }

    pub fn remaining_pair(&self, ongoing: bool) -> [u64; 2] {
        [self.remaining(0, ongoing), self.remaining(1, ongoing)]
    }

    pub fn expired(&self, player: usize) -> bool {
        self.duration(player, true).is_zero()
    }

    pub fn settle(&mut self, player: usize, now: Instant) -> Duration {
        if let Some((active, started)) = self.running {
            if active == player {
                self.remaining[player] =
                    self.remaining[player].saturating_sub(now.duration_since(started));
                self.running = None;
            }
        }
        self.remaining[player]
    }

    pub fn start_turn(&mut self, player: usize, now: Instant) {
        debug_assert!(self.running.is_none());
        self.running = Some((player, now));
    }
}

pub fn match_clocks(first: &SideCfg, second: &SideCfg) -> Option<[u64; 2]> {
    [&first.search, &second.search]
        .into_iter()
        .find_map(|mode| match mode {
            SearchMode::Clock { wtime_ms, btime_ms } => Some([*wtime_ms, *btime_ms]),
            _ => None,
        })
}

struct Inner {
    state: State,
    sides: [SideCfg; 2],
    status: Status,
    history: Vec<MoveRec>,
    thinking: Option<usize>,
    session: u64,
    revision: u64,
    engine_names: [String; 2],
    metadata: [EngineMetadata; 2],
    engine_logs: [Vec<String>; 2],
    events: Vec<String>,
    clocks: Option<ClockState>,
    controls: [Option<Arc<EngineControl>>; 2],
    closed: bool,
    transitioning: bool,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            state: State::initial(),
            sides: Default::default(),
            status: Status::Ongoing,
            history: Vec::new(),
            thinking: None,
            session: 0,
            revision: 0,
            engine_names: Default::default(),
            metadata: Default::default(),
            engine_logs: Default::default(),
            events: Vec::new(),
            clocks: None,
            controls: Default::default(),
            closed: false,
            transitioning: false,
        }
    }
}

struct EngineSlot {
    session: u64,
    engine: CcpEngine,
}

pub struct Game {
    inner: Arc<Mutex<Inner>>,
    engines: Arc<Mutex<[Option<EngineSlot>; 2]>>,
    transition: Arc<Mutex<()>>,
    wake: mpsc::Sender<WorkerMsg>,
    worker: Option<std::thread::JoinHandle<()>>,
    analysis_control: Arc<Mutex<Option<ActiveAnalysis>>>,
    next_analysis_id: AtomicU64,
}

struct ActiveAnalysis {
    id: u64,
    control: Option<Arc<EngineControl>>,
}

enum WorkerMsg {
    Wake,
    Shutdown,
}

fn legal_map(inner: &Inner) -> HashMap<u8, Vec<Move>> {
    let mut map = HashMap::new();
    if inner.status != Status::Ongoing {
        return map;
    }
    for mv in crate::ccp::moves::legal_moves(&inner.state, inner.state.player) {
        map.entry(mv.from).or_insert_with(Vec::new).push(mv);
    }
    for moves in map.values_mut() {
        moves.sort_by(|a, b| a.to.cmp(&b.to).then(a.len.cmp(&b.len)));
        moves.dedup_by_key(|m| m.to);
    }
    map
}

fn san_of(m: &Move) -> String {
    m.witness()
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join("-")
}

fn finish(inner: &mut Inner, winner: Option<usize>, reason: String) {
    if inner.status != Status::Ongoing {
        return;
    }
    let player = inner.state.player;
    if let Some(clocks) = &mut inner.clocks {
        clocks.settle(player, Instant::now());
    }
    inner.status = Status::Over {
        winner,
        reason: reason.clone(),
    };
    inner.thinking = None;
    inner.revision += 1;
    match winner {
        Some(player) => inner
            .events
            .push(format!("{} wins: {reason}", player_label(player))),
        None => inner.events.push(format!("draw: {reason}")),
    }
}

fn expire_locked(inner: &mut Inner) -> Option<[Option<Arc<EngineControl>>; 2]> {
    if inner.status != Status::Ongoing {
        return None;
    }
    let player = inner.state.player;
    let expired = inner
        .clocks
        .as_ref()
        .map(|clocks| clocks.expired(player))
        .unwrap_or(false);
    if !expired {
        return None;
    }
    finish(inner, Some(1 - player), "timeout".into());
    Some(std::mem::take(&mut inner.controls))
}

fn check_terminal(inner: &mut Inner) {
    if inner.status != Status::Ongoing {
        return;
    }
    match crate::ccp::rules::terminal(&inner.state) {
        Outcome::Ongoing => {}
        Outcome::Win(player) => finish(inner, Some(player), "goal".into()),
        Outcome::Draw => {
            let reason = if inner.state.ply >= crate::ccp::rules::MAX_PLY {
                "max_ply draw"
            } else {
                "draw"
            };
            finish(inner, None, reason.into());
        }
    }
}

impl Game {
    pub fn new() -> Game {
        let inner = Arc::new(Mutex::new(Inner::default()));
        let engines = Arc::new(Mutex::new([None, None]));
        let (wake, rx) = mpsc::channel();
        let worker_inner = inner.clone();
        let worker_engines = engines.clone();
        let worker = std::thread::spawn(move || worker_loop(worker_inner, worker_engines, rx));
        Self {
            inner,
            engines,
            transition: Arc::new(Mutex::new(())),
            wake,
            worker: Some(worker),
            analysis_control: Arc::new(Mutex::new(None)),
            next_analysis_id: AtomicU64::new(1),
        }
    }

    pub fn new_game(&self, first: SideCfg, second: SideCfg) {
        let clock_ms = match_clocks(&first, &second);
        assert!(
            clock_ms
                .map(|clocks| clocks.into_iter().all(|ms| ms > 0))
                .unwrap_or(true),
            "match clocks must be greater than zero"
        );
        let _transition = self.transition.lock().unwrap();
        let controls = {
            let mut inner = self.inner.lock().unwrap();
            inner.transitioning = true;
            inner.session += 1;
            inner.revision += 1;
            inner.state = State::initial();
            inner.sides = [first, second];
            inner.status = Status::Ongoing;
            inner.history.clear();
            inner.thinking = None;
            inner.engine_names = Default::default();
            inner.metadata = Default::default();
            inner.engine_logs = Default::default();
            inner.clocks = clock_ms.map(ClockState::stopped);
            std::mem::take(&mut inner.controls)
        };
        kill_controls(controls);
        self.cancel_analysis();
        self.drain_engines();
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(clocks) = &mut inner.clocks {
                clocks.start_turn(0, Instant::now());
            }
            inner.transitioning = false;
        }
        self.kick();
    }

    fn drain_engines(&self) {
        let mut slots = self.engines.lock().unwrap();
        for slot in slots.iter_mut() {
            slot.take();
        }
    }

    fn cancel_analysis(&self) {
        if let Some(active) = self.analysis_control.lock().unwrap().take() {
            if let Some(control) = active.control {
                control.kill();
            }
        }
    }

    pub fn undo(&self) {
        let _transition = self.transition.lock().unwrap();
        let action = {
            let mut inner = self.inner.lock().unwrap();
            if inner.transitioning {
                return;
            }
            match inner.history.pop() {
                None => None,
                Some(m) => {
                    inner.transitioning = true;
                    let current = inner.state.player;
                    if let Some(clocks) = &mut inner.clocks {
                        clocks.settle(current, Instant::now());
                    }
                    inner.session += 1;
                    inner.revision += 1;
                    inner.state.undo_raw(m.from as usize, m.to as usize);
                    inner.status = Status::Ongoing;
                    inner.thinking = None;
                    let player = inner.state.player;
                    inner
                        .events
                        .push(format!("undo {} (clocks preserved)", m.san));
                    Some((player, std::mem::take(&mut inner.controls)))
                }
            }
        };
        if let Some((player, controls)) = action {
            kill_controls(controls);
            self.cancel_analysis();
            self.drain_engines();
            let mut inner = self.inner.lock().unwrap();
            if let Some(clocks) = &mut inner.clocks {
                clocks.resume(player);
            }
            inner.transitioning = false;
            drop(inner);
            self.kick();
        }
    }

    pub fn resign(&self, player: usize) {
        let controls = {
            let mut inner = self.inner.lock().unwrap();
            if inner.status != Status::Ongoing || inner.transitioning {
                return;
            }
            finish(&mut inner, Some(1 - player), "resign".into());
            std::mem::take(&mut inner.controls)
        };
        kill_controls(controls);
        self.kick();
    }

    pub fn stop(&self) -> Result<(), String> {
        let control = {
            let inner = self.inner.lock().unwrap();
            let player = inner.state.player;
            if inner.status != Status::Ongoing
                || inner.transitioning
                || inner.sides[player].kind != SideKind::Engine
                || !inner.sides[player].supports_stop
            {
                return Err("CCP stop is not enabled for this engine".into());
            }
            inner.controls[player]
                .as_ref()
                .filter(|control| control.is_searching())
                .cloned()
                .ok_or("no engine search is running")?
        };
        control.stop()
    }

    pub fn analyze(&self, player: usize, topk: usize) -> Result<AnalysisRequest, String> {
        let id = self.next_analysis_id.fetch_add(1, Ordering::Relaxed);
        let (cfg, cells, state_player, ply, session, revision) = {
            let inner = self.inner.lock().unwrap();
            if inner.closed || inner.transitioning {
                return Err("game is changing".into());
            }
            let cfg = inner.sides[player].clone();
            if cfg.kind != SideKind::Engine {
                return Err("analysis requires an engine side".into());
            }
            let mut slot = self.analysis_control.lock().unwrap();
            if slot.is_some() {
                return Err("analysis is already running".into());
            }
            *slot = Some(ActiveAnalysis { id, control: None });
            (
                cfg,
                inner.state.to_compact(),
                inner.state.player,
                inner.state.ply,
                inner.session,
                inner.revision,
            )
        };
        let (tx, rx) = mpsc::channel();
        let active = self.analysis_control.clone();
        let request_cancel = active.clone();
        std::thread::spawn(move || {
            let result = (|| {
                {
                    let slot = active.lock().unwrap();
                    if slot.as_ref().map(|active| active.id) != Some(id) {
                        return Err("analysis cancelled".into());
                    }
                }
                let mut session = AnalysisSession::launch(&cfg.cmd, &cfg.env, cfg.cwd.as_deref())?;
                {
                    let mut slot = active.lock().unwrap();
                    match slot.as_mut() {
                        Some(active) if active.id == id && active.control.is_none() => {
                            active.control = Some(session.control());
                        }
                        _ => return Err("analysis cancelled".into()),
                    }
                }
                session.run(&cells, state_player, ply, topk, &cfg.handshake())
            })();
            let mut slot = active.lock().unwrap();
            let result = match slot.as_ref().map(|active| active.id) {
                Some(active_id) if active_id == id => {
                    *slot = None;
                    result
                }
                _ => Err("analysis cancelled".into()),
            };
            drop(slot);
            let _ = tx.send(result);
        });
        Ok(AnalysisRequest {
            receiver: rx,
            cancel: request_cancel,
            id,
            session,
            revision,
        })
    }
}

pub struct AnalysisRequest {
    pub receiver: mpsc::Receiver<Result<AnalysisResult, String>>,
    pub session: u64,
    pub revision: u64,
    cancel: Arc<Mutex<Option<ActiveAnalysis>>>,
    id: u64,
}

impl AnalysisRequest {
    pub fn try_recv(&self) -> Result<Result<AnalysisResult, String>, mpsc::TryRecvError> {
        self.receiver.try_recv()
    }
}

impl Drop for AnalysisRequest {
    fn drop(&mut self) {
        let mut slot = self.cancel.lock().unwrap();
        if slot.as_ref().map(|active| active.id) == Some(self.id) {
            if let Some(active) = slot.take() {
                if let Some(control) = active.control {
                    control.kill();
                }
            }
        }
    }
}

impl Game {
    pub fn poll(&self) {
        let controls = {
            let mut inner = self.inner.lock().unwrap();
            expire_locked(&mut inner)
        };
        if let Some(controls) = controls {
            kill_controls(controls);
            self.kick();
        }
    }

    pub fn human_move(&self, from: u8, to: u8) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != Status::Ongoing || inner.transitioning {
            return Err("game is over".into());
        }
        if inner.thinking.is_some() {
            return Err("engine is thinking".into());
        }
        let player = inner.state.player;
        if inner.sides[player].kind != SideKind::Human {
            return Err("not a human turn".into());
        }
        if inner
            .clocks
            .as_ref()
            .map(|c| c.expired(player))
            .unwrap_or(false)
        {
            finish(&mut inner, Some(1 - player), "timeout".into());
            drop(inner);
            self.kick();
            return Err("game is over".into());
        }
        let mv = crate::ccp::moves::legal_moves(&inner.state, player)
            .into_iter()
            .find(|m| m.from == from && m.to == to)
            .ok_or_else(|| format!("illegal move {from}->{to}"))?;
        let san = san_of(&mv);
        let settled = inner
            .clocks
            .as_mut()
            .map(|clocks| clocks.settle(player, Instant::now()));
        if settled
            .map(|remaining| remaining.is_zero())
            .unwrap_or(false)
        {
            finish(&mut inner, Some(1 - player), "timeout".into());
            drop(inner);
            self.kick();
            return Err("game is over".into());
        }
        inner.state.apply_raw(from as usize, to as usize);
        inner.revision += 1;
        let ply = inner.state.ply - 1;
        inner.history.push(MoveRec {
            ply,
            player,
            from,
            to,
            path: mv.witness().to_vec(),
            san: san.clone(),
            ms: None,
            source: "human".into(),
        });
        inner.events.push(format!("{} {san}", player_label(player)));
        check_terminal(&mut inner);
        if inner.status == Status::Ongoing {
            let next = inner.state.player;
            if let Some(clocks) = &mut inner.clocks {
                clocks.start_turn(next, Instant::now());
            }
        }
        drop(inner);
        self.kick();
        Ok(())
    }

    pub fn kick(&self) {
        let _ = self.wake.send(WorkerMsg::Wake);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.poll();
        let inner = self.inner.lock().unwrap();
        let ongoing = inner.status == Status::Ongoing;
        let clocks = inner
            .clocks
            .as_ref()
            .map(|clocks| [clocks.remaining(0, ongoing), clocks.remaining(1, ongoing)]);
        let player = inner.state.player;
        let can_stop = ongoing
            && !inner.transitioning
            && inner.sides[player].kind == SideKind::Engine
            && inner.sides[player].supports_stop
            && inner.controls[player]
                .as_ref()
                .map(|control| control.is_searching())
                .unwrap_or(false);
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
            metadata: inner.metadata.clone(),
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
            human_turn: ongoing
                && !inner.transitioning
                && inner.thinking.is_none()
                && inner.sides[inner.state.player].kind == SideKind::Human,
            session: inner.session,
            revision: inner.revision,
            clocks,
            can_stop,
        }
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let controls = {
            let mut inner = self.inner.lock().unwrap();
            inner.closed = true;
            inner.revision += 1;
            inner.thinking = None;
            std::mem::take(&mut inner.controls)
        };
        kill_controls(controls);
        self.cancel_analysis();
        let _ = self.wake.send(WorkerMsg::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let mut slots = self.engines.lock().unwrap();
        for slot in slots.iter_mut() {
            slot.take();
        }
    }
}

fn kill_controls(controls: [Option<Arc<EngineControl>>; 2]) {
    for control in controls.into_iter().flatten() {
        control.kill();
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
    pub metadata: [EngineMetadata; 2],
    pub engine_logs: [Vec<String>; 2],
    pub legal: HashMap<u8, Vec<Move>>,
    pub human_turn: bool,
    pub session: u64,
    pub revision: u64,
    pub clocks: Option<[u64; 2]>,
    pub can_stop: bool,
}

struct Turn {
    session: u64,
    revision: u64,
    player: usize,
    cells: String,
    ply: u32,
    cfg: SideCfg,
}

fn take_turn(inner: &Arc<Mutex<Inner>>) -> Option<Turn> {
    let mut g = inner.lock().unwrap();
    if g.closed || g.transitioning || g.status != Status::Ongoing {
        return None;
    }
    let player = g.state.player;
    g.thinking = None;
    if let Some(controls) = expire_locked(&mut g) {
        drop(g);
        kill_controls(controls);
        return None;
    }
    if g.sides[player].kind != SideKind::Engine {
        return None;
    }
    let cfg = g.sides[player].clone();
    g.thinking = Some(player);
    Some(Turn {
        session: g.session,
        revision: g.revision,
        player,
        cells: g.state.to_compact(),
        ply: g.state.ply,
        cfg,
    })
}

fn current(inner: &Arc<Mutex<Inner>>, session: u64, revision: u64) -> bool {
    let inner = inner.lock().unwrap();
    !inner.closed
        && !inner.transitioning
        && inner.session == session
        && inner.revision == revision
        && inner.status == Status::Ongoing
}

fn worker_loop(
    inner: Arc<Mutex<Inner>>,
    engines: Arc<Mutex<[Option<EngineSlot>; 2]>>,
    wake: mpsc::Receiver<WorkerMsg>,
) {
    'worker: while let Ok(message) = wake.recv() {
        match message {
            WorkerMsg::Shutdown => break,
            WorkerMsg::Wake => {}
        }
        loop {
            match wake.try_recv() {
                Ok(WorkerMsg::Wake) => {}
                Ok(WorkerMsg::Shutdown) => break 'worker,
                Err(_) => break,
            }
        }
        run_turns(&inner, &engines);
    }
    let mut slots = engines.lock().unwrap();
    for slot in slots.iter_mut() {
        slot.take();
    }
}

fn run_turns(inner: &Arc<Mutex<Inner>>, engines: &Arc<Mutex<[Option<EngineSlot>; 2]>>) {
    'turns: loop {
        let Some(turn) = take_turn(&inner) else { break };
        let started = Instant::now();
        let result = {
            let mut slots = engines.lock().unwrap();
            if !current(inner, turn.session, turn.revision) {
                slots[turn.player].take();
                continue 'turns;
            }
            if slots[turn.player].as_ref().map(|slot| slot.session) != Some(turn.session) {
                slots[turn.player].take();
            }
            if slots[turn.player].is_none() {
                match CcpEngine::launch(&turn.cfg.cmd, &turn.cfg.env, turn.cfg.cwd.as_deref()) {
                    Ok(mut engine) => {
                        let handshake_timeout = {
                            let g = inner.lock().unwrap();
                            g.clocks
                                .as_ref()
                                .map(|clocks| clocks.remaining_duration(turn.player))
                                .unwrap_or(Duration::from_secs(125))
                        };
                        let control = engine.control();
                        {
                            let mut g = inner.lock().unwrap();
                            if g.session != turn.session || g.revision != turn.revision {
                                drop(g);
                                engine.kill();
                                continue 'turns;
                            }
                            g.controls[turn.player] = Some(control);
                        }
                        let handshake =
                            engine.handshake_with_timeout(&turn.cfg.handshake(), handshake_timeout);
                        let mut g = inner.lock().unwrap();
                        if g.session != turn.session || g.revision != turn.revision {
                            drop(g);
                            engine.kill();
                            continue 'turns;
                        }
                        if let Some(controls) = expire_locked(&mut g) {
                            drop(g);
                            kill_controls(controls);
                            engine.kill();
                            break;
                        }
                        g.engine_logs[turn.player] = engine.log.clone();
                        g.engine_names[turn.player] = engine.name.clone();
                        g.metadata[turn.player] = EngineMetadata {
                            name: engine.name.clone(),
                            author: engine.author.clone(),
                            protocol: engine.protocol.clone(),
                            options: engine.options.clone(),
                            info: engine.info.clone(),
                        };
                        if let Err(error) = handshake {
                            if error == "engine cancelled" {
                                drop(g);
                                engine.kill();
                                continue 'turns;
                            }
                            g.thinking = None;
                            finish(
                                &mut g,
                                Some(1 - turn.player),
                                format!("engine forfeit: handshake: {error}"),
                            );
                            drop(g);
                            engine.kill();
                            break;
                        }
                        slots[turn.player] = Some(EngineSlot {
                            session: turn.session,
                            engine,
                        });
                    }
                    Err(error) => {
                        let mut g = inner.lock().unwrap();
                        if g.session != turn.session || g.revision != turn.revision {
                            continue 'turns;
                        }
                        if let Some(controls) = expire_locked(&mut g) {
                            drop(g);
                            kill_controls(controls);
                            break;
                        }
                        g.thinking = None;
                        finish(
                            &mut g,
                            Some(1 - turn.player),
                            format!("engine forfeit: {error}"),
                        );
                        drop(g);
                        break;
                    }
                }
            }
            if !current(&inner, turn.session, turn.revision) {
                slots[turn.player].take();
                continue 'turns;
            }
            let (mode, timeout) = {
                let mut g = inner.lock().unwrap();
                if let Some(controls) = expire_locked(&mut g) {
                    drop(g);
                    kill_controls(controls);
                    slots[turn.player].take();
                    continue 'turns;
                }
                let values = g.clocks.as_ref().map(|c| c.remaining_pair(true));
                let mode = turn.cfg.search_mode(values);
                let timeout = match mode {
                    SearchMode::Clock { .. } => g
                        .clocks
                        .as_ref()
                        .map(|c| c.remaining_duration(turn.player) + Duration::from_secs(2))
                        .unwrap_or_else(|| mode.response_timeout(turn.player)),
                    _ => mode.response_timeout(turn.player),
                };
                (mode, timeout)
            };
            let result = slots[turn.player]
                .as_mut()
                .unwrap()
                .engine
                .think_with_timeout(&turn.cells, turn.player, turn.ply, &mode, timeout);
            if let Some(slot) = slots[turn.player].as_ref() {
                let mut g = inner.lock().unwrap();
                if g.session == turn.session && g.revision == turn.revision {
                    g.engine_logs[turn.player] = slot.engine.log.clone();
                    g.metadata[turn.player].options = slot.engine.options.clone();
                    g.metadata[turn.player].info = slot.engine.info.clone();
                }
            }
            result
        };
        let elapsed = started.elapsed();
        let mut g = inner.lock().unwrap();
        let cancelled = g.controls[turn.player]
            .as_ref()
            .map(|control| control.is_cancelled())
            .unwrap_or(true);
        if g.closed
            || g.session != turn.session
            || g.revision != turn.revision
            || g.status != Status::Ongoing
            || cancelled
        {
            drop(g);
            engines.lock().unwrap()[turn.player].take();
            continue;
        }
        if let Some(controls) = expire_locked(&mut g) {
            drop(g);
            kill_controls(controls);
            engines.lock().unwrap()[turn.player].take();
            break;
        }
        let remaining = g
            .clocks
            .as_mut()
            .map(|clocks| clocks.settle(turn.player, Instant::now()));
        if remaining
            .map(|remaining| remaining.is_zero())
            .unwrap_or(false)
        {
            g.thinking = None;
            finish(&mut g, Some(1 - turn.player), "timeout".into());
            drop(g);
            engines.lock().unwrap()[turn.player].take();
            break;
        }
        let requested_path = match result {
            Ok(path) => path,
            Err(error) => {
                g.thinking = None;
                finish(
                    &mut g,
                    Some(1 - turn.player),
                    format!("engine forfeit: {error}"),
                );
                drop(g);
                engines.lock().unwrap()[turn.player].take();
                break;
            }
        };
        let path =
            match crate::ccp::moves::validate_engine_path(&g.state, turn.player, &requested_path) {
                Ok(path) => path,
                Err(error) => {
                    g.thinking = None;
                    finish(
                        &mut g,
                        Some(1 - turn.player),
                        format!("engine forfeit: {error}"),
                    );
                    drop(g);
                    engines.lock().unwrap()[turn.player].take();
                    break;
                }
            };
        let from = path[0];
        let to = path[path.len() - 1];
        g.state.apply_raw(from as usize, to as usize);
        g.revision += 1;
        let ply = g.state.ply - 1;
        let san = path
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join("-");
        let ms = elapsed.as_millis() as u64;
        g.history.push(MoveRec {
            ply,
            player: turn.player,
            from,
            to,
            path,
            san: san.clone(),
            ms: Some(ms),
            source: "engine".into(),
        });
        g.events
            .push(format!("{} {san} ({ms}ms)", player_label(turn.player)));
        g.thinking = None;
        check_terminal(&mut g);
        let over = g.status != Status::Ongoing;
        if !over {
            let next = g.state.player;
            if let Some(clocks) = &mut g.clocks {
                clocks.start_turn(next, Instant::now());
            }
        }
        drop(g);
        if over {
            break;
        }
    }
    let cleanup = {
        let g = inner.lock().unwrap();
        g.closed || g.status != Status::Ongoing
    };
    if cleanup {
        let mut slots = engines.lock().unwrap();
        for slot in slots.iter_mut() {
            slot.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_identity_ignores_runtime_settings() {
        let a = SideCfg {
            kind: SideKind::Engine,
            cmd: "engine --ccp".into(),
            label: "Engine".into(),
            ..Default::default()
        };
        let mut b = a.clone();
        b.movetime_ms = 2_000;
        b.threads = 4;
        b.search = SearchMode::Depth(12);
        assert!(same_engine(&a, &b));
        b.label = "Another engine".into();
        assert!(!same_engine(&a, &b));
    }

    #[test]
    fn player_labels_are_one_based() {
        assert_eq!(player_label(0), "P1");
        assert_eq!(player_label(1), "P2");
    }

    #[test]
    fn movetime_setting_tracks_legacy_field() {
        let mut cfg = SideCfg::default();
        cfg.movetime_ms = 250;
        assert_eq!(cfg.search_mode(None), SearchMode::MovetimeMs(250));
        cfg.search = SearchMode::Nodes(1000);
        assert_eq!(cfg.search_mode(None), SearchMode::Nodes(1000));
    }

    #[test]
    fn zero_match_clock_is_rejected_before_game_reset() {
        let game = Game::new();
        let initial_session = game.snapshot().session;
        let mut side = SideCfg::default();
        side.search = SearchMode::Clock {
            wtime_ms: 0,
            btime_ms: 1_000,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            game.new_game(side.clone(), SideCfg::default());
        }));
        assert!(result.is_err());
        assert_eq!(game.snapshot().ply, 0);
        assert_eq!(game.snapshot().session, initial_session);
        game.new_game(SideCfg::default(), SideCfg::default());
        assert_eq!(game.snapshot().session, initial_session + 1);
        game.undo();
    }

    #[test]
    fn clock_display_counts_only_current_player() {
        let mut clocks = ClockState::new([10_000, 10_000]);
        clocks.running = Some((0, Instant::now() - Duration::from_millis(100)));
        assert!(clocks.remaining(0, true) <= 9_900);
        assert_eq!(clocks.remaining(1, true), 10_000);
        clocks.settle(0, Instant::now());
        let settled = clocks.remaining_ms();
        clocks.settle(0, Instant::now());
        assert_eq!(clocks.remaining_ms(), settled);
        assert!(clocks.remaining_ms()[0] <= 9_900);
        assert_eq!(clocks.remaining_ms()[1], 10_000);
    }
}
