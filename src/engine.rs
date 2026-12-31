// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! CCP engine subprocess client.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineOption {
    pub name: String,
    pub kind: String,
    pub default: String,
    pub min: Option<String>,
    pub max: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineInfo {
    pub depth: Option<u32>,
    pub nodes: Option<u64>,
    pub score_cp: Option<i32>,
    pub pv: Vec<u8>,
    pub text: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnalysisMove {
    pub path: Vec<u8>,
    pub policy: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnalysisResult {
    pub value: f64,
    pub moves: Vec<AnalysisMove>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchMode {
    MovetimeMs(u64),
    Nodes(u64),
    Depth(u32),
    Clock { wtime_ms: u64, btime_ms: u64 },
}

impl SearchMode {
    pub fn go_command(&self) -> String {
        match self {
            Self::MovetimeMs(ms) => format!("go movetime {ms}"),
            Self::Nodes(nodes) => format!("go nodes {nodes}"),
            Self::Depth(depth) => format!("go depth {depth}"),
            Self::Clock { wtime_ms, btime_ms } => {
                format!("go wtime {wtime_ms} btime {btime_ms}")
            }
        }
    }

    pub fn response_timeout(&self, player: usize) -> Duration {
        match self {
            Self::MovetimeMs(ms) => Duration::from_millis(*ms) + Duration::from_secs(30),
            Self::Nodes(_) | Self::Depth(_) => Duration::from_secs(60),
            Self::Clock { wtime_ms, btime_ms } => {
                let remaining = if player == 0 { *wtime_ms } else { *btime_ms };
                Duration::from_millis(remaining) + Duration::from_secs(30)
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineSetting {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug)]
pub struct HandshakeConfig {
    pub threads: usize,
    pub negotiate_protocol: bool,
    pub gpu: Option<String>,
    pub startpos: bool,
    pub options: Vec<EngineSetting>,
}

impl Default for HandshakeConfig {
    fn default() -> Self {
        Self {
            threads: 1,
            negotiate_protocol: false,
            gpu: None,
            startpos: false,
            options: Vec::new(),
        }
    }
}

pub struct EngineControl {
    stdin: Mutex<ChildStdin>,
    child: Arc<Mutex<Child>>,
    searching: AtomicBool,
    cancelled: AtomicBool,
    killed: AtomicBool,
    stop_requested: AtomicBool,
}

fn terminate(child: Arc<Mutex<Child>>) {
    let deadline = Instant::now() + Duration::from_millis(250);
    let detach = loop {
        match child.try_lock() {
            Ok(mut process) => {
                let _ = process.kill();
                let _ = process.wait();
                return;
            }
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(std::sync::TryLockError::WouldBlock) => break true,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let mut process = poisoned.into_inner();
                let _ = process.kill();
                let _ = process.wait();
                return;
            }
        }
    };
    if detach {
        std::thread::spawn(move || {
            let mut process = child
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = process.kill();
            let _ = process.wait();
        });
    }
}

impl EngineControl {
    fn write_line(stdin: &mut ChildStdin, line: &str) -> Result<(), String> {
        writeln!(stdin, "{line}")
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("engine stdin closed: {e}"))
    }

    pub fn send(&self, line: &str) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("engine cancelled".into());
        }
        let mut stdin = self.stdin.lock().unwrap();
        Self::write_line(&mut stdin, line)
    }

    fn begin_search(&self, line: &str) -> Result<(), String> {
        let mut stdin = self.stdin.lock().unwrap();
        if self.is_cancelled() {
            return Err("engine cancelled".into());
        }
        self.stop_requested.store(false, Ordering::Release);
        self.searching.store(true, Ordering::Release);
        if let Err(error) = Self::write_line(&mut stdin, line) {
            self.end_search();
            return Err(error);
        }
        Ok(())
    }

    fn end_search(&self) {
        self.searching.store(false, Ordering::Release);
    }

    pub fn is_searching(&self) -> bool {
        self.searching.load(Ordering::Acquire)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn stop(&self) -> Result<(), String> {
        let mut stdin = self.stdin.lock().unwrap();
        if self.is_cancelled() {
            return Err("engine cancelled".into());
        }
        if !self.is_searching() {
            return Err("no engine search is running".into());
        }
        if self.stop_requested.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        Self::write_line(&mut stdin, "stop")
    }

    pub fn kill(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.end_search();
        if self.killed.swap(true, Ordering::AcqRel) {
            return;
        }
        terminate(Arc::clone(&self.child));
    }
}

pub struct CcpEngine {
    control: Arc<EngineControl>,
    rx: mpsc::Receiver<String>,
    pub name: String,
    pub author: String,
    pub log: Vec<String>,
    pub options: Vec<EngineOption>,
    pub info: EngineInfo,
    pub protocol: Option<String>,
}

/// Quote-aware command-line split; quoted arguments may contain spaces.
#[cfg(windows)]
pub fn split_cmdline(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    for ch in s.chars() {
        match ch {
            '"' => in_q = !in_q,
            c if c.is_whitespace() && !in_q => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(not(windows))]
fn unix_command(cmdline: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(format!("exec {cmdline}"));
    cmd
}

impl CcpEngine {
    pub fn launch(
        cmdline: &str,
        env: &[(String, String)],
        cwd: Option<&str>,
    ) -> Result<CcpEngine, String> {
        if cmdline.trim().is_empty() {
            return Err("empty engine command".into());
        }
        #[cfg(windows)]
        let argv = split_cmdline(cmdline);
        #[cfg(windows)]
        if argv.is_empty() {
            return Err("empty engine command".into());
        }
        #[cfg(windows)]
        let mut cmd = Command::new(&argv[0]);
        #[cfg(windows)]
        cmd.args(&argv[1..]);
        #[cfg(not(windows))]
        let mut cmd = unix_command(cmdline);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        if let Some(c) = cwd {
            cmd.current_dir(c);
        }
        #[cfg(windows)]
        let program = argv[0].as_str();
        #[cfg(not(windows))]
        let program = cmdline;
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot launch {program:?}: {e}"))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx_err = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let _ = tx_err.send(format!("err: {}", line.unwrap_or_default()));
            }
        });
        Ok(Self {
            control: Arc::new(EngineControl {
                stdin: Mutex::new(stdin),
                child: Arc::new(Mutex::new(child)),
                searching: AtomicBool::new(false),
                cancelled: AtomicBool::new(false),
                killed: AtomicBool::new(false),
                stop_requested: AtomicBool::new(false),
            }),
            rx,
            name: program.to_string(),
            author: String::new(),
            log: Vec::new(),
            options: Vec::new(),
            info: EngineInfo::default(),
            protocol: None,
        })
    }

    fn note(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > 500 {
            self.log.remove(0);
        }
    }

    pub fn control(&self) -> Arc<EngineControl> {
        self.control.clone()
    }

    fn send(&mut self, line: &str) -> Result<(), String> {
        self.note(format!("<< {line}"));
        self.control.send(line)
    }

    fn process_line(&mut self, text: &str) -> Result<(), String> {
        self.note(format!(">> {text}"));
        if let Some(option) = parse_option(text) {
            if !self.options.contains(&option) {
                self.options.push(option);
            }
        } else {
            parse_info(text, &mut self.info);
        }
        if text.starts_with("bestmove ") {
            self.control.end_search();
        }
        if text.starts_with("error ") {
            return Err(text.to_string());
        }
        Ok(())
    }

    fn read_line(&mut self, timeout: Duration) -> Result<String, String> {
        if self.control.is_cancelled() {
            return Err("engine cancelled".into());
        }
        match self.rx.recv_timeout(timeout) {
            Ok(line) => {
                if self.control.is_cancelled() {
                    return Err("engine cancelled".into());
                }
                let text = line.trim_end_matches(['\r', '\n']).to_string();
                self.process_line(&text)?;
                Ok(text)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if self.control.is_cancelled() {
                    return Err("engine cancelled".into());
                }
                let status = self.control.child.lock().unwrap().try_wait().ok().flatten();
                Err(format!("engine exited (rc {status:?})"))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(format!("timeout ({timeout:?}) waiting for engine response"))
            }
        }
    }

    fn read_until(&mut self, prefixes: &[&str], timeout: Duration) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("timeout ({timeout:?}) waiting for {prefixes:?}"));
            }
            let text = self.read_line(left)?;
            if text.starts_with("bestmove ") && !prefixes.contains(&"bestmove") {
                return Err(format!("unexpected stale response: {text}"));
            }
            if prefixes.iter().any(|prefix| text.starts_with(prefix)) {
                return Ok(text);
            }
        }
    }

    pub fn handshake(&mut self, threads: usize) -> Result<(), String> {
        self.handshake_with(&HandshakeConfig {
            threads,
            ..Default::default()
        })
    }

    pub fn handshake_with(&mut self, config: &HandshakeConfig) -> Result<(), String> {
        self.handshake_with_timeout(config, Duration::from_secs(125))
    }

    pub fn handshake_with_timeout(
        &mut self,
        config: &HandshakeConfig,
        timeout: Duration,
    ) -> Result<(), String> {
        let started = Instant::now();
        if timeout.is_zero() {
            return Err("handshake timeout before launch".into());
        }
        let deadline = started + timeout;
        let remaining = |stage: Duration| -> Result<Duration, String> {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                Err(format!("handshake timeout after {:?}", started.elapsed()))
            } else {
                Ok(left.min(stage))
            }
        };
        self.send("ccp")?;
        let mut acknowledged = false;
        while Instant::now() < deadline {
            let left = remaining(Duration::from_secs(30))?;
            let text = self.read_line(left)?;
            if let Some(name) = text.strip_prefix("id name ") {
                self.name = name.to_string();
            } else if let Some(author) = text.strip_prefix("id author ") {
                self.author = author.to_string();
            } else if text == "ccp"
                || text == "uci"
                || text == "ccpok"
                || text.starts_with("protocol ")
            {
                acknowledged = true;
                break;
            } else if text.starts_with("bestmove ") {
                return Err(format!("unexpected stale response: {text}"));
            }
        }
        if !acknowledged {
            return Err("engine did not acknowledge CCP".into());
        }
        if config.negotiate_protocol {
            self.send("protocol")?;
            let response = loop {
                let left = remaining(Duration::from_secs(5))?;
                let text = self.read_line(left)?;
                if text.trim() == "protocol ccp 1" {
                    break text;
                }
                if text.starts_with("protocol ")
                    || text == "ccp"
                    || text == "ccpok"
                    || text == "uci"
                {
                    return Err(format!("unsupported protocol response: {text}"));
                }
                if text.starts_with("bestmove ") {
                    return Err(format!("unexpected stale response: {text}"));
                }
            };
            if response.trim() != "protocol ccp 1" {
                return Err(format!("unsupported protocol response: {response}"));
            }
            self.protocol = Some("ccp 1".into());
        }
        self.send("isready")?;
        self.read_until(&["readyok"], remaining(Duration::from_secs(60))?)?;
        if config.threads >= 1 {
            self.send(&format!("setoption name Threads value {}", config.threads))?;
        }
        if let Some(gpu) = &config.gpu {
            self.send(&format!("setoption name GPU value {gpu}"))?;
        }
        for option in &config.options {
            let name = option.name.trim();
            if name.is_empty() {
                return Err("engine option name cannot be empty".into());
            }
            if name.chars().any(char::is_control) || option.value.chars().any(char::is_control) {
                return Err("engine options cannot contain control characters".into());
            }
            self.send(&format!(
                "setoption name {name} value {}",
                option.value.trim()
            ))?;
        }
        if config.threads >= 1 || config.gpu.is_some() || !config.options.is_empty() {
            self.send("isready")?;
            self.read_until(&["readyok"], remaining(Duration::from_secs(30))?)?;
        }
        if config.startpos {
            self.send("position startpos")?;
        }
        Ok(())
    }

    pub fn think(
        &mut self,
        cells: &str,
        player: usize,
        ply: u32,
        ms: u64,
    ) -> Result<Vec<u8>, String> {
        self.think_with(cells, player, ply, &SearchMode::MovetimeMs(ms))
    }

    pub fn think_with(
        &mut self,
        cells: &str,
        player: usize,
        ply: u32,
        mode: &SearchMode,
    ) -> Result<Vec<u8>, String> {
        let timeout = mode.response_timeout(player);
        self.think_with_timeout(cells, player, ply, mode, timeout)
    }

    pub fn think_with_timeout(
        &mut self,
        cells: &str,
        player: usize,
        ply: u32,
        mode: &SearchMode,
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        self.reject_queued_bestmove()?;
        self.send(&format!("position cells {cells} player {player} ply {ply}"))?;
        let command = mode.go_command();
        self.note(format!("<< {command}"));
        self.control.begin_search(&command)?;
        let result = (|| {
            let line = self.read_until(&["bestmove"], timeout)?;
            parse_bestmove(&line)
        })();
        self.control.end_search();
        result
    }

    fn reject_queued_bestmove(&mut self) -> Result<(), String> {
        while let Ok(line) = self.rx.try_recv() {
            let text = line.trim_end_matches(['\r', '\n']).to_string();
            let stale = text.starts_with("bestmove ");
            self.process_line(&text)?;
            if stale {
                return Err(format!("unexpected stale response: {text}"));
            }
        }
        Ok(())
    }

    pub fn analyze(
        cmdline: &str,
        env: &[(String, String)],
        cwd: Option<&str>,
        cells: &str,
        player: usize,
        ply: u32,
        topk: usize,
        handshake: &HandshakeConfig,
    ) -> Result<AnalysisResult, String> {
        let mut session = AnalysisSession::launch(cmdline, env, cwd)?;
        session.run(cells, player, ply, topk, handshake)
    }
}

pub struct AnalysisSession {
    engine: Option<CcpEngine>,
}

impl AnalysisSession {
    pub fn launch(
        cmdline: &str,
        env: &[(String, String)],
        cwd: Option<&str>,
    ) -> Result<Self, String> {
        Ok(Self {
            engine: Some(CcpEngine::launch(cmdline, env, cwd)?),
        })
    }

    pub fn control(&self) -> Arc<EngineControl> {
        self.engine.as_ref().unwrap().control()
    }

    pub fn run(
        &mut self,
        cells: &str,
        player: usize,
        ply: u32,
        topk: usize,
        handshake: &HandshakeConfig,
    ) -> Result<AnalysisResult, String> {
        if topk == 0 || topk > 121 {
            return Err("analysis topk must be between 1 and 121".into());
        }
        let engine = self.engine.as_mut().unwrap();
        let result = (|| {
            let mut config = handshake.clone();
            config.startpos = false;
            engine.handshake_with(&config)?;
            engine.send(&format!("position cells {cells} player {player} ply {ply}"))?;
            engine.send(&format!("analyze topk {topk}"))?;
            let line = engine.read_until(&["analysis "], Duration::from_secs(60))?;
            let mut analysis = parse_analysis(line.trim_start_matches("analysis "))?;
            if analysis.moves.len() > topk {
                return Err("analysis returned more moves than requested".into());
            }
            let state = crate::ccp::state::State::from_compact(cells, player, ply)
                .ok_or("invalid analysis position")?;
            for mv in &mut analysis.moves {
                mv.path = crate::ccp::moves::validate_engine_path(&state, player, &mv.path)?;
            }
            Ok(analysis)
        })();
        self.cancel();
        result
    }

    pub fn cancel(&mut self) {
        if let Some(mut engine) = self.engine.take() {
            engine.kill();
        }
    }
}

impl Drop for AnalysisSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl CcpEngine {
    pub fn kill(&mut self) {
        self.control.kill();
    }
}

impl Drop for CcpEngine {
    fn drop(&mut self) {
        self.control.kill();
    }
}

pub fn parse_bestmove(line: &str) -> Result<Vec<u8>, String> {
    let rest = line
        .strip_prefix("bestmove ")
        .ok_or_else(|| format!("not a bestmove response: {line:?}"))?;
    let token = rest
        .split_whitespace()
        .next()
        .ok_or_else(|| format!("no move in {line:?}"))?;
    let path: Result<Vec<u8>, _> = token.split('-').map(|p| p.parse::<u8>()).collect();
    let path = path.map_err(|e| format!("unparseable bestmove {token:?}: {e}"))?;
    if path.len() < 2 || path.iter().any(|&cell| cell >= 121) {
        return Err(format!("bestmove {token:?} is not a valid path"));
    }
    Ok(path)
}

pub fn parse_option(line: &str) -> Option<EngineOption> {
    let rest = line.strip_prefix("option name ")?;
    let (name, rest) = rest.split_once(" type ")?;
    let mut kind = String::new();
    let mut default = String::new();
    let mut min = None;
    let mut max = None;
    let mut words = rest.split_whitespace().peekable();
    while let Some(word) = words.next() {
        match word {
            "default" => default = words.next().unwrap_or_default().to_string(),
            "min" => min = words.next().map(str::to_string),
            "max" => max = words.next().map(str::to_string),
            _ if kind.is_empty() => kind = word.to_string(),
            _ => {}
        }
    }
    Some(EngineOption {
        name: name.to_string(),
        kind,
        default,
        min,
        max,
    })
}

pub fn parse_info(line: &str, info: &mut EngineInfo) -> bool {
    let Some(rest) = line.strip_prefix("info ") else {
        return false;
    };
    if let Some(text) = rest.strip_prefix("string ") {
        if info.text.len() < 100 {
            info.text.push(text.to_string());
        }
        return true;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    let mut index = 0;
    let mut matched = false;
    while index < words.len() {
        let key = words[index];
        let value = words.get(index + 1).copied();
        match (key, value) {
            ("depth", Some(value)) => {
                info.depth = value.parse().ok();
                matched = true;
                index += 2;
            }
            ("nodes", Some(value)) => {
                info.nodes = value.parse().ok();
                matched = true;
                index += 2;
            }
            ("score", Some("cp")) => {
                info.score_cp = words.get(index + 2).and_then(|v| v.parse().ok());
                matched = true;
                index += 3;
            }
            ("pv", _) => {
                info.pv = words[index + 1..]
                    .iter()
                    .flat_map(|word| word.split('-'))
                    .filter_map(|cell| cell.parse().ok())
                    .collect();
                matched = true;
                break;
            }
            _ => index += 1,
        }
    }
    matched
}

pub fn parse_analysis(json: &str) -> Result<AnalysisResult, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("invalid analysis JSON: {e}"))?;
    let object = value.as_object().ok_or("analysis must be a JSON object")?;
    let score = object
        .get("value")
        .and_then(serde_json::Value::as_f64)
        .ok_or("analysis value must be a number")?;
    if !score.is_finite() {
        return Err("analysis value must be finite".into());
    }
    let moves = object
        .get("moves")
        .and_then(serde_json::Value::as_array)
        .ok_or("analysis moves must be an array")?;
    let mut parsed = Vec::with_capacity(moves.len());
    for entry in moves {
        let entry = entry.as_object().ok_or("analysis move must be an object")?;
        let path = entry
            .get("move")
            .and_then(serde_json::Value::as_str)
            .ok_or("analysis move path must be a string")?;
        let path = path
            .split('-')
            .map(|cell| {
                cell.parse::<u8>()
                    .map_err(|e| format!("invalid analysis cell: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if path.len() < 2 || path.iter().any(|&cell| cell >= 121) {
            return Err("analysis move path is invalid".into());
        }
        let policy = entry
            .get("policy")
            .and_then(serde_json::Value::as_f64)
            .ok_or("analysis policy must be a number")?;
        if !policy.is_finite() {
            return Err("analysis policy must be finite".into());
        }
        parsed.push(AnalysisMove { path, policy });
    }
    Ok(AnalysisResult {
        value: score,
        moves: parsed,
    })
}

#[cfg(test)]
mod tests {
    use super::{CcpEngine, EngineControl};
    use std::process::{Command, Stdio};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn shutdown_fixture() {
        if std::env::var_os("CCGUI_SHUTDOWN_FIXTURE").is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[test]
    fn kill_is_bounded_while_stdin_is_contended() {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "engine::tests::shutdown_fixture",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("CCGUI_SHUTDOWN_FIXTURE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let control = EngineControl {
            stdin: Mutex::new(stdin),
            child: Arc::new(Mutex::new(child)),
            searching: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            killed: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
        };
        let stdin = control.stdin.lock().unwrap();
        let started = Instant::now();
        control.kill();
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(stdin);
        assert!(matches!(
            control.child.lock().unwrap().try_wait(),
            Ok(Some(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn launches_quoted_unix_engine_and_speaks_ccp() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ccgui engine {} {unique}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let cleanup = Cleanup(dir.clone());
        let script = dir.join("engine stub.sh");
        fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in
        ccp) printf '%s\n' 'id name Unix Test' 'ccp' ;;
        isready) printf '%s\n' 'readyok' ;;
        "position cells "*) ;;
        "go movetime "*) printf '%s\n' 'bestmove 0-1' ;;
        quit) exit 0 ;;
    esac
done
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script, permissions).unwrap();

        let quoted = script.to_string_lossy().replace('\'', "'\\''");
        let mut engine = CcpEngine::launch(&format!("'{quoted}' --ccp"), &[], None).unwrap();
        engine.handshake(2).unwrap();
        assert_eq!(engine.name, "Unix Test");
        assert_eq!(engine.think(&".".repeat(121), 0, 0, 1).unwrap(), [0, 1]);
        engine.kill();
        drop(cleanup);
    }

    #[test]
    fn rejects_empty_engine_command() {
        let err = match CcpEngine::launch(" \t", &[], None) {
            Ok(_) => panic!("empty command launched"),
            Err(err) => err,
        };
        assert_eq!(err, "empty engine command");
    }

    #[cfg(windows)]
    #[test]
    fn splits_plain_and_quoted() {
        assert_eq!(
            super::split_cmdline("engine.exe"),
            vec!["engine.exe".to_string()]
        );
        assert_eq!(
            super::split_cmdline("python \"my bot.py\" --bot pvs"),
            vec![
                "python".to_string(),
                "my bot.py".to_string(),
                "--bot".to_string(),
                "pvs".to_string()
            ]
        );
    }
}
