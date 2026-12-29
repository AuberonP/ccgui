// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! CCP engine client: launches an engine subprocess and speaks the
//! stdin/stdout protocol the official referee uses (`ccp` handshake,
//! `isready`/`readyok`, `position cells ...`, `go movetime N`, `bestmove`).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub struct CcpEngine {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<String>,
    pub name: String,
    pub author: String,
    pub log: Vec<String>,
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
                    Ok(l) => {
                        if tx.send(l).is_err() {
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
        Ok(CcpEngine {
            child,
            stdin,
            rx,
            name: program.to_string(),
            author: String::new(),
            log: Vec::new(),
        })
    }

    fn note(&mut self, l: impl Into<String>) {
        self.log.push(l.into());
        if self.log.len() > 500 {
            self.log.remove(0);
        }
    }

    fn send(&mut self, line: &str) -> Result<(), String> {
        self.note(format!("<< {line}"));
        writeln!(self.stdin, "{line}")
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("engine stdin closed: {e}"))
    }

    fn read_until(&mut self, prefixes: &[&str], timeout: Duration) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("timeout ({timeout:?}) waiting for {prefixes:?}"));
            }
            match self.rx.recv_timeout(left) {
                Ok(line) => {
                    let text = line.trim_end_matches(['\r', '\n']).to_string();
                    self.note(format!(">> {text}"));
                    if prefixes.iter().any(|p| text.starts_with(p)) {
                        return Ok(text);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "engine exited (rc {:?})",
                        self.child.try_wait().ok().flatten()
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(format!("timeout ({timeout:?}) waiting for {prefixes:?}"));
                }
            }
        }
    }

    pub fn handshake(&mut self, threads: usize) -> Result<(), String> {
        self.send("ccp")?;
        // Banner: id lines may precede or follow the protocol ack.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let left = deadline - Instant::now();
            match self.rx.recv_timeout(left) {
                Ok(line) => {
                    let text = line.trim().to_string();
                    self.note(format!(">> {text}"));
                    if let Some(n) = text.strip_prefix("id name ") {
                        self.name = n.to_string();
                    } else if let Some(a) = text.strip_prefix("id author ") {
                        self.author = a.to_string();
                    } else if text == "ccp"
                        || text == "uci"
                        || text == "ccpok"
                        || text.starts_with("protocol ")
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        self.send("isready")?;
        self.read_until(&["readyok"], Duration::from_secs(60))?;
        if threads >= 1 {
            self.send(&format!("setoption name Threads value {threads}"))?;
            self.send("isready")?;
            self.read_until(&["readyok"], Duration::from_secs(30))?;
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
        self.send(&format!("position cells {cells} player {player} ply {ply}"))?;
        self.send(&format!("go movetime {ms}"))?;
        let budget = Duration::from_millis(ms) + Duration::from_secs(30);
        let line = self.read_until(&["bestmove"], budget)?;
        let token = line
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| format!("no move in {line:?}"))?;
        let path: Result<Vec<u8>, _> = token.split('-').map(|p| p.parse::<u8>()).collect();
        let path = path.map_err(|_| format!("unparseable bestmove {token:?}"))?;
        if path.len() < 2 {
            return Err(format!("bestmove {token:?} is not a path"));
        }
        Ok(path)
    }

    pub fn kill(&mut self) {
        let _ = self.send("quit");
        let _ = self.child.kill(); // immediate: engines mid-search ignore quit until they answer
        let _ = self.child.wait();
    }
}

impl Drop for CcpEngine {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::CcpEngine;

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
