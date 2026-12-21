//! Beginner-friendly metadata, performance impact badges, categories, and
//! one-click presets for all F10 settings and runtime performance switches.

use std::collections::BTreeMap;

use eframe::egui::Color32;

/// Performance / quality impact badge shown beside every setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Impact {
    BigFps,
    MediumFps,
    Smoothness,
    Vram,
    Ram,
    Latency,
    Visual,
    Utility,
}

impl Impact {
    pub const fn label(self) -> &'static str {
        match self {
            Impact::BigFps => "++ FPS",
            Impact::MediumFps => "+ FPS",
            Impact::Smoothness => "Smoothness",
            Impact::Vram => "VRAM",
            Impact::Ram => "RAM",
            Impact::Latency => "Latency",
            Impact::Visual => "Visual",
            Impact::Utility => "Utility",
        }
    }

    pub const fn color(self) -> Color32 {
        match self {
            Impact::BigFps => Color32::from_rgb(46, 204, 113),
            Impact::MediumFps => Color32::from_rgb(88, 214, 141),
            Impact::Smoothness => Color32::from_rgb(52, 152, 219),
            Impact::Vram => Color32::from_rgb(243, 156, 18),
            Impact::Ram => Color32::from_rgb(155, 89, 182),
            Impact::Latency => Color32::from_rgb(26, 188, 156),
            Impact::Visual => Color32::from_rgb(149, 165, 166),
            Impact::Utility => Color32::from_rgb(127, 140, 141),
        }
    }
}

/// Grouping for the Graphics / Advanced tab (all `[untested]` F10 settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    RayTracing,
    Water,
    ShadowsLighting,
    LodPopIn,
    TexturesModels,
    EngineMisc,
}

impl Group {
    pub const ALL: [Group; 6] = [
        Group::RayTracing,
        Group::Water,
        Group::ShadowsLighting,
        Group::LodPopIn,
        Group::TexturesModels,
        Group::EngineMisc,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Group::RayTracing => "Ray Tracing & Reflections",
            Group::Water => "Water Quality & Reflections",
            Group::ShadowsLighting => "Shadows, Lighting & Volumetrics",
            Group::LodPopIn => "Draw Distance, LOD & Anti-Pop-In",
            Group::TexturesModels => "Textures, Characters, Trees & Effects",
            Group::EngineMisc => "Engine & Miscellaneous",
        }
    }
}

/// Plain-English guidance + structured 0..=3 impact meters for any F10 setting key.
pub struct SettingGuide {
    pub group: Group,
    /// 0 = none, 1 = low, 2 = medium, 3 = high
    pub fps_impact: u8,
    pub vram_impact: u8,
    pub ram_impact: u8,
    pub tip: &'static str,
}

impl SettingGuide {
    const fn new(group: Group, impact: Impact, tip: &'static str) -> Self {
        let (fps, vram, ram) = match impact {
            Impact::BigFps => (3, 1, 0),
            Impact::MediumFps => (2, 1, 0),
            Impact::Smoothness => (2, 0, 0),
            Impact::Vram => (1, 3, 1),
            Impact::Ram => (0, 0, 3),
            Impact::Latency | Impact::Visual | Impact::Utility => (0, 0, 0),
        };
        Self {
            group,
            fps_impact: fps,
            vram_impact: vram,
            ram_impact: ram,
            tip,
        }
    }
}

pub fn guide_for(key: &str) -> SettingGuide {
    let (group, impact, tip) = guide_parts(key);
    SettingGuide::new(group, impact, tip)
}

fn guide_parts(key: &str) -> (Group, Impact, &'static str) {
    match key {
        // ---- Picture (Core F10) ----
        "resolution" => (
            Group::EngineMisc,
            Impact::BigFps,
            "Biggest GPU cost. Lowering from 4K to 1440p or 1080p massively increases FPS. Needs restart.",
        ),
        "frame_rate" => (
            Group::EngineMisc,
            Impact::Smoothness,
            "Sets the title's FPS target (console default is 30). Set to 60 for smooth PC gameplay.",
        ),
        "upscaler" => (
            Group::EngineMisc,
            Impact::BigFps,
            "Use FSR on AMD GPUs (FSR 4 on RX 9000) or DLSS on NVIDIA GPUs. Much faster and sharper than 'off'.",
        ),
        "upscaler_mode" => (
            Group::EngineMisc,
            Impact::BigFps,
            "Ultra Quality = 0.77x near-native; Quality = 0.67x (+35% FPS); Balanced = 0.58x (+50% FPS); Performance = 0.5x (+70% FPS). Best single FPS slider.",
        ),
        "upscaler_sharpening" => (
            Group::EngineMisc,
            Impact::Visual,
            "Crisps up FSR/DLSS/XeSS output at near-zero FPS cost. 0.2 to 0.7 removes softness without oversharpening.",
        ),
        "upscaler_sharpener" => (
            Group::EngineMisc,
            Impact::Visual,
            "Sharpening filter for FSR, DLSS, and XeSS: 'fsr' uses FSR's native built-in RCAS (zero extra pass on FSR; AMD RCAS on DLSS/XeSS), 'rcas' runs HDR-safe AMD RCAS, 'cas' runs AMD CAS micro-contrast. Switches live.",
        ),
        "graphics_preset" => (
            Group::RayTracing,
            Impact::BigFps,
            "Console preset loaded at boot: PS5 Pro unlocks higher RT reflection, GI and shadow quality (recommended on 16 GB+ GPUs like RX 9070 XT). Needs restart.",
        ),
        "fsr4_model" => (
            Group::EngineMisc,
            Impact::MediumFps,
            "Selects which FSR 4 neural network provider runs: Auto, FP8 (RDNA 4 native), INT8, INT8 RDNA2, or Lite (fastest). Applies on upscaler reset.",
        ),
        "fsr_ray_regeneration" => (
            Group::RayTracing,
            Impact::Visual,
            "AMD FidelityFX ML 3-signal RT denoiser (v1.2.1): denoises Reflections, Indirect Diffuse GI, and Distant Shadows. Requires amd_fidelityfx_denoiser_dx12.dll.",
        ),
        "radiance_cache" => (
            Group::RayTracing,
            Impact::BigFps,
            "In-frame GI screen-probe radiance cache that skips ~55% of redundant RT GI rays per frame for a major FPS boost on RDNA 4. Switches live.",
        ),
        "rt_shadow_accuracy" => (
            Group::RayTracing,
            Impact::Visual,
            "Linearizes RT local shadow mask unpack and composites secondary hair/non-BVH shadows (fixes dark crushed shadows and missing hair shadows). On by default.",
        ),
        "sun_shadow_fix" => (
            Group::ShadowsLighting,
            Impact::Visual,
            "Patches sun shadow cascade 2 & 3 tile classifiers to full-tile mode to eliminate distant checkerboard shadow artifacts. Needs restart.",
        ),
        "frame_generation" => (
            Group::EngineMisc,
            Impact::BigFps,
            "Generates extra frames between real frames (2x, 3x, or 4x on FSR 4 ML MFG and DLSS). Uses precision hybrid spin-wait pacing for silky motion.",
        ),
        "frame_generator" => (
            Group::EngineMisc,
            Impact::BigFps,
            "Choose FSR on AMD cards (supports 2x/3x/4x Multi-Frame Gen on FSR 4 ML) or DLSS on NVIDIA RTX 40/50 cards.",
        ),
        "fsr_mfg_lean" => (
            Group::EngineMisc,
            Impact::Visual,
            "Controls how strongly FSR 3x/4x generated frames lean toward the nearer real frame (1-12, default 2). Higher reduces ghosting on fast pans. Live.",
        ),
        "fsr_mfg_decisive" => (
            Group::EngineMisc,
            Impact::Visual,
            "Sharpens FSR 3x/4x ML blend weights (1 = stock, 2-3 = crisper fast moving edges with less double-vision). Live.",
        ),
        "frame_pacer" => (
            Group::EngineMisc,
            Impact::Latency,
            "Title-frame D3D12 GPU pacer (Anti-Lag 2 control law): Auto keeps Anti-Lag active even during Frame Gen; GPU-Timed runs always; GPU Wait gives lowest latency.",
        ),
        "reflex" => (
            Group::EngineMisc,
            Impact::Latency,
            "NVIDIA only: reduces input lag by syncing CPU submission to the GPU. Leave off on AMD cards.",
        ),
        "anti_lag_2" => (
            Group::EngineMisc,
            Impact::Latency,
            "AMD Radeon only: lowers input latency on RDNA cards. Automatically yields if Frame Generation is on.",
        ),
        "texture_detail" => (
            Group::TexturesModels,
            Impact::Vram,
            "Keep 'full' on 16 GB+ GPUs. Set '1 level down' on 8-12 GB GPUs to cut texture VRAM by ~75% and stop stutters.",
        ),
        "scaling_mode" => (
            Group::EngineMisc,
            Impact::BigFps,
            "Only used when Upscaler is 'off'. Ignored while FSR or DLSS is active.",
        ),
        "taa" => (
            Group::EngineMisc,
            Impact::Visual,
            "Automatically turned off when FSR/DLSS is active (recommended). Leave at 'default'.",
        ),
        "motion_blur" | "motion_blur_limit" | "motion_blur_scale" => (
            Group::EngineMisc,
            Impact::Visual,
            "Turning Motion Blur 'off' makes fast driving clearer and saves a tiny bit of GPU time.",
        ),
        "borderless" => (
            Group::EngineMisc,
            Impact::Utility,
            "Borderless fullscreen gives fast Alt+Tab and clean tearing/VRR support.",
        ),
        "exposure" | "gamma" | "language" | "sync_interval" | "first_person" | "darner_mouse" => (
            Group::EngineMisc,
            Impact::Utility,
            "Preference setting with no FPS impact.",
        ),

        // ---- Ray Tracing & Reflections ----
        "reflection_quality" => (
            Group::RayTracing,
            Impact::BigFps,
            "Controls RT/surface reflection resolution & quality. Lowering to 'low'/'medium' boosts FPS; 'high'/'ultra' sharpens car & glass reflections.",
        ),
        "mirror_quality" => (
            Group::RayTracing,
            Impact::MediumFps,
            "Mirror reflection detail. Lowering saves GPU time in interiors and vehicles.",
        ),
        "bvh_quality" => (
            Group::RayTracing,
            Impact::BigFps,
            "Controls ray-tracing geometry detail (BVH). Lower = more FPS & less VRAM; High/Ultra = sharper distant RT reflections.",
        ),
        "global_illumination_quality" => (
            Group::RayTracing,
            Impact::BigFps,
            "RT Global Illumination quality. Heavy GPU cost — lowering gives a big FPS boost; 'default' matches console.",
        ),
        "rt_directional_shadows" | "rt_local_shadows" => (
            Group::RayTracing,
            Impact::BigFps,
            "Ray-traced shadows. Heavy on GPU — lowering to 'low' or 'medium' gives noticeable FPS gains.",
        ),
        "rt_lod_light_shadows" | "rt_dynamic_shadows" => (
            Group::RayTracing,
            Impact::MediumFps,
            "Extra RT shadow casters. Turning 'off' saves GPU time in dense city/night scenes.",
        ),
        "ssro_sample_count" => (
            Group::RayTracing,
            Impact::MediumFps,
            "Screen-space reflection/occlusion samples (1-8). Lower = higher FPS, higher = less noise on glossy surfaces.",
        ),

        // ---- Water ----
        "water_quality" | "water_lighting_quality" | "water_simulation_quality"
        | "water_surface_wave_sim_quality" | "water_tessellation_quality" => (
            Group::Water,
            Impact::MediumFps,
            "Affects ocean/coastal GPU cost. Lower for more FPS near beaches; High/Ultra for sharper waves & lighting.",
        ),
        "water_reflection_res_x" | "water_reflection_res_y" => (
            Group::Water,
            Impact::MediumFps,
            "Resolution of water reflections. Higher (1024x512 / 2048x1024) makes distant water reflections sharper; lower boosts coastal FPS.",
        ),
        "water_reflection_ssr" => (
            Group::Water,
            Impact::MediumFps,
            "Screen-space reflections on water. 'on' adds crisp near-shore reflections; 'off' saves GPU time.",
        ),

        // ---- Shadows & Lighting ----
        "directional_shadow_quality" | "local_shadow_quality" | "shadow_soft_shadows" => (
            Group::ShadowsLighting,
            Impact::BigFps,
            "Major GPU shadow cost. Lowering to 'medium' gives a strong FPS boost with minimal visual loss.",
        ),
        "volumetrics_quality" | "volumetrics_lighting_quality" => (
            Group::ShadowsLighting,
            Impact::BigFps,
            "Volumetric fog/clouds/light shafts. One of the heaviest GPU settings — lowering to 'low'/'medium' is a huge FPS win.",
        ),
        "volumetrics_raymarch_resolution_unclamped" => (
            Group::ShadowsLighting,
            Impact::BigFps,
            "Unclamped volumetric raymarch is very expensive. Keep 'default' or 'off' unless you have huge GPU headroom.",
        ),
        "lighting_quality"
        | "alpha_transmission"
        | "directional_screen_space_shadow_quality"
        | "shadow_alpha_shadow_quality"
        | "shadow_alpha_tinted_shadows"
        | "shadow_grass_shadows"
        | "shadow_long_shadows"
        | "shadow_particle_shadows"
        | "world_height_shadow_quality"
        | "timecycle_quality" => (
            Group::ShadowsLighting,
            Impact::MediumFps,
            "Lighting/shadow detail. Lowering helps GPU-limited scenes; leave at 'default' for console parity.",
        ),

        // ---- LOD & Anti-Pop-In ----
        "lod_scale" => (
            Group::LodPopIn,
            Impact::MediumFps,
            "Object & vehicle detail distance. Raising to 1.5 or 2 reduces pop-in (costs CPU/GPU); lowering to 0.75 boosts FPS.",
        ),
        "vehicle_hd_count" => (
            Group::LodPopIn,
            Impact::Vram,
            "How many nearby cars use full high-detail meshes at once. Raising to 6-8 cuts car pop-in; lowering saves VRAM & CPU.",
        ),
        "vehicle_lod_bias" => (
            Group::LodPopIn,
            Impact::Visual,
            "Biases when vehicles switch between low-poly and high-detail meshes. Leave 'default' or test -0.5 / +0.5.",
        ),
        "imposter_quality" => (
            Group::LodPopIn,
            Impact::Visual,
            "Quality of distant stand-in models before they swap to full 3D. 'high'/'ultra' makes distant transitions less noticeable.",
        ),
        "small_cull_threshold" => (
            Group::LodPopIn,
            Impact::MediumFps,
            "0 stops small props from popping in/out; higher (1-4) culls tiny objects earlier for extra CPU/GPU FPS.",
        ),
        "max_tex_upgrades_per_frame" => (
            Group::LodPopIn,
            Impact::Smoothness,
            "Max texture mip upgrades per frame. Higher (10-20) sharpens fast-driving streaming; lower (2-5) reduces frame spikes on slow drives.",
        ),
        "grass_lod" => (
            Group::LodPopIn,
            Impact::MediumFps,
            "Grass draw distance. Lowering to 0.5-0.75 boosts FPS in parks/countryside.",
        ),
        k if k.starts_with("tex_lod_scale_") => (
            Group::LodPopIn,
            Impact::Vram,
            "Texture detail distance scale for this asset tier. Higher = sharper distant textures (more VRAM); default = console.",
        ),

        // ---- Textures, Models & Effects ----
        "texture_quality"
        | "texture_streaming_quality"
        | "ped_max_texture_quality"
        | "ped_prop_max_texture_quality"
        | "vehicle_max_texture_quality"
        | "weapon_max_texture_quality"
        | "decoration_resolution_shift" => (
            Group::TexturesModels,
            Impact::Vram,
            "Controls texture VRAM budget for this asset class. Lower on 8-12 GB cards; 'default' or 'high' on 16 GB+.",
        ),
        "manual_mip_bias" => (
            Group::TexturesModels,
            Impact::Visual,
            "Negative (-0.5 / -1) makes textures sharper (can shimmer); positive blurs textures. Default = console.",
        ),
        "tree_quality"
        | "tree_tessellation_enabled"
        | "tessellation"
        | "pom_quality"
        | "particle_quality"
        | "decal_quality"
        | "subsurface_scatter_quality"
        | "deepsurface_quality"
        | "hair_simulation_quality"
        | "hair_gpu_memory_budget"
        | "fur_display_quality" => (
            Group::TexturesModels,
            Impact::MediumFps,
            "Geometry/material effect detail. Lowering saves GPU time in dense scenes; 'default' matches console.",
        ),

        // ---- Engine & Misc ----
        "vrs_enabled" => (
            Group::EngineMisc,
            Impact::MediumFps,
            "Variable Rate Shading: 'on' can save GPU shading cost with minimal visual impact; 'off' keeps full-rate shading everywhere.",
        ),
        "async_compute_enabled" | "transfer_queues_enabled" => (
            Group::EngineMisc,
            Impact::Smoothness,
            "Engine GPU queue scheduling. Leave at 'default' for best stability.",
        ),
        "desired_fps" => (
            Group::EngineMisc,
            Impact::Smoothness,
            "Matches Frame-rate cap (60 for PC gameplay, 'default' for console 30).",
        ),
        _ => (
            Group::EngineMisc,
            Impact::Visual,
            "Title graphics option. Leave at 'default' for native console behavior.",
        ),
    }
}

/// All runtime `LARP_*` performance/memory/compatibility settings exposed in the launcher.
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub larp_exe: String,
    pub title_exe: String,
    pub data_dir: String,
    pub cache_dir: String,
    pub fsr_path: String,
    pub dlss_path: String,
    pub shader_replace: String,
    pub log_enabled: bool,
    pub log_file: String,
    pub walkthrough_done: bool,

    // Performance & pacing
    pub frame_rate: String,         // "", "30", "40", "60", "0"
    pub even_pacing: bool,          // LARP_EVEN_PACING
    pub perf_overlay: bool,         // LARP_PERF_OVERLAY
    pub title_memory_mode: String,  // "title" or "process" (LARP_TITLE_MEMORY)
    pub pipeline_hold: String,      // "all", "drawn", "off" (LARP_PIPELINE_HOLD)
    pub compile_async: bool,        // LARP_COMPILE_ASYNC
    pub pipeline_wait_ms: String,   // "0", "1", "4", "8" (LARP_PIPELINE_WAIT_MS)
    pub drawn_pipeline_limit: String, // "", "3072", "5120", "8192" (LARP_DRAWN_PIPELINE_LIMIT)
    pub stream_budget_mb: String,   // "" = auto/title, or MB (--stream-budget)
    pub kept_mips_mb: String,       // "" = auto, or MB (LARP_KEPT_MIPS_MB)
    pub rt_positions_mb: String,    // "" = 512 default, or MB (LARP_RT_POSITIONS_MB)
    pub texture_workers: String,    // "" = auto, or count (LARP_TEXTURE_WORKERS)
    pub render_threads: String,     // "5".."8" (LARP_SUBRENDER_WORKERS, default "8")
    pub pipeline_threads: String,   // "1".."32" (LARP_PRELOAD_THREADS / LARP_PIPELINE_WORKERS, default max)
    pub in_world_pipeline_threads: String, // "1".."32" (LARP_IN_WORLD_PIPELINE_WORKERS, default max)
    pub texevent_threads: String,   // "" = auto, or "4".."32" (LARP_TEXEVENT_THREADS)
    pub cold_skip: bool,            // LARP_COLD_SKIP (default on)
    pub cull_first: bool,           // LARP_CULL_FIRST (default on)
    pub join_edges: bool,           // LARP_JOIN_EDGES (default on on AMD)
    pub loop_exit: bool,            // LARP_LOOP_EXIT (default on on AMD)
    pub defer_lists: bool,          // LARP_DEFER_LISTS (default on: +6.8% city FPS, 100% GPU util)
    pub skip_intro: bool,           // LARP_SKIP_INTRO (default on)
    pub audio_wasapi: bool,         // LARP_AUDIO_WASAPI (default on: Dolby / Windows APO bridge)
    pub keep_game_taa: bool,        // LARP_KEEP_GAME_TAA (default off)
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        let max_pipeline_threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 32))
            .unwrap_or(8)
            .to_string();
        Self {
            larp_exe: String::new(),
            title_exe: String::new(),
            data_dir: String::new(),
            cache_dir: String::new(),
            fsr_path: String::new(),
            dlss_path: String::new(),
            shader_replace: String::new(),
            log_enabled: false,
            log_file: "play.log".to_owned(),
            walkthrough_done: false,

            frame_rate: "60".to_owned(),
            even_pacing: true,
            perf_overlay: true,
            title_memory_mode: "title".to_owned(),
            pipeline_hold: "all".to_owned(),
            compile_async: true,
            pipeline_wait_ms: "4".to_owned(),
            drawn_pipeline_limit: "5120".to_owned(),
            stream_budget_mb: String::new(),
            kept_mips_mb: String::new(),
            rt_positions_mb: String::new(),
            texture_workers: String::new(),
            render_threads: "8".to_owned(),
            pipeline_threads: max_pipeline_threads.clone(),
            in_world_pipeline_threads: max_pipeline_threads,
            texevent_threads: String::new(),
            cold_skip: true,
            cull_first: true,
            join_edges: true,
            loop_exit: true,
            defer_lists: true,
            skip_intro: true,
            audio_wasapi: true,
            keep_game_taa: false,
        }
    }
}

impl RuntimeConfig {
    /// Returns the exact `(KEY, VALUE)` environment variables to pass to `larp.exe`.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut push = |k: &str, v: &str| {
            let v = v.trim();
            if !v.is_empty() {
                out.push((k.to_owned(), v.to_owned()));
            }
        };
        push("LARP_FRAME_RATE", &self.frame_rate);
        push("LARP_EVEN_PACING", if self.even_pacing { "1" } else { "0" });
        push("LARP_PERF_OVERLAY", if self.perf_overlay { "1" } else { "0" });
        push("LARP_TITLE_MEMORY", &self.title_memory_mode);
        push("LARP_PIPELINE_HOLD", &self.pipeline_hold);
        push("LARP_COMPILE_ASYNC", if self.compile_async { "1" } else { "0" });
        if self.compile_async {
            push("LARP_PIPELINE_WAIT_MS", &self.pipeline_wait_ms);
        }
        push("LARP_DRAWN_PIPELINE_LIMIT", &self.drawn_pipeline_limit);
        push("LARP_KEPT_MIPS_MB", &self.kept_mips_mb);
        push("LARP_RT_POSITIONS_MB", &self.rt_positions_mb);
        push("LARP_TEXTURE_WORKERS", &self.texture_workers);
        push("LARP_SUBRENDER_WORKERS", &self.render_threads);
        push("LARP_PRELOAD_THREADS", &self.pipeline_threads);
        push("LARP_PIPELINE_WORKERS", &self.pipeline_threads);
        push("LARP_IN_WORLD_PIPELINE_WORKERS", &self.in_world_pipeline_threads);
        push("LARP_TEXEVENT_THREADS", &self.texevent_threads);
        push("LARP_COLD_SKIP", if self.cold_skip { "1" } else { "0" });
        push("LARP_CULL_FIRST", if self.cull_first { "1" } else { "0" });
        push("LARP_JOIN_EDGES", if self.join_edges { "1" } else { "0" });
        push("LARP_LOOP_EXIT", if self.loop_exit { "1" } else { "0" });
        push("LARP_DEFER_LISTS", if self.defer_lists { "1" } else { "0" });
        push("LARP_SKIP_INTRO", if self.skip_intro { "1" } else { "0" });
        push("LARP_AUDIO_WASAPI", if self.audio_wasapi { "1" } else { "0" });
        if self.keep_game_taa {
            push("LARP_KEEP_GAME_TAA", "1");
        }
        push("LARP_DATA_DIR", &self.data_dir);
        push("LARP_CACHE_DIR", &self.cache_dir);
        push("LARP_FSR_PATH", &self.fsr_path);
        push("LARP_DLSS_PATH", &self.dlss_path);
        push("LARP_SHADER_REPLACE", &self.shader_replace);
        out
    }

    /// Formats a ready-to-paste PowerShell command matching the current launcher configuration.
    pub fn powershell_command(&self) -> String {
        let mut lines = Vec::new();
        for (k, v) in self.env_vars() {
            lines.push(format!("$env:{k} = \"{}\"", v.replace('"', "`\"")));
        }
        let mut cmd = format!(
            "& \"{}\" run --execute \"{}\"",
            self.larp_exe.trim(),
            self.title_exe.trim()
        );
        if !self.stream_budget_mb.trim().is_empty() {
            cmd.push_str(&format!(" --stream-budget {}", self.stream_budget_mb.trim()));
        }
        if self.log_enabled && !self.log_file.trim().is_empty() {
            cmd.push_str(&format!(
                " 2>&1 | Tee-Object -FilePath \"{}\"",
                self.log_file.trim()
            ));
        }
        lines.push(cmd);
        lines.join("\n")
    }
}

/// One-click presets designed so anyone can get great FPS immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    MaxFps,
    Balanced60,
    ConsoleFidelity,
    UltraAntiPopIn,
}

impl Preset {
    pub const ALL: [Preset; 4] = [
        Preset::MaxFps,
        Preset::Balanced60,
        Preset::ConsoleFidelity,
        Preset::UltraAntiPopIn,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Preset::MaxFps => "Max FPS (8-12 GB GPU)",
            Preset::Balanced60 => "Balanced 60 FPS (Recommended)",
            Preset::ConsoleFidelity => "1:1 Console Fidelity",
            Preset::UltraAntiPopIn => "Ultra + Low Pop-In (16 GB+ GPU)",
        }
    }

    pub const fn ratings(self) -> (u8, u8, u8) {
        // (fps_score, visual_score, vram_usage) each 1..=3
        match self {
            Preset::MaxFps => (3, 1, 1),
            Preset::Balanced60 => (3, 2, 2),
            Preset::ConsoleFidelity => (2, 2, 2),
            Preset::UltraAntiPopIn => (1, 3, 3),
        }
    }

    pub const fn summary(self) -> &'static str {
        match self {
            Preset::MaxFps => {
                "Highest FPS & lowest VRAM/RAM: FSR Performance, 1-level-down textures, low shadows/volumetrics/water, 3072 pipeline cap."
            }
            Preset::Balanced60 => {
                "Best all-around PC setup: FSR Quality + 0.3 sharpening, 60 FPS even pacing, low RAM cap, faster texture streaming, reduced pop-in."
            }
            Preset::ConsoleFidelity => {
                "Exact native console graphics (every title option at default) + FSR Quality, 60 FPS cap, and low-RAM title memory mode."
            }
            Preset::UltraAntiPopIn => {
                "Maximum clarity for high-end 16 GB+ GPUs: 2x LOD distance, 8 HD vehicles, ultra imposters, high RT reflections & 1024x512 water reflections."
            }
        }
    }

    pub fn apply(self, rt: &mut RuntimeConfig, ini: &mut BTreeMap<String, String>) {
        // Start from clean defaults for all F10 settings.
        for s in larp_game::settings::SETTINGS {
            ini.insert(s.key.to_owned(), "default".to_owned());
        }
        // Common smooth runtime base.
        rt.frame_rate = "60".to_owned();
        rt.even_pacing = true;
        rt.perf_overlay = true;
        rt.title_memory_mode = "title".to_owned();
        rt.pipeline_hold = "all".to_owned();
        rt.compile_async = true;
        rt.cold_skip = true;
        rt.cull_first = true;
        rt.join_edges = true;
        rt.loop_exit = true;
        rt.defer_lists = true;
        rt.skip_intro = true;
        rt.keep_game_taa = false;
        rt.stream_budget_mb.clear();
        rt.kept_mips_mb.clear();

        let mut set = |k: &str, v: &str| {
            ini.insert(k.to_owned(), v.to_owned());
        };

        set("display_mode", "borderless");
        set("antilag2", "off");
        set("reshade_master", "off");
        set("motion_blur", "off");
        set("desired_fps", "60");

        match self {
            Preset::MaxFps => {
                rt.pipeline_wait_ms = "1".to_owned();
                rt.drawn_pipeline_limit = "3072".to_owned();
                set("upscaler", "fsr");
                set("upscaler_mode", "performance");
                set("upscaler_sharpening", "0.3");
                set("texture_detail", "1 level down");
                set("directional_shadow_quality", "low");
                set("local_shadow_quality", "low");
                set("volumetrics_quality", "low");
                set("volumetrics_lighting_quality", "low");
                set("reflection_quality", "low");
                set("global_illumination_quality", "low");
                set("water_quality", "low");
                set("water_reflection_res_x", "256");
                set("water_reflection_res_y", "128");
                set("grass_lod", "0.5");
                set("vrs_enabled", "on");
            }
            Preset::Balanced60 => {
                rt.pipeline_wait_ms = "4".to_owned();
                rt.drawn_pipeline_limit = "5120".to_owned();
                set("upscaler", "fsr");
                set("upscaler_mode", "quality");
                set("upscaler_sharpening", "0.3");
                set("texture_detail", "full");
                set("lod_scale", "1.5");
                set("vehicle_hd_count", "6");
                set("max_tex_upgrades_per_frame", "20");
                set("imposter_quality", "high");
            }
            Preset::ConsoleFidelity => {
                rt.pipeline_wait_ms = "4".to_owned();
                rt.drawn_pipeline_limit = "5120".to_owned();
                set("upscaler", "fsr");
                set("upscaler_mode", "quality");
                set("upscaler_sharpening", "default");
            }
            Preset::UltraAntiPopIn => {
                rt.pipeline_wait_ms = "4".to_owned();
                rt.drawn_pipeline_limit = "5120".to_owned();
                set("upscaler", "fsr");
                set("upscaler_mode", "quality");
                set("upscaler_sharpening", "0.3");
                set("texture_detail", "full");
                set("lod_scale", "2");
                set("vehicle_hd_count", "8");
                set("imposter_quality", "ultra");
                set("small_cull_threshold", "0");
                set("max_tex_upgrades_per_frame", "20");
                set("reflection_quality", "high");
                set("bvh_quality", "high");
                set("water_reflection_res_x", "1024");
                set("water_reflection_res_y", "512");
                set("water_reflection_ssr", "on");
            }
        }
    }
}
