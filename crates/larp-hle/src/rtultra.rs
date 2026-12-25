//! RT Ultra: native tuning and correctness guards for the title's ray-traced reflections,
//! global illumination, and local shadows (verified against retail build b99f876b).
//!
//! Three independent layers:
//! - **Always-on Q3 guards (bug fixes, never disabled):** patches the 5 degenerate `[1, 1, 1, 1]`
//!   roughness/remap vectors (`1 / (e1 - e0) = NaN`), keeps `+0x6B4DF58` (`SR_UPSCALE`) synchronized
//!   with active GI tier (eliminates the 8x8 blue/purple dot grid on cars/metal), and clears
//!   aliased tile-list pointers before `SR_DESTROY` (`+0x358D170`) to prevent double-free crashes.
//! - **Experimental RT (`LARP_RT_EXPERIMENTAL=default|on|off`):** strictly opt-in; off when unset
//!   or `default`/`auto` (always-on Q3/NaN/SR_DESTROY guards remain active); only `on`/`1`/`true`
//!   enables Q2+ (32 SSR steps) & full-res Q3 experimental RT.
//! - **Live denoiser preset (`LARP_RT_ULTRA=off|crisp|max|raw|rr|auto` or live F10 `rt_ultra`):**
//!   off when unset (always-on Q3/SR_DESTROY crash guards remain active); `crisp`/`max`/`raw`/`auto`
//!   tune reflection spatial passes, trace distance, GI responsiveness, and local shadows live.

use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

// Retail build ray-tracing quality table (stride 0x100): High (Q2) and Ultra (Q3) rows.
const Q2: usize = 0x06B4_D960;
const Q3: usize = 0x06B4_DA60;
const Q3_PROBE_SPACING: usize = Q3;
const Q3_PROBE_MULT: usize = Q3 + 0x04;
const Q3_PROBE_SCALE: usize = Q3 + 0x0C;
const Q3_CAPS: [usize; 3] = [Q3 + 0x2C, Q3 + 0x30, Q3 + 0x38];
const Q3_ROUGH: [usize; 2] = [Q3 + 0x60, Q3 + 0x70];
const Q3_REMAP: [usize; 3] = [Q3 + 0x80, Q3 + 0x90, Q3 + 0xA0];
const LIVE_ROUGH: [usize; 3] = [0x06B4_DF70, 0x06B4_DF80, 0x06B4_DF90];
const LIVE_REMAP: [usize; 3] = [0x0876_E160, 0x0876_E170, 0x0876_E180];
const GI_TIER: usize = 0x06B4_DEF4;
const SR_UPSCALE: usize = 0x06B4_DF58;
const PROBE_CLAMP: usize = 0x06B4_DC88;
const TILE_BUF_A: usize = 0x0876_E640;
const TILE_VIEW_A: usize = 0x0876_E660;
const TILE_BUF_B: usize = 0x0876_E680;
const TILE_VIEW_B: usize = 0x0876_E6A0;
const SR_RESET: usize = 0x01EE_A9E0;
const SR_RESET_ENTRY: [u8; 7] = [0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const SR_FRAME_UPDATE: usize = 0x0022_AEE0;
const SR_FRAME_UPDATE_ENTRY: [u8; 6] = [0x56, 0x53, 0x48, 0x83, 0xEC, 0x28];
const SR_DESTROY: usize = 0x0358_D170;
const SR_DESTROY_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
];
// Stochastic reflections.
const SR_MIN_ALPHA2: usize = 0x06B4_DF00;
const SR_CAP1: usize = 0x06B4_DF18;
const SR_CAP2: usize = 0x06B4_DF1C;
const SR_DENOISE: usize = 0x06B4_DF28;
const SR_MIN_BLEND: usize = 0x06B4_DF40;
const SR_RAMP: usize = 0x06B4_DF48;
const SR_TRACE4: usize = 0x06B4_E010;
const SR_SPATIAL: usize = 0x06B4_E030;
// RT global illumination.
const GI_SCREEN_WEIGHT: usize = 0x06B4_DC94;
const GI_SCREEN_HYST: usize = 0x06B4_DC98;
const GI_HYST1: usize = 0x06B4_DD94;
const GI_HYST2: usize = 0x06B4_DD9C;
const GI_ITERS: usize = 0x06B4_DE20;
const GI_BATCH: usize = 0x06B4_DE24;
const GI_HYST3: usize = 0x06B4_DE28;
// RT local shadows.
const LS_BLEND: usize = 0x06B5_31DC;
const LS_BASE1: usize = 0x06B5_321C;
const LS_BASE2: usize = 0x06B5_3224;

const STOCK_MIN_ALPHA2: [f32; 2] = [0.025, 0.05];
const STOCK_TRACE4: [f32; 4] = [75.0, 150.0, 75.0, 75.0];
const STOCK_LS: [f32; 3] = [1.0, 0.25, 0.75];
const SAFE_ROUGH: [f32; 4] = [1.0, 2.0, 1.0, 1.0];
const SAFE_REMAP: [f32; 4] = [0.0, 0.25, 0.0, 0.0];

#[cfg(test)]
const NVIDIA_VENDOR_ID: u32 = 0x10DE;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tune {
    denoise: bool,
    spatial: i32,
    cap: i32,
    ramp: f32,
    min_blend: f32,
    min_alpha_scale: f32,
    trace_scale: f32,
    screen_hyst: f32,
    screen_weight: f32,
    hyst: [f32; 3],
    iters: i32,
    batch: u32,
    ls: [f32; 3],
}

/// 2.0 default: 2-pass reflection denoiser, 1.5x trace distance, faster GI response.
const CRISP: Tune = Tune {
    denoise: true,
    spatial: 2,
    cap: 2,
    ramp: 3.0,
    min_blend: 0.15,
    min_alpha_scale: 2.0,
    trace_scale: 1.5,
    screen_hyst: 0.94,
    screen_weight: 5.0,
    hyst: [0.94, 0.90, 0.90],
    iters: 1,
    batch: 12,
    ls: STOCK_LS,
};

/// Aggressive tuning preset: 1-pass denoiser, 3.0x trace distance, fast GI + local shadow tuning.
const MAX: Tune = Tune {
    denoise: true,
    spatial: 1,
    cap: 1,
    ramp: 2.0,
    min_blend: 0.25,
    min_alpha_scale: 3.0,
    trace_scale: 3.0,
    screen_hyst: 0.86,
    screen_weight: 3.5,
    hyst: [0.90, 0.82, 0.85],
    iters: 3,
    batch: 24,
    ls: [0.88, 0.35, 0.82],
};

/// Raw bypass: reflection denoisers disabled, 1 sample straight to upscaler / RR.
const RAW: Tune = Tune {
    denoise: false,
    spatial: 0,
    cap: 1,
    ramp: 1.5,
    min_blend: 0.30,
    min_alpha_scale: 4.0,
    trace_scale: 1.5,
    screen_hyst: 0.94,
    screen_weight: 5.0,
    hyst: [0.94, 0.90, 0.90],
    iters: 1,
    batch: 12,
    ls: STOCK_LS,
};

const RR_LIGHT: Tune = Tune {
    denoise: true,
    spatial: 1,
    cap: 1,
    ramp: 2.0,
    min_blend: 0.25,
    min_alpha_scale: 3.0,
    trace_scale: 1.0,
    screen_hyst: 0.995,
    screen_weight: 8.0,
    hyst: [0.995, 0.95, 0.95],
    iters: 1,
    batch: 8,
    ls: STOCK_LS,
};

const NAMES: [&str; 5] = ["off", "crisp", "max", "raw", "auto"];

/// Live override from F10 / `settings.ini` (`u32::MAX` = follow `LARP_RT_ULTRA` env).
static LIVE_MODE: AtomicU32 = AtomicU32::new(u32::MAX);

/// Sets the RT Ultra denoiser preset live from F10 / `settings.ini` (`None` = off / follow env).
/// `0` off, `1` crisp, `2` max, `3` raw, `4` auto (crisp).
pub fn ask_mode(mode: Option<u32>) {
    let encoded = mode.filter(|&m| m <= 4).unwrap_or(u32::MAX);
    LIVE_MODE.store(encoded, Relaxed);
}

/// Canonical label for the currently active RT Ultra mode (for F10 status line).
pub fn status() -> String {
    if BASE.load(Relaxed) == 0 {
        return "Waiting for title image.".into();
    }
    if !STOCK_OK.load(Relaxed) {
        return "Q3/NaN/SR_DESTROY guards active; live presets unavailable (stock globals mismatch).".into();
    }
    let active = WROTE.load(Relaxed);
    let label = match active {
        1 => "Crisp (2-pass denoiser, 1.5x RT reflection distance)",
        2 => "Max (1-pass denoiser, 3.0x RT reflection distance, fast GI)",
        3 => "Raw (title reflection denoiser bypassed for RR/upscaler)",
        4 => "RR Light (short reflection history for Ray Reconstruction)",
        _ => "Off (stock denoiser; always-on Q3 NaN/SR_UPSCALE/SR_DESTROY guards active)",
    };
    if q3_ready() {
        format!("{label}; full-res Q3 GI active.")
    } else {
        label.into()
    }
}

/// Parses `LARP_RT_ULTRA`: 0 off/stock/keep (default when unset), 1 crisp, 2 max, 3 raw/rr, 4 auto (Crisp).
pub(crate) fn parse_mode(value: Option<&str>) -> u32 {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("off" | "0" | "false" | "stock" | "keep") => 0,
        Some("auto") => 4,
        Some("crisp") => 1,
        Some("max") => 2,
        Some("raw" | "rr") => 3,
        Some(other) => {
            tracing::warn!("LARP_RT_ULTRA={other}: expected auto, crisp, max, raw, rr, stock, keep, or off; leaving off");
            0
        }
    }
}

pub(crate) fn explicit_env_set(value: Option<&str>) -> bool {
    value
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| !v.is_empty() && !matches!(v.as_str(), "off" | "0" | "false"))
}

fn explicit_mode_configured() -> bool {
    static EXPLICIT: OnceLock<bool> = OnceLock::new();
    *EXPLICIT.get_or_init(|| explicit_env_set(std::env::var("LARP_RT_ULTRA").ok().as_deref()))
}

fn env_mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode(std::env::var("LARP_RT_ULTRA").ok().as_deref()))
}

fn active_mode() -> (u32, bool) {
    let live = LIVE_MODE.load(Relaxed);
    if live != u32::MAX {
        (live, live != 0)
    } else {
        (env_mode(), explicit_mode_configured())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RrDenoiser {
    Stock,
    Light,
    Raw,
}

fn parse_rr_denoiser(value: Option<&str>) -> RrDenoiser {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("light") => RrDenoiser::Light,
        Some("raw") => RrDenoiser::Raw,
        _ => RrDenoiser::Stock,
    }
}

fn rr_denoiser() -> RrDenoiser {
    static ASKED: OnceLock<RrDenoiser> = OnceLock::new();
    *ASKED.get_or_init(|| parse_rr_denoiser(std::env::var("LARP_RR_DENOISER").ok().as_deref()))
}

fn q3_probes() -> (i32, i32, f32) {
    static P: OnceLock<(i32, i32, f32)> = OnceLock::new();
    *P.get_or_init(|| match std::env::var("LARP_RT_Q3_PROBES").as_deref().map(str::trim) {
        Ok("16") => (16, 2, 2.0),
        Ok("8") => (8, 1, 4.0),
        Ok("" | "32") | Err(_) => (32, 4, 2.0),
        Ok(other) => {
            tracing::warn!("LARP_RT_Q3_PROBES={other}: expected 32, 16, or 8; defaulting to 32");
            (32, 4, 2.0)
        }
    })
}

/// Resolves `LARP_RT_EXPERIMENTAL` (`off` | `default` | `on`; strictly opt-in).
pub(crate) fn experimental_for(env: Option<&str>, _adapter: Option<(u32, u64)>) -> bool {
    match env.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("0" | "off" | "false" | "default" | "auto") => false,
        Some("1" | "on" | "true") => true,
        Some(other) => {
            tracing::warn!("LARP_RT_EXPERIMENTAL={other}: expected on, off, or default; leaving off");
            false
        }
    }
}

fn experimental_asked() -> bool {
    let env = std::env::var("LARP_RT_EXPERIMENTAL").ok();
    let adapter = larp_gpu::adapter_info();
    let on = experimental_for(env.as_deref(), adapter);
    if let Some((vendor, vram)) = adapter {
        tracing::info!(
            vendor_id = format_args!("{vendor:#06x}"),
            vram_mb = vram >> 20,
            experimental_rt = on,
            "RT Ultra: GPU adapter detection for LARP_RT_EXPERIMENTAL"
        );
    }
    on
}

fn gi_ultra_requested() -> bool {
    std::env::var("LARP_RT_GI_ULTRA")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

static EXPERIMENTAL: AtomicBool = AtomicBool::new(false);
static Q3_READY: AtomicBool = AtomicBool::new(false);
static UPSCALE_OK: AtomicBool = AtomicBool::new(false);

/// Whether experimental ray tracing (Q2+) is active.
pub fn experimental() -> bool {
    EXPERIMENTAL.load(Relaxed)
}

/// Whether global illumination Ultra runs as full-res Q3.
pub fn q3_ready() -> bool {
    Q3_READY.load(Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StockGlobals {
    denoise: u8,
    spatial: i32,
    cap1: i32,
    cap2: i32,
    ramp: f32,
    min_blend: f32,
    min_alpha2: [f32; 2],
    trace4: [f32; 4],
    screen_hyst: f32,
    screen_weight: f32,
    hyst: [f32; 3],
    iters: i32,
    batch: u32,
    ls: [f32; 3],
}

static STOCK_GLOBALS: OnceLock<StockGlobals> = OnceLock::new();
static STOCK_OK: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static WROTE: AtomicU32 = AtomicU32::new(0);
static LIVE_FIXES: AtomicU32 = AtomicU32::new(0);
static DOUBLE_FREES: AtomicU32 = AtomicU32::new(0);

fn at<T: Copy>(base: usize, rva: usize) -> *mut T {
    (base + rva) as *mut T
}

/// # Safety
/// `base` is the mapped title image and `rva` points to writable data of type `T`.
unsafe fn read<T: Copy>(base: usize, rva: usize) -> T {
    unsafe { at::<T>(base, rva).read_volatile() }
}

/// # Safety
/// As [`read`].
unsafe fn write<T: Copy + PartialEq>(base: usize, rva: usize, v: T) {
    unsafe {
        if at::<T>(base, rva).read_volatile() != v {
            at::<T>(base, rva).write_volatile(v);
        }
    }
}

fn degenerate(v: [f32; 4]) -> bool {
    v.iter().any(|value| !value.is_finite()) || ((v[1] - v[0]).abs() < 1e-4 && v[0] > 0.5)
}

unsafe fn stock_mismatches(base: usize) -> Vec<&'static str> {
    let mut bad = Vec::new();
    let f = |rva| unsafe { read::<f32>(base, rva) };
    let i = |rva| unsafe { read::<i32>(base, rva) };
    let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
    if i(Q2 + 0x40) != 24 { bad.push("Q2 SSR steps") }
    if i(Q2 + 0xF0) != 16 { bad.push("Q2 probe atlas") }
    if !near(f(Q2 + 0x70), 0.5) || !near(f(Q2 + 0x74), 0.75) { bad.push("Q2 roughness") }
    if !near(f(SR_RAMP), 8.0) { bad.push("SR ramp") }
    if !near(f(SR_MIN_BLEND), 0.05) { bad.push("SR min blend") }
    if !near(f(SR_MIN_ALPHA2), 0.025) || !near(f(SR_MIN_ALPHA2 + 4), 0.05) { bad.push("SR min alpha") }
    if !near(f(SR_TRACE4), 75.0) || !near(f(SR_TRACE4 + 4), 150.0) { bad.push("SR trace distance") }
    if !near(f(GI_SCREEN_HYST), 0.995) || !near(f(GI_SCREEN_WEIGHT), 8.0) { bad.push("screen probes") }
    if !near(f(GI_HYST1), 0.995) || !near(f(GI_HYST2), 0.95) || !near(f(GI_HYST3), 0.95) { bad.push("radiance cache") }
    if i(GI_ITERS) != 1 || i(GI_BATCH) != 8 { bad.push("radiance cache rate") }
    if !near(f(LS_BLEND), 1.0) || !near(f(LS_BASE1), 0.25) || !near(f(LS_BASE2), 0.75) { bad.push("local shadows") }
    bad
}

unsafe fn q3_mismatches(base: usize) -> Vec<&'static str> {
    let mut bad = Vec::new();
    let i = |rva| unsafe { read::<i32>(base, rva) };
    let scale = unsafe { read::<f32>(base, Q3_PROBE_SCALE) };
    if i(Q3_PROBE_SPACING) != 8
        || i(Q3_PROBE_MULT) != 1
        || !scale.is_finite()
        || (scale - 4.0).abs() > 1e-4
    {
        bad.push("Q3 screen probes");
    }
    if Q3_CAPS.iter().any(|&c| i(c) != 16) {
        bad.push("Q3 reflection passes");
    }
    if i(PROBE_CLAMP) != 32 {
        bad.push("probe spacing clamp");
    }
    bad
}

unsafe fn guard_q3(base: usize) -> u32 {
    let mut n = 0;
    unsafe {
        for (rvas, safe) in [
            (&Q3_ROUGH[..], SAFE_ROUGH),
            (&Q3_REMAP[..], SAFE_REMAP),
            (&LIVE_ROUGH[..], SAFE_ROUGH),
            (&LIVE_REMAP[..], SAFE_REMAP),
        ] {
            for &rva in rvas {
                if degenerate(read(base, rva)) {
                    write(base, rva, safe);
                    n += 1;
                }
            }
        }
    }
    n
}

unsafe fn sync_upscale(base: usize) {
    if crate::beer_rr::armed() {
        return;
    }
    if UPSCALE_OK.load(Relaxed) {
        unsafe {
            let tier: i32 = read(base, GI_TIER);
            let full_res = tier == 3 && q3_ready();
            write(base, SR_UPSCALE, u8::from(!full_res));
        }
    }
}

/// Opt-in override (`LARP_RT_PROBE_ATLAS_32=1`) for raising the radiance cache
/// probe atlas from stock 16 to 32. Off by default because 32 breaks interior
/// mirror reflections (render phase 43 neon pink/blue blowout).
fn parse_probe_atlas_32(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true"))
}

fn probe_atlas_32_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_probe_atlas_32(std::env::var("LARP_RT_PROBE_ATLAS_32").ok().as_deref()))
}

unsafe fn apply_q2_plus_row(q2_row: *mut u8, atlas_32: bool) {
    unsafe {
        q2_row.add(0x40).cast::<i32>().write_unaligned(32i32);
        if atlas_32 {
            q2_row.add(0xF0).cast::<i32>().write_unaligned(32i32);
        }
    }
}

unsafe fn apply_q3_probe_atlas(q3_row: *mut u8, atlas_32: bool) {
    if !atlas_32 {
        unsafe { q3_row.add(0xF0).cast::<i32>().write_unaligned(16i32) };
    }
}

unsafe fn write_q3_row(base: usize, reset_clamp: bool) {
    let (spacing, mult, scale) = q3_probes();
    let (cap, passes) = if denoise_tuned() { (2, 2) } else { (1, 0) };
    unsafe {
        write(base, Q3_PROBE_SPACING, spacing);
        write(base, Q3_PROBE_MULT, mult);
        write(base, Q3_PROBE_SCALE, scale);
        write(base, Q3_CAPS[0], cap);
        write(base, Q3_CAPS[1], cap);
        write(base, Q3_CAPS[2], passes);
        apply_q3_probe_atlas((base + Q3) as *mut u8, probe_atlas_32_enabled());
        if reset_clamp {
            write(base, PROBE_CLAMP, spacing.max(8));
        }
    }
}

unsafe extern "C" fn on_sr_reset(_regs: *mut larp_loader::callhook::Regs) {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    unsafe {
        guard_q3(base);
        if q3_ready() {
            write_q3_row(base, true);
        }
        crate::beer_rr::on_reset(base);
        sync_upscale(base);
    }
}

unsafe extern "C" fn on_sr_frame_update(_regs: *mut larp_loader::callhook::Regs) {
    let base = BASE.load(Relaxed);
    if base != 0 {
        unsafe { sync_upscale(base) };
    }
}

unsafe extern "C" fn on_sr_destroy(_regs: *mut larp_loader::callhook::Regs) {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    let mut cleared = 0;
    unsafe {
        for (a, b) in [(TILE_BUF_A, TILE_BUF_B), (TILE_VIEW_A, TILE_VIEW_B)] {
            for k in 0..3 {
                let x: u64 = read(base, a + k * 8);
                if x != 0 && x == read::<u64>(base, b + k * 8) {
                    at::<u64>(base, a + k * 8).write_volatile(0);
                    cleared += 1;
                }
            }
        }
    }
    if cleared > 0 && DOUBLE_FREES.fetch_add(1, Relaxed) < 4 {
        tracing::info!(
            cleared,
            "RT Ultra: cleared aliased reflection tile pointers before SR_DESTROY to prevent double-free"
        );
    }
}

/// Installs always-on Q3 guards, SR_RESET/SR_FRAME_UPDATE/SR_DESTROY hooks, and snapshots
/// stock RT globals so live F10 presets (`crisp`/`max`/`raw`/`auto`) and `LARP_RT_EXPERIMENTAL`
/// work on both AMD and NVIDIA.
pub fn install(base: usize) -> bool {
    BASE.store(base, Relaxed);
    let guarded = unsafe { guard_q3(base) };
    let upscale = unsafe { read::<u8>(base, SR_UPSCALE) };
    UPSCALE_OK.store(upscale == 1, Relaxed);
    if upscale != 1 {
        tracing::warn!(upscale, "RT Ultra: SR_UPSCALE is not retail 1; leaving upscale switch alone");
    }
    let reset = unsafe { larp_loader::callhook::hook_entry(base + SR_RESET, &SR_RESET_ENTRY, on_sr_reset) };
    let destroy = unsafe { larp_loader::callhook::hook_entry(base + SR_DESTROY, &SR_DESTROY_ENTRY, on_sr_destroy) };
    let frame_update =
        unsafe { larp_loader::callhook::hook_entry(base + SR_FRAME_UPDATE, &SR_FRAME_UPDATE_ENTRY, on_sr_frame_update) };
    if let Err(e) = &frame_update {
        tracing::warn!("RT Ultra: sr_frame_update hook not placed ({e}); SR_UPSCALE is kept per-frame by settings::asking");
    }
    if let Err(e) = &reset {
        tracing::warn!("RT Ultra: SR_RESET hook not placed ({e}); guards apply per-frame only");
    }
    if let Err(e) = &destroy {
        tracing::warn!("RT Ultra: SR_DESTROY hook not placed ({e}); Q3 GI safety stays off");
    }
    install_tuning(base, guarded, reset.is_ok() && destroy.is_ok());
    reset.is_ok()
}

fn install_q3(base: usize, hooks_in: bool) {
    if !hooks_in || !UPSCALE_OK.load(Relaxed) {
        tracing::warn!("RT Ultra: Q3 requires the reset and destroy hooks and a verified SR_UPSCALE switch");
        return;
    }
    let mismatch = unsafe { q3_mismatches(base) };
    if !mismatch.is_empty() {
        tracing::warn!("RT Ultra: Q3 safety clamps skipped because stock values differ ({})", mismatch.join(", "));
        return;
    }
    unsafe { write_q3_row(base, true) };
    Q3_READY.store(true, Release);
    unsafe { sync_upscale(base) };
    tracing::info!(probes = q3_probes().0, "RT Ultra: full-res Q3 safety clamps installed");
}

fn install_tuning(base: usize, guarded: u32, hooks_in: bool) {
    let (m, _) = active_mode();
    let q2plus = experimental_asked();
    if q2plus || gi_ultra_requested() {
        install_q3(base, hooks_in);
    }
    let bad = unsafe { stock_mismatches(base) };
    if !bad.is_empty() {
        tracing::warn!("RT Ultra: stock globals mismatch ({}); live denoiser presets disabled", bad.join(", "));
        return;
    }
    // Always snapshot stock globals when verified so live F10 toggling can switch on/off cleanly.
    let _ = STOCK_GLOBALS.set(unsafe { read_stock_globals(base) });
    STOCK_OK.store(true, Relaxed);
    if q2plus {
        let atlas_32 = probe_atlas_32_enabled();
        unsafe { apply_q2_plus_row((base + Q2) as *mut u8, atlas_32) };
        EXPERIMENTAL.store(true, Relaxed);
        let (spacing, ..) = q3_probes();
        tracing::info!(
            guarded,
            full_res_q3 = q3_ready(),
            q3_probes = spacing,
            probe_atlas = if atlas_32 { 32 } else { 16 },
            "RT Ultra: experimental RT enabled (Q2+ 32 SSR steps, probe atlas at {} + full-res Q3)",
            if atlas_32 { "32 (opt-in)" } else { "stock 16" }
        );
    }
    if m != 0 {
        tracing::info!(preset = NAMES[m as usize], "RT Ultra: live denoiser preset armed");
    } else {
        tracing::info!(guarded, "RT Ultra: always-on Q3/NaN/SR_DESTROY guards active; live F10 presets ready");
    }
}

fn tune_for_mode(m: u32) -> (u32, Tune) {
    match m {
        2 => (2, MAX),
        3 => (3, RAW),
        _ => (1, CRISP),
    }
}

/// Resolves the active per-frame denoiser preset.
fn effective_tune(
    explicit_mode: u32,
    explicit_set: bool,
    rr: RrDenoiser,
    rr_active: bool,
) -> Option<(u32, Tune)> {
    if explicit_mode != 0 {
        return Some(tune_for_mode(explicit_mode));
    }
    if explicit_set || !rr_active {
        return None;
    }
    match rr {
        RrDenoiser::Stock => None,
        RrDenoiser::Light => Some((4, RR_LIGHT)),
        RrDenoiser::Raw => Some((3, RAW)),
    }
}

fn denoise_tuned() -> bool {
    let (m, explicit_set) = active_mode();
    effective_tune(m, explicit_set, rr_denoiser(), larp_gpu::dlss::rr_denoising())
        .is_none_or(|(_, t)| t.denoise)
}

unsafe fn read_stock_globals(base: usize) -> StockGlobals {
    unsafe {
        StockGlobals {
            denoise: read(base, SR_DENOISE),
            spatial: read(base, SR_SPATIAL),
            cap1: read(base, SR_CAP1),
            cap2: read(base, SR_CAP2),
            ramp: read(base, SR_RAMP),
            min_blend: read(base, SR_MIN_BLEND),
            min_alpha2: read(base, SR_MIN_ALPHA2),
            trace4: read(base, SR_TRACE4),
            screen_hyst: read(base, GI_SCREEN_HYST),
            screen_weight: read(base, GI_SCREEN_WEIGHT),
            hyst: [read(base, GI_HYST1), read(base, GI_HYST2), read(base, GI_HYST3)],
            iters: read(base, GI_ITERS),
            batch: read(base, GI_BATCH),
            ls: [read(base, LS_BLEND), read(base, LS_BASE1), read(base, LS_BASE2)],
        }
    }
}

unsafe fn apply_tune(base: usize, t: Tune) {
    let beer = crate::beer_rr::armed();
    unsafe {
        if !beer {
            write(base, SR_DENOISE, u8::from(t.denoise));
            write(base, SR_SPATIAL, if t.denoise { t.spatial } else { 0 });
        } else {
            write(base, SR_SPATIAL, 0i32);
        }
        write(base, SR_CAP1, t.cap);
        write(base, SR_CAP2, t.cap);
        write(base, SR_RAMP, t.ramp);
        write(base, SR_MIN_BLEND, t.min_blend);
        let alpha = STOCK_MIN_ALPHA2.map(|a| (a * t.min_alpha_scale).clamp(0.005, 0.5));
        write(base, SR_MIN_ALPHA2, alpha);
        write(base, SR_TRACE4, STOCK_TRACE4.map(|d| (d * t.trace_scale).clamp(50.0, 600.0)));
        write(base, GI_SCREEN_HYST, t.screen_hyst);
        write(base, GI_SCREEN_WEIGHT, t.screen_weight);
        write(base, GI_HYST1, t.hyst[0]);
        write(base, GI_HYST2, t.hyst[1]);
        write(base, GI_HYST3, t.hyst[2]);
        write(base, GI_ITERS, t.iters);
        write(base, GI_BATCH, t.batch);
        write(base, LS_BLEND, t.ls[0]);
        write(base, LS_BASE1, t.ls[1]);
        write(base, LS_BASE2, t.ls[2]);
    }
}

unsafe fn restore_stock_globals(base: usize, s: &StockGlobals) {
    let beer = crate::beer_rr::armed();
    unsafe {
        if !beer {
            write(base, SR_DENOISE, s.denoise);
            write(base, SR_SPATIAL, s.spatial);
        } else {
            write(base, SR_SPATIAL, 0i32);
        }
        write(base, SR_CAP1, s.cap1);
        write(base, SR_CAP2, s.cap2);
        write(base, SR_RAMP, s.ramp);
        write(base, SR_MIN_BLEND, s.min_blend);
        write(base, SR_MIN_ALPHA2, s.min_alpha2);
        write(base, SR_TRACE4, s.trace4);
        write(base, GI_SCREEN_HYST, s.screen_hyst);
        write(base, GI_SCREEN_WEIGHT, s.screen_weight);
        write(base, GI_HYST1, s.hyst[0]);
        write(base, GI_HYST2, s.hyst[1]);
        write(base, GI_HYST3, s.hyst[2]);
        write(base, GI_ITERS, s.iters);
        write(base, GI_BATCH, s.batch);
        write(base, LS_BLEND, s.ls[0]);
        write(base, LS_BASE1, s.ls[1]);
        write(base, LS_BASE2, s.ls[2]);
    }
}

/// Per-frame RT guard and live denoiser update (invoked from `settings::asking` or fallback thread).
pub fn frame() {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    unsafe {
        let n = guard_q3(base);
        if n > 0 && LIVE_FIXES.fetch_add(1, Relaxed) < 4 {
            tracing::info!(n, "RT Ultra: patched degenerate ultra reflection vector to finite range");
        }
        sync_upscale(base);
    }
    if !STOCK_OK.load(Relaxed) {
        return;
    }
    let (m, explicit_set) = active_mode();
    match effective_tune(m, explicit_set, rr_denoiser(), larp_gpu::dlss::rr_denoising()) {
        Some((which, t)) => {
            unsafe { apply_tune(base, t) };
            if WROTE.swap(which, Relaxed) != which {
                if q3_ready() {
                    unsafe { write_q3_row(base, false) };
                }
                tracing::info!(
                    preset = [
                        "",
                        "crisp",
                        "max",
                        "raw (reflection denoisers off)",
                        "rr light (stock GI, short reflection history)",
                    ][which as usize],
                    auto_rr = (m == 0),
                    "RT Ultra: live denoiser preset applied"
                );
            }
        }
        None => {
            if WROTE.swap(0, Relaxed) != 0 {
                if let Some(stock) = STOCK_GLOBALS.get() {
                    unsafe { restore_stock_globals(base, stock) };
                }
                if q3_ready() {
                    unsafe { write_q3_row(base, false) };
                }
                tracing::info!("RT Ultra: restored stock reflection & GI denoiser globals");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_presets_keep_the_values_in_range() {
        for t in [CRISP, MAX, RAW] {
            assert!(t.ramp >= 1.0 && t.min_blend <= 0.5 && t.trace_scale <= 3.0);
            assert!(t.hyst.iter().all(|h| (0.5..1.0).contains(h)));
        }
        assert!(!RAW.denoise && RAW.spatial == 0);
        assert_eq!(CRISP.spatial, 2);
        assert_eq!(CRISP.trace_scale, 1.5);
        assert_eq!(CRISP.screen_hyst, 0.94);
    }

    #[test]
    fn the_safe_vectors_are_finite_and_the_stock_one_is_not() {
        assert!(degenerate([1.0; 4]));
        for v in [SAFE_ROUGH, SAFE_REMAP] {
            assert!(!degenerate(v));
            assert!((1.0 / (v[1] - v[0])).is_finite());
        }
    }

    #[test]
    fn writes_only_what_differs_and_reads_back() {
        let mut mem = vec![0u128; 4];
        let base = mem.as_mut_ptr() as usize;
        unsafe {
            write(base, 16, [1.0f32; 4]);
            assert_eq!(read::<[f32; 4]>(base, 16), [1.0; 4]);
            write(base, 16, SAFE_ROUGH);
            assert_eq!(read::<[f32; 4]>(base, 16), SAFE_ROUGH);
        }
    }

    #[test]
    fn mode_selection_defaults_off_and_supports_all_modes() {
        assert_eq!(parse_mode(None), 0);
        assert_eq!(parse_mode(Some("")), 0);
        assert_eq!(parse_mode(Some("off")), 0);
        assert_eq!(parse_mode(Some("0")), 0);
        assert_eq!(parse_mode(Some("unknown")), 0);
        assert_eq!(parse_mode(Some("auto")), 4);
        assert_eq!(tune_for_mode(4), (1, CRISP));
        assert_eq!(parse_mode(Some("crisp")), 1);
        assert_eq!(parse_mode(Some("max")), 2);
        assert_eq!(tune_for_mode(2), (2, MAX));
        assert_eq!(parse_mode(Some("raw")), 3);
        assert_eq!(parse_mode(Some("rr")), 3);
        assert_eq!(tune_for_mode(3), (3, RAW));
    }

    #[test]
    fn experimental_rt_defaults_off_unless_explicitly_opted_in() {
        let gb = 1024u64 * 1024 * 1024;
        for off in [None, Some(""), Some("default"), Some("auto"), Some("off"), Some("0"), Some("false"), Some("typo")] {
            assert!(!experimental_for(off, Some((NVIDIA_VENDOR_ID, 32 * gb))));
            assert!(!experimental_for(off, Some((0x1002, 16 * gb))));
            assert!(!experimental_for(off, None));
        }
        assert!(experimental_for(Some("on"), Some((NVIDIA_VENDOR_ID, 16 * gb))));
        assert!(experimental_for(Some("1"), Some((0x1002, 16 * gb))));
        assert!(experimental_for(Some("true"), None));
    }

    #[test]
    fn probe_atlas_32_defaults_off_to_protect_interior_mirrors() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("16")] {
            assert!(!parse_probe_atlas_32(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some("ON"), Some("true"), Some(" 1 ")] {
            assert!(parse_probe_atlas_32(on), "{on:?}");
        }
    }

    #[test]
    fn experimental_q2_and_q3_keep_probe_atlas_16_by_default_and_preserve_32_ssr_steps() {
        const ROW_STRIDE: usize = Q3 - Q2;
        assert_eq!(ROW_STRIDE, 0x100);
        let mut table = [0u8; ROW_STRIDE * 2];
        let q2 = table.as_mut_ptr();
        let q3 = unsafe { q2.add(ROW_STRIDE) };
        let read_i32 = |ptr: *const u8, off: usize| unsafe { ptr.add(off).cast::<i32>().read_unaligned() };
        let write_i32 = |ptr: *mut u8, off: usize, v: i32| unsafe { ptr.add(off).cast::<i32>().write_unaligned(v) };
        write_i32(q2, 0x40, 16);
        write_i32(q2, 0xF0, 16);
        write_i32(q3, 0xF0, 32);
        unsafe {
            apply_q2_plus_row(q2, false);
            apply_q3_probe_atlas(q3, false);
        }
        assert_eq!(read_i32(q2, 0x40), 32);
        assert_eq!(read_i32(q2, 0xF0), 16);
        assert_eq!(read_i32(q3, 0xF0), 16);
        write_i32(q3, 0xF0, 32);
        unsafe {
            apply_q2_plus_row(q2, true);
            apply_q3_probe_atlas(q3, true);
        }
        assert_eq!(read_i32(q2, 0x40), 32);
        assert_eq!(read_i32(q2, 0xF0), 32);
        assert_eq!(read_i32(q3, 0xF0), 32);
    }

    #[test]
    fn apply_tune_and_restore_roundtrip_cleanly() {
        const LO: usize = 0x06B4_0000;
        let mut mem = vec![0u8; 0x2_0000];
        let base = (mem.as_mut_ptr() as usize).wrapping_sub(LO);
        unsafe {
            write(base, SR_DENOISE, 1u8);
            write(base, SR_SPATIAL, 4i32);
            write(base, SR_CAP1, 8i32);
            write(base, SR_CAP2, 8i32);
            write(base, SR_RAMP, 8.0f32);
            write(base, SR_MIN_BLEND, 0.05f32);
            write(base, SR_MIN_ALPHA2, STOCK_MIN_ALPHA2);
            write(base, SR_TRACE4, STOCK_TRACE4);
            write(base, GI_SCREEN_HYST, 0.995f32);
            write(base, GI_SCREEN_WEIGHT, 8.0f32);
            write(base, GI_HYST1, 0.995f32);
            write(base, GI_HYST2, 0.95f32);
            write(base, GI_HYST3, 0.95f32);
            write(base, GI_ITERS, 1i32);
            write(base, GI_BATCH, 8u32);
            write(base, LS_BLEND, 1.0f32);
            write(base, LS_BASE1, 0.25f32);
            write(base, LS_BASE2, 0.75f32);
        }
        let stock = unsafe { read_stock_globals(base) };
        unsafe { apply_tune(base, CRISP) };
        assert_eq!(unsafe { read::<i32>(base, SR_SPATIAL) }, CRISP.spatial);
        assert_eq!(unsafe { read::<[f32; 4]>(base, SR_TRACE4) }, [112.5, 225.0, 112.5, 112.5]);
        unsafe { apply_tune(base, MAX) };
        assert_eq!(unsafe { read::<i32>(base, SR_SPATIAL) }, MAX.spatial);
        assert_eq!(unsafe { read::<[f32; 4]>(base, SR_TRACE4) }, [225.0, 450.0, 225.0, 225.0]);
        unsafe { restore_stock_globals(base, &stock) };
        assert_eq!(unsafe { read_stock_globals(base) }, stock);
    }

    #[test]
    fn rr_keeps_stock_reflection_denoiser_unless_rr_denoiser_or_preset_asked() {
        for unset_or_off in [None, Some(""), Some("off"), Some("0")] {
            let (m, set) = (parse_mode(unset_or_off), explicit_env_set(unset_or_off));
            assert!(!set);
            assert_eq!(effective_tune(m, set, RrDenoiser::Stock, true), None);
            assert_eq!(effective_tune(m, set, RrDenoiser::Light, true), Some((4, RR_LIGHT)));
            assert_eq!(effective_tune(m, set, RrDenoiser::Raw, true), Some((3, RAW)));
        }
        assert_eq!(effective_tune(1, true, RrDenoiser::Stock, false), Some((1, CRISP)));
        assert_eq!(effective_tune(2, true, RrDenoiser::Stock, false), Some((2, MAX)));
        assert_eq!(effective_tune(3, true, RrDenoiser::Stock, false), Some((3, RAW)));
    }
}
