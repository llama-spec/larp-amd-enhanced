#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod guide;
mod hw;
mod ini;
mod runtimes;

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Stroke, Vec2};
use larp_game::settings::{Page, SETTINGS, Setting, When};

use guide::{Group, Impact, Preset, RuntimeConfig, guide_for};
use ini::{IniDoc, find_settings_ini};

// ---- MISTY Matte Dark Indigo + Periwinkle-Violet (#8A7CFF) Theme ----
const BG_CANVAS: Color32 = Color32::from_rgb(16, 16, 22);
const BG_SIDEBAR: Color32 = Color32::from_rgb(18, 18, 25);
const BG_SURFACE: Color32 = Color32::from_rgb(24, 24, 34);
const BG_ELEVATED: Color32 = Color32::from_rgb(33, 33, 46);
const BG_HOVER: Color32 = Color32::from_rgb(44, 44, 62);
const BG_SELECTED: Color32 = Color32::from_rgb(34, 32, 54);

const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 42, 58);
const BORDER_STRONG: Color32 = Color32::from_rgb(64, 64, 88);

// Signature MISTY periwinkle-violet primary (#8A7CFF) + soft lavender accent (#A99EFF).
const XBOX_GREEN: Color32 = Color32::from_rgb(138, 124, 255);
const XBOX_GREEN_HOVER: Color32 = Color32::from_rgb(156, 144, 255);
const XBOX_GREEN_ACCENT: Color32 = Color32::from_rgb(156, 144, 255);
const MINT_OK: Color32 = Color32::from_rgb(110, 231, 160);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(246, 246, 252);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(166, 168, 186);
const TEXT_MUTED: Color32 = Color32::from_rgb(112, 114, 134);
const WARN_AMBER: Color32 = Color32::from_rgb(245, 183, 66);
const ERR_RED: Color32 = Color32::from_rgb(240, 92, 92);

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavPage {
    Home,
    Performance,
    Display,
    ReShade,
    Overlay,
    Graphics,
    Paths,
}

#[derive(Clone)]
struct CommunityPack {
    id: String,
    name: String,
    description: String,
    selected: bool,
}

#[derive(Default)]
struct ReShadeCatalog {
    packs: Vec<CommunityPack>,
    busy: bool,
    status: String,
    error: bool,
    filter: String,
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
    reshade_catalog: Arc<Mutex<ReShadeCatalog>>,
    runtime_dl: Arc<Mutex<runtimes::DownloadState>>,
    specs: hw::PcSpecs,
    show_autoconfig: bool,
    autoconfig_download_runtimes: bool,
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
            reshade_catalog: Arc::new(Mutex::new(ReShadeCatalog::default())),
            runtime_dl: Arc::new(Mutex::new(runtimes::DownloadState::default())),
            specs: hw::PcSpecs::detect(),
            show_autoconfig: false,
            autoconfig_download_runtimes: true,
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
        cmd.env("LARP_HEAP_FIRST_LANE", "1");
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

    fn poll_runtime_dl(&mut self, ctx: &egui::Context) {
        let (busy, finished_ok, fsr, dlss, step) = {
            let mut s = self.runtime_dl.lock().unwrap_or_else(|e| e.into_inner());
            let done = s.finished_ok.take();
            let fsr = if done.is_some() { s.configured_fsr.take() } else { None };
            let dlss = if done.is_some() { s.configured_dlss.take() } else { None };
            (s.busy, done, fsr, dlss, s.current_step.clone())
        };
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
        if let Some(ok) = finished_ok {
            let mut changed = false;
            if let Some(p) = fsr {
                self.rt.fsr_path = p;
                changed = true;
            }
            if let Some(p) = dlss {
                self.rt.dlss_path = p;
                changed = true;
            }
            if changed {
                let _ = self.save_all();
            }
            self.status = step;
            self.status_error = !ok;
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
    if let Some(v) = get("render_threads") { rt.render_threads = v; }
    if let Some(v) = get("pipeline_threads") { rt.pipeline_threads = v; }
    if let Some(v) = get("in_world_pipeline_threads") { rt.in_world_pipeline_threads = v; }
    if let Some(v) = get("texevent_threads") { rt.texevent_threads = v; }
    if let Some(v) = get("cold_skip") { rt.cold_skip = v != "0"; }
    if let Some(v) = get("cull_first") { rt.cull_first = v != "0"; }
    if let Some(v) = get("join_edges") { rt.join_edges = v != "0"; }
    if let Some(v) = get("loop_exit") { rt.loop_exit = v != "0"; }
    if let Some(v) = get("defer_lists") { rt.defer_lists = v != "0"; }
    if let Some(v) = get("skip_intro") { rt.skip_intro = v != "0"; }
    if let Some(v) = get("audio_wasapi") { rt.audio_wasapi = v != "0"; }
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
    doc.set("render_threads", &rt.render_threads, "runtime");
    doc.set("pipeline_threads", &rt.pipeline_threads, "runtime");
    doc.set("in_world_pipeline_threads", &rt.in_world_pipeline_threads, "runtime");
    doc.set("texevent_threads", &rt.texevent_threads, "runtime");
    doc.set("cold_skip", if rt.cold_skip { "1" } else { "0" }, "runtime");
    doc.set("cull_first", if rt.cull_first { "1" } else { "0" }, "runtime");
    doc.set("join_edges", if rt.join_edges { "1" } else { "0" }, "runtime");
    doc.set("loop_exit", if rt.loop_exit { "1" } else { "0" }, "runtime");
    doc.set("defer_lists", if rt.defer_lists { "1" } else { "0" }, "runtime");
    doc.set("skip_intro", if rt.skip_intro { "1" } else { "0" }, "runtime");
    doc.set("audio_wasapi", if rt.audio_wasapi { "1" } else { "0" }, "runtime");
    doc.set("keep_game_taa", if rt.keep_game_taa { "1" } else { "0" }, "runtime");
    doc.save(path)
}

// ---- MISTY Minimalist Vector Rail & Glass Pill Primitives ----

#[derive(Clone, Copy)]
enum RailGlyph {
    Home,
    Display,
    Grid,
    Spark,
    Bars,
    Sliders,
    Folder,
}

fn rail_icon_button(ui: &mut egui::Ui, active: bool, glyph: RailGlyph, tooltip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(38.0), egui::Sense::click());
    let hovered = resp.hovered();
    let p = ui.painter();

    if active {
        p.circle_filled(rect.center(), 17.0, Color32::from_rgba_unmultiplied(138, 124, 255, 34));
    } else if hovered {
        p.circle_filled(rect.center(), 17.0, Color32::from_rgba_unmultiplied(255, 255, 255, 14));
    }

    let col = if active {
        XBOX_GREEN
    } else if hovered {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    };
    let c = rect.center();
    let st = Stroke::new(1.7_f32, col);

    match glyph {
        RailGlyph::Home => {
            // Clean house roof + base
            p.line_segment([c + Vec2::new(-7.0, 0.0), c + Vec2::new(0.0, -7.0)], st);
            p.line_segment([c + Vec2::new(0.0, -7.0), c + Vec2::new(7.0, 0.0)], st);
            p.rect_stroke(
                Rect::from_center_size(c + Vec2::new(0.0, 3.0), Vec2::new(10.0, 7.5)),
                CornerRadius::same(1),
                st,
                egui::StrokeKind::Inside,
            );
        }
        RailGlyph::Display => {
            p.rect_stroke(
                Rect::from_center_size(c + Vec2::new(0.0, -1.5), Vec2::new(14.0, 10.0)),
                CornerRadius::same(2),
                st,
                egui::StrokeKind::Inside,
            );
            p.line_segment([c + Vec2::new(-4.0, 6.0), c + Vec2::new(4.0, 6.0)], st);
        }
        RailGlyph::Grid => {
            // Exact 4-square MISTY active icon
            for (dx, dy) in [(-4.0, -4.0), (4.0, -4.0), (-4.0, 4.0), (4.0, 4.0)] {
                let r = Rect::from_center_size(c + Vec2::new(dx, dy), Vec2::splat(5.5));
                if active {
                    p.rect_filled(r, CornerRadius::same(1), col);
                } else {
                    p.rect_stroke(r, CornerRadius::same(1), st, egui::StrokeKind::Inside);
                }
            }
        }
        RailGlyph::Spark => {
            // Diamond / shader star
            p.line_segment([c + Vec2::new(0.0, -7.0), c + Vec2::new(6.0, 0.0)], st);
            p.line_segment([c + Vec2::new(6.0, 0.0), c + Vec2::new(0.0, 7.0)], st);
            p.line_segment([c + Vec2::new(0.0, 7.0), c + Vec2::new(-6.0, 0.0)], st);
            p.line_segment([c + Vec2::new(-6.0, 0.0), c + Vec2::new(0.0, -7.0)], st);
        }
        RailGlyph::Bars => {
            p.line_segment([c + Vec2::new(-5.0, 6.0), c + Vec2::new(-5.0, -1.0)], st);
            p.line_segment([c + Vec2::new(0.0, 6.0), c + Vec2::new(0.0, -6.0)], st);
            p.line_segment([c + Vec2::new(5.0, 6.0), c + Vec2::new(5.0, -3.0)], st);
        }
        RailGlyph::Sliders => {
            p.circle_stroke(c, 5.5, st);
            p.circle_filled(c, 2.0, col);
        }
        RailGlyph::Folder => {
            p.rect_stroke(
                Rect::from_center_size(c + Vec2::new(0.0, 1.0), Vec2::new(14.0, 10.0)),
                CornerRadius::same(2),
                st,
                egui::StrokeKind::Inside,
            );
            p.line_segment([c + Vec2::new(-6.0, -4.0), c + Vec2::new(-1.0, -4.0)], st);
        }
    }

    resp.on_hover_text(tooltip).clicked()
}

fn draw_xbox_mark(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter();
    p.circle_filled(rect.center(), size * 0.48, XBOX_GREEN);
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "L",
        egui::FontId::proportional(size * 0.54),
        Color32::WHITE,
    );
}

/// Builds a crisp 64x64 RGBA window/taskbar icon for LARP Launcher (replaces default egui 'e').
fn make_larp_icon() -> egui::IconData {
    const W: usize = 64;
    const H: usize = 64;
    let mut rgba = vec![0u8; W * H * 4];
    for y in 0..H {
        for x in 0..W {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            // Rounded squircle mask (radius 16px)
            let dx = (fx - 32.0).abs() - 16.0;
            let dy = (fy - 32.0).abs() - 16.0;
            let dist = (dx.max(0.0).hypot(dy.max(0.0))) + dx.max(dy).min(0.0) - 16.0;
            if dist > 0.5 {
                continue;
            }
            let alpha = ((0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
            // Deep indigo gradient background
            let mut r = 20.0 + (fy / 64.0) * 10.0;
            let mut g = 20.0 + (fy / 64.0) * 8.0;
            let mut b = 32.0 + (fx / 64.0) * 16.0;
            // Subtle periwinkle rim border
            if dist > -2.2 {
                r = 138.0;
                g = 124.0;
                b = 255.0;
            }
            // Bold geometric 'L' monogram in MISTY periwinkle-violet (#8A7CFF)
            let in_vert = (19.0..=29.0).contains(&fx) && (14.0..=50.0).contains(&fy);
            let in_horiz = (19.0..=47.0).contains(&fx) && (40.0..=50.0).contains(&fy);
            if in_vert || in_horiz {
                r = 138.0;
                g = 124.0;
                b = 255.0;
            }
            let idx = (y * W + x) * 4;
            rgba[idx] = r.clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = alpha;
        }
    }
    egui::IconData {
        rgba,
        width: W as u32,
        height: H as u32,
    }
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

fn semibold_family() -> egui::FontFamily {
    egui::FontFamily::Name("semibold".into())
}

fn bold_text(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text)
        .family(semibold_family())
        .size(size)
        .color(color)
}

fn format_label(raw: &str) -> String {
    let mut chars = raw.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {
            let mut s = String::with_capacity(raw.len());
            s.push(c.to_ascii_uppercase());
            s.push_str(chars.as_str());
            s
        }
        _ => raw.to_owned(),
    }
}

fn format_choice(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .split_whitespace()
        .map(format_choice_token)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_choice_token(tok: &str) -> String {
    let (prefix, rest) = if let Some(r) = tok.strip_prefix('(') {
        ("(", r)
    } else {
        ("", tok)
    };
    let (core, suffix) = if let Some(c) = rest.strip_suffix(')') {
        (c, ")")
    } else {
        (rest, "")
    };

    let lower = core.to_ascii_lowercase();
    let formatted = match lower.as_str() {
        "fsr" => "FSR".to_owned(),
        "dlss" => "DLSS".to_owned(),
        "xess" => "XeSS".to_owned(),
        "hdr" => "HDR".to_owned(),
        "hdr10" => "HDR10".to_owned(),
        "srgb" => "sRGB".to_owned(),
        "taa" => "TAA".to_owned(),
        "rt" => "RT".to_owned(),
        "bvh" => "BVH".to_owned(),
        "gi" => "GI".to_owned(),
        "lod" => "LOD".to_owned(),
        "vram" => "VRAM".to_owned(),
        "ram" => "RAM".to_owned(),
        "fps" => "FPS".to_owned(),
        "cpu" => "CPU".to_owned(),
        "gpu" => "GPU".to_owned(),
        "ev" => "EV".to_owned(),
        "ms" => "ms".to_owned(),
        "x" => "x".to_owned(),
        _ => {
            // Keep numeric / resolution / multiplier tokens like "3840x2160", "2x", "+0.5", "0.7" as-is.
            let first = core.chars().next();
            if first.is_some_and(|c| c.is_ascii_digit() || c == '+' || c == '-') {
                core.to_owned()
            } else if core.contains('-') {
                core.split('-')
                    .map(format_choice_token)
                    .collect::<Vec<_>>()
                    .join("-")
            } else {
                format_label(core)
            }
        }
    };
    format!("{prefix}{formatted}{suffix}")
}

fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired_size = Vec2::new(42.0, 22.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, "")
    });

    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let radius = rect.height() * 0.5;
        let bg = if *on {
            if response.hovered() {
                XBOX_GREEN_HOVER
            } else {
                XBOX_GREEN
            }
        } else if response.hovered() {
            Color32::from_rgb(52, 52, 70)
        } else {
            Color32::from_rgb(36, 36, 50)
        };
        let border = if *on {
            Color32::TRANSPARENT
        } else {
            BORDER_STRONG
        };
        ui.painter()
            .rect(rect, radius, bg, Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);

        let knob_r = radius - 3.0;
        let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        let knob_color = if *on {
            Color32::WHITE
        } else {
            Color32::from_rgb(206, 208, 224)
        };
        ui.painter()
            .circle_filled(Pos2::new(knob_x, rect.center().y), knob_r, knob_color);
    }
    response
}

fn is_pure_on_off(s: &Setting) -> bool {
    s.choices.len() == 2
        && s.choices.iter().any(|c| c.text == "off")
        && s.choices.iter().any(|c| c.text == "on")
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
    let desc = if !g.tip.is_empty() { g.tip } else { s.about };
    let default_bool = match s.target.layer_default() {
        Some("on") => Some(true),
        Some("off") => Some(false),
        _ => None,
    };
    let use_toggle = is_pure_on_off(s) && default_bool.is_some();

    let row_bg = if selected {
        Color32::from_rgb(24, 24, 34)
    } else {
        Color32::TRANSPARENT
    };

    let frame = egui::Frame::new()
        .fill(row_bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 11))
        .show(ui, |ui| {
            let total_w = ui.available_width();
            let ctrl_w = if use_toggle { 64.0 } else { 206.0 };
            let text_w = (total_w - ctrl_w - 16.0).max(160.0);

            ui.horizontal_centered(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            if modified {
                                let (dot_rect, _) =
                                    ui.allocate_exact_size(Vec2::new(7.0, 18.0), egui::Sense::hover());
                                ui.painter()
                                    .circle_filled(dot_rect.center(), 3.0, XBOX_GREEN_ACCENT);
                            }
                            ui.label(bold_text(
                                format_label(s.label),
                                14.5,
                                if modified {
                                    TEXT_PRIMARY
                                } else {
                                    Color32::from_rgb(234, 236, 244)
                                },
                            ));
                            if g.fps_impact >= 3 {
                                ui.label(bold_text("HIGH FPS", 10.0, XBOX_GREEN_ACCENT));
                            } else if g.vram_impact >= 3 {
                                ui.label(bold_text("VRAM", 10.0, WARN_AMBER));
                            }
                        });
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(desc)
                                    .size(12.0)
                                    .color(Color32::from_rgb(138, 140, 160)),
                            )
                            .wrap(),
                        );
                    },
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if use_toggle {
                        let def_on = default_bool.unwrap_or(false);
                        let mut is_on = match current.as_str() {
                            "on" => true,
                            "off" => false,
                            _ => def_on,
                        };
                        if toggle_switch(ui, &mut is_on).changed() {
                            *current = if is_on { "on".to_owned() } else { "off".to_owned() };
                        }
                    } else {
                        egui::ComboBox::from_id_salt(s.key)
                            .width(192.0)
                            .selected_text(format_choice(current.as_str()))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(current, "default".to_owned(), "Default");
                                for c in s.choices {
                                    ui.selectable_value(
                                        current,
                                        c.text.to_owned(),
                                        format_choice(c.text),
                                    );
                                }
                            });
                    }
                });
            });
        });

    let sep_y = frame.response.rect.bottom();
    ui.painter().line_segment(
        [
            Pos2::new(frame.response.rect.left() + 8.0, sep_y),
            Pos2::new(frame.response.rect.right() - 8.0, sep_y),
        ],
        Stroke::new(1.0_f32, Color32::from_rgb(30, 30, 42)),
    );

    if frame.response.hovered() || frame.response.clicked() {
        *inspector = InspectorInfo {
            category: match s.page {
                Page::Picture => "DISPLAY & PICTURE (F10)".to_owned(),
                Page::ReShade => "RESHADE & FILTERS (F10)".to_owned(),
                Page::Overlay => "STATS OVERLAY (F9)".to_owned(),
                Page::Untested => g.group.title().to_ascii_uppercase(),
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
    let row_bg = if selected {
        Color32::from_rgb(24, 24, 34)
    } else {
        Color32::TRANSPARENT
    };

    let frame = egui::Frame::new()
        .fill(row_bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 11))
        .show(ui, |ui| {
            let total_w = ui.available_width();
            let text_w = (total_w - 230.0).max(180.0);

            ui.horizontal_centered(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(bold_text(format_label(title), 14.5, TEXT_PRIMARY));
                            ui.label(bold_text(impact.label(), 10.0, impact.color()));
                        });
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(about)
                                    .size(12.0)
                                    .color(Color32::from_rgb(138, 140, 160)),
                            )
                            .wrap(),
                        );
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
            });
        });

    let sep_y = frame.response.rect.bottom();
    ui.painter().line_segment(
        [
            Pos2::new(frame.response.rect.left() + 8.0, sep_y),
            Pos2::new(frame.response.rect.right() - 8.0, sep_y),
        ],
        Stroke::new(1.0_f32, Color32::from_rgb(30, 30, 42)),
    );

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
        self.poll_runtime_dl(ctx);

        // ---- MISTY Ultra-Slim Left Icon Rail ----
        egui::SidePanel::left("misty_rail")
            .resizable(false)
            .exact_width(72.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(14, 14, 20))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 30, 42)))
                    .inner_margin(egui::Margin::symmetric(12, 20)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    // Top MISTY-style bold periwinkle 'L' brand mark
                    let (logo_r, logo_resp) = ui.allocate_exact_size(Vec2::splat(36.0), egui::Sense::click());
                    ui.painter().text(
                        logo_r.center(),
                        egui::Align2::CENTER_CENTER,
                        "L",
                        egui::FontId::proportional(24.0),
                        XBOX_GREEN,
                    );
                    if logo_resp.on_hover_text("LARP Launcher — Home").clicked() {
                        self.page = NavPage::Home;
                    }

                    ui.add_space(46.0);

                    // Floating dark vertical capsule for primary navigation icons (exact MISTY rail)
                    egui::Frame::new()
                        .fill(Color32::from_rgb(24, 24, 34))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 38, 54)))
                        .corner_radius(CornerRadius::same(22))
                        .inner_margin(egui::Margin::symmetric(5, 8))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                if rail_icon_button(ui, self.page == NavPage::Home, RailGlyph::Home, "Home") {
                                    self.page = NavPage::Home;
                                }
                                if rail_icon_button(
                                    ui,
                                    self.page == NavPage::Display,
                                    RailGlyph::Display,
                                    "Display & Upscaling (F10)",
                                ) {
                                    self.page = NavPage::Display;
                                }
                                if rail_icon_button(
                                    ui,
                                    self.page == NavPage::Graphics,
                                    RailGlyph::Grid,
                                    "Graphics & Ray Tracing",
                                ) {
                                    self.page = NavPage::Graphics;
                                }
                                if rail_icon_button(
                                    ui,
                                    self.page == NavPage::ReShade,
                                    RailGlyph::Spark,
                                    "ReShade & Community Shaders",
                                ) {
                                    self.page = NavPage::ReShade;
                                }
                                if rail_icon_button(
                                    ui,
                                    self.page == NavPage::Overlay,
                                    RailGlyph::Bars,
                                    "Overlay & Stats (F9)",
                                ) {
                                    self.page = NavPage::Overlay;
                                }
                                if rail_icon_button(
                                    ui,
                                    self.page == NavPage::Performance,
                                    RailGlyph::Sliders,
                                    "Engine & Memory",
                                ) {
                                    self.page = NavPage::Performance;
                                }
                            });
                        });
                });

                // Bottom pinned Paths + Setup Guide circular pill
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(Color32::from_rgb(24, 24, 34))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 38, 54)))
                        .corner_radius(CornerRadius::same(22))
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            if rail_icon_button(
                                ui,
                                self.page == NavPage::Paths,
                                RailGlyph::Folder,
                                if self.paths_ready() {
                                    "Paths & Files (Ready)"
                                } else {
                                    "Paths & Files (Needs Setup)"
                                },
                            ) {
                                self.page = NavPage::Paths;
                            }
                        });
                });
            });

        // ---- Right Setting Inspector (shown on Settings pages only) ----
        if matches!(self.page, NavPage::Performance | NavPage::Display | NavPage::ReShade | NavPage::Overlay | NavPage::Graphics) {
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
                        NavPage::ReShade => self.ui_reshade(ui, ctx),
                        NavPage::Overlay => self.ui_overlay(ui),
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

        // ---- Auto-Config Hardware Modal ----
        if self.show_autoconfig {
            self.ui_autoconfig_modal(ctx);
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
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(76, 94, 24)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.label(RichText::new("RECOMMENDATION").size(10.5).strong().color(XBOX_GREEN_ACCENT));
                ui.add_space(4.0);
                ui.label(RichText::new(&info.tip).size(12.5).color(TEXT_PRIMARY));
            });
    }

    fn ui_home(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let avail = ui.available_size();
        let hero_h = avail.y.max(580.0);
        let (canvas, _) = ui.allocate_exact_size(Vec2::new(avail.x, hero_h), egui::Sense::hover());
        let p = ui.painter();

        // Atmospheric MISTY dark canvas backdrop with subtle layered ambient glow
        p.rect_filled(canvas, CornerRadius::same(18), Color32::from_rgb(18, 18, 26));
        p.circle_filled(
            Pos2::new(canvas.right() - 160.0, canvas.center().y - 30.0),
            270.0,
            Color32::from_rgba_unmultiplied(138, 124, 255, 28),
        );
        p.circle_filled(
            Pos2::new(canvas.right() - 80.0, canvas.bottom() - 90.0),
            190.0,
            Color32::from_rgba_unmultiplied(56, 132, 224, 24),
        );
        p.circle_filled(
            Pos2::new(canvas.left() + 180.0, canvas.top() + 80.0),
            160.0,
            Color32::from_rgba_unmultiplied(110, 88, 220, 16),
        );
        p.rect_stroke(
            canvas,
            CornerRadius::same(18),
            Stroke::new(1.0_f32, Color32::from_rgb(36, 36, 52)),
            egui::StrokeKind::Inside,
        );

        let inner = canvas.shrink2(Vec2::new(40.0, 28.0));
        let mut home = ui.new_child(egui::UiBuilder::new().max_rect(inner));

        // ---- Top Floating Glass Pill Bar (mirrors MISTY's 3 top floating pills) ----
        home.horizontal(|ui| {
            let rr_on = self.values.get("fsr_ray_regeneration").is_some_and(|v| v == "on");
            let upscaler_mode = self
                .values
                .get("upscaler_mode")
                .map(String::as_str)
                .unwrap_or("ultra quality");

            // Left glass pill: active upscaler & RR stack
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(30, 30, 44, 215))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 48, 68)))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(egui::Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new("Upscaler Stack").size(10.0).color(TEXT_MUTED));
                        ui.label(
                            RichText::new(format!(
                                "FSR 4.1.2 ({upscaler_mode})  •  RR {}",
                                if rr_on { "1.2.1" } else { "OFF" }
                            ))
                            .size(12.0)
                            .strong()
                            .color(if rr_on { MINT_OK } else { TEXT_PRIMARY }),
                        );
                    });
                });

            ui.add_space(12.0);

            // Center glass pill: live launcher status
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(30, 30, 44, 215))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 48, 68)))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(egui::Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new("Runtime Status").size(10.0).color(TEXT_MUTED));
                        ui.label(
                            RichText::new(&self.status)
                                .size(12.0)
                                .strong()
                                .color(if self.status_error { ERR_RED } else { TEXT_PRIMARY }),
                        );
                    });
                });

            // Right profile / preset cluster
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (av_r, _) = ui.allocate_exact_size(Vec2::splat(36.0), egui::Sense::hover());
                ui.painter().circle_filled(av_r.center(), 17.0, XBOX_GREEN);
                ui.painter().text(
                    av_r.center(),
                    egui::Align2::CENTER_CENTER,
                    "L",
                    egui::FontId::proportional(16.0),
                    Color32::WHITE,
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new(&self.specs.gpu_name).size(12.0).strong().color(TEXT_PRIMARY));
                    ui.label(
                        RichText::new(format!(
                            "{:.0} GB VRAM  •  {:.0} GB RAM  •  {}x{}",
                            self.specs.vram_gb, self.specs.ram_gb, self.specs.display_w, self.specs.display_h
                        ))
                        .size(10.5)
                        .color(TEXT_MUTED),
                    );
                });
            });
        });

        // ---- Center-Left MISTY Minimalist Hero ----
        home.add_space(88.0);
        home.vertical(|ui| {
            // Subtle uppercase breadcrumb pill
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(36, 36, 52, 200))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(12, 4))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("•  XBOX SERIES X  •  NATIVE PC RUNTIME")
                            .size(10.5)
                            .strong()
                            .color(XBOX_GREEN_ACCENT),
                    );
                });

            ui.add_space(12.0);
            ui.label(
                RichText::new("LARP")
                    .size(50.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            ui.add_space(6.0);

            let fps_txt = if self.rt.frame_rate.is_empty() || self.rt.frame_rate == "0" {
                "Uncapped".to_owned()
            } else {
                format!("{} FPS Paced", self.rt.frame_rate)
            };
            let filter = self
                .values
                .get("color_filter")
                .map(String::as_str)
                .unwrap_or("default");
            let desc = if self.paths_ready() {
                format!(
                    "Native Windows runtime with FSR 4.1.2, AMD Ray Regeneration 1.2.1,\n\
                     built-in ReShade ({filter}) and {fps_txt} ({} of {} F10 options tuned).",
                    self.modified_count(),
                    SETTINGS.len()
                )
            } else {
                "Configure larp.exe and your title executable in Paths & Files\n\
                 to launch with FSR 4.1.2, Ray Regeneration 1.2.1, and live F10 controls."
                    .to_owned()
            };
            ui.label(RichText::new(desc).size(13.5).color(TEXT_SECONDARY));

            ui.add_space(26.0);

            // Exact MISTY Dual Pill CTA Row: [ PLAY ]  [ CONFIGURE ]
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let running = self.child.is_some();
                if running {
                    if ui
                        .add_sized(
                            [152.0, 44.0],
                            egui::Button::new(RichText::new("STOP").strong().size(14.0).color(Color32::WHITE))
                                .fill(ERR_RED)
                                .corner_radius(CornerRadius::same(22)),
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
                        [152.0, 44.0],
                        egui::Button::new(RichText::new("PLAY").strong().size(14.5).color(Color32::WHITE))
                            .fill(XBOX_GREEN)
                            .corner_radius(CornerRadius::same(22)),
                    )
                    .clicked()
                {
                    self.launch();
                }

                if ui
                    .add_sized(
                        [156.0, 44.0],
                        egui::Button::new(RichText::new("CONFIGURE").strong().size(13.0).color(TEXT_PRIMARY))
                            .fill(Color32::from_rgba_unmultiplied(32, 32, 46, 220))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(58, 58, 82)))
                            .corner_radius(CornerRadius::same(22)),
                    )
                    .clicked()
                {
                    self.page = NavPage::Display;
                }

                if ui
                    .add_sized(
                        [156.0, 44.0],
                        egui::Button::new(RichText::new("AUTO-CONFIG").strong().size(13.0).color(XBOX_GREEN_ACCENT))
                            .fill(Color32::from_rgba_unmultiplied(34, 32, 54, 220))
                            .stroke(Stroke::new(1.0_f32, XBOX_GREEN))
                            .corner_radius(CornerRadius::same(22)),
                    )
                    .on_hover_text("Detect your GPU, VRAM, CPU, RAM & Monitor and auto-tune all settings")
                    .clicked()
                {
                    self.show_autoconfig = true;
                }

                if !self.paths_ready()
                    && ui
                        .add_sized(
                            [136.0, 44.0],
                            egui::Button::new(RichText::new("SET PATHS").strong().size(12.5).color(WARN_AMBER))
                                .fill(Color32::from_rgba_unmultiplied(46, 38, 22, 220))
                                .stroke(Stroke::new(1.0_f32, WARN_AMBER))
                                .corner_radius(CornerRadius::same(22)),
                        )
                        .clicked()
                {
                    self.page = NavPage::Paths;
                }

                let rt_base = runtimes::runtime_base_dir(&self.rt);
                let rt_plan = runtimes::RuntimePlan::for_specs(&self.specs);
                let rt_missing = runtimes::RuntimeStatus::scan(&rt_base, &self.rt).missing_for(&rt_plan);
                let (dl_busy, dl_prog) = {
                    let s = self.runtime_dl.lock().unwrap_or_else(|e| e.into_inner());
                    (s.busy, s.progress)
                };
                if dl_busy {
                    ui.add_sized(
                        [164.0, 44.0],
                        egui::Button::new(
                            RichText::new(format!("DOWNLOADING {:.0}%", dl_prog * 100.0))
                                .strong()
                                .size(12.0)
                                .color(MINT_OK),
                        )
                        .fill(Color32::from_rgba_unmultiplied(24, 42, 34, 220))
                        .stroke(Stroke::new(1.0_f32, MINT_OK))
                        .corner_radius(CornerRadius::same(22)),
                    );
                } else if !rt_missing.is_empty()
                    && ui
                        .add_sized(
                            [158.0, 44.0],
                            egui::Button::new(RichText::new("GET RUNTIMES").strong().size(12.5).color(MINT_OK))
                                .fill(Color32::from_rgba_unmultiplied(22, 42, 34, 220))
                                .stroke(Stroke::new(1.0_f32, MINT_OK))
                                .corner_radius(CornerRadius::same(22)),
                        )
                        .on_hover_text(format!("Auto-download missing runtimes for your GPU: {}", rt_plan.summary))
                        .clicked()
                {
                    runtimes::start_download(Arc::clone(&self.runtime_dl), rt_base, rt_missing, false);
                    self.status = format!("Downloading runtimes: {}", rt_plan.summary);
                    self.status_error = false;
                }
            });
        });

        // ---- Bottom Floating Glass Pill Bar (mirrors MISTY's bottom pill dock) ----
        home.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;

                // Cycle Preset pill
                let preset_txt = match self.selected_preset {
                    Some(pr) => format!("Preset: {}", pr.name().split('(').next().unwrap_or(pr.name()).trim()),
                    None => "Preset: Cycle".to_owned(),
                };
                if ui
                    .add_sized(
                        [168.0, 36.0],
                        egui::Button::new(RichText::new(preset_txt).size(12.0).color(TEXT_PRIMARY))
                            .fill(Color32::from_rgba_unmultiplied(28, 28, 40, 215))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 48, 68)))
                            .corner_radius(CornerRadius::same(18)),
                    )
                    .clicked()
                {
                    let next_idx = match self.selected_preset {
                        Some(cur) => {
                            let i = Preset::ALL.iter().position(|&p| p == cur).unwrap_or(0);
                            (i + 1) % Preset::ALL.len()
                        }
                        None => 1, // Balanced 60 first
                    };
                    let next = Preset::ALL[next_idx];
                    next.apply(&mut self.rt, &mut self.values);
                    self.selected_preset = Some(next);
                    self.status = format!("Applied {}", next.name());
                    self.status_error = false;
                }

                if ui
                    .add_sized(
                        [134.0, 36.0],
                        egui::Button::new(RichText::new("ReShade Packs").size(12.0).color(TEXT_PRIMARY))
                            .fill(Color32::from_rgba_unmultiplied(28, 28, 40, 215))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 48, 68)))
                            .corner_radius(CornerRadius::same(18)),
                    )
                    .clicked()
                {
                    self.page = NavPage::ReShade;
                }

                if ui
                    .add_sized(
                        [112.0, 36.0],
                        egui::Button::new(RichText::new("Copy PS1").size(12.0).color(TEXT_SECONDARY))
                            .fill(Color32::from_rgba_unmultiplied(28, 28, 40, 215))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 48, 68)))
                            .corner_radius(CornerRadius::same(18)),
                    )
                    .clicked()
                {
                    ctx.copy_text(self.rt.powershell_command());
                    self.status = "PowerShell command copied".to_owned();
                    self.status_error = false;
                }

                // Right-side quick toggles
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    if ui
                        .add_sized(
                            [76.0, 36.0],
                            egui::Button::new(RichText::new("Save").size(12.0).strong().color(TEXT_PRIMARY))
                                .fill(Color32::from_rgba_unmultiplied(28, 28, 40, 215))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 48, 68)))
                                .corner_radius(CornerRadius::same(18)),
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

                    let rr_on = self.values.get("fsr_ray_regeneration").is_some_and(|v| v == "on");
                    if ui
                        .add_sized(
                            [116.0, 36.0],
                            egui::Button::new(
                                RichText::new(if rr_on { "FSR RR: ON" } else { "FSR RR: OFF" })
                                    .size(12.0)
                                    .strong()
                                    .color(if rr_on { MINT_OK } else { TEXT_SECONDARY }),
                            )
                            .fill(if rr_on {
                                Color32::from_rgba_unmultiplied(26, 48, 38, 220)
                            } else {
                                Color32::from_rgba_unmultiplied(28, 28, 40, 215)
                            })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if rr_on { MINT_OK } else { Color32::from_rgb(48, 48, 68) },
                            ))
                            .corner_radius(CornerRadius::same(18)),
                        )
                        .clicked()
                    {
                        let next = if rr_on { "off" } else { "on" };
                        self.values.insert("fsr_ray_regeneration".to_owned(), next.to_owned());
                        self.status = format!("FSR Ray Regeneration -> {next}");
                        self.status_error = false;
                    }

                    let stats_val = self
                        .values
                        .get("stats_preset")
                        .map(String::as_str)
                        .unwrap_or("all")
                        .to_owned();
                    if ui
                        .add_sized(
                            [118.0, 36.0],
                            egui::Button::new(RichText::new(format!("F9: {stats_val}")).size(12.0).color(TEXT_SECONDARY))
                                .fill(Color32::from_rgba_unmultiplied(28, 28, 40, 215))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 48, 68)))
                                .corner_radius(CornerRadius::same(18)),
                        )
                        .clicked()
                    {
                        let cycle = ["all", "standard", "compact", "fps only"];
                        let pos = cycle.iter().position(|&v| v == stats_val.as_str()).unwrap_or(0);
                        let next = cycle[(pos + 1) % cycle.len()];
                        self.values.insert("stats_preset".to_owned(), next.to_owned());
                        self.status = format!("F9 Stats -> {next}");
                        self.status_error = false;
                    }
                });
            });
        });
    }

    fn ui_performance(&mut self, ui: &mut egui::Ui) {
        ui.label(bold_text("Performance & Engine", 22.0, TEXT_PRIMARY));
        ui.add_space(2.0);
        ui.label(
            RichText::new("Hover any setting to inspect its exact FPS, RAM, and VRAM impact on the right.")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(16.0);
        ui.label(bold_text("THREADS & PERFORMANCE", 11.0, TEXT_MUTED));
        ui.add_space(4.0);

        runtime_row(
            ui,
            "Frame Rate Cap",
            "LARP_FRAME_RATE",
            Impact::Smoothness,
            "Overrides the console's 30 FPS cap.",
            "Set 60 for smooth PC gameplay, 40 for balanced frametimes, or 0 for uncapped.",
            &mut self.inspector,
            |ui| {
                let cur_lbl = match self.rt.frame_rate.as_str() {
                    "" => "Default",
                    "0" => "0 (Uncapped)",
                    other => other,
                };
                egui::ComboBox::from_id_salt("rt_fps")
                    .width(192.0)
                    .selected_text(cur_lbl)
                    .show_ui(ui, |ui| {
                        for (val, lbl) in [("", "Default"), ("30", "30"), ("40", "40"), ("60", "60"), ("0", "0 (Uncapped)")] {
                            ui.selectable_value(&mut self.rt.frame_rate, val.to_owned(), lbl);
                        }
                    });
            },
        );

        runtime_row(
            ui,
            "Rendering Threads",
            "LARP_SUBRENDER_WORKERS",
            Impact::BigFps,
            "Number of parallel command-list recording (rendering) threads used by the title (5 to 8).",
            "Default is 8 (best FPS and GPU utilization in dense city scenes). Use 5 to keep the console's original 5-thread count.",
            &mut self.inspector,
            |ui| {
                let cur_lbl = match self.rt.render_threads.as_str() {
                    "" | "8" => "8 (Default)".to_owned(),
                    "5" => "5 (Console)".to_owned(),
                    other => other.to_owned(),
                };
                egui::ComboBox::from_id_salt("rt_render_threads")
                    .width(192.0)
                    .selected_text(cur_lbl)
                    .show_ui(ui, |ui| {
                        for (val, lbl) in [("8", "8 (Default)"), ("7", "7"), ("6", "6"), ("5", "5 (Console)")] {
                            ui.selectable_value(&mut self.rt.render_threads, val.to_owned(), lbl);
                        }
                    });
            },
        );

        let max_cpu = self.specs.logical_cores.clamp(1, 32);
        let max_str = max_cpu.to_string();
        runtime_row(
            ui,
            "Pipeline Compilation Threads",
            "LARP_PRELOAD_THREADS / LARP_PIPELINE_WORKERS",
            Impact::MediumFps,
            "Number of background worker threads compiling D3D12 shader pipelines (PSOs) during startup and preload.",
            "Defaults to your CPU's maximum supported thread count for fastest shader cache builds. Lower if you want less background CPU load.",
            &mut self.inspector,
            |ui| {
                let cur_lbl = if self.rt.pipeline_threads.is_empty() || self.rt.pipeline_threads == max_str {
                    format!("{max_cpu} (Max)")
                } else {
                    self.rt.pipeline_threads.clone()
                };
                egui::ComboBox::from_id_salt("rt_pipeline_threads")
                    .width(192.0)
                    .selected_text(cur_lbl)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.rt.pipeline_threads,
                            max_str.clone(),
                            format!("{max_cpu} (Max)"),
                        );
                        for &n in &[24usize, 16, 12, 8, 6, 4, 2] {
                            if n < max_cpu {
                                ui.selectable_value(&mut self.rt.pipeline_threads, n.to_string(), format!("{n}"));
                            }
                        }
                    });
            },
        );

        runtime_row(
            ui,
            "In-World Pipeline Threads",
            "LARP_IN_WORLD_PIPELINE_WORKERS",
            Impact::MediumFps,
            "Number of shader pipeline compiler threads kept active while in-world (streaming new areas).",
            "Defaults to your CPU's maximum thread count to clear queued pipelines quickly. Lower to 8-12 if you notice CPU contention while playing.",
            &mut self.inspector,
            |ui| {
                let cur_lbl = if self.rt.in_world_pipeline_threads.is_empty() || self.rt.in_world_pipeline_threads == max_str {
                    format!("{max_cpu} (Max)")
                } else {
                    self.rt.in_world_pipeline_threads.clone()
                };
                egui::ComboBox::from_id_salt("rt_in_world_pipeline_threads")
                    .width(192.0)
                    .selected_text(cur_lbl)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.rt.in_world_pipeline_threads,
                            max_str.clone(),
                            format!("{max_cpu} (Max)"),
                        );
                        for &n in &[24usize, 16, 12, 8, 6, 4, 2] {
                            if n < max_cpu {
                                ui.selectable_value(
                                    &mut self.rt.in_world_pipeline_threads,
                                    n.to_string(),
                                    format!("{n}"),
                                );
                            }
                        }
                    });
            },
        );

        runtime_row(
            ui,
            "Texture Event Threads",
            "LARP_TEXEVENT_THREADS",
            Impact::Smoothness,
            "Background worker threads processing streamed texture upload & mip-residency events.",
            "Auto works well on most CPUs; set 8 or 16 on high-core-count CPUs (16-32 threads) for faster texture pop-in resolution.",
            &mut self.inspector,
            |ui| {
                let cur_lbl = if self.rt.texevent_threads.is_empty() {
                    "Auto".to_owned()
                } else {
                    self.rt.texevent_threads.clone()
                };
                egui::ComboBox::from_id_salt("rt_texevent_threads")
                    .width(192.0)
                    .selected_text(cur_lbl)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.rt.texevent_threads, String::new(), "Auto");
                        for &n in &[32usize, 24, 16, 12, 8, 4, 2] {
                            if n <= max_cpu {
                                ui.selectable_value(&mut self.rt.texevent_threads, n.to_string(), format!("{n}"));
                            }
                        }
                    });
            },
        );

        runtime_row(
            ui,
            "Deferred Command Lists",
            "LARP_DEFER_LISTS",
            Impact::BigFps,
            "Decouples game command recording from D3D12 translation onto 8 worker threads so the GPU stays at 100% while driving fast.",
            "Keep Enabled (+6.8% city FPS and eliminates GPU usage dips during fast driving).",
            &mut self.inspector,
            |ui| { toggle_switch(ui, &mut self.rt.defer_lists); },
        );

        runtime_row(
            ui,
            "Skip Intro Movies",
            "LARP_SKIP_INTRO",
            Impact::Utility,
            "Skips boot logo Bink videos so the game reaches the menu faster.",
            "Keep Enabled for fast startup; turn Off to watch boot intros.",
            &mut self.inspector,
            |ui| { toggle_switch(ui, &mut self.rt.skip_intro); },
        );

        runtime_row(
            ui,
            "WASAPI Audio Bridge (Dolby / APO)",
            "LARP_AUDIO_WASAPI",
            Impact::Utility,
            "Routes game audio through Windows shared-mode WASAPI so Dolby Digital Plus, Atmos, Equalizer APO, and headset DSPs stay active.",
            "Keep Enabled for Dolby / EQ APO effects; turn Off to pass raw Windows Spatial Audio directly.",
            &mut self.inspector,
            |ui| { toggle_switch(ui, &mut self.rt.audio_wasapi); },
        );

        runtime_row(
            ui,
            "Even Frame Pacing",
            "LARP_EVEN_PACING",
            Impact::Smoothness,
            "Smooths frame delivery intervals to eliminate micro-jitter and improve 1% lows.",
            "Keep Enabled for noticeably smoother motion even at 40-55 FPS.",
            &mut self.inspector,
            |ui| { toggle_switch(ui, &mut self.rt.even_pacing); },
        );

        runtime_row(
            ui,
            "Performance Overlay (F9)",
            "LARP_PERF_OVERLAY",
            Impact::Utility,
            "Displays live FPS, frametime graph, CPU/GPU/VRAM bottleneck 'Limit', RAM, VRAM, and pipelines.",
            "Press F9 anytime in-game to show or hide it.",
            &mut self.inspector,
            |ui| { toggle_switch(ui, &mut self.rt.perf_overlay); },
        );

        runtime_row(
            ui,
            "Title Memory Reporting",
            "LARP_TITLE_MEMORY",
            Impact::Ram,
            "Controls whether the title sees only its own memory ('Title') or the whole host process ('Process').",
            "Use 'Title' so driver & layer overhead doesn't trigger false low-memory LOD drops.",
            &mut self.inspector,
            |ui| {
                egui::ComboBox::from_id_salt("rt_title_mem")
                    .width(192.0)
                    .selected_text(format_choice(&self.rt.title_memory_mode))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.rt.title_memory_mode, "title".to_owned(), "Title");
                        ui.selectable_value(&mut self.rt.title_memory_mode, "process".to_owned(), "Process");
                    });
            },
        );

        runtime_row(
            ui,
            "Startup Pipeline Hold",
            "LARP_PIPELINE_HOLD",
            Impact::Smoothness,
            "Pre-warms shaders at startup so gameplay runs without shader compilation freezes.",
            "'All' gives the smoothest gameplay; 'Drawn' boots faster.",
            &mut self.inspector,
            |ui| {
                egui::ComboBox::from_id_salt("rt_hold")
                    .width(192.0)
                    .selected_text(format_choice(&self.rt.pipeline_hold))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.rt.pipeline_hold, "all".to_owned(), "All");
                        ui.selectable_value(&mut self.rt.pipeline_hold, "drawn".to_owned(), "Drawn");
                        ui.selectable_value(&mut self.rt.pipeline_hold, "off".to_owned(), "Off");
                    });
            },
        );

        runtime_row(
            ui,
            "Async Pipeline Compile",
            "LARP_COMPILE_ASYNC / WAIT_MS",
            Impact::Smoothness,
            "Compiles unseen shaders in the background instead of stalling the render thread.",
            "4 ms wait prevents 1-frame pop-in while keeping frametimes smooth; 1 ms minimizes stutter.",
            &mut self.inspector,
            |ui| {
                toggle_switch(ui, &mut self.rt.compile_async);
                if self.rt.compile_async {
                    ui.add_space(6.0);
                    egui::ComboBox::from_id_salt("rt_wait_ms")
                        .width(96.0)
                        .selected_text(format!("{} ms", self.rt.pipeline_wait_ms))
                        .show_ui(ui, |ui| {
                            for ms in ["0", "1", "2", "4", "8"] {
                                ui.selectable_value(&mut self.rt.pipeline_wait_ms, ms.to_owned(), format!("{ms} ms"));
                            }
                        });
                }
            },
        );

        runtime_row(
            ui,
            "Resident Pipeline Cap",
            "LARP_DRAWN_PIPELINE_LIMIT",
            Impact::Ram,
            "Caps how many previously-used graphics pipelines stay resident in host RAM during warmup.",
            "5120 is balanced for 32 GB PCs; 3072 saves extra RAM on 16 GB systems.",
            &mut self.inspector,
            |ui| {
                let cur_lbl = match self.rt.drawn_pipeline_limit.as_str() {
                    "" => "Default",
                    "3072" => "3072 (Low RAM)",
                    "5120" => "5120 (Balanced)",
                    "8192" => "8192 (High RAM)",
                    other => other,
                };
                egui::ComboBox::from_id_salt("rt_pso_cap")
                    .width(192.0)
                    .selected_text(cur_lbl)
                    .show_ui(ui, |ui| {
                        for (val, lbl) in [("3072", "3072 (Low RAM)"), ("5120", "5120 (Balanced)"), ("8192", "8192 (High RAM)"), ("", "Default")] {
                            ui.selectable_value(&mut self.rt.drawn_pipeline_limit, val.to_owned(), lbl);
                        }
                    });
            },
        );

        runtime_row(
            ui,
            "Stream Pool VRAM Budget",
            "--stream-budget (MB)",
            Impact::Vram,
            "Lowers the title's streaming VRAM pool while protecting vehicles, buildings, and geometry at >= 85%.",
            "Leave blank on 16 GB+ GPUs. Set 3072-4096 on 8-12 GB cards to prevent VRAM spill.",
            &mut self.inspector,
            |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.rt.stream_budget_mb).desired_width(140.0).hint_text("Auto / Full"));
            },
        );

        runtime_row(
            ui,
            "Unused Mip Cache Cap",
            "LARP_KEPT_MIPS_MB",
            Impact::Vram,
            "Caps how much VRAM holds recently-evicted textures for instant re-use.",
            "Leave blank for automatic DXGI budget scaling.",
            &mut self.inspector,
            |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.rt.kept_mips_mb).desired_width(140.0).hint_text("Auto"));
            },
        );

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

        runtime_row(
            ui,
            "RT Pool / Detile Workers / Game TAA",
            "LARP_RT_POSITIONS_MB / TEXTURE_WORKERS / KEEP_GAME_TAA",
            Impact::Utility,
            "Advanced overrides for RT triangle pool size (default 512 MB), detile worker threads, and title TAA.",
            "Leave blank & unchecked unless troubleshooting.",
            &mut self.inspector,
            |ui| {
                toggle_switch(ui, &mut self.rt.keep_game_taa);
                ui.label(RichText::new("TAA").size(12.0).color(TEXT_SECONDARY));
                ui.add(egui::TextEdit::singleline(&mut self.rt.texture_workers).desired_width(58.0).hint_text("Threads"));
                ui.add(egui::TextEdit::singleline(&mut self.rt.rt_positions_mb).desired_width(64.0).hint_text("512"));
            },
        );
    }

    fn ui_display(&mut self, ui: &mut egui::Ui) {
        ui.label(bold_text("Display & Upscaling", 22.0, TEXT_PRIMARY));
        ui.add_space(2.0);
        ui.label(
            RichText::new("Core F10 picture settings — biggest levers for FPS, sharpness, and input latency.")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(14.0);

        for s in SETTINGS.iter().filter(|s| s.page == Page::Picture) {
            setting_row_f10(ui, s, &mut self.values, &mut self.inspector);
        }
    }

    fn spawn_reshade_fetch(&self, ctx: &egui::Context) {
        let state = Arc::clone(&self.reshade_catalog);
        let ctx = ctx.clone();
        {
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            if g.busy {
                return;
            }
            g.busy = true;
            g.error = false;
            g.status = "Fetching community catalog from crosire/reshade-shaders...".to_owned();
        }
        std::thread::spawn(move || {
            #[cfg(windows)]
            use std::os::windows::process::CommandExt;
            let mut cmd = Command::new("curl.exe");
            cmd.args([
                "-fsSL",
                "--connect-timeout",
                "15",
                "--max-time",
                "30",
                "https://raw.githubusercontent.com/crosire/reshade-shaders/list/EffectPackages.ini",
            ]);
            #[cfg(windows)]
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            let res = cmd.output();
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            g.busy = false;
            match res {
                Ok(out) if out.status.success() => {
                    let text = String::from_utf8_lossy(&out.stdout);
                    let mut packs = Vec::new();
                    let mut cur: Option<CommunityPack> = None;
                    for raw in text.lines() {
                        let line = raw.trim();
                        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                            continue;
                        }
                        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                            if let Some(p) = cur.take() && !p.name.is_empty() {
                                packs.push(p);
                            }
                            cur = Some(CommunityPack {
                                id: sec.trim().to_owned(),
                                name: String::new(),
                                description: String::new(),
                                selected: false,
                            });
                            continue;
                        }
                        if let (Some((k, v)), Some(p)) = (line.split_once('='), cur.as_mut()) {
                            match k.trim() {
                                "PackageName" => p.name = v.trim().to_owned(),
                                "PackageDescription" => p.description = v.trim().to_owned(),
                                "Enabled" | "Required" if v.trim() == "1" => p.selected = true,
                                _ => {}
                            }
                        }
                    }
                    if let Some(p) = cur && !p.name.is_empty() {
                        packs.push(p);
                    }
                    let count = packs.len();
                    g.packs = packs;
                    g.status = format!("Loaded {count} community shader packs.");
                    g.error = false;
                }
                Ok(out) => {
                    g.status = format!(
                        "Catalog fetch failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    );
                    g.error = true;
                }
                Err(e) => {
                    g.status = format!("Could not run curl.exe: {e}");
                    g.error = true;
                }
            }
            ctx.request_repaint();
        });
    }

    fn spawn_reshade_cli(&self, ctx: &egui::Context, args: Vec<String>, label: String) {
        let larp = self.rt.larp_exe.trim().to_owned();
        let state = Arc::clone(&self.reshade_catalog);
        let ctx = ctx.clone();
        if !Path::new(&larp).is_file() {
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            g.status = "Set larp.exe in Paths & Files first.".to_owned();
            g.error = true;
            return;
        }
        {
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            if g.busy {
                return;
            }
            g.busy = true;
            g.error = false;
            g.status = label;
        }
        std::thread::spawn(move || {
            #[cfg(windows)]
            use std::os::windows::process::CommandExt;
            let mut cmd = Command::new(&larp);
            cmd.arg("reshade");
            for a in &args {
                cmd.arg(a);
            }
            #[cfg(windows)]
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            let res = cmd.output();
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            g.busy = false;
            match res {
                Ok(out) if out.status.success() => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let last = stdout
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("Done.");
                    g.status = last.trim().to_owned();
                    g.error = false;
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr);
                    g.status = format!("Failed: {}", err.trim());
                    g.error = true;
                }
                Err(e) => {
                    g.status = format!("Could not run larp.exe: {e}");
                    g.error = true;
                }
            }
            ctx.request_repaint();
        });
    }

    fn ui_reshade(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.label(RichText::new("ReShade & Community Shaders").size(20.0).strong().color(TEXT_PRIMARY));
        ui.label(
            RichText::new("Built-in live ReShadeFX presets/sliders (~0 FPS cost) plus 1-click community shader packs for ReShade64.dll. Everything here is also toggleable in F10 -> [ReShade].")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(12.0);

        for s in SETTINGS.iter().filter(|s| s.page == Page::ReShade) {
            setting_row_f10(ui, s, &mut self.values, &mut self.inspector);
            ui.add_space(4.0);
        }

        ui.add_space(16.0);
        ui.label(RichText::new("Community ReShade Shader Packs (crosire/reshade-shaders)").size(15.5).strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);

        // Status of ReShade64.dll + installed shaders beside larp.exe
        let larp_dir = Path::new(self.rt.larp_exe.trim()).parent().map(Path::to_path_buf);
        let dll_ready = larp_dir.as_ref().is_some_and(|d| {
            d.join("reshade").join("ReShade64.dll").is_file()
                || d.parent()
                    .and_then(|p| p.parent())
                    .and_then(|p| p.parent())
                    .is_some_and(|r| r.join("reshade").join("ReShade64.dll").is_file())
        });
        let shaders_installed = larp_dir
            .as_ref()
            .is_some_and(|d| d.join("reshade-shaders").join("Shaders").is_dir());

        egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(if dll_ready { "ReShade64.dll: READY" } else { "ReShade64.dll: MISSING" })
                            .size(12.0)
                            .strong()
                            .color(if dll_ready { XBOX_GREEN_ACCENT } else { WARN_AMBER }),
                    );
                    ui.label(RichText::new("  |  ").color(TEXT_MUTED));
                    ui.label(
                        RichText::new(if shaders_installed {
                            "Shaders folder: INSTALLED"
                        } else {
                            "Shaders folder: Not installed yet"
                        })
                        .size(12.0)
                        .color(if shaders_installed { XBOX_GREEN_ACCENT } else { TEXT_SECONDARY }),
                    );
                });
                ui.add_space(10.0);

                let (busy, status_text, is_err, has_packs, selected_ids) = {
                    let g = self.reshade_catalog.lock().unwrap_or_else(|e| e.into_inner());
                    let ids: Vec<String> = g.packs.iter().filter(|p| p.selected).map(|p| p.id.clone()).collect();
                    (g.busy, g.status.clone(), g.error, !g.packs.is_empty(), ids)
                };

                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(RichText::new("Fetch Catalog").size(12.5).color(TEXT_PRIMARY))
                                .fill(BG_ELEVATED)
                                .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                                .corner_radius(CornerRadius::same(5)),
                        )
                        .clicked()
                    {
                        self.spawn_reshade_fetch(ctx);
                    }
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(RichText::new("Install Recommended (5 packs)").size(12.5).color(Color32::WHITE))
                                .fill(XBOX_GREEN)
                                .corner_radius(CornerRadius::same(5)),
                        )
                        .clicked()
                    {
                        self.spawn_reshade_cli(
                            ctx,
                            vec!["install".to_owned(), "recommended".to_owned()],
                            "Downloading & installing recommended packs (Standard, SweetFX, qUINT, AstrayFX, iMMERSE)...".to_owned(),
                        );
                    }
                    if has_packs
                        && !selected_ids.is_empty()
                        && ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(
                                    RichText::new(format!("Install Selected ({})", selected_ids.len()))
                                        .size(12.5)
                                        .color(Color32::WHITE),
                                )
                                .fill(XBOX_GREEN_HOVER)
                                .corner_radius(CornerRadius::same(5)),
                            )
                            .clicked()
                    {
                        let mut args = vec!["install".to_owned()];
                        args.extend(selected_ids.clone());
                        self.spawn_reshade_cli(
                            ctx,
                            args,
                            format!("Downloading & installing {} selected pack(s)...", selected_ids.len()),
                        );
                    }
                    if shaders_installed
                        && ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(RichText::new("Remove Shaders").size(12.5).color(ERR_RED))
                                    .fill(BG_ELEVATED)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(5)),
                            )
                            .clicked()
                    {
                        self.spawn_reshade_cli(
                            ctx,
                            vec!["remove".to_owned()],
                            "Removing reshade-shaders...".to_owned(),
                        );
                    }
                });

                if !status_text.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(&status_text)
                            .size(12.0)
                            .color(if is_err { ERR_RED } else { XBOX_GREEN_ACCENT }),
                    );
                }

                if has_packs {
                    ui.add_space(8.0);
                    let mut g = self.reshade_catalog.lock().unwrap_or_else(|e| e.into_inner());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Filter:").size(12.0).color(TEXT_MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut g.filter)
                                .hint_text("Search shader packs (e.g. SweetFX, qUINT, iMMERSE, OtisFX)...")
                                .desired_width(340.0),
                        );
                    });
                    ui.add_space(6.0);
                    let q = g.filter.trim().to_ascii_lowercase();
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for p in &mut g.packs {
                            if !q.is_empty()
                                && !p.name.to_ascii_lowercase().contains(&q)
                                && !p.description.to_ascii_lowercase().contains(&q)
                                && !p.id.to_ascii_lowercase().contains(&q)
                            {
                                continue;
                            }
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut p.selected, RichText::new(format!("[{}] {}", p.id, p.name)).size(12.5).color(TEXT_PRIMARY));
                            });
                            if !p.description.is_empty() {
                                ui.label(RichText::new(format!("      {}", p.description)).size(11.0).color(TEXT_MUTED));
                            }
                            ui.add_space(2.0);
                        }
                    });
                }
            });
    }

    fn ui_overlay(&mut self, ui: &mut egui::Ui) {
        ui.label(bold_text("Overlay & Stats (F9)", 22.0, TEXT_PRIMARY));
        ui.add_space(2.0);
        ui.label(
            RichText::new("Choose a quick F9 stats layout (FPS Only -> All) or switch to Custom to toggle individual hardware, FPS, graph, CPU/GPU, VRAM pool, and RT/Upscaler rows.")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(12.0);

        ui.horizontal_wrapped(|ui| {
            let cur = self
                .values
                .get("stats_preset")
                .cloned()
                .unwrap_or_else(|| "default".to_owned());
            for (val, title) in [
                ("fps only", "FPS Only"),
                ("compact", "Compact"),
                ("standard", "Standard"),
                ("all", "All Stats (Full)"),
                ("custom", "Custom"),
            ] {
                let active = cur.as_str() == val || (cur.as_str() == "default" && val == "all");
                if ui
                    .add(
                        egui::Button::new(bold_text(
                            title,
                            12.5,
                            if active { BG_CANVAS } else { TEXT_PRIMARY },
                        ))
                        .fill(if active { XBOX_GREEN } else { BG_SURFACE })
                        .stroke(Stroke::new(1.0_f32, if active { XBOX_GREEN_ACCENT } else { BORDER_SUBTLE }))
                        .corner_radius(CornerRadius::same(14)),
                    )
                    .clicked()
                {
                    self.values.insert("stats_preset".to_owned(), val.to_owned());
                }
            }
        });
        ui.add_space(12.0);

        for s in SETTINGS.iter().filter(|s| s.page == Page::Overlay) {
            setting_row_f10(ui, s, &mut self.values, &mut self.inspector);
        }
    }

    fn ui_graphics(&mut self, ui: &mut egui::Ui) {
        ui.label(bold_text("Graphics, Ray Tracing & LOD", 22.0, TEXT_PRIMARY));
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
                let base_dir = runtimes::runtime_base_dir(&self.rt);
                let plan = runtimes::RuntimePlan::for_specs(&self.specs);
                let status = runtimes::RuntimeStatus::scan(&base_dir, &self.rt);
                let dl = self.runtime_dl.lock().unwrap_or_else(|e| e.into_inner()).clone();

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("AUTOMATIC RUNTIME DOWNLOADER (D3D12 / FSR / DLSS)")
                            .size(10.5)
                            .strong()
                            .color(XBOX_GREEN_ACCENT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("Target folder: {}", base_dir.display()))
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Detected {} ({:.1} GB) — Recommended: {}",
                        self.specs.gpu_name, self.specs.vram_gb, plan.summary
                    ))
                    .size(12.0)
                    .color(TEXT_SECONDARY),
                );
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    let badge = |ui: &mut egui::Ui, name: &str, ok: bool| {
                        let (txt, col) = if ok { ("Installed", MINT_OK) } else { ("Missing", WARN_AMBER) };
                        ui.label(RichText::new(format!("{name}:")).size(12.0).color(TEXT_MUTED));
                        ui.label(RichText::new(txt).size(12.0).strong().color(col));
                        ui.add_space(14.0);
                    };
                    badge(ui, "D3D12 1.620.2", status.d3d12_ok);
                    badge(ui, "AMD FSR 4", status.fsr_ok);
                    badge(ui, "NVIDIA DLSS", status.dlss_ok && status.streamline_ok);
                });

                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !dl.busy,
                            egui::Button::new(
                                RichText::new("Download for My PC")
                                    .strong()
                                    .size(12.5)
                                    .color(Color32::WHITE),
                            )
                            .fill(XBOX_GREEN)
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        let missing = status.missing_for(&plan);
                        let to_get = if missing.is_empty() { plan.kinds.clone() } else { missing };
                        let force = status.missing_for(&plan).is_empty();
                        runtimes::start_download(Arc::clone(&self.runtime_dl), base_dir.clone(), to_get, force);
                    }
                    if ui.add_enabled(!dl.busy, egui::Button::new("D3D12 1.620.2")).clicked() {
                        runtimes::start_download(
                            Arc::clone(&self.runtime_dl),
                            base_dir.clone(),
                            vec![runtimes::RuntimeKind::D3d12],
                            true,
                        );
                    }
                    if ui.add_enabled(!dl.busy, egui::Button::new("AMD FSR 4 + FG + RR")).clicked() {
                        runtimes::start_download(
                            Arc::clone(&self.runtime_dl),
                            base_dir.clone(),
                            vec![runtimes::RuntimeKind::Fsr],
                            true,
                        );
                    }
                    if ui.add_enabled(!dl.busy, egui::Button::new("NVIDIA DLSS + Streamline")).clicked() {
                        runtimes::start_download(
                            Arc::clone(&self.runtime_dl),
                            base_dir.clone(),
                            vec![runtimes::RuntimeKind::Dlss],
                            true,
                        );
                    }
                });

                if dl.busy || !dl.current_step.is_empty() {
                    ui.add_space(8.0);
                    if dl.busy {
                        ui.add(
                            egui::ProgressBar::new(dl.progress)
                                .desired_height(14.0)
                                .text(&dl.current_step),
                        );
                    } else {
                        let col = if dl.finished_ok == Some(false) { ERR_RED } else { MINT_OK };
                        ui.label(RichText::new(&dl.current_step).size(12.0).color(col));
                    }
                }
                if !dl.log.is_empty() {
                    ui.add_space(4.0);
                    for line in dl.log.iter().rev().take(4).rev() {
                        ui.label(RichText::new(line).size(11.0).color(TEXT_MUTED));
                    }
                }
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

    fn ui_autoconfig_modal(&mut self, ctx: &egui::Context) {
        let plan = self.specs.recommend_plan();
        egui::Area::new(egui::Id::new("autoconfig_backdrop"))
            .fixed_pos(Pos2::ZERO)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let screen = ctx.screen_rect();
                ui.painter().rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(6, 6, 12, 195));
            });

        egui::Window::new("Auto-Configure for Your PC")
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(620.0, 500.0))
            .frame(
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(egui::Margin::same(24)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    draw_xbox_mark(ui, 30.0);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("PC Hardware Auto-Config")
                                .size(19.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.label(
                            RichText::new("Detected via native Windows DXGI / CPUID — zero external tools")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                });

                ui.add_space(16.0);

                // Detected Specs Grid Card
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        let spec_row = |ui: &mut egui::Ui, label: &str, value: String| {
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [76.0, 18.0],
                                    egui::Label::new(RichText::new(label).size(12.0).strong().color(TEXT_MUTED)),
                                );
                                ui.label(RichText::new(value).size(12.5).color(TEXT_PRIMARY));
                            });
                        };
                        spec_row(
                            ui,
                            "GPU",
                            format!("{}  ({:.1} GB VRAM)", self.specs.gpu_name, self.specs.vram_gb),
                        );
                        spec_row(
                            ui,
                            "CPU",
                            format!("{}  ({} threads)", self.specs.cpu_name, self.specs.logical_cores),
                        );
                        spec_row(ui, "RAM", format!("{:.1} GB System Memory", self.specs.ram_gb));
                        spec_row(
                            ui,
                            "Display",
                            format!(
                                "{}x{} @ {} Hz",
                                self.specs.display_w, self.specs.display_h, self.specs.refresh_hz
                            ),
                        );
                    });

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("RECOMMENDED:").size(11.0).strong().color(TEXT_MUTED));
                    ui.label(RichText::new(&plan.headline).size(13.5).strong().color(MINT_OK));
                });
                ui.add_space(6.0);

                egui::Frame::new()
                    .fill(BG_SELECTED)
                    .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        for reason in &plan.reasons {
                            ui.label(RichText::new(format!("•  {reason}")).size(12.0).color(TEXT_PRIMARY));
                            ui.add_space(2.0);
                        }
                    });

                let rt_base = runtimes::runtime_base_dir(&self.rt);
                let rt_plan = runtimes::RuntimePlan::for_specs(&self.specs);
                let rt_missing = runtimes::RuntimeStatus::scan(&rt_base, &self.rt).missing_for(&rt_plan);
                ui.add_space(10.0);
                if rt_missing.is_empty() {
                    ui.label(
                        RichText::new(format!("✓  Required runtimes already installed ({})", rt_plan.summary))
                            .size(12.0)
                            .color(MINT_OK),
                    );
                } else {
                    let missing_names: Vec<&str> = rt_missing.iter().map(|k| k.label()).collect();
                    ui.checkbox(
                        &mut self.autoconfig_download_runtimes,
                        RichText::new(format!(
                            "Auto-download & configure missing runtimes: {}",
                            missing_names.join(" + ")
                        ))
                        .size(12.0)
                        .color(MINT_OK),
                    );
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if ui
                            .add_sized(
                                [216.0, 38.0],
                                egui::Button::new(
                                    RichText::new("Apply Recommended Settings")
                                        .strong()
                                        .size(13.0)
                                        .color(Color32::WHITE),
                                )
                                .fill(XBOX_GREEN)
                                .corner_radius(CornerRadius::same(19)),
                            )
                            .clicked()
                        {
                            let applied = self.specs.apply_auto_config(&mut self.rt, &mut self.values);
                            self.selected_preset = None;
                            if self.autoconfig_download_runtimes && !rt_missing.is_empty() {
                                runtimes::start_download(
                                    Arc::clone(&self.runtime_dl),
                                    rt_base.clone(),
                                    rt_missing.clone(),
                                    false,
                                );
                            }
                            match self.save_all() {
                                Ok(()) => {
                                    self.status = if self.autoconfig_download_runtimes && !rt_missing.is_empty() {
                                        format!("Auto-configured: {} — downloading runtimes...", applied.headline)
                                    } else {
                                        format!("Auto-configured: {} (saved)", applied.headline)
                                    };
                                    self.status_error = false;
                                }
                                Err(e) => {
                                    self.status = format!("Auto-configured (save failed: {e})");
                                    self.status_error = true;
                                }
                            }
                            self.show_autoconfig = false;
                        }

                        if ui
                            .add_sized(
                                [92.0, 38.0],
                                egui::Button::new(RichText::new("Cancel").size(12.5).color(TEXT_SECONDARY))
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(19)),
                            )
                            .clicked()
                        {
                            self.show_autoconfig = false;
                        }
                    });
                });
            });
    }
}

fn install_native_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let regular_bytes = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf").ok();
    let semibold_bytes = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf")
        .or_else(|_| std::fs::read(r"C:\Windows\Fonts\segoeuib.ttf"))
        .ok();

    if let Some(bytes) = regular_bytes {
        fonts.font_data.insert(
            "segoe_ui".to_owned(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".to_owned());
    }

    let mut sb_list = Vec::new();
    if let Some(bytes) = semibold_bytes {
        fonts.font_data.insert(
            "segoe_ui_semibold".to_owned(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        sb_list.push("segoe_ui_semibold".to_owned());
    }
    if let Some(prop) = fonts.families.get(&egui::FontFamily::Proportional) {
        sb_list.extend(prop.iter().cloned());
    }
    fonts.families.insert(semibold_family(), sb_list);

    ctx.set_fonts(fonts);
}

fn configure_xbox_fluent_theme(ctx: &egui::Context) {
    install_native_fonts(ctx);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.combo_height = 280.0;
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(13.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(13.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(20.0, semibold_family()),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(11.5, egui::FontFamily::Proportional),
    );

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG_CANVAS;
    v.window_fill = BG_SIDEBAR;
    v.extreme_bg_color = Color32::from_rgb(24, 24, 34);
    v.faint_bg_color = BG_SURFACE;
    v.selection.bg_fill = XBOX_GREEN;
    v.selection.stroke = Stroke::new(1.0_f32, XBOX_GREEN_ACCENT);

    v.widgets.noninteractive.bg_fill = BG_SURFACE;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SECONDARY);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(7);

    v.widgets.inactive.bg_fill = Color32::from_rgb(28, 28, 40);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    v.widgets.inactive.corner_radius = CornerRadius::same(7);

    v.widgets.hovered.bg_fill = BG_HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.hovered.corner_radius = CornerRadius::same(7);

    v.widgets.active.bg_fill = XBOX_GREEN_HOVER;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, XBOX_GREEN_ACCENT);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.active.corner_radius = CornerRadius::same(7);

    style.visuals = v;
    ctx.set_style(style);
}

#[cfg(test)]
mod ui_format_tests {
    use super::{format_choice, format_label};

    #[test]
    fn capitalizes_choices_and_preserves_acronyms_and_numbers() {
        assert_eq!(format_choice("default"), "Default");
        assert_eq!(format_choice("ultra quality"), "Ultra Quality");
        assert_eq!(format_choice("fsr"), "FSR");
        assert_eq!(format_choice("dlss"), "DLSS");
        assert_eq!(format_choice("fps only"), "FPS Only");
        assert_eq!(format_choice("1 level down"), "1 Level Down");
        assert_eq!(format_choice("3840x2160"), "3840x2160");
        assert_eq!(format_choice("default (English)"), "Default (English)");
        assert_eq!(format_choice("off"), "Off");
        assert_eq!(format_choice("on"), "On");
        assert_eq!(format_label("frame-rate cap"), "Frame-rate cap");
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("LARP Launcher")
            .with_icon(Arc::new(make_larp_icon()))
            .with_inner_size(Vec2::new(1180.0, 740.0))
            .with_min_inner_size(Vec2::new(960.0, 620.0)),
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
