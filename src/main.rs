// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Auberon Palma
// This program is free software: see LICENSE for copying and warranty terms.
//! CCAI Chinese Checkers — native desktop GUI.
//!
//! Opponents: any engine speaking the CCP stdin/stdout protocol
//! (`ccp` / `isready` / `position cells …` / `go movetime N` / `bestmove`).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::time::{Duration, Instant};

use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2};

use ccgui::game::{player_label, same_engine, Game, SideCfg, SideKind, Snapshot, Status};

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

/// Normalized (0..1) cell positions from the engine's own axial tables.
fn board_points() -> [Pos2; 121] {
    let mut pts = [(0.0f32, 0.0f32); 121];
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for i in 0..121 {
        let q = ccgui::ccp::board::COORD_Q[i] as f32;
        let r = ccgui::ccp::board::COORD_R[i] as f32;
        let x = 3f32.sqrt() * (q + r / 2.0);
        let y = 1.5 * r;
        pts[i] = (x, y);
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let w = (max_x - min_x).max(1e-6);
    let h = (max_y - min_y).max(1e-6);
    let pad = 0.05f32;
    let mut out = [Pos2::ZERO; 121];
    for i in 0..121 {
        let nx = (pts[i].0 - min_x) / w;
        let ny = (pts[i].1 - min_y) / h;
        out[i] = Pos2::new(pad + nx * (1.0 - 2.0 * pad), pad + ny * (1.0 - 2.0 * pad));
    }
    out
}

fn norm_to_screen(rect: Rect, norm: Pos2) -> Pos2 {
    let s = rect.width().min(rect.height());
    let ox = rect.center().x - s / 2.0;
    let oy = rect.top() + (rect.height() - s) / 2.0;
    Pos2::new(ox + norm.x * s, oy + norm.y * s)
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

pub struct App {
    game: Game,
    cfg: [SideCfg; 2],
    engines: Vec<SideCfg>,
    sel: [usize; 2], // 0 = Human, 1..=N = engine, N+1 = Add engine
    adding_engine: Option<usize>,
    engine_name: String,
    engine_cmd: String,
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
}

impl App {
    fn new() -> App {
        let game = Game::new();
        let cfg = [SideCfg::default(), SideCfg::default()];
        game.new_game(cfg[0].clone(), cfg[1].clone());
        App {
            game,
            cfg,
            engines: Vec::new(),
            sel: [0, 0],
            adding_engine: None,
            engine_name: String::new(),
            engine_cmd: String::new(),
            pts: board_points(),
            selected: None,
            anim: None,
            seen_len: 0,
            last_gen: 1,
            log_tab: 0,
            msg: None,
            auto: false,
            score: [0, 0, 0],
            was_over: false,
            over_at: None,
        }
    }

    fn flash(&mut self, s: impl Into<String>) {
        self.msg = Some((s.into(), Instant::now()));
    }

    fn idx_of(&self, p: usize) -> usize {
        if self.cfg[p].kind == SideKind::Human {
            return 0;
        }
        self.engines
            .iter()
            .position(|e| same_engine(e, &self.cfg[p]))
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    fn apply_side_sel(&mut self, p: usize, idx: usize) {
        if idx == self.engines.len() + 1 {
            self.sel[p] = self.idx_of(p);
            self.adding_engine = Some(p);
            self.engine_name.clear();
            self.engine_cmd.clear();
            return;
        }
        self.sel[p] = idx;
        self.cfg[p] = if idx == 0 {
            SideCfg::default()
        } else {
            self.engines[idx - 1].clone()
        };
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
                let engine = SideCfg {
                    kind: SideKind::Engine,
                    cmd: cmd.to_string(),
                    label: name.to_string(),
                    ..SideCfg::default()
                };
                self.engines.push(engine.clone());
                self.sel[p] = self.engines.len();
                self.cfg[p] = engine;
                self.adding_engine = None;
            }
        }
        if !open || cancel {
            self.adding_engine = None;
        }
    }

    fn side_panel(&mut self, ui: &mut Ui, snap: &Snapshot) {
        ui.heading("CCAI Chinese Checkers");
        ui.label("Any CCP engine can play.");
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
                ui.horizontal(|ui| {
                    ui.label("movetime");
                    ui.add(
                        egui::DragValue::new(&mut self.cfg[p].movetime_ms)
                            .range(50..=10_000)
                            .speed(50)
                            .suffix(" ms"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.cfg[p].threads)
                            .range(1..=32)
                            .prefix("threads "),
                    );
                });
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
            self.selected = None;
            self.anim = None;
            self.seen_len = 0;
            self.score = [0, 0, 0];
            self.was_over = false;
            self.game.new_game(self.cfg[0].clone(), self.cfg[1].clone());
        }
        ui.horizontal(|ui| {
            if ui.button("Undo").clicked() {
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
        ui.label(format!(
            "Match score — P1 {} : {} P2 ({} draws)",
            self.score[0], self.score[1], self.score[2]
        ));
        if let Some((m, t)) = &self.msg {
            if t.elapsed() < Duration::from_secs(4) {
                ui.colored_label(Color32::from_rgb(240, 130, 100), m);
            }
        }

        ui.separator();
        ui.label(
            egui::RichText::new("Referee: CCP rules linked in-process.")
                .weak()
                .size(11.0),
        );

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

    fn log_panel(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let tabs = ["Events", "P1 protocol", "P2 protocol"];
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
            .show(ui, |ui| {
                let lines: Vec<String> = match self.log_tab {
                    0 => snap.events.clone(),
                    1 => snap.engine_logs[0].iter().rev().cloned().collect(),
                    _ => snap.engine_logs[1].iter().rev().cloned().collect(),
                };
                for l in lines {
                    ui.label(egui::RichText::new(l).monospace().size(11.0));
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
        let s = rect.width().min(rect.height());
        let spacing = s * 0.0676; // ≈ adjacent-cell distance in this layout
        let hole_r = spacing * 0.34;
        let marble_r = spacing * 0.30;
        let pts = self.pts;
        let at = |i: usize| norm_to_screen(rect, pts[i]);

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
        let snap = self.game.snapshot();

        // reset transient state on new game / undo
        if snap.gen != self.last_gen {
            self.last_gen = snap.gen;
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
            if let Status::Over { winner, .. } = &snap.status {
                match winner {
                    Some(0) => self.score[0] += 1,
                    Some(1) => self.score[1] += 1,
                    None => self.score[2] += 1,
                    _ => {}
                }
            }
            ctx.request_repaint_after(Duration::from_millis(1000));
        } else if !over {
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
            self.over_at = None;
            self.selected = None;
            self.anim = None;
            self.seen_len = 0;
            self.game.new_game(self.cfg[0].clone(), self.cfg[1].clone());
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
        "CCAI Chinese Checkers",
        opts,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(App::new()))
        }),
    )
}
