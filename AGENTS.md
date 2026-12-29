# Repo notes for coding agents

- Native Windows and Linux Chinese Checkers app: Rust + eframe/egui 0.31 (glow). Bins: ccgui (GUI), ccmatch (headless batch), makeicon (icon generator). Lib: src/lib.rs (pub mod engine, game, ccp).
- The app hosts any engines speaking the CCP stdio protocol (see README). It must stay self-contained: NO path or git dependencies on external engine repos, no hardcoded machine-local absolute paths in src/.
- Build: cargo build --release (cargo at ~/.cargo/bin). On Windows, rebuilding fails with access-denied if ccgui.exe is running.
- Tests: cargo test. Rules semantics are safety-critical — board/rules/movegen live in src/ccp/. Board tables are derived from geometric definitions; tests/data/legal_paths.jsonl is an independently generated deterministic corpus, not external referee data.
- Style: no low-value comments; comment only non-obvious invariants.
- Use task subagents, todo lists, and find/@file references as necessary for parallelizable exploration and audits.
