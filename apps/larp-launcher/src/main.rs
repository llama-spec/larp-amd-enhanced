#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod guide;
mod ini;

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Stroke, Vec2};
use larp_game::settings::{Page, SETTINGS, Setting, When};

use guide::{Group, Impact, Preset, RuntimeConfig, guide_for};
use ini::{IniDoc, find_settings_ini};

// ---- Disciplined Xbox Series X|S Fluent Palette ----
const BG_CANVAS: Color32 = Color32::from_rgb(15, 17, 20);
const BG_SIDEBAR: Color32 = Color32::from_rgb(20, 23, 27);
const BG_SURFACE: Color32 = Color32::from_rgb(26, 30, 35);
const BG_ELEVATED: Color32 = Color32::from_rgb(33, 38, 45);
const BG_HOVER: Color32 = Color32::from_rgb(38, 44, 52);
const BG_SELECTED: Color32 = Color32::from_rgb(24, 38, 29);

const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 48, 56);
const BORDER_STRONG: Color32 = Color32::from_rgb(58, 66, 76);

const XBOX_GREEN: Color32 = Color32::from_rgb(16, 124, 16);
const XBOX_GREEN_HOVER: Color32 = Color32::from_rgb(22, 148, 28);
const XBOX_GREEN_ACCENT: Color32 = Color32::from_rgb(46, 204, 88);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(242, 245, 248);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(176, 184, 194);
const TEXT_MUTED: Color32 = Color32::from_rgb(122, 132, 144);
const WARN_AMBER: Color32 = Color32::from_rgb(235, 170, 65);
const ERR_RED: Color32 = Color32::from_rgb(225, 82, 82);

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavPage {
    Home,
    Performance,
    Display,
    Graphics,
    Paths,
}

#[derive(Clone)]
struct InspectorInfo {
    category: String,
    title: String,
    subtitle: String,
    when: Option<When>,
    fps_impact: u8,
    vram_impact: u8,
    ram_impact: u8,
    about: String,
    tip: String,
}

impl Default for InspectorInfo {
    fn default() -> Self {
        Self {
            category: "SETTING INSPECTOR".to_owned(),
            title: "Hover or select any setting".to_owned(),
            subtitle: "Performance & Quality Guide".to_owned(),
            when: None,
            fps_impact: 0,
            vram_impact: 0,
            ram_impact: 0,
            about: "Move your cursor over any option on the left to see exactly what it does, its FPS/VRAM/RAM impact, and how to tune it.".to_owned(),
            tip: "Green dot beside a row means it differs from the console default.".to_owned(),
        }
    }
}

struct LauncherApp {
    page: NavPage,
    rt: RuntimeConfig,
    settings_path: Option<PathBuf>,
    settings_doc: IniDoc,
    values: BTreeMap<String, String>,
    search: String,
    only_modified: bool,
    active_group: Option<Group>,
    inspector: InspectorInfo,
    status: String,
    status_error: bool,
    child: Option<Child>,
    launcher_ini: PathBuf,
    show_walkthrough: bool,
    walkthrough_step: usize,
    walkthrough_show_advanced: bool,
    selected_preset: Option<Preset>,
}

fn find_first_file(candidates: &[PathBuf]) -> Option<String> {
    candidates
        .iter()
        .find(|p| p.is_file())
        .map(|p| p.display().to_string())
}

fn find_first_dir(candidates: &[PathBuf]) -> Option<String> {
    candidates
        .iter()
        .find(|p| p.is_dir())
        .map(|p| p.display().to_string())
}

impl LauncherApp {
    fn new() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let parent_dir = exe_dir.parent().map(Path::to_path_buf);
        let launcher_ini = exe_dir.join("launcher.ini");

        let mut rt = RuntimeConfig::default();

        // Smart portable auto-detection (works whether dropped in an empty folder
        // alongside larp.exe, inside a release root, or inside a bin/ subfolder).
        let mut larp_candidates = vec![exe_dir.join("larp.exe"), exe_dir.join("bin").join("larp.exe")];
        if let Some(p) = &parent_dir {
            larp_candidates.push(p.join("larp.exe"));
            larp_candidates.push(p.join("bin").join("larp.exe"));
        }
        if let Some(found) = find_first_file(&larp_candidates) {
            rt.larp_exe = found;
        }

        let mut data_candidates = vec![exe_dir.join("data")];
        let mut cache_candidates = vec![exe_dir.join("cache")];
        let mut fsr_candidates = vec![exe_dir.join("fsr"), exe_dir.join("bin").join("fsr")];
        let mut dlss_candidates = vec![exe_dir.join("dlss"), exe_dir.join("bin").join("dlss")];
        let mut sr_candidates = vec![
            exe_dir.join("shader-replace"),
            exe_dir.join("bin").join("shader-replace"),
        ];
        if let Some(p) = &parent_dir {
            data_candidates.push(p.join("data"));
            cache_candidates.push(p.join("cache"));
            fsr_candidates.push(p.join("fsr"));
            fsr_candidates.push(p.join("bin").join("fsr"));
            dlss_candidates.push(p.join("dlss"));
            dlss_candidates.push(p.join("bin").join("dlss"));
            sr_candidates.push(p.join("shader-replace"));
            sr_candidates.push(p.join("bin").join("shader-replace"));
        }

        rt.data_dir = find_first_dir(&data_candidates)
            .unwrap_or_else(|| exe_dir.join("data").display().to_string());
        rt.cache_dir = find_first_dir(&cache_candidates)
            .unwrap_or_else(|| exe_dir.join("cache").display().to_string());
        if let Some(found) = find_first_dir(&fsr_candidates) {
            rt.fsr_path = found;
        }
        if let Some(found) = find_first_dir(&dlss_candidates) {
            rt.dlss_path = found;
        }
        if let Some(found) = find_first_dir(&sr_candidates) {
            rt.shader_replace = found;
        }

        let ini_existed = launcher_ini.is_file();
        load_launcher_ini(&launcher_ini, &mut rt);
        let show_walkthrough = !ini_existed || !rt.walkthrough_done;

        let mut app = Self {
            page: NavPage::Home,
            rt,
            settings_path: None,
            settings_doc: IniDoc::blank_settings(),
            values: BTreeMap::new(),
            search: String::new(),
            only_modified: false,
            active_group: Some(Group::RayTracing),
            inspector: InspectorInfo::default(),
            status: "Ready".to_owned(),
            status_error: false,
            child: None,
            launcher_ini,
            show_walkthrough,
            walkthrough_step: 0,
            walkthrough_show_advanced: false,
            selected_preset: None,
        };
        app.reload_settings_ini();
        app
    }

    fn reload_settings_ini(&mut self) {
        self.values.clear();
        for s in SETTINGS {
            self.values.insert(s.key.to_owned(), "default".to_owned());
        }
        let data = self.rt.data_dir.trim();
        let found = if !data.is_empty() {
            find_settings_ini(Path::new(data))
        } else {
            None
        };
        self.settings_path = found.clone();
        if let Some(path) = found {
            self.settings_doc = IniDoc::load_or_blank(&path);
            for (k, v) in self.settings_doc.entries() {
                if self.values.contains_key(&k) {
                    self.values.insert(k, v);
                }
            }
            self.status = format!("Loaded {}", path.file_name().and_then(|n| n.to_str()).unwrap_or("settings.ini"));
            self.status_error = false;
        } else {
            self.settings_doc = IniDoc::blank_settings();
        }
    }

    fn save_all(&mut self) -> Result<(), String> {
        save_launcher_ini(&self.launcher_ini, &self.rt)
            .map_err(|e| format!("Could not save launcher.ini: {e}"))?;

        let target_ini = self.settings_path.clone().or_else(|| {
            let data = self.rt.data_dir.trim();
            if data.is_empty() {
                None
            } else {
                Some(
                    find_settings_ini(Path::new(data))
                        .unwrap_or_else(|| Path::new(data).join("settings.ini")),
                )
            }
        });

        if let Some(path) = target_ini {
            for s in SETTINGS {
                let val = self
                    .values
                    .get(s.key)
                    .map(String::as_str)
                    .unwrap_or("default");
                self.settings_doc.set_setting(s.key, val, s.page);
            }
            self.settings_doc
                .save(&path)
                .map_err(|e| format!("Could not save {}: {e}", path.display()))?;
            self.settings_path = Some(path);
        }
        Ok(())
    }

    fn paths_ready(&self) -> bool {
        Path::new(self.rt.larp_exe.trim()).is_file() && Path::new(self.rt.title_exe.trim()).is_file()
    }

    fn launch(&mut self) {
        if let Some(child) = &mut self.child {
            if child.try_wait().ok().flatten().is_none() {
                self.status = "Already running".to_owned();
                self.status_error = true;
                return;
            }
            self.child = None;
        }
        let larp = self.rt.larp_exe.trim().to_owned();
        let title = self.rt.title_exe.trim().to_owned();
        if !Path::new(&larp).is_file() {
            self.status = "Set larp.exe in Paths & Files first".to_owned();
            self.status_error = true;
            self.page = NavPage::Paths;
            return;
        }
        if !Path::new(&title).is_file() {
            self.status = "Set Title Executable in Paths & Files first".to_owned();
            self.status_error = true;
            self.page = NavPage::Paths;
            return;
        }
        if let Err(e) = self.save_all() {
            self.status = e;
            self.status_error = true;
            return;
        }

        let mut cmd = Command::new(&larp);
        cmd.arg("run").arg("--execute").arg(&title);
        if !self.rt.stream_budget_mb.trim().is_empty() {
            cmd.arg("--stream-budget").arg(self.rt.stream_budget_mb.trim());
        }
        for (k, v) in self.rt.env_vars() {
            cmd.env(k, v);
        }
        if self.rt.log_enabled && !self.rt.log_file.trim().is_empty() {
            match File::create(self.rt.log_file.trim()) {
                Ok(file) => {
                    if let Ok(err_file) = file.try_clone() {
                        cmd.stdout(Stdio::from(file)).stderr(Stdio::from(err_file));
                    }
                }
                Err(e) => {
                    self.status = format!("Log file error: {e}");
                    self.status_error = true;
                    return;
                }
            }
        }

        match cmd.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.child = Some(child);
                self.status = format!("Running (PID {pid})");
                self.status_error = false;
            }
            Err(e) => {
                self.status = format!("Launch failed: {e}");
                self.status_error = true;
            }
        }
    }

    fn poll_child(&mut self) {
        if let Some(child) = &mut self.child
            && let Ok(Some(exit)) = child.try_wait()
        {
            self.status = format!("Exited ({exit})");
            self.status_error = !exit.success();
            self.child = None;
        }
    }

    fn modified_count(&self) -> usize {
        self.values.values().filter(|v| v.as_str() != "default").count()
    }
}

fn load_launcher_ini(path: &Path, rt: &mut RuntimeConfig) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let entries = IniDoc::parse(&text).entries();
    let get = |k: &str| entries.get(k).cloned();
    if let Some(v) = get("larp_exe") { rt.larp_exe = v; }
    if let Some(v) = get("title_exe") { rt.title_exe = v; }
    if let Some(v) = get("data_dir") { rt.data_dir = v; }
    if let Some(v) = get("cache_dir") { rt.cache_dir = v; }
    if let Some(v) = get("fsr_path") { rt.fsr_path = v; }
    if let Some(v) = get("dlss_path") { rt.dlss_path = v; }
    if let Some(v) = get("shader_replace") { rt.shader_replace = v; }
    if let Some(v) = get("log_enabled") { rt.log_enabled = v == "1" || v == "true"; }
    if let Some(v) = get("log_file") { rt.log_file = v; }
    if let Some(v) = get("walkthrough_done") { rt.walkthrough_done = v == "1" || v == "true"; }
    if let Some(v) = get("frame_rate") { rt.frame_rate = v; }
    if let Some(v) = get("even_pacing") { rt.even_pacing = v != "0"; }
    if let Some(v) = get("perf_overlay") { rt.perf_overlay = v != "0"; }
    if let Some(v) = get("title_memory_mode") { rt.title_memory_mode = v; }
    if let Some(v) = get("pipeline_hold") { rt.pipeline_hold = v; }
    if let Some(v) = get("compile_async") { rt.compile_async = v != "0"; }
    if let Some(v) = get("pipeline_wait_ms") { rt.pipeline_wait_ms = v; }
    if let Some(v) = get("drawn_pipeline_limit") { rt.drawn_pipeline_limit = v; }
    if let Some(v) = get("stream_budget_mb") { rt.stream_budget_mb = v; }
    if let Some(v) = get("kept_mips_mb") { rt.kept_mips_mb = v; }
    if let Some(v) = get("rt_positions_mb") { rt.rt_positions_mb = v; }
    if let Some(v) = get("texture_workers") { rt.texture_workers = v; }
    if let Some(v) = get("cold_skip") { rt.cold_skip = v != "0"; }
    if let Some(v) = get("cull_first") { rt.cull_first = v != "0"; }
    if let Some(v) = get("join_edges") { rt.join_edges = v != "0"; }
    if let Some(v) = get("loop_exit") { rt.loop_exit = v != "0"; }
    if let Some(v) = get("keep_game_taa") { rt.keep_game_taa = v == "1"; }
}

fn save_launcher_ini(path: &Path, rt: &RuntimeConfig) -> std::io::Result<()> {
    let mut doc = IniDoc::parse("; larp-launcher configuration\n[paths]\n[runtime]\n");
    doc.set("larp_exe", &rt.larp_exe, "paths");
    doc.set("title_exe", &rt.title_exe, "paths");
    doc.set("data_dir", &rt.data_dir, "paths");
    doc.set("cache_dir", &rt.cache_dir, "paths");
    doc.set("fsr_path", &rt.fsr_path, "paths");
    doc.set("dlss_path", &rt.dlss_path, "paths");
    doc.set("shader_replace", &rt.shader_replace, "paths");
    doc.set("log_enabled", if rt.log_enabled { "1" } else { "0" }, "paths");
    doc.set("log_file", &rt.log_file, "paths");
    doc.set("walkthrough_done", if rt.walkthrough_done { "1" } else { "0" }, "paths");

    doc.set("frame_rate", &rt.frame_rate, "runtime");
    doc.set("even_pacing", if rt.even_pacing { "1" } else { "0" }, "runtime");
    doc.set("perf_overlay", if rt.perf_overlay { "1" } else { "0" }, "runtime");
    doc.set("title_memory_mode", &rt.title_memory_mode, "runtime");
    doc.set("pipeline_hold", &rt.pipeline_hold, "runtime");
    doc.set("compile_async", if rt.compile_async { "1" } else { "0" }, "runtime");
    doc.set("pipeline_wait_ms", &rt.pipeline_wait_ms, "runtime");
    doc.set("drawn_pipeline_limit", &rt.drawn_pipeline_limit, "runtime");
    doc.set("stream_budget_mb", &rt.stream_budget_mb, "runtime");
    doc.set("kept_mips_mb", &rt.kept_mips_mb, "runtime");
    doc.set("rt_positions_mb", &rt.rt_positions_mb, "runtime");
    doc.set("texture_workers", &rt.texture_workers, "runtime");
    doc.set("cold_skip", if rt.cold_skip { "1" } else { "0" }, "runtime");
    doc.set("cull_first", if rt.cull_first { "1" } else { "0" }, "runtime");
    doc.set("join_edges", if rt.join_edges { "1" } else { "0" }, "runtime");
    doc.set("loop_exit", if rt.loop_exit { "1" } else { "0" }, "runtime");
    doc.set("keep_game_taa", if rt.keep_game_taa { "1" } else { "0" }, "runtime");
    doc.save(path)
}

// ---- Custom Xbox UI Primitives ----

fn draw_xbox_mark(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let r = size * 0.48;
    p.circle_filled(c, r, XBOX_GREEN);
    p.circle_stroke(c, r, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 45)));
    let d = r * 0.44;
    let s = Stroke::new((size * 0.085).max(1.8_f32), Color32::WHITE);
    p.line_segment([c + Vec2::new(-d, -d), c + Vec2::new(d, d)], s);
    p.line_segment([c + Vec2::new(-d, d), c + Vec2::new(d, -d)], s);
}

fn sidebar_item(ui: &mut egui::Ui, active: bool, title: &str, badge_text: Option<&str>) -> bool {
    let width = ui.available_width();
    let height = 38.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::click());
    let hovered = resp.hovered();

    let fill = if active {
        BG_ELEVATED
    } else if hovered {
        BG_SURFACE
    } else {
        Color32::TRANSPARENT
    };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), fill);
    if active {
        let bar = Rect::from_min_size(
            Pos2::new(rect.left() + 2.0, rect.top() + 8.0),
            Vec2::new(3.5, rect.height() - 16.0),
        );
        p.rect_filled(bar, CornerRadius::same(2), XBOX_GREEN_ACCENT);
    }

    let text_color = if active {
        TEXT_PRIMARY
    } else if hovered {
        Color32::from_rgb(220, 226, 232)
    } else {
        TEXT_SECONDARY
    };
    p.text(
        Pos2::new(rect.left() + 16.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(13.5),
        text_color,
    );

    if let Some(b) = badge_text {
        p.text(
            Pos2::new(rect.right() - 12.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            b,
            egui::FontId::proportional(11.0),
            if active { XBOX_GREEN_ACCENT } else { TEXT_MUTED },
        );
    }

    resp.clicked()
}

fn impact_meter(ui: &mut egui::Ui, label: &str, level: u8, active_color: Color32) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [78.0, 16.0],
            egui::Label::new(RichText::new(label).size(11.5).color(TEXT_MUTED)),
        );
        let seg_w = 42.0;
        let seg_h = 6.0;
        let gap = 5.0;
        let total = seg_w * 3.0 + gap * 2.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(total, 14.0), egui::Sense::hover());
        let p = ui.painter();
        let y = rect.center().y - seg_h * 0.5;
        for i in 0..3u8 {
            let x = rect.left() + (i as f32) * (seg_w + gap);
            let r = Rect::from_min_size(Pos2::new(x, y), Vec2::new(seg_w, seg_h));
            let c = if i < level { active_color } else { Color32::from_rgb(44, 50, 58) };
            p.rect_filled(r, CornerRadius::same(3), c);
        }
        let word = match level {
            0 => "None",
            1 => "Low",
            2 => "Med",
            _ => "High",
        };
        ui.label(RichText::new(word).size(11.0).color(if level > 0 { TEXT_SECONDARY } else { TEXT_MUTED }));
    });
}

fn path_field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String, pick_file: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_sized(
            [140.0, 28.0],
            egui::Label::new(RichText::new(label).size(13.0).color(TEXT_SECONDARY)),
        );
        let edit = ui.add_sized(
            [ui.available_width() - 94.0, 28.0],
            egui::TextEdit::singleline(value)
                .hint_text(hint)
                .margin(egui::Margin::symmetric(8, 5)),
        );
        if edit.changed() {
            changed = true;
        }
        if ui
            .add_sized(
                [84.0, 28.0],
                egui::Button::new(RichText::new("Browse").size(12.5).color(TEXT_PRIMARY))
                    .fill(BG_ELEVATED)
                    .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                    .corner_radius(CornerRadius::same(5)),
            )
            .clicked()
        {
            let picked = if pick_file {
                rfd::FileDialog::new().add_filter("Executable", &["exe"]).pick_file()
            } else {
                rfd::FileDialog::new().pick_folder()
            };
            if let Some(path) = picked {
                *value = path.display().to_string();
                changed = true;
            }
        }
    });
    changed
}

fn setting_row_f10(
    ui: &mut egui::Ui,
    s: &Setting,
    values: &mut BTreeMap<String, String>,
    inspector: &mut InspectorInfo,
) {
    let g = guide_for(s.key);
    let current = values
        .entry(s.key.to_owned())
        .or_insert_with(|| "default".to_owned());
    let modified = current.as_str() != "default";
    let selected = inspector.title == s.label;

    let frame = egui::Frame::new()
        .fill(if selected { BG_ELEVATED } else { BG_SURFACE })
        .stroke(Stroke::new(
            1.0_f32,
            if selected { BORDER_STRONG } else { Color32::TRANSPARENT },
        ))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                // Subtle modified indicator dot
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 18.0), egui::Sense::hover());
                if modified {
                    ui.painter().circle_filled(dot_rect.center(), 3.0, XBOX_GREEN_ACCENT);
                }
                ui.label(
                    RichText::new(s.label)
                        .size(13.5)
                        .color(if modified { TEXT_PRIMARY } else { Color32::from_rgb(220, 226, 232) }),
                );
                if g.fps_impact >= 3 {
                    ui.label(
                        RichText::new("HIGH FPS")
                            .size(10.0)
                            .strong()
                            .color(XBOX_GREEN_ACCENT),
                    );
                } else if g.vram_impact >= 3 {
                    ui.label(RichText::new("VRAM").size(10.0).strong().color(WARN_AMBER));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt(s.key)
                        .width(150.0)
                        .selected_text(current.as_str())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(current, "default".to_owned(), "default");
                            for c in s.choices {
                                ui.selectable_value(current, c.text.to_owned(), c.text);
                            }
                        });
                });
            });
        });

    if frame.response.hovered() || frame.response.clicked() {
        *inspector = InspectorInfo {
            category: if s.page == Page::Picture {
                "DISPLAY & PICTURE (F10)".to_owned()
            } else {
                g.group.title().to_ascii_uppercase()
            },
            title: s.label.to_owned(),
            subtitle: s.env.unwrap_or(s.key).to_owned(),
            when: Some(s.when),
            fps_impact: g.fps_impact,
            vram_impact: g.vram_impact,
            ram_impact: g.ram_impact,
            about: s.about.to_owned(),
            tip: g.tip.to_owned(),
        };
    }
}

fn runtime_row(
    ui: &mut egui::Ui,
    title: &str,
    env_name: &str,
    impact: Impact,
    about: &str,
    tip: &str,
    inspector: &mut InspectorInfo,
    control: impl FnOnce(&mut egui::Ui),
) {
    let selected = inspector.title == title;
    let frame = egui::Frame::new()
        .fill(if selected { BG_ELEVATED } else { BG_SURFACE })
        .stroke(Stroke::new(
            1.0_f32,
            if selected { BORDER_STRONG } else { Color32::TRANSPARENT },
        ))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(13.5).color(TEXT_PRIMARY));
                ui.label(
                    RichText::new(impact.label())
                        .size(10.0)
                        .strong()
                        .color(impact.color()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
            });
        });

    if frame.response.hovered() || frame.response.clicked() {
        let (fps, vram, ram) = match impact {
            Impact::BigFps => (3, 0, 0),
            Impact::MediumFps | Impact::Smoothness => (2, 0, 0),
            Impact::Vram => (1, 3, 0),
            Impact::Ram => (0, 0, 3),
            _ => (0, 0, 0),
        };
        *inspector = InspectorInfo {
            category: "ENGINE RUNTIME SWITCH".to_owned(),
            title: title.to_owned(),
            subtitle: env_name.to_owned(),
            when: Some(When::Start("applied when launching larp.exe")),
            fps_impact: fps,
            vram_impact: vram,
            ram_impact: ram,
            about: about.to_owned(),
            tip: tip.to_owned(),
        };
    }
}

impl eframe::App for LauncherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_child();

        // ---- Left Xbox Navigation Sidebar ----
        egui::SidePanel::left("xbox_sidebar")
            .resizable(false)
            .exact_width(220.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(12, 16)),
            )
            .show(ctx, |ui| {
                // Brand mark
                ui.horizontal(|ui| {
                    draw_xbox_mark(ui, 30.0);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("LARP").size(16.0).strong().color(TEXT_PRIMARY));
                        ui.label(RichText::new("Series X|S Layer").size(11.0).color(TEXT_MUTED));
                    });
                });

                ui.add_space(20.0);
                ui.label(RichText::new("DASHBOARD").size(10.5).strong().color(TEXT_MUTED));
                ui.add_space(6.0);

                if sidebar_item(ui, self.page == NavPage::Home, "Home", None) {
                    self.page = NavPage::Home;
                }
                ui.add_space(2.0);
                if sidebar_item(ui, self.page == NavPage::Performance, "Performance", Some("Engine")) {
                    self.page = NavPage::Performance;
                }
                ui.add_space(2.0);
                if sidebar_item(ui, self.page == NavPage::Display, "Display & Upscaling", Some("F10")) {
                    self.page = NavPage::Display;
                }
                ui.add_space(2.0);
                let mod_n = self.modified_count();
                let gfx_badge = if mod_n > 0 { Some(format!("{mod_n}")) } else { None };
                if sidebar_item(ui, self.page == NavPage::Graphics, "Graphics & RT", gfx_badge.as_deref()) {
                    self.page = NavPage::Graphics;
                }
                ui.add_space(2.0);
                let paths_badge = if self.paths_ready() { Some("OK") } else { Some("!") };
                if sidebar_item(ui, self.page == NavPage::Paths, "Paths & Files", paths_badge) {
                    self.page = NavPage::Paths;
                }

                // Bottom pinned action dock
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(2.0);
                    let running = self.child.is_some();
                    if running {
                        if ui
                            .add_sized(
                                [ui.available_width(), 40.0],
                                egui::Button::new(RichText::new("STOP SESSION").strong().size(13.5).color(Color32::WHITE))
                                    .fill(ERR_RED)
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                            && let Some(mut c) = self.child.take()
                        {
                            let _ = c.kill();
                            self.status = "Stopped".to_owned();
                            self.status_error = false;
                        }
                    } else if ui
                        .add_sized(
                            [ui.available_width(), 40.0],
                            egui::Button::new(RichText::new("PLAY").strong().size(14.5).color(Color32::WHITE))
                                .fill(XBOX_GREEN)
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        self.launch();
                    }

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let half = (ui.available_width() - 6.0) * 0.5;
                        if ui
                            .add_sized(
                                [half, 30.0],
                                egui::Button::new(RichText::new("Save").size(12.5).color(TEXT_PRIMARY))
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(5)),
                            )
                            .clicked()
                        {
                            match self.save_all() {
                                Ok(()) => {
                                    self.status = "Saved".to_owned();
                                    self.status_error = false;
                                }
                                Err(e) => {
                                    self.status = e;
                                    self.status_error = true;
                                }
                            }
                        }
                        if ui
                            .add_sized(
                                [half, 30.0],
                                egui::Button::new(RichText::new("Setup Guide").size(12.5).color(TEXT_SECONDARY))
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(5)),
                            )
                            .clicked()
                        {
                            self.walkthrough_step = 0;
                            self.show_walkthrough = true;
                        }
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    // Live compact status pill
                    ui.horizontal(|ui| {
                        let dot_color = if self.status_error {
                            ERR_RED
                        } else if self.child.is_some() {
                            XBOX_GREEN_ACCENT
                        } else if self.paths_ready() {
                            XBOX_GREEN_ACCENT
                        } else {
                            WARN_AMBER
                        };
                        let (r, _) = ui.allocate_exact_size(Vec2::new(8.0, 14.0), egui::Sense::hover());
                        ui.painter().circle_filled(r.center(), 3.5, dot_color);
                        ui.label(
                            RichText::new(&self.status)
                                .size(11.5)
                                .color(if self.status_error { ERR_RED } else { TEXT_SECONDARY }),
                        );
                    });
                });
            });

        // ---- Right Setting Inspector (shown on Settings pages only) ----
        if matches!(self.page, NavPage::Performance | NavPage::Display | NavPage::Graphics) {
            egui::SidePanel::right("setting_inspector")
                .resizable(false)
                .exact_width(305.0)
                .frame(
                    egui::Frame::new()
                        .fill(BG_SIDEBAR)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .inner_margin(egui::Margin::same(18)),
                )
                .show(ctx, |ui| {
                    self.ui_inspector(ui);
                });
        }

        // ---- Main Canvas ----
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(egui::Margin::symmetric(24, 20)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    match self.page {
                        NavPage::Home => self.ui_home(ui, ctx),
                        NavPage::Performance => self.ui_performance(ui),
                        NavPage::Display => self.ui_display(ui),
                        NavPage::Graphics => self.ui_graphics(ui),
                        NavPage::Paths => self.ui_paths(ui, ctx),
                    }
                    ui.add_space(20.0);
                });
            });

        // ---- First-Time Setup OOBE Modal ----
        if self.show_walkthrough {
            self.ui_walkthrough(ctx);
        }

        if self.child.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }
}

impl LauncherApp {
    fn ui_inspector(&self, ui: &mut egui::Ui) {
        let info = &self.inspector;
        ui.label(RichText::new(&info.category).size(10.5).strong().color(XBOX_GREEN_ACCENT));
        ui.add_space(6.0);
        ui.label(RichText::new(&info.title).size(18.0).strong().color(TEXT_PRIMARY));
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&info.subtitle).size(11.5).monospace().color(TEXT_MUTED));
            if let Some(when) = info.when {
                let (txt, col) = match when {
                    When::Now => ("Live", XBOX_GREEN_ACCENT),
                    When::Reset => ("Frame Reset", Color32::from_rgb(100, 180, 240)),
                    When::Start(_) => ("Restart", WARN_AMBER),
                };
                ui.label(RichText::new(format!("• {txt}")).size(11.5).color(col));
            }
        });

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(14.0);

        ui.label(RichText::new("PERFORMANCE IMPACT").size(10.5).strong().color(TEXT_MUTED));
        ui.add_space(8.0);
        impact_meter(ui, "FPS Impact", info.fps_impact, XBOX_GREEN_ACCENT);
        ui.add_space(4.0);
        impact_meter(ui, "VRAM Cost", info.vram_impact, WARN_AMBER);
        ui.add_space(4.0);
        impact_meter(ui, "RAM Cost", info.ram_impact, Color32::from_rgb(168, 120, 235));

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(14.0);

        ui.label(RichText::new("DESCRIPTION").size(10.5).strong().color(TEXT_MUTED));
        ui.add_space(6.0);
        ui.label(RichText::new(&info.about).size(13.0).color(TEXT_SECONDARY));

        ui.add_space(16.0);
        egui::Frame::new()
            .fill(BG_SELECTED)
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(32, 92, 46)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.label(RichText::new("RECOMMENDATION").size(10.5).strong().color(XBOX_GREEN_ACCENT));
                ui.add_space(4.0);
                ui.label(RichText::new(&info.tip).size(12.5).color(TEXT_PRIMARY));
            });
    }

    fn ui_home(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // ---- Xbox Hero Banner ----
        let banner_h = 164.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), banner_h), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(10), BG_SURFACE);
        // Subtle atmospheric Xbox-green corner glow (clean, restrained)
        p.circle_filled(
            Pos2::new(rect.right() - 70.0, rect.top() + 30.0),
            125.0,
            Color32::from_rgba_unmultiplied(16, 124, 16, 38),
        );
        p.circle_filled(
            Pos2::new(rect.right() - 40.0, rect.top() + 20.0),
            65.0,
            Color32::from_rgba_unmultiplied(46, 204, 88, 22),
        );
        p.rect_stroke(rect, CornerRadius::same(10), Stroke::new(1.0_f32, BORDER_SUBTLE), egui::StrokeKind::Inside);

        let inner = rect.shrink2(Vec2::new(24.0, 20.0));
        let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        child_ui.vertical(|ui| {
            let preset_label = self
                .selected_preset
                .map(Preset::name)
                .unwrap_or("Custom Configuration");
            ui.label(
                RichText::new(format!("ACTIVE PROFILE  •  {}", preset_label.to_ascii_uppercase()))
                    .size(11.0)
                    .strong()
                    .color(XBOX_GREEN_ACCENT),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("Ready to Launch")
                    .size(26.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(4.0);
            let sub = if self.paths_ready() {
                format!(
                    "{} of {} F10 graphics options customized  •  Frame cap: {} FPS  •  Even Pacing: {}",
                    self.modified_count(),
                    SETTINGS.len(),
                    if self.rt.frame_rate.is_empty() { "Default" } else { &self.rt.frame_rate },
                    if self.rt.even_pacing { "On" } else { "Off" }
                )
            } else {
                "Set your larp.exe and title executable in Paths & Files (or run the Setup Guide) to launch.".to_owned()
            };
            ui.label(RichText::new(sub).size(13.0).color(TEXT_SECONDARY));
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if ui
                    .add_sized(
                        [136.0, 36.0],
                        egui::Button::new(RichText::new("PLAY NOW").strong().size(13.5).color(Color32::WHITE))
                            .fill(XBOX_GREEN)
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    self.launch();
                }
                ui.add_space(6.0);
                if ui
                    .add_sized(
                        [150.0, 36.0],
                        egui::Button::new(RichText::new("Copy PowerShell").size(12.5).color(TEXT_PRIMARY))
                            .fill(BG_ELEVATED)
                            .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    ctx.copy_text(self.rt.powershell_command());
                    self.status = "PowerShell command copied".to_owned();
                    self.status_error = false;
                }
                if !self.paths_ready() {
                    ui.add_space(6.0);
                    if ui
                        .add_sized(
                            [130.0, 36.0],
                            egui::Button::new(RichText::new("Configure Paths").size(12.5).color(WARN_AMBER))
                                .fill(BG_ELEVATED)
                                .stroke(Stroke::new(1.0_f32, WARN_AMBER))
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        self.page = NavPage::Paths;
                    }
                }
            });
        });

        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Performance Presets").size(17.0).strong().color(TEXT_PRIMARY));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Reset F10 to Default").size(12.0).color(TEXT_SECONDARY))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(5)),
                    )
                    .clicked()
                {
                    for s in SETTINGS {
                        self.values.insert(s.key.to_owned(), "default".to_owned());
                    }
                    self.selected_preset = None;
                    self.status = "All F10 settings reset to default".to_owned();
                    self.status_error = false;
                }
            });
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new("One click tunes FSR, frame pacing, RAM caps, and all F10 graphics settings for your hardware.")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(12.0);

        ui.columns(2, |cols| {
            for (idx, preset) in Preset::ALL.iter().enumerate() {
                let col = &mut cols[idx % 2];
                let active = self.selected_preset == Some(*preset);
                let (fps_r, vis_r, vram_r) = preset.ratings();
                egui::Frame::new()
                    .fill(if active { BG_SELECTED } else { BG_SURFACE })
                    .stroke(Stroke::new(
                        if active { 1.5_f32 } else { 1.0_f32 },
                        if active { XBOX_GREEN_ACCENT } else { BORDER_SUBTLE },
                    ))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(16))
                    .show(col, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(preset.name()).size(14.5).strong().color(TEXT_PRIMARY));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let btn = egui::Button::new(
                                    RichText::new(if active { "Active" } else { "Apply" })
                                        .size(12.0)
                                        .strong()
                                        .color(if active { Color32::WHITE } else { TEXT_PRIMARY }),
                                )
                                .fill(if active { XBOX_GREEN } else { BG_ELEVATED })
                                .corner_radius(CornerRadius::same(5));
                                if ui.add(btn).clicked() {
                                    preset.apply(&mut self.rt, &mut self.values);
                                    self.selected_preset = Some(*preset);
                                    self.status = format!("Applied {}", preset.name());
                                    self.status_error = false;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        ui.label(RichText::new(preset.summary()).size(12.0).color(TEXT_SECONDARY));
                        ui.add_space(10.0);
                        impact_meter(ui, "FPS", fps_r, XBOX_GREEN_ACCENT);
                        impact_meter(ui, "Visuals", vis_r, Color32::from_rgb(96, 175, 245));
                        impact_meter(ui, "VRAM Use", vram_r, WARN_AMBER);
                    });
                col.add_space(12.0);
            }
        });
    }

    fn ui_performance(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Performance & Engine").size(20.0).strong().color(TEXT_PRIMARY));
        ui.label(
            RichText::new("Hover any setting to inspect its exact FPS, RAM, and VRAM impact on the right.")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(14.0);

        runtime_row(
            ui,
            "Frame Rate Cap",
            "LARP_FRAME_RATE",
            Impact::Smoothness,
            "Overrides the console's 30 FPS cap.",
            "Set 60 for smooth PC gameplay, 40 for balanced frametimes, or 0 for uncapped.",
            &mut self.inspector,
            |ui| {
                egui::ComboBox::from_id_salt("rt_fps")
                    .width(145.0)
                    .selected_text(if self.rt.frame_rate.is_empty() { "default" } else { &self.rt.frame_rate })
                    .show_ui(ui, |ui| {
                        for (val, lbl) in [("", "default"), ("30", "30"), ("40", "40"), ("60", "60"), ("0", "0 (uncapped)")] {
                            ui.selectable_value(&mut self.rt.frame_rate, val.to_owned(), lbl);
                        }
                    });
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Even Frame Pacing",
            "LARP_EVEN_PACING",
            Impact::Smoothness,
            "Smooths frame delivery intervals to eliminate micro-jitter and improve 1% lows.",
            "Keep Enabled for noticeably smoother motion even at 40-55 FPS.",
            &mut self.inspector,
            |ui| { ui.checkbox(&mut self.rt.even_pacing, ""); },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Performance Overlay (F9)",
            "LARP_PERF_OVERLAY",
            Impact::Utility,
            "Displays live FPS, frametime graph, CPU/GPU/VRAM bottleneck 'Limit', RAM, VRAM, and pipelines.",
            "Press F9 anytime in-game to show or hide it.",
            &mut self.inspector,
            |ui| { ui.checkbox(&mut self.rt.perf_overlay, ""); },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Title Memory Reporting",
            "LARP_TITLE_MEMORY",
            Impact::Ram,
            "Controls whether the title sees only its own memory ('title') or the whole host process ('process').",
            "Use 'title' so driver & layer overhead doesn't trigger false low-memory LOD drops.",
            &mut self.inspector,
            |ui| {
                egui::ComboBox::from_id_salt("rt_title_mem")
                    .width(145.0)
                    .selected_text(&self.rt.title_memory_mode)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.rt.title_memory_mode, "title".to_owned(), "title");
                        ui.selectable_value(&mut self.rt.title_memory_mode, "process".to_owned(), "process");
                    });
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Startup Pipeline Hold",
            "LARP_PIPELINE_HOLD",
            Impact::Smoothness,
            "Pre-warms shaders at startup so gameplay runs without shader compilation freezes.",
            "'all' gives the smoothest gameplay; 'drawn' boots faster.",
            &mut self.inspector,
            |ui| {
                egui::ComboBox::from_id_salt("rt_hold")
                    .width(145.0)
                    .selected_text(&self.rt.pipeline_hold)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.rt.pipeline_hold, "all".to_owned(), "all");
                        ui.selectable_value(&mut self.rt.pipeline_hold, "drawn".to_owned(), "drawn");
                        ui.selectable_value(&mut self.rt.pipeline_hold, "off".to_owned(), "off");
                    });
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Async Pipeline Compile",
            "LARP_COMPILE_ASYNC / WAIT_MS",
            Impact::Smoothness,
            "Compiles unseen shaders in the background instead of stalling the render thread.",
            "4 ms wait prevents 1-frame pop-in while keeping frametimes smooth; 1 ms minimizes stutter.",
            &mut self.inspector,
            |ui| {
                if self.rt.compile_async {
                    egui::ComboBox::from_id_salt("rt_wait_ms")
                        .width(86.0)
                        .selected_text(format!("{} ms", self.rt.pipeline_wait_ms))
                        .show_ui(ui, |ui| {
                            for ms in ["0", "1", "2", "4", "8"] {
                                ui.selectable_value(&mut self.rt.pipeline_wait_ms, ms.to_owned(), format!("{ms} ms"));
                            }
                        });
                }
                ui.checkbox(&mut self.rt.compile_async, "Async");
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Resident Pipeline Cap",
            "LARP_DRAWN_PIPELINE_LIMIT",
            Impact::Ram,
            "Caps how many previously-used graphics pipelines stay resident in host RAM during warmup.",
            "5120 is balanced for 32 GB PCs; 3072 saves extra RAM on 16 GB systems.",
            &mut self.inspector,
            |ui| {
                egui::ComboBox::from_id_salt("rt_pso_cap")
                    .width(145.0)
                    .selected_text(if self.rt.drawn_pipeline_limit.is_empty() { "5120" } else { &self.rt.drawn_pipeline_limit })
                    .show_ui(ui, |ui| {
                        for (val, lbl) in [("3072", "3072 (Low RAM)"), ("5120", "5120 (Balanced)"), ("8192", "8192 (High RAM)"), ("", "default")] {
                            ui.selectable_value(&mut self.rt.drawn_pipeline_limit, val.to_owned(), lbl);
                        }
                    });
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Stream Pool VRAM Budget",
            "--stream-budget (MB)",
            Impact::Vram,
            "Lowers the title's streaming VRAM pool while protecting vehicles, buildings, and geometry at >= 85%.",
            "Leave blank on 16 GB+ GPUs. Set 3072-4096 on 8-12 GB cards to prevent VRAM spill.",
            &mut self.inspector,
            |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.rt.stream_budget_mb).desired_width(110.0).hint_text("auto / full"));
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "Unused Mip Cache Cap",
            "LARP_KEPT_MIPS_MB",
            Impact::Vram,
            "Caps how much VRAM holds recently-evicted textures for instant re-use.",
            "Leave blank for automatic DXGI budget scaling.",
            &mut self.inspector,
            |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.rt.kept_mips_mb).desired_width(110.0).hint_text("auto"));
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "CPU & RDNA Shader Optimizations",
            "COLD_SKIP / CULL_FIRST / JOIN_EDGES / LOOP_EXIT",
            Impact::BigFps,
            "Enables O(1) cold-page skipping, occlusion cull-first sync, and AMD RDNA CFG/loop lowering.",
            "Keep all 4 enabled for maximum FPS (+2-4 FPS on RDNA) and lowest CPU prep time.",
            &mut self.inspector,
            |ui| {
                ui.checkbox(&mut self.rt.loop_exit, "Loop");
                ui.checkbox(&mut self.rt.join_edges, "Edges");
                ui.checkbox(&mut self.rt.cull_first, "Cull");
                ui.checkbox(&mut self.rt.cold_skip, "ColdSkip");
            },
        );
        ui.add_space(5.0);

        runtime_row(
            ui,
            "RT Pool / Detile Workers / Game TAA",
            "LARP_RT_POSITIONS_MB / TEXTURE_WORKERS / KEEP_GAME_TAA",
            Impact::Utility,
            "Advanced overrides for RT triangle pool size (default 512 MB), detile worker threads, and title TAA.",
            "Leave blank & unchecked unless troubleshooting.",
            &mut self.inspector,
            |ui| {
                ui.checkbox(&mut self.rt.keep_game_taa, "TAA");
                ui.add(egui::TextEdit::singleline(&mut self.rt.texture_workers).desired_width(58.0).hint_text("thr"));
                ui.add(egui::TextEdit::singleline(&mut self.rt.rt_positions_mb).desired_width(64.0).hint_text("512"));
            },
        );
    }

    fn ui_display(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Display & Upscaling").size(20.0).strong().color(TEXT_PRIMARY));
        ui.label(
            RichText::new("Core F10 picture settings — biggest levers for FPS, sharpness, and input latency.")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(14.0);

        for s in SETTINGS.iter().filter(|s| s.page == Page::Picture) {
            setting_row_f10(ui, s, &mut self.values, &mut self.inspector);
            ui.add_space(4.0);
        }
    }

    fn ui_graphics(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Graphics, Ray Tracing & LOD").size(20.0).strong().color(TEXT_PRIMARY));
        ui.add_space(8.0);

        // Clean category pill bar + search
        ui.horizontal_wrapped(|ui| {
            let all_active = self.active_group.is_none();
            if ui
                .add(
                    egui::Button::new(RichText::new("All").size(12.0).color(if all_active { Color32::WHITE } else { TEXT_SECONDARY }))
                        .fill(if all_active { XBOX_GREEN } else { BG_SURFACE })
                        .corner_radius(CornerRadius::same(14)),
                )
                .clicked()
            {
                self.active_group = None;
            }
            for g in Group::ALL {
                let active = self.active_group == Some(g);
                let short = match g {
                    Group::RayTracing => "Ray Tracing",
                    Group::Water => "Water",
                    Group::ShadowsLighting => "Shadows & Lighting",
                    Group::LodPopIn => "LOD & Pop-In",
                    Group::TexturesModels => "Textures & Models",
                    Group::EngineMisc => "Engine",
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(short).size(12.0).color(if active { Color32::WHITE } else { TEXT_SECONDARY }))
                            .fill(if active { XBOX_GREEN } else { BG_SURFACE })
                            .corner_radius(CornerRadius::same(14)),
                    )
                    .clicked()
                {
                    self.active_group = Some(g);
                }
            }
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(280.0)
                    .hint_text("Search 80+ F10 settings (e.g. reflection, water, lod)..."),
            );
            if !self.search.is_empty() && ui.button("Clear").clicked() {
                self.search.clear();
            }
            ui.checkbox(&mut self.only_modified, "Modified only");
        });
        ui.add_space(12.0);

        let q = self.search.trim().to_ascii_lowercase();
        let mut shown = 0usize;
        for s in SETTINGS.iter().filter(|s| s.page == Page::Untested) {
            let g = guide_for(s.key);
            if q.is_empty()
                && let Some(filter_group) = self.active_group
                && g.group != filter_group
            {
                continue;
            }
            if self.only_modified
                && self.values.get(s.key).map(String::as_str).unwrap_or("default") == "default"
            {
                continue;
            }
            if !q.is_empty()
                && !s.key.to_ascii_lowercase().contains(&q)
                && !s.label.to_ascii_lowercase().contains(&q)
                && !s.about.to_ascii_lowercase().contains(&q)
                && !g.tip.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            setting_row_f10(ui, s, &mut self.values, &mut self.inspector);
            ui.add_space(4.0);
            shown += 1;
        }
        if shown == 0 {
            ui.add_space(20.0);
            ui.label(RichText::new("No settings match the current filter.").color(TEXT_MUTED));
        }
    }

    fn ui_paths(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.label(RichText::new("Paths & Files").size(20.0).strong().color(TEXT_PRIMARY));
        ui.label(
            RichText::new("Configure your executable, saves/settings folder, shader cache, and optional upscaler DLLs.")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(16.0);

        egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.label(RichText::new("REQUIRED").size(10.5).strong().color(XBOX_GREEN_ACCENT));
                ui.add_space(8.0);
                path_field(ui, "larp.exe", "Path to larp.exe", &mut self.rt.larp_exe, true);
                ui.add_space(8.0);
                path_field(ui, "Title Executable", "Path to title .exe", &mut self.rt.title_exe, true);
            });

        ui.add_space(12.0);
        egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.label(RichText::new("DATA, CACHE & UPSCALERS").size(10.5).strong().color(TEXT_MUTED));
                ui.add_space(8.0);
                if path_field(ui, "Data Directory", "LARP_DATA_DIR (settings.ini & saves)", &mut self.rt.data_dir, false) {
                    self.reload_settings_ini();
                }
                ui.add_space(8.0);
                path_field(ui, "Cache Directory", "LARP_CACHE_DIR (shader & dstorage cache)", &mut self.rt.cache_dir, false);
                ui.add_space(8.0);
                path_field(ui, "FSR DLL Folder", "LARP_FSR_PATH (AMD FidelityFX)", &mut self.rt.fsr_path, false);
                ui.add_space(8.0);
                path_field(ui, "DLSS DLL Folder", "LARP_DLSS_PATH (NVIDIA DLSS)", &mut self.rt.dlss_path, false);
                ui.add_space(8.0);
                path_field(ui, "Shader Replace", "LARP_SHADER_REPLACE (optional .dxil folder)", &mut self.rt.shader_replace, false);
            });

        ui.add_space(12.0);
        egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.label(RichText::new("DIAGNOSTICS & TOOLS").size(10.5).strong().color(TEXT_MUTED));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.rt.log_enabled, "Write session log to:");
                    ui.add_enabled(
                        self.rt.log_enabled,
                        egui::TextEdit::singleline(&mut self.rt.log_file)
                            .desired_width(280.0)
                            .hint_text("play.log"),
                    );
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Reload settings.ini").clicked() {
                        self.reload_settings_ini();
                    }
                    if ui.button("Copy PowerShell Command").clicked() {
                        ctx.copy_text(self.rt.powershell_command());
                        self.status = "PowerShell command copied".to_owned();
                        self.status_error = false;
                    }
                    if let Some(p) = &self.settings_path {
                        ui.label(RichText::new(format!("Active: {}", p.display())).size(11.5).color(TEXT_MUTED));
                    }
                });
            });
    }

    fn ui_walkthrough(&mut self, ctx: &egui::Context) {
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("oobe_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(8, 10, 12, 195),
                );
            });

        egui::Window::new("oobe_wizard")
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(720.0, 510.0))
            .frame(
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(26)),
            )
            .show(ctx, |ui| {
                // Top 3px Xbox Green signature accent bar
                let top_rect = Rect::from_min_size(
                    Pos2::new(ui.max_rect().left() - 26.0, ui.max_rect().top() - 26.0),
                    Vec2::new(720.0, 3.0),
                );
                ui.painter().rect_filled(top_rect, CornerRadius::ZERO, XBOX_GREEN_ACCENT);

                // Header
                ui.horizontal(|ui| {
                    draw_xbox_mark(ui, 32.0);
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Welcome to LARP").size(20.0).strong().color(TEXT_PRIMARY));
                        ui.label(
                            RichText::new(format!("Guided Setup  •  Step {} of 4", self.walkthrough_step + 1))
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Skip").size(12.0).color(TEXT_MUTED))
                                    .fill(Color32::TRANSPARENT),
                            )
                            .clicked()
                        {
                            self.rt.walkthrough_done = true;
                            self.show_walkthrough = false;
                            let _ = save_launcher_ini(&self.launcher_ini, &self.rt);
                        }
                    });
                });

                ui.add_space(18.0);

                // Step content
                egui::ScrollArea::vertical().max_height(335.0).show(ui, |ui| {
                    match self.walkthrough_step {
                        0 => {
                            ui.label(RichText::new("1. Select Your Game Executable").size(16.0).strong().color(TEXT_PRIMARY));
                            ui.label(
                                RichText::new("Data and shader cache folders are configured automatically beside the launcher. Just pick your title .exe below.")
                                    .size(12.5)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.add_space(14.0);
                            path_field(ui, "Title Executable", "Browse for your title .exe", &mut self.rt.title_exe, true);
                            ui.add_space(10.0);

                            let larp_found = Path::new(self.rt.larp_exe.trim()).is_file();
                            if !larp_found {
                                path_field(ui, "larp.exe", "Browse for larp.exe", &mut self.rt.larp_exe, true);
                                ui.add_space(10.0);
                            }

                            egui::Frame::new()
                                .fill(BG_SURFACE)
                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| {
                                    ui.label(RichText::new("AUTO-DETECTED").size(10.0).strong().color(XBOX_GREEN_ACCENT));
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "larp.exe: {}  •  Data: {}  •  Cache: {}",
                                            if larp_found { "Found" } else { "Not found" },
                                            if self.rt.data_dir.is_empty() { "Default" } else { "Auto" },
                                            if self.rt.cache_dir.is_empty() { "Default" } else { "Auto" },
                                        ))
                                        .size(12.0)
                                        .color(TEXT_SECONDARY),
                                    );
                                    let fsr_ok = !self.rt.fsr_path.is_empty();
                                    let dlss_ok = !self.rt.dlss_path.is_empty();
                                    ui.label(
                                        RichText::new(format!(
                                            "Optional upscalers: FSR {}  •  DLSS {}",
                                            if fsr_ok { "Detected" } else { "Not set (optional)" },
                                            if dlss_ok { "Detected" } else { "Not set (optional)" },
                                        ))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    );
                                });

                            ui.add_space(10.0);
                            ui.checkbox(
                                &mut self.walkthrough_show_advanced,
                                "Customize optional folders (larp.exe, Data, Cache, FSR, DLSS)",
                            );
                            if self.walkthrough_show_advanced {
                                ui.add_space(8.0);
                                path_field(ui, "larp.exe", "Path to larp.exe", &mut self.rt.larp_exe, true);
                                ui.add_space(6.0);
                                if path_field(ui, "Data Directory", "Folder for settings.ini & saves", &mut self.rt.data_dir, false) {
                                    self.reload_settings_ini();
                                }
                                ui.add_space(6.0);
                                path_field(ui, "Cache Directory", "Folder for shader & dstorage cache", &mut self.rt.cache_dir, false);
                                ui.add_space(6.0);
                                path_field(ui, "FSR DLL Folder", "Optional AMD FidelityFX folder", &mut self.rt.fsr_path, false);
                                ui.add_space(6.0);
                                path_field(ui, "DLSS DLL Folder", "Optional NVIDIA DLSS folder", &mut self.rt.dlss_path, false);
                            }
                        }
                        1 => {
                            ui.label(RichText::new("2. Choose Your Performance Profile").size(16.0).strong().color(TEXT_PRIMARY));
                            ui.label(
                                RichText::new("Pick the preset that fits your GPU. Every option stays editable later.")
                                    .size(12.5)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.add_space(12.0);
                            ui.columns(2, |cols| {
                                for (idx, preset) in Preset::ALL.iter().enumerate() {
                                    let col = &mut cols[idx % 2];
                                    let active = self.selected_preset == Some(*preset);
                                    let (fps_r, vis_r, vram_r) = preset.ratings();
                                    let resp = egui::Frame::new()
                                        .fill(if active { BG_SELECTED } else { BG_SURFACE })
                                        .stroke(Stroke::new(
                                            if active { 1.5_f32 } else { 1.0_f32 },
                                            if active { XBOX_GREEN_ACCENT } else { BORDER_SUBTLE },
                                        ))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(egui::Margin::same(12))
                                        .show(col, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new(preset.name()).size(13.0).strong().color(TEXT_PRIMARY));
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    if ui
                                                        .add(
                                                            egui::Button::new(RichText::new(if active { "Selected" } else { "Select" }).size(11.5))
                                                                .fill(if active { XBOX_GREEN } else { BG_ELEVATED }),
                                                        )
                                                        .clicked()
                                                    {
                                                        preset.apply(&mut self.rt, &mut self.values);
                                                        self.selected_preset = Some(*preset);
                                                    }
                                                });
                                            });
                                            ui.add_space(4.0);
                                            ui.label(RichText::new(preset.summary()).size(11.5).color(TEXT_MUTED));
                                            ui.add_space(6.0);
                                            impact_meter(ui, "FPS", fps_r, XBOX_GREEN_ACCENT);
                                            impact_meter(ui, "Visuals", vis_r, Color32::from_rgb(96, 175, 245));
                                            impact_meter(ui, "VRAM", vram_r, WARN_AMBER);
                                        });
                                    if resp.response.clicked() {
                                        preset.apply(&mut self.rt, &mut self.values);
                                        self.selected_preset = Some(*preset);
                                    }
                                    col.add_space(10.0);
                                }
                            });
                        }
                        2 => {
                            ui.label(RichText::new("3. In-Game Shortcuts & Overlay Guide").size(16.0).strong().color(TEXT_PRIMARY));
                            ui.label(
                                RichText::new("Know these three hotkeys and how to read the live bottleneck indicator.")
                                    .size(12.5)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.add_space(12.0);
                            for (key, desc) in [
                                ("F9", "Toggle the Performance Overlay (FPS, 1% low, RAM, VRAM, and 'Limit')."),
                                ("F10", "Open the live Graphics Menu in-game to tweak FSR, sharpening, LODs, or RT."),
                                ("Alt + Enter", "Switch between Borderless Fullscreen and Windowed mode."),
                                ("Limit: GPU", "GPU is maxed out — lower Upscaler Mode, Resolution, Shadows, or Volumetrics."),
                                ("Limit: CPU", "CPU is preparing draws — keep Cold Skip & Even Pacing ON, or lower LOD Scale."),
                                ("Limit: VRAM", "VRAM is full — set Texture Detail to '1 level down' or set a Stream Budget."),
                            ] {
                                egui::Frame::new()
                                    .fill(BG_SURFACE)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(egui::Margin::symmetric(12, 8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.add_sized(
                                                [96.0, 18.0],
                                                egui::Label::new(RichText::new(key).strong().monospace().size(12.0).color(XBOX_GREEN_ACCENT)),
                                            );
                                            ui.label(RichText::new(desc).size(12.5).color(TEXT_SECONDARY));
                                        });
                                    });
                                ui.add_space(5.0);
                            }
                        }
                        _ => {
                            ui.label(RichText::new("4. All Set!").size(16.0).strong().color(TEXT_PRIMARY));
                            ui.label(
                                RichText::new("Your dashboard is ready. You can re-run this walkthrough anytime via Setup Guide in the sidebar.")
                                    .size(12.5)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.add_space(14.0);
                            let larp_ok = Path::new(self.rt.larp_exe.trim()).is_file();
                            let title_ok = Path::new(self.rt.title_exe.trim()).is_file();
                            let preset_name = self.selected_preset.map(Preset::name).unwrap_or("Custom / Existing");
                            egui::Frame::new()
                                .fill(BG_SURFACE)
                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::same(16))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("larp.exe: {}", if larp_ok { "Ready" } else { "Not set yet" }))
                                            .size(13.0)
                                            .color(if larp_ok { XBOX_GREEN_ACCENT } else { WARN_AMBER }),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(format!("Title executable: {}", if title_ok { "Ready" } else { "Not set yet" }))
                                            .size(13.0)
                                            .color(if title_ok { XBOX_GREEN_ACCENT } else { WARN_AMBER }),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(format!("Profile: {preset_name}")).size(13.0).color(TEXT_PRIMARY));
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(format!("Customized F10 options: {} / {}", self.modified_count(), SETTINGS.len()))
                                            .size(13.0)
                                            .color(TEXT_SECONDARY),
                                    );
                                });
                        }
                    }
                });

                // Footer with step dots + Back/Next/Finish
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.horizontal(|ui| {
                        // Step dots
                        let (dots_rect, _) = ui.allocate_exact_size(Vec2::new(72.0, 32.0), egui::Sense::hover());
                        for i in 0..4 {
                            let cx = dots_rect.left() + 8.0 + (i as f32) * 16.0;
                            let cy = dots_rect.center().y;
                            let active = i == self.walkthrough_step;
                            ui.painter().circle_filled(
                                Pos2::new(cx, cy),
                                if active { 4.5 } else { 3.0 },
                                if active { XBOX_GREEN_ACCENT } else { BORDER_STRONG },
                            );
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.walkthrough_step < 3 {
                                if ui
                                    .add_sized(
                                        [104.0, 34.0],
                                        egui::Button::new(RichText::new("Continue").strong().color(Color32::WHITE))
                                            .fill(XBOX_GREEN)
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                {
                                    self.walkthrough_step += 1;
                                }
                            } else {
                                if ui
                                    .add_sized(
                                        [130.0, 34.0],
                                        egui::Button::new(RichText::new("Finish & PLAY").strong().color(Color32::WHITE))
                                            .fill(XBOX_GREEN)
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                {
                                    self.rt.walkthrough_done = true;
                                    self.show_walkthrough = false;
                                    self.launch();
                                }
                                ui.add_space(6.0);
                                if ui
                                    .add_sized(
                                        [116.0, 34.0],
                                        egui::Button::new(RichText::new("Finish & Save").color(TEXT_PRIMARY))
                                            .fill(BG_ELEVATED)
                                            .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                {
                                    self.rt.walkthrough_done = true;
                                    self.show_walkthrough = false;
                                    match self.save_all() {
                                        Ok(()) => {
                                            self.status = "Setup complete".to_owned();
                                            self.status_error = false;
                                        }
                                        Err(e) => {
                                            self.status = e;
                                            self.status_error = true;
                                        }
                                    }
                                }
                            }
                            if self.walkthrough_step > 0 {
                                ui.add_space(6.0);
                                if ui
                                    .add_sized(
                                        [84.0, 34.0],
                                        egui::Button::new(RichText::new("Back").color(TEXT_SECONDARY))
                                            .fill(BG_SURFACE)
                                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                {
                                    self.walkthrough_step -= 1;
                                }
                            }
                        });
                    });
                });
            });
    }
}

fn configure_xbox_fluent_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG_CANVAS;
    v.window_fill = BG_SIDEBAR;
    v.extreme_bg_color = Color32::from_rgb(12, 14, 17);
    v.faint_bg_color = BG_SURFACE;
    v.selection.bg_fill = XBOX_GREEN;
    v.selection.stroke = Stroke::new(1.0_f32, XBOX_GREEN_ACCENT);

    v.widgets.noninteractive.bg_fill = BG_SURFACE;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SECONDARY);

    v.widgets.inactive.bg_fill = BG_ELEVATED;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);

    v.widgets.hovered.bg_fill = BG_HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);

    v.widgets.active.bg_fill = XBOX_GREEN_HOVER;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, XBOX_GREEN_ACCENT);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);

    style.visuals = v;
    ctx.set_style(style);
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("LARP — Xbox Series X|S PC Launcher")
            .with_inner_size(Vec2::new(1120.0, 740.0))
            .with_min_inner_size(Vec2::new(920.0, 600.0)),
        ..Default::default()
    };
    eframe::run_native(
        "LARP Launcher",
        options,
        Box::new(|cc| {
            configure_xbox_fluent_theme(&cc.egui_ctx);
            Ok(Box::new(LauncherApp::new()))
        }),
    )
}
