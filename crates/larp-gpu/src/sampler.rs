//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)
//!
//! Includes live auto upscaler mip LOD bias (`LARP_TEXTURE_BIAS` / F10 `texture_bias`):
//! - `auto` / `nvidia` (default): NVIDIA DLSS guide curve (`log2(scale) - ramp * 0.95`),
//!   applied to upscaler-marked console samplers (`word[12] < 0`) across FSR, DLSS, and XeSS.
//! - `nyquist` / `soft`: soft Nyquist curve (`log2(scale)` clamped to `-1.0`).
//! - explicit float `0.0..=2.0`: fixed secondary bias offset.
//! Live-rewrites every tracked upscaler sampler in active host sampler heaps whenever
//! render scale or `texture_bias` changes.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    fn host(&self) -> D3D12_SAMPLER_DESC {
        self.host_with_aniso16(crate::pipeline::samplers::aniso16_enabled())
    }

    fn host_with_aniso16(&self, aniso16: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let point_1x = self.mag == 2 && self.min == 2 && self.anisotropy == 1;
        let aniso = !point_1x && (self.mag >= 2 || self.min >= 2);
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            0x55
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.address[2] as i32),
            MipLODBias: self.bias,
            MaxAnisotropy: if !aniso {
                1
            } else if aniso16 && reduction == 0 {
                16
            } else {
                self.anisotropy.clamp(1, 16)
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: self.min_lod,
            // Without a mip filter the console samples mip 0 only.
            MaxLOD: if self.mip == 0 {
                self.min_lod
            } else {
                self.max_lod
            },
        }
    }
}

/// The host's level bias for the console description's two bias words: LOD bias (word 11) and
/// secondary LOD bias (word 12). When the secondary bias is negative (marked by the title for its
/// upscaler), `offset` eases it toward `0.0` (never past `0.0`) so textures stay sharp under
/// DLSS/FSR/XeSS without fine-pattern moire.
#[doc(hidden)]
pub fn level_bias_with_offset(first: f32, second: f32, offset: f32) -> f32 {
    /// `LOD_BIAS_SEC`'s range: six bits, four of them fraction.
    const SECOND: (f32, f32) = (-2.0, 31.0 / 16.0);
    let number = |v: f32| if v.is_finite() { v } else { 0.0 };
    let first = number(first);
    let second = number(second).clamp(SECOND.0, SECOND.1);
    let second = if second < 0.0 {
        if offset < 0.0 {
            (second + offset).clamp(-3.0, 0.0)
        } else {
            (second + offset).min(0.0)
        }
    } else {
        second
    };
    let sum = if second == 0.0 { first } else { first + second };
    sum.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
}

fn level_bias(first: f32, second: f32) -> f32 {
    let number = |v: f32| if v.is_finite() { v } else { 0.0 };
    let sec_clamped = number(second).clamp(-2.0, 31.0 / 16.0);
    let off = if sec_clamped < 0.0 {
        offset_for(sec_clamped)
    } else {
        0.0
    };
    level_bias_with_offset(first, second, off)
}

/// Auto by default (`-1.0f32`).
static OFFSET_BITS: AtomicU32 = AtomicU32::new(0xBF80_0000);
static NVIDIA_CURVE: AtomicBool = AtomicBool::new(false);
static NYQUIST_CURVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq)]
enum AutoCurve {
    Nvidia,
    Nyquist,
}

impl AutoCurve {
    fn select(nvidia_asked: bool, nyquist_asked: bool) -> Self {
        if nyquist_asked && !nvidia_asked { Self::Nyquist } else { Self::Nvidia }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Nvidia => "nvidia",
            Self::Nyquist => "nyquist",
        }
    }

    fn offset_for_scale(self, scale: f32, second: f32) -> f32 {
        match self {
            Self::Nvidia => nvidia_offset_for_scale(scale, second),
            Self::Nyquist => nyquist_offset_for_scale(scale, second),
        }
    }

    /// The secondary mip LOD bias the auto offset gives a sampler the console biased for `scale`.
    fn effective_bias(self, scale: f32) -> f32 {
        let second = if scale.is_finite() && scale > 0.0 {
            (scale.log2() - 1.0).clamp(-2.0, 31.0 / 16.0)
        } else {
            -1.0
        };
        level_bias_with_offset(0.0, second, self.offset_for_scale(scale, second))
    }
}

fn parse_nvidia_curve(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("nvidia"))
}

fn parse_nyquist_curve(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| v.eq_ignore_ascii_case("nyquist") || v.eq_ignore_ascii_case("soft"))
}

fn parse_fixed_offset(value: Option<&str>) -> Option<f32> {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 2.0))
}

fn startup_curve(value: Option<&str>) -> AutoCurve {
    AutoCurve::select(parse_nvidia_curve(value), parse_nyquist_curve(value))
}

#[doc(hidden)]
pub fn auto_offset_for_env(value: Option<&str>, scale: f32, second: f32) -> f32 {
    startup_curve(value).offset_for_scale(scale, second)
}

fn auto_curve() -> AutoCurve {
    let _ = upscaler_bias_offset();
    AutoCurve::select(NVIDIA_CURVE.load(Ordering::Relaxed), NYQUIST_CURVE.load(Ordering::Relaxed))
}

fn upscaler_bias_offset() -> f32 {
    static FROM_ENV: std::sync::Once = std::sync::Once::new();
    FROM_ENV.call_once(|| {
        let v = std::env::var("LARP_TEXTURE_BIAS").ok();
        let v = v.as_deref();
        if parse_nvidia_curve(v) {
            NVIDIA_CURVE.store(true, Ordering::Relaxed);
        }
        if parse_nyquist_curve(v) {
            NYQUIST_CURVE.store(true, Ordering::Relaxed);
        }
        let fixed = parse_fixed_offset(v);
        if let Some(n) = fixed {
            OFFSET_BITS.store(n.to_bits(), Ordering::Relaxed);
        }
        match (fixed, startup_curve(v)) {
            (Some(offset), curve) => tracing::info!(
                offset,
                auto_curve = curve.name(),
                "samplers: explicit upscaler mip LOD bias offset active (LARP_TEXTURE_BIAS)"
            ),
            (None, AutoCurve::Nvidia) => {
                tracing::info!("samplers: auto mip LOD bias follows the NVIDIA DLSS guide curve (default)")
            }
            (None, AutoCurve::Nyquist) => {
                tracing::info!("samplers: auto mip LOD bias follows the soft Nyquist curve (LARP_TEXTURE_BIAS=nyquist opt-in)")
            }
        }
    });
    f32::from_bits(OFFSET_BITS.load(Ordering::Relaxed))
}

/// Optional explicit secondary mip bias override (`LARP_SECONDARY_MIP_BIAS`):
/// - `"raw"` / `"native"` -> `Some(0.0)` (restores console's full negative secondary mip bias without softening)
/// - finite float in `[-2.0, 2.0]` -> `Some(v)` (negative values deepen negative secondary mip bias)
/// - unset / empty -> `None` (follows `LARP_TEXTURE_BIAS` / `auto`)
#[doc(hidden)]
pub fn parse_secondary_mip_bias(raw: Option<&str>) -> Option<f32> {
    let v = raw.map(str::trim).filter(|s| !s.is_empty())?;
    if v.eq_ignore_ascii_case("raw") || v.eq_ignore_ascii_case("native") {
        return Some(0.0);
    }
    v.parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(-2.0, 2.0))
}

fn secondary_mip_bias_override() -> Option<f32> {
    static OVERRIDE: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let parsed = parse_secondary_mip_bias(std::env::var("LARP_SECONDARY_MIP_BIAS").ok().as_deref());
        if let Some(v) = parsed {
            tracing::info!(offset = v, "samplers: secondary mip LOD bias override active (LARP_SECONDARY_MIP_BIAS)");
        }
        parsed
    })
}

fn offset_for(second: f32) -> f32 {
    resolve_offset(secondary_mip_bias_override(), upscaler_bias_offset(), || auto_offset(second))
}

fn resolve_offset(secondary: Option<f32>, set: f32, auto: impl FnOnce() -> f32) -> f32 {
    match secondary {
        Some(explicit) => explicit,
        None if set >= 0.0 => set,
        None => auto(),
    }
}

#[doc(hidden)]
pub const DLSS_MIP_BIAS_EPSILON: f32 = 0.05;
const DLAA_SCALE: f32 = 0.99;
const FULL_BIAS_SCALE: f32 = 0.85;
#[doc(hidden)]
pub const AUTO_BIAS_FLOOR: f32 = -1.0;

fn effective_scale_for(scale: f32, second: f32) -> f32 {
    if scale.is_finite() && scale > 0.2 {
        scale
    } else if second.is_finite() {
        2.0f32.powf((second.clamp(-2.0, 0.0) + 1.0).min(0.0))
    } else {
        1.0
    }
}

/// Nyquist-matched auto mip LOD bias offset: targets `scale.log2().clamp(AUTO_BIAS_FLOOR, 0.0)`
/// (`0.0` at DLAA `1.0x`, `-0.585` at Quality `0.6667x`, `-0.786` at Balanced `0.58x`,
/// `-1.0` at Performance `0.50x` and below).
#[doc(hidden)]
pub fn nyquist_offset_for_scale(scale: f32, second: f32) -> f32 {
    let effective_scale = effective_scale_for(scale, second);
    if effective_scale >= DLAA_SCALE {
        return 1.0;
    }
    let log2_s = effective_scale.log2();
    let target = log2_s.clamp(AUTO_BIAS_FLOOR, 0.0);
    let console_sec = (log2_s - 1.0).clamp(-2.0, 0.0);
    (target - console_sec).clamp(-1.0, 1.0)
}

#[doc(hidden)]
pub fn nvidia_offset_for_scale(scale: f32, second: f32) -> f32 {
    offset_for_curve(scale, second, f32::NEG_INFINITY)
}

fn offset_for_curve(scale: f32, second: f32, floor: f32) -> f32 {
    let effective_scale = effective_scale_for(scale, second);
    if effective_scale >= DLAA_SCALE {
        return 1.0;
    }
    let log2_s = effective_scale.log2();
    let ramp = ((DLAA_SCALE - effective_scale) / (DLAA_SCALE - FULL_BIAS_SCALE)).clamp(0.0, 1.0);
    let target = (log2_s - ramp * (1.0 - DLSS_MIP_BIAS_EPSILON)).max(floor);
    let console_sec = (log2_s - 1.0).clamp(-2.0, 0.0);
    (target - console_sec).clamp(-1.0, 1.0)
}

pub(crate) fn auto_offset(second: f32) -> f32 {
    auto_curve().offset_for_scale(crate::dlss::render_scale(), second)
}

/// Upscaler-marked host sampler slots and their console descriptions, for live rewriting when
/// `texture_bias` or render scale changes.
static MARKED: Mutex<Option<HashMap<usize, [u32; 27]>>> = Mutex::new(None);
/// Active host sampler heaps (start, end, kept alive) so live rewrites stay within valid heaps.
static HEAPS: Mutex<Vec<Noted<ID3D12DescriptorHeap>>> = Mutex::new(Vec::new());
static NEXT_REGISTRATION: AtomicU64 = AtomicU64::new(1);

struct Noted<H> {
    token: u64,
    start: usize,
    end: usize,
    heap: H,
}

#[must_use]
pub(crate) struct Registration(u64);

impl Drop for Registration {
    fn drop(&mut self) {
        unregister(&HEAPS, &MARKED, self.0, crate::host::retire);
    }
}

fn unregister<H>(heaps: &Mutex<Vec<Noted<H>>>, marked: &Mutex<Option<HashMap<usize, [u32; 27]>>>, token: u64, retire: impl FnOnce(H)) {
    if let Some(heap) = forget(heaps, marked, token) {
        retire(heap);
    }
}

/// Records a host sampler heap of `bytes` starting at CPU descriptor handle `start`.
pub(crate) fn note_heap(heap: &ID3D12DescriptorHeap, start: usize, bytes: usize) -> Registration {
    Registration(note(&HEAPS, heap.clone(), start, bytes))
}

fn note<H>(heaps: &Mutex<Vec<Noted<H>>>, heap: H, start: usize, bytes: usize) -> u64 {
    let token = NEXT_REGISTRATION.fetch_add(1, Ordering::Relaxed);
    heaps
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Noted { token, start, end: start + bytes, heap });
    token
}

fn forget<H>(heaps: &Mutex<Vec<Noted<H>>>, marked: &Mutex<Option<HashMap<usize, [u32; 27]>>>, token: u64) -> Option<H> {
    let mut heaps = heaps.lock().unwrap_or_else(|e| e.into_inner());
    let at = heaps.iter().position(|noted| noted.token == token)?;
    let gone = heaps.swap_remove(at);
    let still_noted = |slot: usize| heaps.iter().any(|noted| (noted.start..noted.end).contains(&slot));
    if let Some(marked) = marked.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        marked.retain(|&slot, _| !(gone.start..gone.end).contains(&slot) || still_noted(slot));
    }
    Some(gone.heap)
}

/// Records or clears an upscaler-marked console sampler at CPU descriptor handle `at`.
pub(crate) fn written(at: usize, words: Option<&[u32; 27]>) {
    let marked = words.filter(|w| f32::from_bits(w[12]).is_finite() && f32::from_bits(w[12]) < 0.0);
    let mut m = MARKED.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(HashMap::new);
    match marked {
        Some(w) => {
            m.insert(at, *w);
        }
        None => {
            m.remove(&at);
        }
    }
}

/// Sets the upscaler mip LOD bias offset (`0.0..=2.0`, or `< 0.0` / non-finite for `auto`) and
/// immediately rewrites every tracked upscaler sampler in our host sampler heaps.
pub fn set_upscaler_bias(offset: f32) {
    let _ = upscaler_bias_offset();
    let v = if !offset.is_finite() || offset < 0.0 {
        -1.0
    } else {
        offset.clamp(0.0, 2.0)
    };
    if OFFSET_BITS.swap(v.to_bits(), Ordering::Relaxed) == v.to_bits() {
        return;
    }
    remake(v);
}

/// Live-toggles the NVIDIA DLSS guide auto mip LOD bias curve.
pub fn set_nvidia_curve(enabled: bool) {
    let offset = upscaler_bias_offset();
    if NVIDIA_CURVE.swap(enabled, Ordering::Relaxed) == enabled {
        return;
    }
    if offset < 0.0 {
        remake(-1.0);
    }
}

/// Live-toggles the soft Nyquist auto mip LOD bias curve.
pub fn set_nyquist_curve(enabled: bool) {
    let offset = upscaler_bias_offset();
    if NYQUIST_CURVE.swap(enabled, Ordering::Relaxed) == enabled {
        return;
    }
    if offset < 0.0 {
        remake(-1.0);
    }
}

/// Sets `texture_bias` from F10 / `settings.ini`:
/// - `None` or `-1.0`: `auto` (NVIDIA DLSS guide curve)
/// - `-2.0`: `nvidia` (NVIDIA DLSS guide curve)
/// - `-3.0`: `nyquist` (soft Nyquist curve)
/// - `>= 0.0`: fixed secondary bias offset (`0.0` = raw console bias, `0.5` = softer, `1.0` = neutral)
pub fn set_mode_live(value: Option<f64>) {
    let _ = upscaler_bias_offset();
    match value {
        None => {
            let prev_n = NVIDIA_CURVE.swap(false, Ordering::Relaxed);
            let prev_q = NYQUIST_CURVE.swap(false, Ordering::Relaxed);
            let prev_o = OFFSET_BITS.swap((-1.0f32).to_bits(), Ordering::Relaxed);
            if prev_n || prev_q || prev_o != (-1.0f32).to_bits() {
                remake(-1.0);
            }
        }
        Some(v) if v <= -2.5 => {
            let prev_n = NVIDIA_CURVE.swap(false, Ordering::Relaxed);
            let prev_q = NYQUIST_CURVE.swap(true, Ordering::Relaxed);
            let prev_o = OFFSET_BITS.swap((-1.0f32).to_bits(), Ordering::Relaxed);
            if prev_n || !prev_q || prev_o != (-1.0f32).to_bits() {
                remake(-1.0);
            }
        }
        Some(v) if v < 0.0 => {
            let prev_n = NVIDIA_CURVE.swap(true, Ordering::Relaxed);
            let prev_q = NYQUIST_CURVE.swap(false, Ordering::Relaxed);
            let prev_o = OFFSET_BITS.swap((-1.0f32).to_bits(), Ordering::Relaxed);
            if !prev_n || prev_q || prev_o != (-1.0f32).to_bits() {
                remake(-1.0);
            }
        }
        Some(v) => {
            NVIDIA_CURVE.store(false, Ordering::Relaxed);
            NYQUIST_CURVE.store(false, Ordering::Relaxed);
            set_upscaler_bias(v as f32);
        }
    }
}

/// Returns `(offset, curve_name)` representing the live upscaler mip LOD bias state.
pub fn status() -> String {
    let offset = upscaler_bias_offset();
    let scale = crate::dlss::render_scale();
    if offset < 0.0 || !offset.is_finite() {
        let curve = auto_curve();
        let bias = curve.effective_bias(scale);
        format!(
            "Auto ({} curve): effective bias {bias:+.2} at {:.0}% render scale.",
            curve.name(),
            scale * 100.0
        )
    } else {
        format!("Fixed secondary bias offset +{offset:.2}.")
    }
}

/// Rewrites tracked upscaler samplers whenever render scale changes under `auto` mode.
pub(crate) fn render_scale_changed() {
    if upscaler_bias_offset() < 0.0 {
        remake(-1.0);
    }
}

fn remake(v: f32) {
    let Some(host) = crate::host::host_if_initialized() else { return };
    let heaps = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    let marked = MARKED.lock().unwrap_or_else(|e| e.into_inner());
    let mut made = 0;
    for (&at, words) in marked.iter().flatten() {
        if !heaps.iter().any(|noted| (noted.start..noted.end).contains(&at)) {
            continue;
        }
        let desc = crate::mip_bias::adjust_console(words);
        // SAFETY: slot lies inside a live host sampler heap held in `HEAPS`.
        unsafe {
            host.device
                .CreateSampler(&desc, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at });
        }
        made += 1;
    }
    if v < 0.0 {
        let scale = crate::dlss::render_scale();
        let curve = auto_curve();
        tracing::info!(
            curve = curve.name(),
            scale,
            bias = curve.effective_bias(scale),
            samplers = made,
            "samplers: upscaler texture mip LOD bias updated live"
        );
    } else {
        tracing::info!(
            offset = v,
            samplers = made,
            "samplers: upscaler texture mip LOD bias updated live"
        );
    }
}

/// The console's sampler description (27 words).
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: level_bias(f(11), f(12)),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    struct HeapClone(&'static str, Rc<Cell<u32>>);

    impl Drop for HeapClone {
        fn drop(&mut self) {
            self.1.set(self.1.get() + 1);
        }
    }

    type Marked = Mutex<Option<HashMap<usize, [u32; 27]>>>;

    fn marked_at(slots: &[usize]) -> Marked {
        Mutex::new(Some(slots.iter().map(|&slot| (slot, [0; 27])).collect()))
    }

    fn marked_slots(marked: &Marked) -> Vec<usize> {
        let mut slots: Vec<usize> = marked.lock().unwrap().as_ref().unwrap().keys().copied().collect();
        slots.sort_unstable();
        slots
    }

    #[test]
    fn default_auto_curve_follows_nvidia_dlss_guide_and_nyquist_is_opt_in() {
        assert_eq!(startup_curve(None), AutoCurve::Nvidia);
        assert_eq!(startup_curve(Some("nvidia")), AutoCurve::Nvidia);
        assert_eq!(startup_curve(Some("nyquist")), AutoCurve::Nyquist);
        assert_eq!(startup_curve(Some("soft")), AutoCurve::Nyquist);

        // At 0.6667x (Quality), NVIDIA guide targets ~log2(2/3) - 0.95 = -1.535;
        // Nyquist targets log2(2/3) = -0.585.
        let q = 2.0f32 / 3.0;
        let nv = AutoCurve::Nvidia.effective_bias(q);
        let nyq = AutoCurve::Nyquist.effective_bias(q);
        assert!((nv - (-1.535)).abs() < 0.02, "nvidia={nv}");
        assert!((nyq - (-0.585)).abs() < 0.02, "nyquist={nyq}");
        // At DLAA 1.0x, both curves neutralize the console's negative bias to 0.0.
        assert!((AutoCurve::Nvidia.effective_bias(1.0)).abs() < 1e-4);
        assert!((AutoCurve::Nyquist.effective_bias(1.0)).abs() < 1e-4);
    }

    #[test]
    fn forgetting_a_token_drops_only_unreferenced_marked_slots() {
        let dropped = Rc::new(Cell::new(0));
        let heaps: Mutex<Vec<Noted<HeapClone>>> = Mutex::new(Vec::new());
        let marked = marked_at(&[0x1010, 0x1200, 0x2010]);
        let first = note(&heaps, HeapClone("first", dropped.clone()), 0x1000, 0x100);
        let again = note(&heaps, HeapClone("again", dropped.clone()), 0x1000, 0x100);
        let other = note(&heaps, HeapClone("other", dropped.clone()), 0x2000, 0x100);
        assert!(first != again && again != other);

        let gone = forget(&heaps, &marked, again).unwrap();
        assert_eq!(gone.0, "again");
        drop(gone);
        assert_eq!(marked_slots(&marked), [0x1010, 0x1200, 0x2010]);

        let gone = forget(&heaps, &marked, first).unwrap();
        drop(gone);
        assert_eq!(marked_slots(&marked), [0x1200, 0x2010]);

        let gone = forget(&heaps, &marked, other).unwrap();
        drop(gone);
        assert_eq!(marked_slots(&marked), [0x1200]);
        assert_eq!(dropped.get(), 3);
    }

    #[test]
    fn level_bias_with_offset_clamps_and_eases_negative_secondary() {
        assert!((level_bias_with_offset(0.0, -1.5, 0.0) - (-1.5)).abs() < 1e-4);
        assert!((level_bias_with_offset(0.0, -1.5, 0.5) - (-1.0)).abs() < 1e-4);
        assert!((level_bias_with_offset(0.0, -1.5, 2.0) - 0.0).abs() < 1e-4);
        assert!((level_bias_with_offset(-0.25, 0.0, 1.0) - (-0.25)).abs() < 1e-4);
    }
}
