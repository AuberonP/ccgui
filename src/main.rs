// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! CCAI Chinese Checkers — native desktop GUI.
//!
//! Opponents: any engine speaking the CCP stdin/stdout protocol
//! (`ccp` / `isready` / `position cells …` / `go movetime N` / `bestmove`).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2};

use ccgui::engine::{AnalysisResult, EngineSetting, SearchMode};
use ccgui::game::{player_label, Game, SideCfg, SideKind, Snapshot, Status};
use ccgui::presets::EngineDefinition;

const P1_COLOR: Color32 = Color32::from_rgb(224, 108, 90);
const P2_COLOR: Color32 = Color32::from_rgb(90, 200, 224);
const HOLE_COLOR: Color32 = Color32::from_rgb(52, 56, 66);
const SEL_COLOR: Color32 = Color32::from_rgb(240, 210, 80);
const DEST_COLOR: Color32 = Color32::from_rgba_premultiplied(240, 210, 80, 120);

fn player_color(p: usize) -> Color32 {
    if p == 0 {
        P1_COLOR
    } else {
        P2_COLOR
    }
}

/// Board coordinates in axial-space units; screen mapping preserves geometry.
fn board_points() -> [Pos2; 121] {
    let mut pts = [Pos2::ZERO; 121];
    for i in 0..121 {
        let q = ccgui::ccp::board::COORD_Q[i] as f32;
        let r = ccgui::ccp::board::COORD_R[i] as f32;
        pts[i] = Pos2::new(3f32.sqrt() * (q + r / 2.0), 1.5 * r);
    }
    pts
}

fn board_transform(rect: Rect, pts: &[Pos2; 121]) -> (f32, Vec2, f32) {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for point in pts {
        min_x = min_x.min(point.x);
        max_x = max_x.max(point.x);
        min_y = min_y.min(point.y);
        max_y = max_y.max(point.y);
    }
    let margin = 0.08;
    let scale = (rect.width() * (1.0 - 2.0 * margin) / (max_x - min_x))
        .min(rect.height() * (1.0 - 2.0 * margin) / (max_y - min_y));
    let center = Pos2::new((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
    let adjacent = pts[1].distance(pts[0]);
    (
        scale,
        rect.center().to_vec2() - center.to_vec2() * scale - rect.left_top().to_vec2(),
        adjacent * scale,
    )
}

fn board_point(rect: Rect, point: Pos2, scale: f32, offset: Vec2) -> Pos2 {
    rect.left_top() + offset + point.to_vec2() * scale
}

/// Convex hull (Andrew monotone chain, collinear points dropped). HOME cell
/// ids are listed in scanline order, so the 10 points must be reduced to the
/// triangle corners before they can be used as a polygon.
fn convex_hull(mut p: Vec<Pos2>) -> Vec<Pos2> {
    p.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    let cross =
        |o: &Pos2, a: &Pos2, b: &Pos2| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut lower: Vec<Pos2> = Vec::new();
    for q in &p {
        while lower.len() >= 2 && cross(&lower[lower.len() - 2], &lower[lower.len() - 1], q) <= 0.0
        {
            lower.pop();
        }
        lower.push(*q);
    }
    let mut upper: Vec<Pos2> = Vec::new();
    for q in p.iter().rev() {
        while upper.len() >= 2 && cross(&upper[upper.len() - 2], &upper[upper.len() - 1], q) <= 0.0
        {
            upper.pop();
        }
        upper.push(*q);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

struct Anim {
    player: usize,
    path: Vec<usize>,
    start: Instant,
    dur: f64,
}

struct AnalysisState {
    session: u64,
    revision: u64,
    request: ccgui::game::AnalysisRequest,
}

pub struct App {
    game: Game,
    cfg: [SideCfg; 2],
    engines: Vec<EngineDefinition>,
    preset_path: Option<PathBuf>,
    sel: [usize; 2], // 0 = Human, 1..=N = engine, N+1 = Add engine
    adding_engine: Option<usize>,
    options_side: Option<usize>,
    options_original: Option<EngineDefinition>,
    options_draft: EngineDefinition,
    engine_name: String,
    engine_cmd: String,
    engine_draft: EngineDefinition,
    pts: [Pos2; 121],
    selected: Option<usize>,
    anim: Option<Anim>,
    seen_len: usize,
    last_gen: u64,
    log_tab: usize, // 0 events, 1 P1, 2 P2
    msg: Option<(String, Instant)>,
    auto: bool,      // engine-vs-engine: start a fresh game on finish
    score: [u32; 3], // P1 wins, P2 wins, draws (since last manual reset)
    was_over: bool,
    over_at: Option<Instant>,
    analysis: Option<AnalysisState>,
    analysis_result: Option<(u64, u64, AnalysisResult)>,
    analysis_error: Option<(u64, u64, String)>,
    analysis_topk: usize,
    analysis_player: usize,
    clock_enabled: bool,
    clock_minutes: [u64; 2],
    clock_seconds: [u64; 2],
    scored_revision: u64,
}

impl App {
    fn new() -> App {
        let (engines, preset_path, load_error) = match ccgui::presets::default_path() {
            Ok(path) => match ccgui::presets::load(&path) {
                Ok(engines) => (engines, Some(path), None),
                Err(error) => (
                    Vec::new(),
                    None,
                    Some(format!(
                        "Could not load engine presets: {error}. Fix or remove the file and restart to enable saving."
                    )),
                ),
            },
            Err(error) => (
                Vec::new(),
                None,
                Some(format!("Engine preset storage is unavailable: {error}")),
            ),
        };
        let game = Game::new();
        let cfg = [SideCfg::default(), SideCfg::default()];
        game.new_game(cfg[0].clone(), cfg[1].clone());
        App {
            game,
            cfg,
            engines,
            preset_path,
            sel: [0, 0],
            adding_engine: None,
            options_side: None,
            options_original: None,
            options_draft: EngineDefinition::default(),
            engine_name: String::new(),
            engine_cmd: String::new(),
            engine_draft: EngineDefinition::default(),
            pts: board_points(),
            selected: None,
            anim: None,
            seen_len: 0,
            last_gen: 1,
            log_tab: 0,
            msg: load_error.map(|error| (error, Instant::now())),
            auto: false,
            score: [0, 0, 0],
            was_over: false,
            over_at: None,
            analysis: None,
            analysis_result: None,
            analysis_error: None,
            analysis_topk: 5,
            analysis_player: 0,
            clock_enabled: false,
            clock_minutes: [5, 5],
            clock_seconds: [0, 0],
            scored_revision: 0,
        }
    }

    fn flash(&mut self, s: impl Into<String>) {
        self.msg = Some((s.into(), Instant::now()));
    }

    fn validate_clock_inputs(&mut self) -> bool {
        let valid = clock_inputs_valid(self.clock_enabled, self.clock_minutes, self.clock_seconds);
        if !valid {
            self.auto = false;
            self.flash("Each player's match clock must be greater than zero");
        }
        valid
    }

    fn idx_of(&self, p: usize) -> usize {
        if self.cfg[p].kind == SideKind::Human {
            return 0;
        }
        self.engines
            .iter()
            .position(|engine| {
                engine.label == self.cfg[p].label && engine.command == self.cfg[p].cmd
            })
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    fn apply_side_sel(&mut self, p: usize, idx: usize) {
        if idx == self.engines.len() + 1 {
            self.sel[p] = self.idx_of(p);
            self.adding_engine = Some(p);
            self.engine_name.clear();
            self.engine_cmd.clear();
            self.engine_draft = EngineDefinition::default();
            return;
        }
        let Some(engine) = idx.checked_sub(1).and_then(|index| self.engines.get(index)) else {
            self.sel[p] = 0;
            self.cfg[p] = SideCfg::default();
            return;
        };
        self.sel[p] = idx;
        self.cfg[p] = engine.to_side();
    }

    fn add_engine_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = self.adding_engine else { return };
        let mut open = true;
        let mut add = false;
        let mut cancel = false;
        egui::Window::new("Add engine")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.text_edit_singleline(&mut self.engine_name);
                });
                ui.label("Command line");
                ui.add(
                    egui::TextEdit::singleline(&mut self.engine_cmd)
                        .desired_width(420.0)
                        .font(egui::TextStyle::Monospace),
                );
                ui.label("Include the executable and any arguments; quote paths with spaces.");
                ui.separator();
                Self::engine_options_ui(ui, &mut self.engine_draft);
                ui.horizontal(|ui| {
                    if ui.button("Add engine").clicked() {
                        add = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if add {
            let name = self.engine_name.trim();
            let cmd = self.engine_cmd.trim();
            if name.is_empty() || cmd.is_empty() {
                self.flash("Engine name and command line are required");
            } else if self.engines.iter().any(|e| e.label == name) {
                self.flash("An engine with that name already exists");
            } else {
                let engine = EngineDefinition {
                    label: name.to_string(),
                    command: cmd.to_string(),
                    ..self.engine_draft.clone()
                };
                if let Err(error) = ccgui::presets::validate_for_ui(&engine) {
                    self.flash(error);
                    return;
                }
                let path = match &self.preset_path {
                    Some(path) => path.clone(),
                    None => {
                        self.flash("Engine presets could not be saved: engine preset storage is unavailable");
                        return;
                    }
                };
                match ccgui::presets::append(&path, &engine) {
                    Ok(engines) => {
                        self.engines = engines;
                        self.sel[p] = self.engines.len();
                        self.cfg[p] = self.engines[self.engines.len() - 1].to_side();
                        self.adding_engine = None;
                    }
                    Err(error) => {
                        self.flash(format!("Engine presets could not be saved: {error}"));
                    }
                }
            }
        }
        if !open || cancel {
            self.adding_engine = None;
        }
    }

    fn options_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = self.options_side else { return };
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        egui::Window::new(format!("{} engine options", player_label(p)))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                Self::engine_options_ui(ui, &mut self.options_draft);
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if save {
            if let Err(error) = ccgui::presets::validate_for_ui(&self.options_draft) {
                self.flash(error);
            } else if let Err(error) = self.sync_engine_definition(p) {
                self.flash(format!("Engine presets could not be saved: {error}"));
            } else {
                self.options_side = None;
                self.options_original = None;
            }
        }
        if cancel || !open {
            self.options_side = None;
            self.options_original = None;
        }
    }

    fn sync_engine_definition(&mut self, p: usize) -> Result<(), String> {
        let original = self
            .options_original
            .clone()
            .ok_or_else(|| "no saved engine preset is selected".to_string())?;
        let path = self
            .preset_path
            .clone()
            .ok_or_else(|| "engine preset storage is unavailable".to_string())?;
        let selected = self
            .idx_of(p)
            .checked_sub(1)
            .and_then(|index| self.engines.get(index));
        if selected != Some(&original) {
            return Err("the edited engine is no longer selected".into());
        }
        self.engines = ccgui::presets::update(&path, &original, &self.options_draft)?;
        apply_definition_to_matching_sides(&mut self.cfg, &original, &self.options_draft);
        Ok(())
    }

    fn engine_options_ui(ui: &mut Ui, cfg: &mut EngineDefinition) {
        ui.checkbox(&mut cfg.negotiate_protocol, "Negotiate CCP protocol");
        ui.checkbox(&mut cfg.supports_stop, "Supports CCP stop");
        ui.checkbox(
            &mut cfg.startpos,
            "Send position startpos during handshake (full positions still sent)",
        );
        ui.horizontal(|ui| {
            ui.label("Threads (0 omits option)");
            ui.add(egui::DragValue::new(&mut cfg.threads).range(0..=32));
        });
        ui.horizontal(|ui| {
            let mut enabled = cfg.gpu.is_some();
            if ui.checkbox(&mut enabled, "GPU option").changed() {
                cfg.gpu = enabled.then(String::new);
            }
            if enabled {
                let mut value = cfg.gpu.clone().unwrap_or_default();
                ui.label("value");
                if ui.text_edit_singleline(&mut value).changed() {
                    cfg.gpu = Some(value);
                }
            } else {
                cfg.gpu = None;
            }
        });
        ui.separator();
        ui.label("Additional setoption commands");
        let mut remove = None;
        for (index, option) in cfg.options.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.text_edit_singleline(&mut option.name);
                ui.label("value");
                ui.text_edit_singleline(&mut option.value);
                if ui.button("Remove").clicked() {
                    remove = Some(index);
                }
            });
        }
        if let Some(index) = remove {
            cfg.options.remove(index);
        }
        if ui.button("Add option").clicked() {
            cfg.options.push(EngineSetting::default());
        }
    }

    fn side_panel(&mut self, ui: &mut Ui, snap: &Snapshot) {
        ui.heading("Chinese Checkers");
        ui.separator();
        ui.label(egui::RichText::new("Timer").strong());
        ui.checkbox(&mut self.clock_enabled, "Enabled");
        if self.clock_enabled {
            for (p, label) in [(0, "P1"), (1, "P2")] {
                ui.horizontal(|ui| {
                    ui.label(label);
                    ui.add(egui::DragValue::new(&mut self.clock_minutes[p]).range(0..=1440));
                    ui.label("min");
                    ui.add(egui::DragValue::new(&mut self.clock_seconds[p]).range(0..=59));
                    ui.label("sec");
                });
            }
        }
        if let Some(clocks) = snap.clocks {
            ui.horizontal(|ui| {
                ui.label("P1");
                ui.label(format_clock(clocks[0]));
                ui.label("P2");
                ui.label(format_clock(clocks[1]));
            });
        }
        ui.separator();

        for p in 0..2 {
            let names: Vec<String> = std::iter::once("Human".to_string())
                .chain(self.engines.iter().map(|x| x.label.clone()))
                .chain(std::iter::once("Add engine…".to_string()))
                .collect();
            let cur = names[self.sel[p].min(names.len() - 1)].clone();
            egui::Grid::new(format!("side{p}"))
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label(format!("{}:", player_label(p)));
                    egui::ComboBox::from_id_salt(format!("selp{p}"))
                        .selected_text(cur)
                        .show_ui(ui, |ui| {
                            for (i, n) in names.iter().enumerate() {
                                ui.selectable_value(&mut self.sel[p], i, n);
                            }
                        });
                    ui.end_row();
                });
            if self.sel[p] != self.idx_of(p) {
                self.apply_side_sel(p, self.sel[p]);
            }
            if self.cfg[p].kind == SideKind::Engine {
                if ui.button("Options…").clicked() {
                    let preset = self
                        .idx_of(p)
                        .checked_sub(1)
                        .and_then(|index| self.engines.get(index).cloned());
                    self.options_original = preset.clone();
                    self.options_draft = preset.unwrap_or_else(|| {
                        EngineDefinition::from_side(&self.cfg[p]).unwrap_or_default()
                    });
                    self.options_side = Some(p);
                }
                ui.horizontal(|ui| {
                    let label = match self.cfg[p].search {
                        SearchMode::MovetimeMs(_) => "movetime",
                        SearchMode::Nodes(_) => "nodes",
                        SearchMode::Depth(_) => "depth",
                        SearchMode::Clock { .. } => "clock",
                    };
                    egui::ComboBox::from_id_salt(format!("search-mode-{p}"))
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for (name, mode) in [
                                ("movetime", SearchMode::MovetimeMs(self.cfg[p].movetime_ms)),
                                ("nodes", SearchMode::Nodes(100_000)),
                                ("depth", SearchMode::Depth(12)),
                            ] {
                                let selected = std::mem::discriminant(&self.cfg[p].search)
                                    == std::mem::discriminant(&mode);
                                if ui.selectable_label(selected, name).clicked() {
                                    self.cfg[p].search = mode;
                                }
                            }
                        });
                });
                match &mut self.cfg[p].search {
                    SearchMode::MovetimeMs(_) => {
                        ui.add(
                            egui::DragValue::new(&mut self.cfg[p].movetime_ms)
                                .range(50..=10_000)
                                .speed(50)
                                .suffix(" ms"),
                        );
                    }
                    SearchMode::Nodes(nodes) => {
                        ui.add(
                            egui::DragValue::new(nodes)
                                .range(1..=100_000_000)
                                .prefix("nodes "),
                        );
                    }
                    SearchMode::Depth(depth) => {
                        ui.add(egui::DragValue::new(depth).range(1..=256).prefix("depth "));
                    }
                    SearchMode::Clock { .. } => {}
                }
                let metadata = &snap.metadata[p];
                if !metadata.options.is_empty() {
                    let options = metadata
                        .options
                        .iter()
                        .map(|option| option.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.label(format!("options: {options}")).on_hover_text(
                        "Advertised by the engine; advertisement does not prove implementation",
                    );
                }
                let info = &metadata.info;
                if info.depth.is_some() || info.nodes.is_some() || info.score_cp.is_some() {
                    ui.label(format!(
                        "info depth {:?} · nodes {:?} · cp {:?} · pv {:?}",
                        info.depth, info.nodes, info.score_cp, info.pv
                    ));
                }
            }
            let name = &snap.engine_names[p];
            let info = if self.cfg[p].kind == SideKind::Human {
                "human".to_string()
            } else if !name.is_empty() {
                name.clone()
            } else {
                format!("{} (not launched)", self.cfg[p].label)
            };
            ui.label(egui::RichText::new(info).weak().size(11.0));
            ui.separator();
        }

        if ui.button("New game").clicked() {
            if !self.validate_clock_inputs() {
                return;
            }
            self.apply_match_clocks();
            self.analysis = None;
            self.analysis_result = None;
            self.analysis_error = None;
            self.selected = None;
            self.anim = None;
            self.seen_len = 0;
            self.score = [0, 0, 0];
            self.was_over = false;
            self.scored_revision = 0;
            self.game.new_game(self.cfg[0].clone(), self.cfg[1].clone());
        }
        if snap.can_stop && ui.button("Stop").clicked() {
            if let Err(error) = self.game.stop() {
                self.flash(error);
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Undo").clicked() {
                self.analysis = None;
                self.analysis_result = None;
                self.game.undo();
            }
            if ui.button("Swap sides").clicked() {
                self.cfg.swap(0, 1);
                self.sel.swap(0, 1);
            }
        });
        ui.horizontal(|ui| {
            for p in 0..2 {
                if ui
                    .button(format!("{} resigns", player_label(p)))
                    .on_hover_text("call it: opponent wins")
                    .clicked()
                {
                    self.game.resign(p);
                }
            }
        });
        ui.horizontal(|ui| {
            let engines_vs =
                self.cfg[0].kind == SideKind::Engine && self.cfg[1].kind == SideKind::Engine;
            let resp = ui.add_enabled(
                engines_vs,
                egui::Checkbox::new(&mut self.auto, "auto-replay"),
            );
            resp.on_hover_text("engine vs engine: restart automatically when a game finishes");
            if ui.button("New match").clicked() {
                self.score = [0, 0, 0];
            }
        });
        if self.sel[1] != self.sel[0] {
            if ui.button("P2 := P1 (mirror matchup)").clicked() {
                self.sel[1] = self.sel[0];
                self.cfg[1] = self.cfg[0].clone();
            }
        }
        ui.separator();
        ui.label(egui::RichText::new("Match score").strong());
        ui.label(format!(
            "P1 {} : {} P2 · {} draws",
            self.score[0], self.score[1], self.score[2]
        ));
        if let Some((m, t)) = &self.msg {
            if t.elapsed() < Duration::from_secs(4) {
                ui.colored_label(Color32::from_rgb(240, 130, 100), m);
            }
        }

        ui.separator();
        ui.label(egui::RichText::new("Moves").strong());
        egui::ScrollArea::vertical()
            .id_salt("moves")
            .max_height(200.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for m in &snap.history {
                    let ms = m.ms.map(|v| format!(" ({}ms)", v)).unwrap_or_default();
                    let row = format!("{}. {} {}{}", m.ply + 1, player_label(m.player), m.san, ms);
                    ui.add_enabled(false, egui::Label::new(row))
                        .on_hover_text(&m.source);
                }
                if snap.history.is_empty() {
                    ui.weak("(no moves yet)");
                }
            });
    }

    fn apply_match_clocks(&mut self) {
        let initial_ms = [self.clock_millis(0), self.clock_millis(1)];
        for side in &mut self.cfg {
            side.search = if self.clock_enabled {
                SearchMode::Clock {
                    wtime_ms: initial_ms[0],
                    btime_ms: initial_ms[1],
                }
            } else if matches!(side.search, SearchMode::Clock { .. }) {
                SearchMode::MovetimeMs(side.movetime_ms)
            } else {
                side.search.clone()
            };
        }
    }

    fn clock_millis(&self, player: usize) -> u64 {
        self.clock_minutes[player]
            .saturating_mul(60)
            .saturating_add(self.clock_seconds[player])
            .saturating_mul(1000)
    }

    fn log_panel(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let tabs = ["Events", "P1 protocol", "P2 protocol", "Analysis"];
        ui.horizontal(|ui| {
            for (i, t) in tabs.iter().enumerate() {
                if ui.selectable_label(self.log_tab == i, *t).clicked() {
                    self.log_tab = i;
                }
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("log")
            .auto_shrink([false, false])
            .show(ui, |ui| match self.log_tab {
                0..=2 => {
                    let lines: Vec<String> = match self.log_tab {
                        0 => snap.events.clone(),
                        1 => snap.engine_logs[0].iter().rev().cloned().collect(),
                        _ => snap.engine_logs[1].iter().rev().cloned().collect(),
                    };
                    for line in lines {
                        ui.label(egui::RichText::new(line).monospace().size(11.0));
                    }
                }
                _ => {
                    ui.horizontal(|ui| {
                        ui.label("side");
                        egui::ComboBox::from_id_salt("analysis-side")
                            .selected_text(player_label(self.analysis_player))
                            .show_ui(ui, |ui| {
                                for p in 0..2 {
                                    if ui
                                        .selectable_label(
                                            self.analysis_player == p,
                                            player_label(p),
                                        )
                                        .clicked()
                                    {
                                        self.analysis_player = p;
                                        self.analysis = None;
                                        self.analysis_result = None;
                                        self.analysis_error = None;
                                    }
                                }
                            });
                        if ui
                            .add(
                                egui::DragValue::new(&mut self.analysis_topk)
                                    .range(1..=121)
                                    .prefix("topk "),
                            )
                            .changed()
                        {
                            self.analysis = None;
                            self.analysis_result = None;
                            self.analysis_error = None;
                        }
                        if ui.button("Analyze").clicked() {
                            match self.game.analyze(self.analysis_player, self.analysis_topk) {
                                Ok(request) => {
                                    self.analysis = Some(AnalysisState {
                                        session: request.session,
                                        revision: request.revision,
                                        request,
                                    });
                                    self.analysis_result = None;
                                    self.analysis_error = None;
                                }
                                Err(error) => {
                                    self.analysis_error = Some((snap.session, snap.revision, error))
                                }
                            }
                        }
                    });
                    if let Some((session, revision, error)) = &self.analysis_error {
                        if *session == snap.session && *revision == snap.revision {
                            ui.colored_label(Color32::from_rgb(240, 130, 100), error);
                        }
                    }
                    if let Some((session, revision, result)) = &self.analysis_result {
                        ui.label(format!(
                            "session {session} · revision {revision} · value {:.4}",
                            result.value
                        ));
                        for mv in &result.moves {
                            let path = mv
                                .path
                                .iter()
                                .map(u8::to_string)
                                .collect::<Vec<_>>()
                                .join("-");
                            ui.label(format!("{path} · policy {:.4}", mv.policy));
                        }
                    } else if self.analysis.is_some() {
                        ui.label("Analyzing in a separate engine process…");
                    }
                }
            });
    }

    fn status_line(snap: &Snapshot) -> (String, Color32) {
        match &snap.status {
            Status::Over {
                winner: Some(w),
                reason,
            } => (
                format!("{} wins — {reason} (ply {})", player_label(*w), snap.ply),
                player_color(*w),
            ),
            Status::Over {
                winner: None,
                reason,
            } => (format!("Draw — {reason}"), Color32::GRAY),
            Status::Ongoing => match snap.thinking {
                Some(p) => {
                    let name = &snap.engine_names[p];
                    let who = if name.is_empty() {
                        format!("{} thinking", player_label(p))
                    } else {
                        format!("{} ({name}) thinking", player_label(p))
                    };
                    (who, player_color(p))
                }
                None => {
                    let who = if snap.sides[snap.player].kind == SideKind::Human {
                        "your move"
                    } else {
                        "engine to move"
                    };
                    (
                        format!("{} — {who}", player_label(snap.player)),
                        player_color(snap.player),
                    )
                }
            },
        }
    }

    fn board(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click());
        let rect = resp.rect;
        let pts = self.pts;
        let (scale, offset, spacing) = board_transform(rect, &pts);
        let hole_r = spacing * 0.34;
        let marble_r = spacing * 0.30;
        let at = |i: usize| board_point(rect, pts[i], scale, offset);

        // goal triangles (p's target = opponent home), hull-ordered so the
        // fill is the actual triangle and not a self-intersecting blob
        for p in 0..2 {
            let tri: Vec<Pos2> = convex_hull(
                ccgui::ccp::board::HOME[1 - p]
                    .iter()
                    .map(|&c| at(c as usize))
                    .collect(),
            );
            // bleed the triangle out past the corner cell centers by ~one marble
            let n = tri.len().max(1) as f32;
            let ctr = tri.iter().fold(Vec2::ZERO, |a, p| a + p.to_vec2()) / n;
            let tri: Vec<Pos2> = tri
                .iter()
                .map(|p| {
                    let v = p.to_vec2() - ctr;
                    let e = ctr + v * ((v.length() + hole_r * 0.8) / v.length().max(1e-3));
                    Pos2::new(e.x, e.y)
                })
                .collect();
            let fill = if p == 0 {
                Color32::from_rgba_premultiplied(224, 108, 90, 22)
            } else {
                Color32::from_rgba_premultiplied(90, 200, 224, 22)
            };
            painter.add(Shape::convex_polygon(
                tri,
                fill,
                Stroke::new(1.0_f32, Color32::from_gray(70)),
            ));
        }

        // holes
        for i in 0..121 {
            painter.circle_filled(at(i), hole_r, HOLE_COLOR);
        }

        // selection ring + destination hints (human turn only)
        if snap.human_turn {
            if let Some(sel) = self.selected {
                painter.circle_stroke(at(sel), marble_r + 3.0, Stroke::new(2.5_f32, SEL_COLOR));
                if let Some(moves) = snap.legal.get(&(sel as u8)) {
                    for m in moves {
                        painter.circle_filled(at(m.to as usize), hole_r * 0.55, DEST_COLOR);
                    }
                }
            }
        }

        // travelling marble (advance / retire animation)
        let mut flying: Option<(Pos2, usize)> = None;
        let mut skip_cell: Option<usize> = None;
        if let Some(a) = &self.anim {
            let t = a.start.elapsed().as_secs_f64() / a.dur;
            if t >= 1.0 {
                self.anim = None;
            } else {
                let segs = a.path.len() - 1;
                let f = ((t * segs as f64) as usize).min(segs - 1);
                let fr = (t * segs as f64) - f as f64;
                let pa = at(a.path[f]);
                let pb = at(a.path[f + 1]);
                flying = Some((
                    Pos2::new(
                        pa.x + (pb.x - pa.x) * fr as f32,
                        pa.y + (pb.y - pa.y) * fr as f32,
                    ),
                    a.player,
                ));
                skip_cell = Some(*a.path.last().unwrap());
            }
        }

        // marbles
        let cells = snap.cells.as_bytes();
        for i in 0..121 {
            if Some(i) == skip_cell {
                continue;
            }
            let owner = match cells[i] {
                b'0' => 0,
                b'1' => 1,
                _ => continue,
            };
            let c = at(i);
            let col = player_color(owner);
            painter.circle_filled(c, marble_r, col);
            painter.circle_filled(
                c - Vec2::new(marble_r * 0.28, marble_r * 0.32),
                marble_r * 0.45,
                col.linear_multiply(1.35),
            );
            painter.circle_stroke(
                c,
                marble_r,
                Stroke::new(1.0_f32, Color32::from_black_alpha(90)),
            );
        }
        if let Some((pos, owner)) = flying {
            let col = player_color(owner);
            painter.circle_filled(pos, marble_r * 1.06, col);
            painter.circle_stroke(pos, marble_r * 1.06, Stroke::new(2.0_f32, Color32::WHITE));
        }

        // status line
        let (text, color) = Self::status_line(snap);
        painter.text(
            Pos2::new(rect.center().x, rect.top() + 6.0),
            Align2::CENTER_TOP,
            text,
            FontId::proportional(16.0),
            color,
        );

        // clicks
        if let Some(pos) = resp.interact_pointer_pos() {
            if let Some(i) = (0..121)
                .map(|c| (c, pos.distance(at(c))))
                .filter(|(_, d)| *d < spacing * 0.62)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(c, _)| c)
            {
                self.handle_click(i, snap);
            }
        }
    }

    fn handle_click(&mut self, cell: usize, snap: &Snapshot) {
        if !snap.human_turn {
            return;
        }
        let ch = if snap.player == 0 { b'0' } else { b'1' };
        let mine = snap.cells.as_bytes()[cell] == ch;
        if let Some(sel) = self.selected {
            if let Some(moves) = snap.legal.get(&(sel as u8)) {
                if moves.iter().any(|m| m.to as usize == cell) {
                    match self.game.human_move(sel as u8, cell as u8) {
                        Ok(()) => self.selected = None,
                        Err(e) => self.flash(e),
                    }
                    return;
                }
            }
        }
        self.selected = if mine { Some(cell) } else { None };
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.add_engine_dialog(ctx);
        self.options_dialog(ctx);
        if let Some(analysis) = &self.analysis {
            match analysis.request.try_recv() {
                Ok(Ok(result)) => {
                    self.analysis_result = Some((analysis.session, analysis.revision, result));
                    self.analysis_error = None;
                    self.analysis = None;
                }
                Ok(Err(error)) => {
                    self.analysis_error = Some((analysis.session, analysis.revision, error));
                    self.analysis = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.analysis_error = Some((
                        analysis.session,
                        analysis.revision,
                        "analysis worker disconnected".into(),
                    ));
                    self.analysis = None;
                }
            }
        }
        let snap = self.game.snapshot();
        if self
            .analysis_result
            .as_ref()
            .map(|(session, revision, _)| *session != snap.session || *revision != snap.revision)
            .unwrap_or(false)
        {
            self.analysis_result = None;
        }
        if self
            .analysis_error
            .as_ref()
            .map(|(session, revision, _)| *session != snap.session || *revision != snap.revision)
            .unwrap_or(false)
        {
            self.analysis_error = None;
        }
        if self
            .analysis
            .as_ref()
            .map(|analysis| analysis.session != snap.session || analysis.revision != snap.revision)
            .unwrap_or(false)
        {
            self.analysis = None;
        }

        // reset transient state on new game / undo
        if snap.session != self.last_gen {
            self.last_gen = snap.session;
            self.selected = None;
            self.anim = None;
            self.seen_len = 0;
        }
        // trigger move animation on new plies
        if snap.history.len() > self.seen_len {
            if let Some(last) = snap.history.last() {
                let dur = if snap.sides[last.player].kind == SideKind::Engine {
                    0.28
                } else {
                    0.18
                };
                self.anim = Some(Anim {
                    player: last.player,
                    path: last.path.iter().map(|&c| c as usize).collect(),
                    start: Instant::now(),
                    dur,
                });
            }
        }
        self.seen_len = snap.history.len();

        // auto-replay: tally finished games, restart after a short pause
        let over = matches!(snap.status, Status::Over { .. });
        if over && !self.was_over {
            self.was_over = true;
            self.over_at = Some(Instant::now());
            ctx.request_repaint_after(Duration::from_millis(1000));
        }
        if over && self.scored_revision != snap.revision {
            self.scored_revision = snap.revision;
            if let Status::Over { winner, .. } = &snap.status {
                match winner {
                    Some(0) => self.score[0] += 1,
                    Some(1) => self.score[1] += 1,
                    None => self.score[2] += 1,
                    _ => {}
                }
            }
        } else if !over {
            self.scored_revision = 0;
        }
        if !over {
            self.was_over = false;
        }
        if self.auto
            && over
            && self.cfg[0].kind == SideKind::Engine
            && self.cfg[1].kind == SideKind::Engine
            && self
                .over_at
                .map(|t| t.elapsed() >= Duration::from_millis(900))
                .unwrap_or(false)
        {
            if self.validate_clock_inputs() {
                self.over_at = None;
                self.selected = None;
                self.anim = None;
                self.seen_len = 0;
                self.apply_match_clocks();
                self.game.new_game(self.cfg[0].clone(), self.cfg[1].clone());
            }
        }

        egui::SidePanel::left("setup")
            .default_width(340.0)
            .resizable(false)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("setupscroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.side_panel(ui, &snap));
            });
        egui::TopBottomPanel::bottom("log")
            .default_height(170.0)
            .show(ctx, |ui| self.log_panel(ui, &snap));
        egui::CentralPanel::default().show(ctx, |ui| self.board(ui, &snap));

        let want = if self.anim.is_some() {
            Duration::from_millis(16)
        } else if snap.thinking.is_some() {
            Duration::from_millis(120)
        } else {
            Duration::from_millis(250)
        };
        ctx.request_repaint_after(want);
    }
}

fn apply_definition_to_matching_sides(
    sides: &mut [SideCfg; 2],
    original: &EngineDefinition,
    updated: &EngineDefinition,
) {
    for side in sides {
        if side.kind == SideKind::Engine
            && side.label == original.label
            && side.cmd == original.command
        {
            updated.apply_to(side);
        }
    }
}

fn clock_inputs_valid(enabled: bool, minutes: [u64; 2], seconds: [u64; 2]) -> bool {
    !enabled
        || minutes
            .into_iter()
            .zip(seconds)
            .all(|(minutes, seconds)| minutes > 0 || seconds > 0)
}

fn format_clock(ms: u64) -> String {
    let total_seconds = ms.div_ceil(1000);
    format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_total_clocks_are_rejected_only_when_enabled() {
        assert!(!clock_inputs_valid(true, [0, 5], [0, 0]));
        assert!(!clock_inputs_valid(true, [5, 0], [0, 0]));
        assert!(clock_inputs_valid(true, [0, 5], [1, 0]));
        assert!(clock_inputs_valid(true, [5, 0], [0, 1]));
        assert!(clock_inputs_valid(false, [0, 0], [0, 0]));
    }

    #[test]
    fn clock_display_uses_minutes_and_seconds() {
        assert_eq!(format_clock(0), "0:00");
        assert_eq!(format_clock(1), "0:01");
        assert_eq!(format_clock(59_000), "0:59");
        assert_eq!(format_clock(60_000), "1:00");
        assert_eq!(format_clock(61_000), "1:01");
        assert_eq!(format_clock(300_000), "5:00");
        assert_eq!(format_clock(3_599_999), "60:00");
    }

    #[test]
    fn custom_option_names_are_validated() {
        let mut cfg = EngineDefinition {
            label: "Test".into(),
            command: "engine".into(),
            ..EngineDefinition::default()
        };
        cfg.options.push(EngineSetting {
            name: "UCI Chess960".into(),
            value: "true".into(),
        });
        assert!(ccgui::presets::validate_for_ui(&cfg).is_ok());
        cfg.options[0].value = "bad\nvalue".into();
        assert!(ccgui::presets::validate_for_ui(&cfg).is_err());
        cfg.options[0].value = "true".into();
        cfg.options[0].name = "  ".into();
        assert!(ccgui::presets::validate_for_ui(&cfg).is_err());
    }

    #[test]
    fn idx_of_matches_preset_identity_and_human() {
        let mut app = App::new();
        let first = EngineDefinition {
            label: "First".into(),
            command: "first".into(),
            ..EngineDefinition::default()
        };
        let second = EngineDefinition {
            label: "Second".into(),
            command: "second".into(),
            ..EngineDefinition::default()
        };
        app.engines = vec![first.clone(), second.clone()];
        app.cfg[0] = second.to_side();
        assert_eq!(app.idx_of(0), 2);
        app.cfg[0] = first.to_side();
        assert_eq!(app.idx_of(0), 1);
        app.cfg[0] = SideCfg::default();
        assert_eq!(app.idx_of(0), 0);

        app.cfg[0].label = "Missing".into();
        app.cfg[0].cmd = "missing".into();
        app.cfg[0].kind = SideKind::Engine;
        assert_eq!(app.idx_of(0), 0);
        app.apply_side_sel(0, 99);
        assert_eq!(app.sel[0], 0);
        assert_eq!(app.cfg[0], SideCfg::default());
    }

    #[test]
    fn applying_definition_updates_all_matching_sides_only() {
        let original = EngineDefinition {
            label: "Shared".into(),
            command: "engine".into(),
            ..EngineDefinition::default()
        };
        let mut updated = original.clone();
        updated.threads = 8;
        let mut sides = [original.to_side(), original.to_side()];
        sides[0].search = SearchMode::Depth(12);
        sides[1].search = SearchMode::Nodes(1234);
        apply_definition_to_matching_sides(&mut sides, &original, &updated);
        assert_eq!(sides[0].threads, 8);
        assert_eq!(sides[1].threads, 8);
        assert_eq!(sides[0].search, SearchMode::Depth(12));
        assert_eq!(sides[1].search, SearchMode::Nodes(1234));

        let mut sides = [original.to_side(), SideCfg::default()];
        apply_definition_to_matching_sides(&mut sides, &original, &updated);
        assert_eq!(sides[1].kind, SideKind::Human);
        assert_eq!(sides[1].label, "Human");
    }

    #[test]
    fn board_transform_preserves_geometry_and_stays_inside_panel() {
        let pts = board_points();
        let rect = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(900.0, 700.0));
        let (scale, offset, spacing) = board_transform(rect, &pts);
        assert!(scale > 0.0);
        assert!(spacing > 0.0);
        for point in pts {
            let screen = board_point(rect, point, scale, offset);
            assert!(screen.x >= rect.left() && screen.x <= rect.right());
            assert!(screen.y >= rect.top() && screen.y <= rect.bottom());
        }
        let a = board_point(rect, pts[0], scale, offset);
        let b = board_point(rect, pts[1], scale, offset);
        assert!((a.distance(b) - spacing).abs() < 0.001);
        let center = pts
            .iter()
            .fold(Vec2::ZERO, |sum, point| sum + point.to_vec2())
            / pts.len() as f32;
        let screen_center = board_point(rect, Pos2::new(center.x, center.y), scale, offset);
        assert!((screen_center.x - rect.center().x).abs() < rect.width() * 0.1);
        assert!((screen_center.y - rect.center().y).abs() < rect.height() * 0.1);
    }
}

fn main() -> eframe::Result<()> {
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icon-256.rgba").to_vec(),
        width: 256,
        height: 256,
    };
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 880.0])
            .with_icon(std::sync::Arc::new(icon)),
        ..Default::default()
    };
    eframe::run_native(
        "Chinese Checkers",
        opts,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(App::new()))
        }),
    )
}
