# CCAI-GUI

CCAI-GUI is a native Windows and Linux Chinese Checkers game and CCP-engine host built with Rust and eframe/egui. Two people can play locally, or either side can be a user-added CCP-compatible engine. The rules referee is included in this crate; no external engine repository is needed to build it.

![CCAI-GUI screenshot](docs/screenshot.png)

## Features

- Interactive 121-cell board with legal-destination hints, goal triangles, move animation, undo, resignation, and side swapping.
- Human and named, user-added CCP engines for P1 and P2; both sides default to Human.
- **Add engine…** at the bottom of either opponent menu opens name, command-line, and engine-option fields. Added engines are reusable for both sides and persist across restarts.
- A separate **Options…** window edits protocol negotiation, start-position handshake, Threads, GPU, CCP Stop support, and additional named `setoption` commands without cluttering the main sidebar.
- Per-engine movetime (50–10,000 ms), node/depth limits, and an optional engine-dependent thread-count request (0–32).
- Optional match clocks for human and engine turns, edited in minutes and seconds and displayed as `M:SS`, with timeout forfeits. Undo preserves elapsed clock time.
- Optional protocol negotiation, GPU option, and `position startpos` handshake settings. Full `position cells … player … ply …` updates are still sent every turn for interoperability.
- Opt-in Stop support for engines implementing the recommended `stop` command. Stop appears only while a configured engine is actively searching. There is no Resume control: stopping finishes the search and its `bestmove` completes the turn. An Analysis tab is available for engines implementing `analyze topk N`.
- Move list with thinking times, match score, automatic engine-vs-engine replay, and Events/P1 protocol/P2 protocol/Analysis tabs.
- `ccmatch` headless batch matches with optional color swapping, search modes, clocks, and append-only JSONL results.

## Build

Install a stable Rust toolchain with Cargo. The GUI requires `assets/icon-256.rgba` at compile time. If `assets/icon-256.rgba` or `assets/app.ico` is missing, generate the icons before the first full build:

```sh
cargo run --release --bin makeicon
cargo build --release
```

This builds `ccgui`, `ccmatch`, and `makeicon`. On Windows, `build.rs` also embeds `assets/app.ico` into the executable when present.

### Windows

```powershell
cargo build --release
.\target\release\ccgui.exe
```

### Linux (Debian/Ubuntu)

Install the system libraries required by eframe/glow, then build and run:

```sh
sudo apt-get update
sudo apt-get install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libssl-dev pkg-config
cargo build --release
./target/release/ccgui
```

A graphical X11 or Wayland session and working OpenGL drivers are required. Linux support includes the GUI, engine host, and headless tools; the Windows executable icon is not embedded on Linux.

## Connect any CCP engine

CCP (Chinese Checkers Protocol) is documented in the [JumpStar Chinese Checkers engine repository](https://github.com/jphilleo/jumpstar-chinese-checkers-engine), specifically its [CCP protocol reference](https://github.com/jphilleo/jumpstar-chinese-checkers-engine/blob/main/docs/benchmark/CCP_PROTOCOL.md). CCAI-GUI implements the match-play commands used by that protocol; the upstream repository is a reference, not a build dependency.

For either P1 or P2, choose **Add engine…** at the bottom of the opponent menu. Enter a display name and the engine's complete command line, including arguments. The same dialog configures protocol negotiation, start-position handshake, Threads, GPU, CCP Stop support, and additional named `setoption` commands. Choose **Add engine** to add it to both opponent menus and select it for that side. Use **Options…** beside an engine to edit those settings later. Set movetime and search limits as needed, then start a new game. No engine is bundled or presumed to be installed.

Named engine definitions are saved after **Add engine** or **Apply** and loaded at the next startup. Windows uses `%APPDATA%\ccai-gui\engines.json`; Linux uses `$XDG_CONFIG_HOME/ccai-gui/engines.json`, or `~/.config/ccai-gui/engines.json` when `XDG_CONFIG_HOME` is unset. The versioned JSON file contains the command line and engine-option settings. Side assignments, movetime/search-mode adjustments, clocks, and match state remain session-only. A sidecar `engines.json.lock` serializes updates across GUI processes. Saves use a temporary file and replacement; an unreadable or invalid existing file is reported and left untouched rather than overwritten. If saving fails, the change is not applied and the UI reports the error.

Use a command for the operating system running the GUI; Windows executables do not run natively on Linux. Quote paths or arguments containing spaces.

Windows example:

```text
"C:\engines\my bot.exe" --ccp
```

Linux example:

```sh
"/home/user/engines/my bot" --ccp
```

On Windows, the command is split into an executable and arguments with double-quote support. On Linux, it is executed by `/bin/sh -c` with `exec`, so normal shell quoting is supported; avoid shell operators unless you intentionally need them. The engine must be executable by your user.

The host launches the command as a subprocess and communicates over stdin/stdout:

1. Send `ccp`. The engine may identify itself with `id name ...` and `id author ...`; the host accepts `ccp`, `ccpok`, `uci`, or `protocol ...` as the protocol acknowledgement.
2. Optionally send `protocol` when negotiation is enabled, requiring `protocol ccp 1`. Engines that answer with another CCP banner are reported as unsupported immediately.
3. Send `isready` and wait for `readyok`.
4. Send the optional CCP extension `setoption name Threads value N` when threads are nonzero, `setoption name GPU value VALUE` when configured, and each additional named `setoption name NAME value VALUE` row. If any option is present, send another `isready` and wait for `readyok`. The engine decides whether to apply these settings; `readyok` does not prove its search uses the requested resources.
5. When enabled, send `position startpos` as an additional handshake command. This does not replace full position updates.
6. For each turn, send `position cells CELLS player P ply N`, where `CELLS` is exactly 121 characters (`0` for the first player, `1` for the second, `.` for empty), `P` is the zero-based CCP player ID (`0` for GUI P1, `1` for GUI P2), and `N` is the current ply.
7. Send the configured search command: `go movetime MS`, `go nodes N`, `go depth N`, or `go wtime W btime B`. Wait for `bestmove FROM-D...-TO`. The move is a hyphen-separated path of decimal cell IDs from 0 through 120; intermediate IDs are hop landings. A direct step therefore has two IDs.
8. **Stop** appears only while the current engine has **Supports CCP stop** enabled in **Options…** and an active search. It sends `stop`; the engine's `bestmove` then completes the turn. There is no Resume control because CCP has no resume command and stopping does not pause the match. New game, undo, resignation, timeout, and shutdown cancel the affected engine process so stale replies cannot be applied. Support is an explicit per-engine setting; enabling it does not make an engine implement `stop`.
9. The Analysis tab launches a separate engine process, sends `analyze topk N`, and validates the returned JSON and move paths. Engines without that optional extension report an error.
10. On shutdown or cancellation, the subprocess is terminated and reaped; stale replies are discarded. Cancellation does not wait indefinitely on engine I/O.

The referee validates complete move paths and canonicalizes endpoint-only replies to a legal witness. Invalid replies, protocol failures, and timeouts forfeit the game. Validated path cells are retained for animation.

## Headless matches

Run `ccmatch` with two engine command lines.

Windows:

```powershell
.\target\release\ccmatch.exe --p0 "C:\engines\bot-a.exe" --p1 "C:\engines\bot-b.exe" --games 4 --movetime 200 --out matches.jsonl
```

Linux:

```sh
./target/release/ccmatch --p0 /home/user/engines/bot-a --p1 /home/user/engines/bot-b --games 4 --movetime 200 --out matches.jsonl
```

Colors swap each game by default; `--noswap` keeps the first side at P1. Use `--p0-movetime` or `--p1-movetime` for per-side limits, `--threads N` for both engines, `--maxply N` for an additional ply cap, and `--opening FILE` to script the first side's moves. Search modes are selected with `--nodes N`, `--depth N`, or `--clock MS` (mutually exclusive). Optional handshake settings are `--protocol`, `--gpu VALUE`, and `--startpos`. The output file defaults to `ccmatch.jsonl` and is appended, not truncated. The existing `--p0`/`--p1` option names are retained for script compatibility.

Each JSONL record contains `game`, `p0`, `p1`, `winner` (`0`, `1`, or `null`), `reason`, `ply`, per-side thinking times in `ms`, elapsed `secs`, and the `moves` array. Clock matches also include `clocks` with remaining milliseconds for P1/P2. These protocol and JSON fields retain millisecond units for compatibility even though the GUI edits clocks in minutes/seconds and displays them as `M:SS`. Field names and winner IDs remain zero-based for compatibility; `p0` is GUI P1 and `p1` is GUI P2. Reasons include `goal`, `draw`, `max_ply draw`, `maxply`, `timeout`, and protocol/rule forfeits. Match-clock time includes engine startup and handshakes; a flag fall during startup is a timeout, not a search forfeit.

The application performs no network requests.

## Tests

```sh
cargo test
```

The tests cover independently constructed board geometry, compact state round-trips and apply/undo hashing, legal move generation and complete witness paths across 1,110 deterministic playout positions, goal locking, endpoint canonicalization, engine-path validation, icon geometry, terminal win/draw rules, optional CCP commands, Stop, analysis validation/cancellation, clock accounting, and bounded worker/process shutdown. The expected paths in `tests/data/legal_paths.jsonl` are generated independently from the board’s geometric definition, not from an external engine or referee.

## License

Copyright (c) 2026 Auberon Palma.

This program is free software licensed under **AGPL-3.0-or-later**. See [LICENSE](LICENSE) for the full GNU Affero General Public License version 3 and the terms for later versions.
