mod support;

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use ccgui::engine::{HandshakeConfig, SearchMode};
use ccgui::game::{ClockState, Game, SideCfg, SideKind, Status};
use support::{
    fake_command, fake_engine_requested, fake_pid, process_exited, run_fake_engine, sent, TempDir,
};

fn side(mode: &str, log: &Path, search: SearchMode) -> SideCfg {
    let (cmd, env) = fake_command(&std::env::current_exe().unwrap(), mode, log);
    SideCfg {
        kind: SideKind::Engine,
        cmd,
        env,
        label: "Fake".into(),
        threads: 0,
        movetime_ms: 20_000,
        search,
        ..Default::default()
    }
}

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("condition timed out");
}

fn wait_for(path: &Path, needle: &str) {
    wait_until(|| {
        fs::read_to_string(path)
            .map(|text| text.contains(needle))
            .unwrap_or(false)
    });
}

#[test]
fn fake_engine_process() {
    if fake_engine_requested() {
        run_fake_engine();
    }
}

#[test]
fn stop_requires_engine_support_and_an_active_search() {
    let dir = TempDir::new("game-stop-gate");
    let log = dir.0.join("stop.log");
    let game = Game::new();
    let mut unsupported = side("stop", &log, SearchMode::MovetimeMs(20_000));
    unsupported.supports_stop = false;
    game.new_game(unsupported, SideCfg::default());
    wait_for(&log, "<< go movetime 20000");
    let snapshot = game.snapshot();
    assert!(!snapshot.can_stop);
    assert!(game.stop().is_err());
    assert!(!sent(&log).contains("<< stop"));

    let supported_log = dir.0.join("supported.log");
    let mut supported = side("stop", &supported_log, SearchMode::MovetimeMs(20_000));
    supported.supports_stop = true;
    game.new_game(supported, SideCfg::default());
    wait_for(&supported_log, "<< go movetime 20000");
    wait_until(|| game.snapshot().can_stop);
    let snapshot = game.snapshot();
    assert!(snapshot.can_stop);
    game.stop().unwrap();
    wait_until(|| game.snapshot().history.len() == 1);
    assert!(sent(&supported_log).contains("<< stop"));
    let next = game.snapshot();
    assert!(!next.can_stop);
}

#[test]
fn supported_engine_does_not_show_stop_before_search() {
    let dir = TempDir::new("game-stop-idle");
    let log = dir.0.join("idle.log");
    let game = Game::new();
    let mut supported = side("ready_slow", &log, SearchMode::Depth(12));
    supported.supports_stop = true;
    game.new_game(supported, SideCfg::default());
    wait_for(&log, "<< isready");
    let snapshot = game.snapshot();
    assert!(!snapshot.can_stop);
    assert!(game.stop().is_err());
}

#[test]
fn stop_finishes_current_engine_move() {
    let dir = TempDir::new("game-stop");
    let log = dir.0.join("stop.log");
    let game = Game::new();
    let mut supported = side("stop", &log, SearchMode::MovetimeMs(20_000));
    supported.supports_stop = true;
    game.new_game(supported, SideCfg::default());
    wait_for(&log, "<< go movetime 20000");
    wait_until(|| game.snapshot().can_stop);
    game.stop().unwrap();
    wait_until(|| game.snapshot().history.len() == 1);
    let snapshot = game.snapshot();
    assert_eq!(snapshot.history[0].path, [3, 14]);
    assert_eq!(snapshot.player, 1);
    assert!(sent(&log).contains("<< stop"));
}

#[test]
fn reset_kills_inflight_engine_without_applying_stale_move() {
    let dir = TempDir::new("game-reset");
    let log = dir.0.join("reset.log");
    let game = Game::new();
    game.new_game(
        side("stop", &log, SearchMode::MovetimeMs(20_000)),
        SideCfg::default(),
    );
    wait_for(&log, "<< go movetime 20000");
    let old_session = game.snapshot().session;
    game.new_game(SideCfg::default(), SideCfg::default());
    thread::sleep(Duration::from_millis(200));
    let snapshot = game.snapshot();
    assert!(snapshot.session > old_session);
    assert!(snapshot.history.is_empty());
    assert_eq!(snapshot.ply, 0);
    assert_eq!(snapshot.player, 0);
    assert!(snapshot.human_turn);
}

#[test]
fn analysis_uses_side_handshake_settings() {
    let dir = TempDir::new("game-analysis");
    let log = dir.0.join("analysis.log");
    let game = Game::new();
    let mut cfg = side("stop", &log, SearchMode::Depth(12));
    cfg.negotiate_protocol = true;
    cfg.gpu = Some("0".into());
    cfg.threads = 3;
    game.new_game(cfg, SideCfg::default());
    wait_for(&log, "<< go depth 12");
    let request = game.analyze(0, 2).unwrap();
    let result = request
        .receiver
        .recv_timeout(Duration::from_secs(8))
        .unwrap()
        .unwrap();
    assert_eq!(result.value, 0.17);
    assert_eq!(result.moves[0].path, [3, 14]);
    let sent = sent(&log);
    assert!(sent.contains("<< protocol"));
    assert!(sent.contains("<< setoption name Threads value 3"));
    assert!(sent.contains("<< setoption name GPU value 0"));
    assert!(sent.contains("<< analyze topk 2"));
}

#[test]
fn analysis_request_captures_current_session_and_revision() {
    let dir = TempDir::new("game-analysis-revision");
    let log = dir.0.join("analysis-revision.log");
    let game = Game::new();
    game.new_game(
        side("normal", &log, SearchMode::Depth(12)),
        SideCfg::default(),
    );
    let stale_ui_snapshot = game.snapshot();
    wait_until(|| game.snapshot().history.len() == 1);
    let current = game.snapshot();
    assert!(current.revision > stale_ui_snapshot.revision);

    let request = game.analyze(0, 2).unwrap();
    assert_eq!(request.session, current.session);
    assert_eq!(request.revision, current.revision);
    request
        .receiver
        .recv_timeout(Duration::from_secs(8))
        .unwrap()
        .unwrap();
}

#[test]
fn concurrent_new_games_are_serialized() {
    let game = std::sync::Arc::new(Game::new());
    let workers = 8;
    let iterations = 25;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(workers));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let game = game.clone();
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            let mut cfg = SideCfg::default();
            cfg.search = SearchMode::Clock {
                wtime_ms: 60_000,
                btime_ms: 60_000,
            };
            barrier.wait();
            for _ in 0..iterations {
                game.new_game(cfg.clone(), SideCfg::default());
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let snapshot = game.snapshot();
    assert_eq!(snapshot.session, (workers * iterations) as u64);
    assert!(snapshot.human_turn);
    assert!(snapshot.clocks.is_some());
}

#[test]
fn immediate_new_game_cancels_pending_analysis() {
    for _ in 0..4 {
        let dir = TempDir::new("game-analysis-pending-reset");
        let log = dir.0.join("analysis-pending.log");
        let game = Game::new();
        game.new_game(
            side("analysis_veryslow", &log, SearchMode::Depth(12)),
            SideCfg::default(),
        );
        let request = game.analyze(0, 2).unwrap();
        game.new_game(SideCfg::default(), SideCfg::default());
        let result = request
            .receiver
            .recv_timeout(Duration::from_secs(8))
            .unwrap();
        assert!(result.is_err(), "cancelled analysis returned success");
        let log_text = fs::read_to_string(&log).unwrap_or_default();
        assert!(!log_text.contains("<< analyze topk"), "{log_text}");
        let pid_file = log.with_extension("pid");
        if pid_file.exists() {
            let pid = fake_pid(&log);
            wait_until(|| process_exited(pid));
        }
    }
}

#[test]
fn immediate_analysis_drop_prevents_stale_launch() {
    let dir = TempDir::new("game-analysis-immediate-drop");
    let log = dir.0.join("analysis.log");
    let game = Game::new();
    game.new_game(
        side("analysis_slow", &log, SearchMode::Depth(12)),
        SideCfg::default(),
    );
    let request = game.analyze(0, 2).unwrap();
    drop(request);
    thread::sleep(Duration::from_millis(500));
    assert!(!sent(&log).contains("<< analyze topk 2"));
    let next = game.analyze(0, 2).unwrap();
    let result = next
        .receiver
        .recv_timeout(Duration::from_secs(8))
        .unwrap()
        .unwrap();
    assert_eq!(result.value, 0.17);
}

#[test]
fn new_game_cancels_active_analysis() {
    let dir = TempDir::new("game-analysis-reset");
    let log = dir.0.join("analysis.log");
    let game = Game::new();
    game.new_game(
        side("analysis_slow", &log, SearchMode::Depth(12)),
        SideCfg::default(),
    );
    let request = game.analyze(0, 2).unwrap();
    wait_for(&log, "<< analyze topk 2");
    game.new_game(SideCfg::default(), SideCfg::default());
    let result = request
        .receiver
        .recv_timeout(Duration::from_secs(8))
        .unwrap();
    assert!(result.is_err());
    assert!(game.analyze(0, 2).is_err());
}

#[test]
fn completed_analysis_request_can_be_replaced() {
    let dir = TempDir::new("game-analysis-handoff");
    let log = dir.0.join("analysis.log");
    let game = Game::new();
    game.new_game(
        side("normal", &log, SearchMode::Depth(12)),
        SideCfg::default(),
    );
    let old = game.analyze(0, 2).unwrap();
    old.receiver
        .recv_timeout(Duration::from_secs(8))
        .unwrap()
        .unwrap();
    let new = game.analyze(0, 2).unwrap();
    let result = new
        .receiver
        .recv_timeout(Duration::from_secs(8))
        .unwrap()
        .unwrap();
    assert_eq!(result.value, 0.17);
    drop(old);
    drop(new);
}

#[test]
fn engine_match_advances_multiple_plies() {
    let dir = TempDir::new("game-match");
    let log = dir.0.join("match.log");
    let game = Game::new();
    game.new_game(
        side("normal", &log, SearchMode::Depth(12)),
        side("normal", &log, SearchMode::Depth(12)),
    );
    wait_until(|| game.snapshot().history.len() >= 4);
    let snapshot = game.snapshot();
    assert_eq!(snapshot.ply, snapshot.history.len() as u32);
    assert!(snapshot.history.len() >= 4);
    assert!(snapshot.session > 0);
    assert!(matches!(snapshot.status, Status::Ongoing));
    for mv in &snapshot.history {
        assert_eq!(mv.path[0], mv.from);
        assert_eq!(mv.path[mv.path.len() - 1], mv.to);
    }
}

#[test]
fn engine_clocks_alternate_without_double_charging() {
    let dir = TempDir::new("game-clocks");
    let log = dir.0.join("clocks.log");
    let game = Game::new();
    let mode = SearchMode::Clock {
        wtime_ms: 10_000,
        btime_ms: 20_000,
    };
    game.new_game(side("slow", &log, mode.clone()), side("slow", &log, mode));
    wait_until(|| game.snapshot().history.len() >= 2);
    let snapshot = game.snapshot();
    let clocks = snapshot.clocks.unwrap();
    assert!(clocks[0] < 10_000, "P1 clock did not decrease: {clocks:?}");
    assert!(clocks[0] > 9_000, "P1 clock decreased too much: {clocks:?}");
    assert!(clocks[1] < 20_000, "P2 clock did not decrease: {clocks:?}");
    assert!(
        clocks[1] > 19_000,
        "P2 clock decreased too much: {clocks:?}"
    );
    let commands: Vec<[u64; 2]> = sent(&log)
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
    assert!(commands.len() >= 2, "{commands:?}");
    assert!(commands[0][0] <= 10_000 && commands[0][0] > 9_000);
    assert_eq!(commands[0][1], 20_000);
    assert!(commands[1][0] < commands[0][0]);
    assert!(commands[1][1] < 20_000 && commands[1][1] > 19_000);
    if commands.len() >= 3 {
        assert!(commands[2][0] <= commands[1][0]);
        assert!(commands[2][1] < commands[1][1]);
    }
}

#[test]
fn mixed_human_engine_clock_is_initialized() {
    let game = Game::new();
    let mut human = SideCfg::default();
    human.search = SearchMode::Clock {
        wtime_ms: 5_000,
        btime_ms: 7_000,
    };
    game.new_game(human, SideCfg::default());
    let clocks = game.snapshot().clocks.unwrap();
    assert!(clocks[0] <= 5_000 && clocks[0] >= 4_990, "{clocks:?}");
    assert_eq!(clocks[1], 7_000);
}

#[test]
fn clock_settlement_preserves_fractional_milliseconds() {
    let start = Instant::now();
    let mut clocks = ClockState::stopped([10, 10]);
    clocks.start_turn(0, start);
    for index in 1..=20 {
        let now = start + Duration::from_micros(400 * index);
        clocks.settle(0, now);
        if index < 20 {
            clocks.start_turn(0, now);
        }
    }
    assert_eq!(clocks.remaining_ms(), [2, 10]);
    assert!(!clocks.expired(0));
    clocks.start_turn(0, start + Duration::from_micros(8_000));
    clocks.settle(0, start + Duration::from_micros(10_000));
    assert!(clocks.expired(0));

    let mut tiny = ClockState::stopped([1, 1]);
    tiny.start_turn(0, start);
    tiny.settle(0, start + Duration::from_micros(999));
    assert_eq!(tiny.remaining_ms(), [1, 1]);
    assert!(!tiny.expired(0));
}

#[test]
fn reset_during_handshake_kills_engine_without_stale_install() {
    let dir = TempDir::new("game-handshake-reset");
    let log = dir.0.join("handshake.log");
    let game = Game::new();
    game.new_game(
        side("handshake_slow", &log, SearchMode::Depth(12)),
        SideCfg::default(),
    );
    wait_for(&log, "<< ccp");
    let old_session = game.snapshot().session;
    let started = Instant::now();
    game.new_game(SideCfg::default(), SideCfg::default());
    assert!(started.elapsed() < Duration::from_millis(500));
    thread::sleep(Duration::from_millis(300));
    let snapshot = game.snapshot();
    assert!(snapshot.session > old_session);
    assert!(snapshot.history.is_empty());
    assert_eq!(snapshot.ply, 0);
    assert!(snapshot.human_turn);
    assert!(snapshot.thinking.is_none());
}

#[test]
fn handshake_flag_fall_is_timeout_not_search_forfeit() {
    let dir = TempDir::new("game-handshake-timeout");
    let log = dir.0.join("handshake-timeout.log");
    let game = Game::new();
    let mode = SearchMode::Clock {
        wtime_ms: 100,
        btime_ms: 10_000,
    };
    game.new_game(
        side("handshake_slow", &log, mode.clone()),
        side("normal", &log, mode),
    );
    wait_until(|| matches!(game.snapshot().status, Status::Over { .. }));
    let snapshot = game.snapshot();
    assert!(matches!(
        snapshot.status,
        Status::Over {
            winner: Some(1),
            ref reason
        } if reason == "timeout"
    ));
    assert!(
        !sent(&log).contains("<< go "),
        "search started after flag fall"
    );
}

#[test]
fn undo_restores_clock_to_previous_player() {
    let game = Game::new();
    let mode = SearchMode::Clock {
        wtime_ms: 10_000,
        btime_ms: 10_000,
    };
    let mut first = SideCfg {
        search: mode.clone(),
        ..Default::default()
    };
    first.kind = SideKind::Human;
    let second = first.clone();
    game.new_game(first, second);
    thread::sleep(Duration::from_millis(20));
    game.human_move(6, 15).unwrap();
    assert_eq!(game.snapshot().player, 1);
    thread::sleep(Duration::from_millis(20));
    game.human_move(111, 103).unwrap();
    assert_eq!(game.snapshot().player, 0);
    game.undo();
    let snapshot = game.snapshot();
    assert_eq!(snapshot.player, 1);
    assert_eq!(snapshot.history.len(), 1);
    let before = snapshot.clocks.unwrap();
    assert!(
        before[0] < 10_000,
        "undo must preserve elapsed P1 time: {before:?}"
    );
    assert!(
        before[1] < 10_000,
        "undo must not refund P2 time: {before:?}"
    );
    thread::sleep(Duration::from_millis(60));
    let after = game.snapshot().clocks.unwrap();
    assert!(after[0] <= before[0]);
    assert!(after[1] < before[1]);
}

#[test]
fn undo_after_engine_move_preserves_settled_clocks() {
    let dir = TempDir::new("game-engine-undo");
    let log = dir.0.join("engine-undo.log");
    let game = Game::new();
    let mode = SearchMode::Clock {
        wtime_ms: 10_000,
        btime_ms: 10_000,
    };
    let mut human = SideCfg {
        search: mode.clone(),
        ..Default::default()
    };
    human.kind = SideKind::Human;
    game.new_game(human, side("slow", &log, mode));
    thread::sleep(Duration::from_millis(20));
    game.human_move(6, 15).unwrap();
    wait_until(|| game.snapshot().history.len() == 2);
    let before = game.snapshot().clocks.unwrap();
    assert!(before[0] < 10_000, "human time was not charged: {before:?}");
    assert!(
        before[1] < 10_000,
        "engine time was not charged: {before:?}"
    );
    game.undo();
    let restored = game.snapshot();
    assert_eq!(restored.history.len(), 1);
    assert_eq!(restored.player, 1);
    let clocks = restored.clocks.unwrap();
    assert!(clocks[0] <= before[0]);
    assert!(clocks[1] <= before[1]);
    thread::sleep(Duration::from_millis(30));
    let after = game.snapshot().clocks.unwrap();
    assert!(after[0] <= clocks[0]);
    assert!(after[1] < clocks[1]);
}

#[test]
fn resign_during_search_rejects_late_result() {
    let dir = TempDir::new("game-resign");
    let log = dir.0.join("resign.log");
    let game = Game::new();
    game.new_game(
        side("slow", &log, SearchMode::MovetimeMs(20_000)),
        SideCfg::default(),
    );
    wait_for(&log, "<< go movetime 20000");
    let old_session = game.snapshot().session;
    game.resign(0);
    thread::sleep(Duration::from_millis(400));
    let snapshot = game.snapshot();
    assert!(snapshot.history.is_empty());
    assert!(matches!(
        snapshot.status,
        Status::Over {
            winner: Some(1),
            ref reason
        } if reason == "resign"
    ));
    assert_eq!(snapshot.session, old_session);
    assert!(snapshot.revision > 0);
}

#[test]
fn human_flag_fall_terminates_previous_engine() {
    let dir = TempDir::new("game-human-timeout-process");
    let log = dir.0.join("human-timeout.log");
    let game = Game::new();
    let mode = SearchMode::Clock {
        wtime_ms: 10_000,
        btime_ms: 100,
    };
    let mut human = SideCfg {
        search: mode.clone(),
        ..Default::default()
    };
    human.kind = SideKind::Human;
    game.new_game(side("normal", &log, mode), human);
    let deadline = Instant::now() + Duration::from_secs(8);
    while game.snapshot().history.is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if game.snapshot().history.is_empty() {
        let snapshot = game.snapshot();
        let status = match snapshot.status {
            Status::Ongoing => "ongoing".to_string(),
            Status::Over { winner, reason } => format!("over winner={winner:?} reason={reason}"),
        };
        panic!(
            "no engine move: player={} ply={} status={} log={}",
            snapshot.player,
            snapshot.ply,
            status,
            fs::read_to_string(&log).unwrap_or_default()
        );
    }
    let pid = fake_pid(&log);
    let deadline = Instant::now() + Duration::from_secs(8);
    while !matches!(game.snapshot().status, Status::Over { .. }) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let snapshot = game.snapshot();
    assert!(
        matches!(snapshot.status, Status::Over { .. }),
        "game did not time out: player={} ply={} clocks={:?} log={}",
        snapshot.player,
        snapshot.ply,
        snapshot.clocks,
        fs::read_to_string(&log).unwrap_or_default()
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while !process_exited(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        process_exited(pid),
        "engine {pid} survived human timeout; log={}",
        fs::read_to_string(&log).unwrap_or_default()
    );
}

#[test]
fn human_clock_expiry_forfeits_current_player() {
    let game = Game::new();
    let mut human = SideCfg::default();
    human.search = SearchMode::Clock {
        wtime_ms: 40,
        btime_ms: 40,
    };
    let mut engine = human.clone();
    engine.kind = SideKind::Engine;
    engine.cmd = "unused".into();
    game.new_game(human, engine);
    thread::sleep(Duration::from_millis(80));
    let snapshot = game.snapshot();
    assert!(matches!(
        snapshot.status,
        Status::Over {
            winner: Some(1),
            ref reason
        } if reason == "timeout"
    ));
    assert_eq!(snapshot.clocks.unwrap()[1], 40);
}

#[test]
fn human_move_after_flag_fall_is_rejected() {
    let game = Game::new();
    let mut human = SideCfg::default();
    human.search = SearchMode::Clock {
        wtime_ms: 1,
        btime_ms: 10_000,
    };
    game.new_game(human, SideCfg::default());
    thread::sleep(Duration::from_millis(5));
    let error = game.human_move(6, 15).unwrap_err();
    assert_eq!(error, "game is over");
    let snapshot = game.snapshot();
    assert!(snapshot.history.is_empty());
    assert!(matches!(
        snapshot.status,
        Status::Over {
            winner: Some(1),
            ref reason
        } if reason == "timeout"
    ));
}

#[test]
fn engine_flag_fall_rejects_late_bestmove() {
    let dir = TempDir::new("game-engine-timeout");
    let log = dir.0.join("engine-timeout.log");
    let game = Game::new();
    let mode = SearchMode::Clock {
        wtime_ms: 80,
        btime_ms: 10_000,
    };
    game.new_game(side("slow", &log, mode.clone()), side("normal", &log, mode));
    wait_until(|| matches!(game.snapshot().status, Status::Over { .. }));
    let snapshot = game.snapshot();
    assert!(matches!(
        snapshot.status,
        Status::Over {
            winner: Some(1),
            ref reason
        } if reason == "timeout"
    ));
    assert!(snapshot.history.is_empty());
}

#[test]
fn terminal_game_terminates_reusable_engines() {
    let dir = TempDir::new("game-terminal-process");
    let log = dir.0.join("terminal.log");
    let game = Game::new();
    game.new_game(
        side("normal", &log, SearchMode::MovetimeMs(20)),
        side("normal", &log, SearchMode::MovetimeMs(20)),
    );
    wait_until(|| matches!(game.snapshot().status, Status::Over { .. }));
    let pid = fake_pid(&log);
    wait_until(|| process_exited(pid));
}

#[test]
fn protocol_timeout_terminates_failed_engine() {
    let dir = TempDir::new("game-no-reply-process");
    let log = dir.0.join("no-reply.log");
    let game = Game::new();
    let mode = SearchMode::Clock {
        wtime_ms: 50,
        btime_ms: 10_000,
    };
    game.new_game(side("no_reply", &log, mode), SideCfg::default());
    wait_for(&log, "<< go wtime ");
    let pid = fake_pid(&log);
    wait_until(|| matches!(game.snapshot().status, Status::Over { .. }));
    wait_until(|| process_exited(pid));
}

fn assert_drop_terminates_game(game: Game, log: &Path) {
    let pid = fake_pid(log);
    let started = Instant::now();
    drop(game);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "Game::drop blocked for {:?}",
        started.elapsed()
    );
    wait_until(|| process_exited(pid));
}

#[test]
fn drop_during_handshake_terminates_worker_and_engine() {
    let dir = TempDir::new("game-drop-handshake");
    let log = dir.0.join("handshake.log");
    let game = Game::new();
    game.new_game(
        side("handshake_slow", &log, SearchMode::Depth(12)),
        SideCfg::default(),
    );
    wait_for(&log, "<< ccp");
    wait_until(|| log.with_extension("pid").exists());
    assert_drop_terminates_game(game, &log);
}

#[test]
fn drop_during_search_terminates_worker_and_engine() {
    let dir = TempDir::new("game-drop-search");
    let log = dir.0.join("search.log");
    let game = Game::new();
    game.new_game(
        side("stop", &log, SearchMode::MovetimeMs(20_000)),
        SideCfg::default(),
    );
    wait_for(&log, "<< go movetime 20000");
    assert_drop_terminates_game(game, &log);
}

#[test]
fn drop_during_analysis_terminates_worker_and_engine() {
    let dir = TempDir::new("game-drop-analysis");
    let log = dir.0.join("analysis.log");
    let game = Game::new();
    game.new_game(
        side("analysis_slow", &log, SearchMode::Depth(12)),
        SideCfg::default(),
    );
    let request = game.analyze(0, 2).unwrap();
    wait_for(&log, "<< analyze topk 2");
    drop(request);
    assert_drop_terminates_game(game, &log);
}

#[test]
fn analysis_requires_engine_side() {
    let game = Game::new();
    game.new_game(SideCfg::default(), SideCfg::default());
    assert!(game.analyze(0, 2).is_err());
}

#[allow(dead_code)]
fn handshake_default_for_test() -> HandshakeConfig {
    HandshakeConfig::default()
}
