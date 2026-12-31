mod support;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use support::{fake_command, fake_engine_requested, run_fake_engine, sent, TempDir};

fn ccmatch_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ccmatch"))
}

fn run_match(extra: &[&str]) -> (TempDir, std::process::Output, PathBuf, PathBuf) {
    run_match_with_mode("normal", extra)
}

fn run_match_with_mode(
    mode: &str,
    extra: &[&str],
) -> (TempDir, std::process::Output, PathBuf, PathBuf) {
    let dir = TempDir::new("ccmatch-cli");
    let engine_log = dir.0.join("engine.log");
    let output_log = dir.0.join("match.jsonl");
    let executable = std::env::current_exe().unwrap();
    let (engine, env) = fake_command(&executable, mode, &engine_log);
    let mut command = Command::new(ccmatch_binary());
    command
        .args([
            "--p0", &engine, "--p1", &engine, "--games", "1", "--maxply", "4", "--noswap", "--out",
        ])
        .arg(&output_log)
        .args(extra)
        .envs(env);
    let output = command.output().unwrap();
    (dir, output, engine_log, output_log)
}

#[test]
fn fake_engine_process() {
    if fake_engine_requested() {
        run_fake_engine();
    }
}

#[test]
fn nodes_depth_and_optional_handshake_are_forwarded() {
    for (option, expected) in [
        ("--nodes", "<< go nodes 100000"),
        ("--depth", "<< go depth 12"),
    ] {
        let value = if option == "--nodes" { "100000" } else { "12" };
        let (_dir, output, engine_log, match_log) = run_match(&[
            option,
            value,
            "--threads",
            "0",
            "--protocol",
            "--gpu",
            "0",
            "--startpos",
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let sent = fs::read_to_string(engine_log).unwrap();
        assert!(sent.contains(expected), "{sent}");
        assert!(sent.contains("<< protocol"));
        assert!(sent.contains("<< setoption name GPU value 0"));
        assert!(sent.contains("<< position startpos"));
        let record: serde_json::Value = serde_json::from_str(
            fs::read_to_string(match_log)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(record["ply"], 4);
        assert!(record.get("clocks").is_none());
    }
}

#[test]
fn clock_mode_emits_clock_commands_and_remaining_times() {
    let (_dir, output, engine_log, match_log) =
        run_match_with_mode("slow", &["--clock", "10000", "--threads", "0"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = fs::read_to_string(engine_log).unwrap();
    let commands: Vec<[u64; 2]> = sent
        .lines()
        .filter_map(|line| line.strip_prefix("<< go wtime "))
        .map(|line| {
            let mut values = line.split_whitespace();
            let wtime = values.next().unwrap().parse().unwrap();
            assert_eq!(values.next(), Some("btime"));
            let btime = values.next().unwrap().parse().unwrap();
            [wtime, btime]
        })
        .collect();
    assert!(commands.len() >= 4, "{sent}");
    let p1: Vec<u64> = commands.iter().step_by(2).map(|values| values[0]).collect();
    let p2: Vec<u64> = commands
        .iter()
        .skip(1)
        .step_by(2)
        .map(|values| values[1])
        .collect();
    assert!(p1.len() >= 2 && p2.len() >= 2, "{commands:?}");
    assert!(p1.windows(2).all(|pair| pair[1] < pair[0]), "{commands:?}");
    assert!(p2.windows(2).all(|pair| pair[1] < pair[0]), "{commands:?}");
    for values in &commands {
        assert!(values[0] <= 10_000 && values[0] > 9_000, "{commands:?}");
        assert!(values[1] <= 10_000 && values[1] > 9_000, "{commands:?}");
    }
    let record: serde_json::Value = serde_json::from_str(
        fs::read_to_string(match_log)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(record["ply"], 4);
    let clocks = record["clocks"].as_array().unwrap();
    assert_eq!(clocks.len(), 2);
    assert!(clocks[0].as_u64().unwrap() <= 10_000);
    assert!(clocks[1].as_u64().unwrap() <= 10_000);
}

#[test]
fn slow_handshake_clock_times_out_without_search() {
    for mode in ["handshake_slow", "ready_slow"] {
        let (_dir, output, engine_log, match_log) =
            run_match_with_mode(mode, &["--clock", "100", "--threads", "0"]);
        assert!(output.status.success(), "{mode}");
        let record: serde_json::Value = serde_json::from_str(
            fs::read_to_string(match_log)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(record["reason"], "timeout", "{mode}");
        assert_eq!(record["ply"], 0, "{mode}");
        assert!(
            !sent(&engine_log).contains("<< go "),
            "{mode}: {}",
            sent(&engine_log)
        );
    }
}

#[test]
fn search_modes_are_mutually_exclusive() {
    let (_dir, output, _engine_log, _match_log) = run_match(&["--nodes", "10", "--depth", "2"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("mutually exclusive"));
}

#[test]
fn zero_limits_are_rejected() {
    for option in ["--nodes", "--depth", "--clock"] {
        let (_dir, output, _engine_log, _match_log) = run_match(&[option, "0"]);
        assert!(!output.status.success(), "{option} accepted zero");
        assert!(String::from_utf8_lossy(&output.stderr).contains("greater than zero"));
    }
}
