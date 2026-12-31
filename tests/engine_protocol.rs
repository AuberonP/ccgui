mod support;

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use ccgui::ccp::state::State;
use ccgui::engine::{
    parse_analysis, parse_bestmove, parse_info, parse_option, CcpEngine, EngineInfo,
    HandshakeConfig, SearchMode,
};
use support::{
    fake_command, fake_engine_requested, process_exited, run_fake_engine, sent, TempDir,
};

fn launch(mode: &str) -> (TempDir, CcpEngine, std::path::PathBuf) {
    let dir = TempDir::new("protocol");
    let log = dir.0.join("protocol.log");
    let (command, env) = fake_command(&std::env::current_exe().unwrap(), mode, &log);
    let engine = CcpEngine::launch(&command, &env, None).unwrap();
    (dir, engine, log)
}

fn wait_for(path: &Path, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if fs::read_to_string(path)
            .map(|text| text.contains(needle))
            .unwrap_or(false)
        {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {needle:?} in {}", path.display());
}

#[test]
fn fake_engine_process() {
    if fake_engine_requested() {
        run_fake_engine();
    }
}

#[test]
fn default_handshake_and_movetime_remain_compatible() {
    let (_dir, mut engine, log) = launch("normal");
    engine.handshake(2).unwrap();
    assert_eq!(engine.name, "Fake CCP");
    assert_eq!(engine.author, "CCAI-GUI tests");
    assert_eq!(engine.options.len(), 2);
    let cells = State::initial().to_compact();
    assert_eq!(engine.think(&cells, 0, 0, 25).unwrap(), [3, 6, 14]);
    let sent = sent(&log);
    assert!(sent.contains("<< ccp\n<< isready\n<< setoption name Threads value 2\n<< isready"));
    assert!(sent.contains(&format!("<< position cells {cells} player 0 ply 0")));
    assert!(sent.contains("<< go movetime 25"));
    assert!(!sent.contains("<< protocol"));
    assert!(!sent.contains("GPU"));
    assert!(!sent.contains("position startpos"));
    engine.kill();
}

#[test]
fn optional_handshake_commands_are_explicit() {
    let (_dir, mut engine, log) = launch("normal");
    engine
        .handshake_with(&HandshakeConfig {
            threads: 0,
            negotiate_protocol: true,
            gpu: Some("0".into()),
            startpos: true,
            options: vec![ccgui::engine::EngineSetting {
                name: "UCI_Chess960".into(),
                value: "true".into(),
            }],
        })
        .unwrap();
    assert_eq!(engine.protocol.as_deref(), Some("ccp 1"));
    let cells = State::initial().to_compact();
    engine.think(&cells, 0, 0, 25).unwrap();
    let sent = sent(&log);
    assert!(sent.contains(
        "<< protocol\n<< isready\n<< setoption name GPU value 0\n<< setoption name UCI_Chess960 value true\n<< isready\n<< position startpos"
    ));
    assert!(sent.contains("<< setoption name UCI_Chess960 value true\n<< isready"));
    assert!(!sent.contains("setoption name Threads"));
    assert!(sent.contains(&format!("<< position cells {cells} player 0 ply 0")));
    engine.kill();
}

#[test]
fn bad_protocol_and_rejected_options_are_errors() {
    let (_dir, mut engine, _log) = launch("bad_protocol");
    let error = engine
        .handshake_with(&HandshakeConfig {
            threads: 0,
            negotiate_protocol: true,
            gpu: None,
            startpos: false,
            options: Vec::new(),
        })
        .unwrap_err();
    assert!(error.contains("unsupported protocol response"), "{error}");
    engine.kill();

    let (_dir, mut engine, _log) = launch("reject_option");
    let error = engine
        .handshake_with(&HandshakeConfig {
            threads: 0,
            negotiate_protocol: false,
            gpu: Some("0".into()),
            startpos: false,
            options: Vec::new(),
        })
        .unwrap_err();
    assert!(error.contains("unsupported GPU"), "{error}");
    engine.kill();
}

#[test]
fn repeated_ccp_banner_rejects_protocol_negotiation() {
    let (_dir, mut engine, _log) = launch("hello_protocol");
    let error = engine
        .handshake_with(&HandshakeConfig {
            threads: 0,
            negotiate_protocol: true,
            gpu: None,
            startpos: false,
            options: Vec::new(),
        })
        .unwrap_err();
    assert!(error.contains("unsupported protocol response"), "{error}");
    engine.kill();
}

#[test]
fn search_modes_emit_the_requested_limits() {
    let cases = [
        (SearchMode::Nodes(100_000), "<< go nodes 100000"),
        (SearchMode::Depth(12), "<< go depth 12"),
        (
            SearchMode::Clock {
                wtime_ms: 600_000,
                btime_ms: 590_000,
            },
            "<< go wtime 600000 btime 590000",
        ),
    ];
    for (mode, expected) in cases {
        let (_dir, mut engine, log) = launch("normal");
        engine.handshake(0).unwrap();
        let cells = State::initial().to_compact();
        engine.think_with(&cells, 0, 0, &mode).unwrap();
        assert!(sent(&log).contains(expected));
        engine.kill();
    }
}

#[test]
fn search_info_is_parsed() {
    let (_dir, mut engine, _log) = launch("info");
    engine.handshake(0).unwrap();
    let cells = State::initial().to_compact();
    engine
        .think_with(&cells, 0, 0, &SearchMode::Depth(12))
        .unwrap();
    assert_eq!(engine.info.depth, Some(8));
    assert_eq!(engine.info.nodes, Some(24_109));
    assert_eq!(engine.info.score_cp, Some(42));
    assert_eq!(engine.info.pv, [6, 15]);
    engine.kill();
}

#[test]
fn shutdown_terminates_and_reaps_engine_processes() {
    for mode in ["normal", "no_reply"] {
        let dir = TempDir::new("shutdown");
        let log = dir.0.join("engine.log");
        let (command, env) = fake_command(&std::env::current_exe().unwrap(), mode, &log);
        let mut engine = CcpEngine::launch(&command, &env, None).unwrap();
        engine.handshake(0).unwrap();
        let pid = support::fake_pid(&log);
        let started = Instant::now();
        engine.kill();
        assert!(started.elapsed() < Duration::from_secs(2));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !process_exited(pid) {
            assert!(Instant::now() < deadline, "shutdown timed out for {mode}");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!sent(&log).contains("<< quit"));
    }
}

#[test]
fn stop_is_sent_while_search_is_blocked() {
    let (_dir, mut engine, log) = launch("stop");
    engine.handshake(0).unwrap();
    let control = engine.control();
    let cells = State::initial().to_compact();
    let worker = thread::spawn(move || engine.think(&cells, 0, 0, 20_000));
    wait_for(&log, "<< go movetime 20000");
    control.stop().unwrap();
    let result = worker.join().unwrap().unwrap();
    assert_eq!(result, [3, 6, 14]);
    assert!(sent(&log).contains("<< stop"));
}

#[test]
fn queued_stale_bestmove_is_rejected_before_next_search() {
    let (_dir, mut engine, _log) = launch("delayed_bestmove");
    engine.handshake(0).unwrap();
    let cells = State::initial().to_compact();
    assert_eq!(engine.think(&cells, 0, 0, 1).unwrap(), [3, 6, 14]);
    thread::sleep(Duration::from_millis(350));
    let error = engine.think(&cells, 1, 1, 1).unwrap_err();
    assert!(error.contains("stale response"), "{error}");
}

#[test]
fn analysis_uses_a_separate_process_and_validates_moves() {
    let dir = TempDir::new("protocol-analysis");
    let log = dir.0.join("analysis.log");
    let (command, env) = fake_command(&std::env::current_exe().unwrap(), "normal", &log);
    let cells = State::initial().to_compact();
    let result = CcpEngine::analyze(
        &command,
        &env,
        None,
        &cells,
        0,
        0,
        2,
        &HandshakeConfig::default(),
    )
    .unwrap();
    assert_eq!(result.value, 0.17);
    assert_eq!(result.moves.len(), 1);
    assert_eq!(result.moves[0].path, [3, 14]);
    assert!(sent(&log).contains("<< analyze topk 2"));

    let (bad_command, bad_env) = fake_command(
        &std::env::current_exe().unwrap(),
        "bad_analysis",
        &dir.0.join("bad.log"),
    );
    assert!(CcpEngine::analyze(
        &bad_command,
        &bad_env,
        None,
        &cells,
        0,
        0,
        2,
        &HandshakeConfig::default(),
    )
    .is_err());
    let (illegal_command, illegal_env) = fake_command(
        &std::env::current_exe().unwrap(),
        "illegal_analysis",
        &dir.0.join("illegal.log"),
    );
    assert!(CcpEngine::analyze(
        &illegal_command,
        &illegal_env,
        None,
        &cells,
        0,
        0,
        2,
        &HandshakeConfig::default(),
    )
    .is_err());
}

#[test]
fn parsers_reject_malformed_data() {
    assert!(parse_bestmove("bestmove 0").is_err());
    assert!(parse_bestmove("bestmove 0-121").is_err());
    assert!(parse_bestmove("bestmove nope").is_err());
    assert!(parse_bestmove("info bestmove 0-1").is_err());
    assert!(parse_analysis("{}").is_err());
    assert!(parse_analysis(r#"{"value":2,"moves":[]}"#).is_ok());
    assert!(parse_analysis(r#"{"value":0,"moves":[{"move":"0-1","policy":2}]}"#).is_ok());

    let option = parse_option("option name Threads type spin default 1 min 1 max 128").unwrap();
    assert_eq!(option.name, "Threads");
    assert_eq!(option.kind, "spin");
    assert_eq!(option.default, "1");
    assert_eq!(option.min.as_deref(), Some("1"));
    assert_eq!(option.max.as_deref(), Some("128"));

    let mut info = EngineInfo::default();
    assert!(parse_info(
        "info depth 8 nodes 24109 score cp 42 pv 4-15-28",
        &mut info
    ));
    assert_eq!(
        (info.depth, info.nodes, info.score_cp),
        (Some(8), Some(24_109), Some(42))
    );
    assert_eq!(info.pv, [4, 15, 28]);
}
