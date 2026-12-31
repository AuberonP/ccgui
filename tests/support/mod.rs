#![allow(dead_code)]

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn process_exited(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use std::mem;
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
            fn GetExitCodeProcess(process: *mut std::ffi::c_void, code: *mut u32) -> i32;
            fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        }
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        unsafe {
            let process = OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return true;
            }
            let mut code = mem::zeroed();
            let result = GetExitCodeProcess(process, &mut code) != 0 && code != STILL_ACTIVE;
            CloseHandle(process);
            result
        }
    }
    #[cfg(not(windows))]
    {
        let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        };
        let Some(end) = stat.rfind(')') else {
            return false;
        };
        matches!(
            stat[end + 1..].trim_start().as_bytes().first(),
            Some(b'Z') | Some(b'X')
        )
    }
}

use ccgui::ccp::board::{in_goal, JUMP_LAND, NEIGHBORS};
use ccgui::ccp::state::State;

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("ccgui-{label}-{}-{unique}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn fake_command(executable: &Path, mode: &str, log: &Path) -> (String, Vec<(String, String)>) {
    let command = format!(
        "\"{}\" --exact fake_engine_process --nocapture --test-threads=1",
        executable.display()
    );
    let env = vec![
        ("CCGUI_FAKE_ENGINE".into(), "1".into()),
        ("FAKE_CCP_MODE".into(), mode.into()),
        ("FAKE_CCP_LOG".into(), log.to_string_lossy().into_owned()),
        (
            "FAKE_CCP_PID_FILE".into(),
            log.with_extension("pid").to_string_lossy().into_owned(),
        ),
    ];
    (command, env)
}

pub fn fake_pid(log: &Path) -> u32 {
    fs::read_to_string(log.with_extension("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

pub fn sent(log: &Path) -> String {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("<< "))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn fake_engine_requested() -> bool {
    std::env::var("CCGUI_FAKE_ENGINE").as_deref() == Ok("1")
}

pub fn run_fake_engine() {
    let mode = std::env::var("FAKE_CCP_MODE").unwrap_or_else(|_| "normal".into());
    let log_path = std::env::var("FAKE_CCP_LOG").ok();
    if let Ok(path) = std::env::var("FAKE_CCP_PID_FILE") {
        fs::write(path, std::process::id().to_string()).unwrap();
    }
    let log = |line: &str| {
        if let Some(path) = &log_path {
            if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = file.write_all(format!("{line}\n").as_bytes());
            }
        }
    };
    let mut output = io::stdout().lock();
    let mut emit = |line: &str| {
        let _ = writeln!(output, "{line}");
        let _ = output.flush();
        log(line);
    };
    emit("");
    emit("id name Fake CCP");
    emit("id author CCAI-GUI tests");
    emit("option name Threads type spin default 1 min 1 max 32");
    emit("option name GPU type string default cpu");

    let stdin = io::stdin();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in stdin.lock().lines() {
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

    let mut position = "position startpos".to_string();
    let mut searching = false;
    let mut stop = false;
    loop {
        if searching && stop {
            let bestmove = fake_bestmove(&position);
            emit(&format!("bestmove {bestmove}"));
            searching = false;
            stop = false;
        }
        let line = match if searching {
            rx.recv_timeout(Duration::from_millis(10))
        } else {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        log(&format!("<< {line}"));
        let parts: Vec<&str> = line.split_whitespace().collect();
        let Some(command) = parts.first().copied() else {
            continue;
        };
        match command {
            "ccp" | "uci" => {
                if mode == "handshake_slow" {
                    thread::sleep(Duration::from_secs(5));
                }
                emit("ccpok");
            }
            "protocol" => {
                if mode == "bad_protocol" {
                    emit("protocol other 9");
                } else if mode == "hello_protocol" {
                    emit("id name Fake CCP");
                    emit("id author CCAI-GUI tests");
                    emit("ccpok");
                } else {
                    emit("protocol ccp 1");
                }
            }
            "isready" => {
                if mode == "ready_slow" {
                    thread::sleep(Duration::from_secs(5));
                }
                emit("readyok");
            }
            "setoption" => {
                if mode == "reject_option" && parts.contains(&"GPU") {
                    emit("error unsupported GPU");
                } else {
                    emit(&format!("info string option accepted {line}"));
                }
            }
            "position" => {
                position = line;
                searching = false;
                stop = false;
            }
            "go" => {
                searching = true;
                stop = false;
                if mode == "no_reply" {
                    continue;
                }
                let bestmove = fake_bestmove(&position);
                if mode == "analysis_slow" {
                    searching = false;
                } else if mode == "delayed_bestmove" {
                    thread::sleep(Duration::from_millis(150));
                    emit(&format!("bestmove {bestmove}"));
                    thread::sleep(Duration::from_millis(150));
                    emit("bestmove 0-1");
                    searching = false;
                } else if mode == "slow" {
                    thread::sleep(Duration::from_millis(150));
                    emit(&format!("bestmove {bestmove}"));
                    searching = false;
                } else if mode == "handshake_slow" {
                    thread::sleep(Duration::from_millis(150));
                    emit(&format!("bestmove {bestmove}"));
                    searching = false;
                } else if mode == "info" {
                    emit("info depth 8 nodes 24109 score cp 42 pv 6-15");
                    emit(&format!("bestmove {bestmove}"));
                    searching = false;
                } else if mode != "stop" {
                    emit(&format!("bestmove {bestmove}"));
                    searching = false;
                }
            }
            "stop" => {
                if searching {
                    stop = true;
                } else {
                    emit("info string no search to stop");
                }
            }
            "analyze" => {
                if mode == "analysis_slow" || mode == "analysis_veryslow" {
                    thread::sleep(if mode == "analysis_veryslow" {
                        Duration::from_secs(5)
                    } else {
                        Duration::from_millis(300)
                    });
                    let first = fake_bestmove(&position);
                    emit(&format!(
                        "analysis {{\"value\":0.17,\"moves\":[{{\"move\":\"{first}\",\"policy\":0.75}}]}}"
                    ));
                } else if mode == "bad_analysis" {
                    emit("analysis {not-json}");
                } else if mode == "illegal_analysis" {
                    emit("analysis {\"value\":0.5,\"moves\":[{\"move\":\"120-119\",\"policy\":1.0}]}");
                } else {
                    let first = fake_bestmove(&position);
                    emit(&format!(
                        "analysis {{\"value\":0.17,\"moves\":[{{\"move\":\"{first}\",\"policy\":0.75}}]}}"
                    ));
                }
            }
            "quit" => break,
            _ => emit(&format!("info string ignored unknown command {command}")),
        }
    }
}

fn fake_bestmove(position: &str) -> String {
    let state = if position == "position startpos" {
        State::initial()
    } else {
        let parts: Vec<&str> = position.split_whitespace().collect();
        let cells = parts.get(2).copied().unwrap_or("");
        let player = parts
            .get(4)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let ply = parts
            .get(6)
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        State::from_compact(cells, player, ply).unwrap()
    };
    let player = state.player;
    let mut best: Option<(usize, Vec<u8>)> = None;
    for from in 0..121 {
        if state.cells[from] != player as i8 {
            continue;
        }
        let locked = in_goal(player, from);
        for &neighbor in &NEIGHBORS[from] {
            if neighbor >= 0 {
                let neighbor = neighbor as usize;
                if state.cells[neighbor] == -1 && (!locked || in_goal(player, neighbor)) {
                    consider(&mut best, neighbor, vec![from as u8, neighbor as u8]);
                }
            }
        }
        for direction in 0..6 {
            let midpoint = NEIGHBORS[from][direction];
            let landing = JUMP_LAND[from][direction];
            if midpoint < 0 || landing < 0 {
                continue;
            }
            let (midpoint, landing) = (midpoint as usize, landing as usize);
            if state.cells[midpoint] != -1
                && state.cells[landing] == -1
                && (!locked || in_goal(player, landing))
            {
                consider(
                    &mut best,
                    landing,
                    vec![from as u8, midpoint as u8, landing as u8],
                );
            }
        }
    }
    let (_, path) = best.expect("fake engine received a terminal position");
    path.iter().map(u8::to_string).collect::<Vec<_>>().join("-")
}

fn consider(best: &mut Option<(usize, Vec<u8>)>, landing: usize, path: Vec<u8>) {
    if best
        .as_ref()
        .map(|current| landing < current.0)
        .unwrap_or(true)
    {
        *best = Some((landing, path));
    }
}
