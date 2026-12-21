//! AMD FidelityFX Super Resolution Ray Regeneration (`amd_fidelityfx_denoiser_dx12.dll` 1.2.1)
//! fed by GTA 6's real RT reflection hit distance (`63381c3250b287fa`), real world-space
//! camera view matrix & position delta (`71883e40620a567a`), and full G-buffer guides
//! (`albedo:0`, `normals+gloss:1`, `specular f0sq:2`).
//!
//! Zero-overhead bypass when `off` (single relaxed `AtomicBool` load).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::host::HostList;

/// `FFX_DENOISER_VERSION` = `(1 << 22) | (2 << 12) | 1` (`ffx_denoiser.h` 1.2.1).
pub const DENOISER_VERSION: u32 = (1 << 22) | (2 << 12) | 1;

/// `FfxApiDenoiserSignalFlags`.
pub const SIGNAL_INDIRECT_SPECULAR: u32 = 1 << 5;

/// `FfxApiDispatchDenoiserFlags`.
pub const DISPATCH_RESET: u32 = 1 << 0;
pub const DISPATCH_NON_ENCODED_ALBEDO: u32 = 1 << 1;

/// `FfxApiConfigureDenoiserKey` (`ffx_denoiser.h`).
const KEY_CROSS_BILATERAL_NORMAL_STRENGTH: u64 = 1;
const KEY_STABILITY_BIAS: u64 = 2;
const KEY_DISOCCLUSION_THRESHOLD: u64 = 6;

/// GTA 6's 6-target G-buffer format signature (DXGI_FORMAT numeric IDs).
pub const GBUFFER_SIGNATURE: [u32; 6] = [29, 28, 28, 28, 34, 28];

const GROUP: u32 = 8;
// Convert pass: 8 SRVs + 6 UAVs = 14 views; Remod pass: 4 SRVs + 1 UAV = 5 views -> 19 views/slot.
const VIEWS_PER_SLOT: u32 = 19;
const REMOD_TABLE_OFFSET: u32 = 14;
const RING_SLOTS: usize = 16;
const MAX_CONSECUTIVE_FAILURES: u32 = 30;

/// `ffxCreateContextDescDenoiser`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateDenoiser {
    header: Header,
    version: u32,
    max_render_size: [u32; 2],
    signal_flags: u32,
    checkerboard_signal_flags: u32,
    flags: u32,
}

/// `ffxConfigureDescDenoiserKeyValue`.
#[repr(C)]
#[derive(Clone, Copy)]
struct ConfigureDenoiserKeyValue {
    header: Header,
    key: u64,
    count: u64,
    data: *const c_void,
}

/// `FfxApiDenoiserSignal`.
#[repr(C)]
#[derive(Clone, Copy)]
struct DenoiserSignal {
    input: ffx::Resource,
    output: ffx::Resource,
    checkerboard_origin: u32,
}

/// `ffxDispatchDescDenoiser`.
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchDenoiser {
    header: Header,
    command_list: *mut c_void,
    linear_depth: ffx::Resource,
    motion_vectors: ffx::Resource,
    normals: ffx::Resource,
    specular_albedo: ffx::Resource,
    diffuse_albedo: ffx::Resource,
    motion_vector_scale: [f32; 3],
    jitter_offsets: [f32; 2],
    camera_position_delta: [f32; 3],
    view: [f32; 16],
    projection: [f32; 16],
    linear_depth_bounds: [f32; 2],
    render_size: [u32; 2],
    frame_index: u32,
    flags: u32,
}

/// `ffxDispatchDescDenoiserIndirectSpecular` (`FFX_API_DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR`).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchDenoiserIndirectSpecular {
    header: Header,
    signal: DenoiserSignal,
}

const _: () = {
    assert!(std::mem::size_of::<CreateDenoiser>() == 0x28);
    assert!(std::mem::size_of::<ConfigureDenoiserKeyValue>() == 0x28);
    assert!(std::mem::size_of::<DenoiserSignal>() == 0x68);
    assert!(std::mem::size_of::<DispatchDenoiser>() == 0x1C0);
    assert!(std::mem::size_of::<DispatchDenoiserIndirectSpecular>() == 0x78);
    assert!(std::mem::offset_of!(DispatchDenoiser, linear_depth) == 0x18);
    assert!(std::mem::offset_of!(DispatchDenoiser, motion_vector_scale) == 0x108);
    assert!(std::mem::offset_of!(DispatchDenoiser, view) == 0x128);
    assert!(std::mem::offset_of!(DispatchDenoiser, projection) == 0x168);
    assert!(std::mem::offset_of!(DispatchDenoiser, render_size) == 0x1B0);
};

/// Single-pass fused 8x8 compute shader converting GTA 6's G-buffer + depth + motion vectors
/// + RT reflection hit distance (`63381c3250b287fa`) + `EnvBRDFApprox2` specular albedo,
/// and demodulating radiance by diffuse albedo so surface textures stay 100% razor-sharp.
const CONVERT_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=24, b0), DescriptorTable(SRV(t0, numDescriptors=8), UAV(u0, numDescriptors=6))"

cbuffer Constants : register(b0) {
    uint width;
    uint height;
    float near_plane;
    float far_plane;
    float mv_scale_x;
    float mv_scale_y;
    uint flags;
    uint mv_width;
    uint mv_height;
    uint hit_width;
    uint hit_height;
    float scale_x;
    float3 cam_right;
    float scale_y;
    float3 cam_up;
    uint has_cam;
    float3 cam_back;
    uint has_hit;
};

Texture2D<float4> albedo_in : register(t0);
Texture2D<float4> normals_in : register(t1);
Texture2D<float> depth_in : register(t2);
Texture2D<float2> mv_in : register(t3);
Texture2D<float> prev_lin_depth_in : register(t4);
Texture2D<float4> color_in : register(t5);
Texture2D<float4> specular_in : register(t6);
Texture2D<float> hit_in : register(t7);

RWTexture2D<float> lin_depth_out : register(u0);
RWTexture2D<float4> mv_out : register(u1);
RWTexture2D<float4> normals_out : register(u2);
RWTexture2D<float4> albedo_out : register(u3);
RWTexture2D<float4> demod_out : register(u4);
RWTexture2D<float4> spec_albedo_out : register(u5);

float3 decode_oct24(float3 gba) {
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    float len2 = dot(n, n);
    return len2 > 1e-12 ? n * rsqrt(len2) : float3(0.0, 0.0, 1.0);
}

float2 encode_oct(float3 n) {
    float inv_l1 = rcp(abs(n.x) + abs(n.y) + abs(n.z) + 1e-6);
    float3 p = n * inv_l1;
    if (p.z < 0.0) {
        float2 s = float2(p.x >= 0.0 ? 1.0 : -1.0, p.y >= 0.0 ? 1.0 : -1.0);
        p.xy = (1.0 - abs(p.yx)) * s;
    }
    return p.xy * 0.5 + 0.5;
}

float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = saturate(abs(NoV));
    float4 X = float4(1.0, NoV, NoV * NoV, NoV * NoV * NoV);
    float4 Y = float4(1.0, alpha, alpha * alpha, alpha * alpha * alpha);
    float2x2 M1 = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 M2 = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 M3 = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 M4 = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float sc = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50.0);
    return mad(SpecularColor, max(0.0, sc), max(0.0, bias));
}

float linearize_depth(float z) {
    float n = max(min(near_plane, far_plane), 1e-4);
    float f = max(max(near_plane, far_plane), n + 1.0);
    bool inverted = (flags & 1u) != 0u;
    float denom = inverted ? (n + z * (f - n)) : (f - z * (f - n));
    return clamp((n * f) / max(denom, 1e-6), n, f);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }

    float raw_z = depth_in[id.xy];
    float cur_lin_z = linearize_depth(raw_z);
    float3 raw_col = color_in[id.xy].rgb;
    if (!all(isfinite(raw_col))) {
        raw_col = float3(0.0, 0.0, 0.0);
    }

    uint2 mv_coord = (mv_width == width && mv_height == height)
        ? id.xy
        : min(id.xy * uint2(mv_width, mv_height) / uint2(width, height), uint2(mv_width - 1, mv_height - 1));
    float2 raw_mv = mv_in[mv_coord];
    float2 mv_uv = (raw_mv * float2(mv_scale_x, mv_scale_y)) / float2(width, height);
    if (!all(isfinite(mv_uv))) {
        mv_uv = float2(0.0, 0.0);
    }

    float depth_delta = 0.0;
    if ((flags & 2u) != 0u) {
        float2 cur_uv = (float2(id.xy) + 0.5) / float2(width, height);
        float2 prev_uv = cur_uv + mv_uv;
        if (all(prev_uv >= 0.0) && all(prev_uv <= 1.0)) {
            int2 prev_px = clamp(int2(prev_uv * float2(width, height)), int2(0, 0), int2(width - 1, height - 1));
            float prev_lin_z = prev_lin_depth_in[prev_px];
            if (isfinite(prev_lin_z)) {
                depth_delta = prev_lin_z - cur_lin_z;
            }
        }
    }
    mv_out[id.xy] = float4(mv_uv, depth_delta, 0.0);

    float4 n_tex = normals_in[id.xy];
    float3 alb = albedo_in[id.xy].rgb;
    float3 spec_raw = specular_in[id.xy].rgb;
    bool is_sky = (!any(n_tex.rgb) && !any(alb)) || (cur_lin_z >= max(near_plane, far_plane) * 0.99);
    if (is_sky) {
        lin_depth_out[id.xy] = max(near_plane, far_plane) * 2.0;
        albedo_out[id.xy] = float4(1.0, 1.0, 1.0, 1.0);
        spec_albedo_out[id.xy] = float4(1.0, 1.0, 1.0, 1.0);
        normals_out[id.xy] = float4(0.5, 0.5, 1.0, 0.0);
        demod_out[id.xy] = float4(raw_col, 1000.0);
        return;
    }

    lin_depth_out[id.xy] = cur_lin_z;
    float3 n = decode_oct24(n_tex.gba);
    float2 oct = encode_oct(n);
    float roughness = saturate(1.0 - n_tex.r);
    normals_out[id.xy] = float4(oct, roughness, 0.0);

    // Specular F0 from GTA 6 slot 2 (f0sq) integrated with EnvBRDFApprox2 using real camera rays.
    float3 x2 = spec_raw * spec_raw;
    float3 f0 = x2 * (2.0 - x2);
    float nov = 0.5;
    if (has_cam != 0u && scale_x > 1e-4 && scale_y > 1e-4) {
        float2 ndc = float2(((float)id.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)id.y + 0.5) / height * 2.0);
        float3 ray = normalize(ndc.x / scale_x * cam_right + ndc.y / scale_y * cam_up - cam_back);
        nov = dot(n, -ray);
    }
    float3 spec_alb = max(EnvBRDFApprox2(f0, roughness * roughness, nov), 0.04);
    spec_albedo_out[id.xy] = float4(spec_alb, 1.0);

    // Resample GTA 6's real half-res RT reflection ray hit distance (63381c3250b287fa) into alpha.
    float hit_dist = 10.0;
    if (has_hit != 0u && hit_width > 0u && hit_height > 0u) {
        uint2 hc = min(id.xy * uint2(hit_width, hit_height) / uint2(width, height), uint2(hit_width - 1, hit_height - 1));
        float h = hit_in[hc];
        if (isfinite(h) && h >= 0.0) {
            hit_dist = clamp(h, 0.01, 1000.0);
        }
    }

    // Demodulate by diffuse albedo so AMD's denoiser filters lighting/RT noise while preserving textures.
    float3 safe_alb = max(saturate(alb), 0.06);
    float3 demod = clamp(raw_col / safe_alb, 0.0, 65000.0);
    albedo_out[id.xy] = float4(1.0, 1.0, 1.0, 1.0);
    demod_out[id.xy] = float4(demod, hit_dist);
}
"#;

/// Fast 8x8 post-denoise remodulation pass multiplying crisp full-res G-buffer albedo back
/// into AMD's denoised signal while preserving sky and bright HDR emissives.
const REMOD_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=4), UAV(u0, numDescriptors=1))"

cbuffer RemodConstants : register(b0) {
    uint width;
    uint height;
    float blend_strength;
    uint pad0;
};

Texture2D<float4> raw_color_in : register(t0);
Texture2D<float4> denoised_lit_in : register(t1);
Texture2D<float4> albedo_in : register(t2);
Texture2D<float4> normals_in : register(t3);

RWTexture2D<float4> final_out : register(u0);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float4 raw4 = raw_color_in[id.xy];
    float3 raw_col = raw4.rgb;
    float4 n_tex = normals_in[id.xy];
    float3 alb = albedo_in[id.xy].rgb;

    if (!any(n_tex.rgb) && !any(alb)) {
        final_out[id.xy] = raw4;
        return;
    }

    float3 lit = denoised_lit_in[id.xy].rgb;
    if (!all(isfinite(lit))) {
        final_out[id.xy] = raw4;
        return;
    }

    float3 safe_alb = max(saturate(alb), 0.06);
    float3 remod = max(lit, 0.0) * safe_alb;

    float luma = dot(max(raw_col, 0.0), float3(0.2126, 0.7152, 0.0722));
    float emissive_keep = saturate((luma - 3.0) / 5.0);
    float roughness = saturate(1.0 - n_tex.r);
    float rough_weight = smoothstep(0.06, 0.30, roughness);
    float w = blend_strength * rough_weight * (1.0 - emissive_keep);

    final_out[id.xy] = float4(lerp(raw_col, remod, w), raw4.a);
}
"#;

/// GTA 6 world-space camera view captured from shader `71883e40620a567a`.
#[derive(Clone, Copy, Debug)]
pub struct CameraView {
    pub world_to_view: [f32; 16],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub back: [f32; 3],
    pub position: [f32; 3],
    pub scale: [f32; 2],
}

impl CameraView {
    pub fn of_constants(words: &[u32]) -> Option<Self> {
        if words.len() < 51 {
            return None;
        }
        let w = |i: usize| f32::from_bits(words[i]);
        let block = |at: usize| -> [[f32; 4]; 4] { std::array::from_fn(|r| std::array::from_fn(|c| w(at + r * 4 + c))) };
        let (rot, inv) = (block(0), block(32));
        let dot = |a: &[f32; 4], b: &[f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let ortho = (0..3).all(|i| {
            (0..3).all(|j| (dot(&rot[i], &rot[j]) - f32::from(u8::from(i == j))).abs() < 1e-3) && rot[i][3] == 0.0
        });
        let no_trans = rot[3] == [0.0, 0.0, 0.0, 1.0] && inv[3] == [0.0, 0.0, 0.0, 1.0];
        let transposed = (0..3).all(|i| (0..3).all(|j| (rot[i][j] - inv[j][i]).abs() < 1e-4));
        if !(ortho && no_trans && transposed) {
            return None;
        }
        let position = [w(48), w(49), w(50)];
        if !position.iter().all(|p| p.is_finite()) {
            return None;
        }
        let scale = [w(16), w(21)].map(|s| if s.is_finite() && s > 0.0 { s } else { 0.0 });
        let mut wtv = rot;
        for j in 0..3 {
            wtv[3][j] = -(position[0] * rot[0][j] + position[1] * rot[1][j] + position[2] * rot[2][j]);
        }
        wtv[3][3] = 1.0;
        let flat = std::array::from_fn(|i| wtv[i / 4][i % 4]);
        Some(Self {
            world_to_view: flat,
            right: [inv[0][0], inv[0][1], inv[0][2]],
            up: [inv[1][0], inv[1][1], inv[1][2]],
            back: [inv[2][0], inv[2][1], inv[2][2]],
            position,
            scale,
        })
    }
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static GAVE_UP: AtomicBool = AtomicBool::new(false);
static CONSECUTIVE_FAILURES: AtomicU32 = AtomicU32::new(0);
static DISPATCHED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

static CAMERA: Mutex<Option<CameraView>> = Mutex::new(None);
static HIT_DIST: Mutex<Option<ID3D12Resource>> = Mutex::new(None);
static LAST_MOTION: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

#[inline]
pub fn active() -> bool {
    ENABLED.load(Relaxed) && !GAVE_UP.load(Relaxed)
}

pub fn set_enabled(on: bool) {
    let was = ENABLED.swap(on, Relaxed);
    if on {
        GAVE_UP.store(false, Relaxed);
        CONSECUTIVE_FAILURES.store(0, Relaxed);
    } else if was {
        crate::fsrrr_signals::reset();
        if let Ok(mut guard) = POOL.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = GBUFFER.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = HIT_DIST.lock() {
            *guard = None;
        }
    }
}

pub fn init_from_env() {
    if let Ok(v) = std::env::var("LARP_FSR_RR") {
        let trimmed = v.trim();
        let on = trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("on");
        set_enabled(on);
    }
}

pub(crate) fn note_camera(words: &[u32]) {
    if let Some(cam) = CameraView::of_constants(words) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(pos = ?cam.position, "FSR Ray Regeneration: captured GTA 6 world-space camera matrix");
        }
        if let Ok(mut guard) = CAMERA.lock() {
            *guard = Some(cam);
        }
    }
}

pub(crate) fn note_hit_distance(tex: ID3D12Resource) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        let desc = unsafe { tex.GetDesc() };
        tracing::info!(
            w = desc.Width,
            h = desc.Height,
            fmt = ?desc.Format,
            "FSR Ray Regeneration: captured GTA 6 RT reflection ray hit distance"
        );
    }
    if let Ok(mut guard) = HIT_DIST.lock() {
        *guard = Some(tex);
    }
}

pub fn status_line() -> String {
    if !ENABLED.load(Relaxed) {
        return "off".to_owned();
    }
    if GAVE_UP.load(Relaxed) {
        return "failed (fallback)".to_owned();
    }
    if let Ok(guard) = POOL.lock()
        && let Some(pool) = guard.as_ref()
    {
        let extra = crate::fsrrr_signals::active_tags();
        return if extra.is_empty() {
            format!("{} (R)", pool.provider)
        } else {
            format!("{} (R+{extra})", pool.provider)
        };
    }
    if ffx::api().is_some() && !ffx::versions(ffx::CREATE_DENOISER).is_empty() {
        "ready (waiting)".to_owned()
    } else {
        "no denoiser dll".to_owned()
    }
}

#[derive(Clone)]
pub(crate) struct CapturedGbuffer {
    pub(crate) albedo: ID3D12Resource,
    pub(crate) albedo_format: DXGI_FORMAT,
    pub(crate) normals: ID3D12Resource,
    pub(crate) normals_format: DXGI_FORMAT,
    pub(crate) specular: ID3D12Resource,
    pub(crate) specular_format: DXGI_FORMAT,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

unsafe impl Send for CapturedGbuffer {}

static GBUFFER: Mutex<Option<CapturedGbuffer>> = Mutex::new(None);

pub(crate) fn latest_gbuffer() -> Option<CapturedGbuffer> {
    GBUFFER.lock().ok().and_then(|g| g.clone())
}

pub(crate) fn latest_camera_pos() -> Option<[f32; 3]> {
    CAMERA.lock().ok().and_then(|c| c.map(|v| v.position))
}

pub(crate) fn latest_motion() -> Option<ID3D12Resource> {
    LAST_MOTION.lock().ok().and_then(|m| m.clone())
}

pub(crate) fn note_motion(tex: ID3D12Resource) {
    if let Ok(mut g) = LAST_MOTION.lock() {
        *g = Some(tex);
    }
}

pub(crate) fn observe_gbuffer(targets: &[(&ID3D12Resource, u32); 6]) {
    for (i, &(_, fmt)) in targets.iter().enumerate() {
        if fmt != GBUFFER_SIGNATURE[i] {
            return;
        }
    }
    let desc0 = unsafe { targets[0].0.GetDesc() };
    let desc1 = unsafe { targets[1].0.GetDesc() };
    if desc0.Width != desc1.Width || desc0.Height != desc1.Height || desc0.Width < 320 || desc0.Height < 180 {
        return;
    }
    let captured = CapturedGbuffer {
        albedo: targets[0].0.clone(),
        albedo_format: DXGI_FORMAT(targets[0].1 as i32),
        normals: targets[1].0.clone(),
        normals_format: DXGI_FORMAT(targets[1].1 as i32),
        specular: targets[2].0.clone(),
        specular_format: DXGI_FORMAT(targets[2].1 as i32),
        width: desc0.Width as u32,
        height: desc0.Height,
    };
    if let Ok(mut guard) = GBUFFER.lock() {
        *guard = Some(captured);
    }
}

pub(crate) struct FrameParams<'a> {
    pub color: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub motion_vectors: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub reset: bool,
}

struct Pipelines {
    convert_root: ID3D12RootSignature,
    convert_pso: ID3D12PipelineState,
    remod_root: ID3D12RootSignature,
    remod_pso: ID3D12PipelineState,
}

unsafe impl Send for Pipelines {}
unsafe impl Sync for Pipelines {}

fn build_compute_pso(device: &ID3D12Device, hlsl: &str, name: &str) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
    let code = crate::host::compile(hlsl, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("FSR RR {name} HLSL compile: {e}"))?;
    unsafe {
        let root: ID3D12RootSignature =
            device.CreateRootSignature(0, &code).map_err(|e| format!("{name} CreateRootSignature: {e}"))?;
        let pso: ID3D12PipelineState = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
            .map_err(|e| format!("{name} CreateComputePipelineState: {e}"))?;
        Ok((root, pso))
    }
}

fn pipelines(device: &ID3D12Device) -> Result<&'static Pipelines, String> {
    static MADE: OnceLock<Result<Pipelines, String>> = OnceLock::new();
    let res = MADE.get_or_init(|| {
        let (convert_root, convert_pso) = build_compute_pso(device, CONVERT_HLSL, "convert")?;
        let (remod_root, remod_pso) = build_compute_pso(device, REMOD_HLSL, "remod")?;
        Ok(Pipelines {
            convert_root,
            convert_pso,
            remod_root,
            remod_pso,
        })
    });
    res.as_ref().map_err(|e| e.clone())
}

struct DescriptorRing {
    heap: ID3D12DescriptorHeap,
    cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE,
    gpu_start: D3D12_GPU_DESCRIPTOR_HANDLE,
    stride: u32,
    tokens: Vec<Arc<()>>,
    next: usize,
}

unsafe impl Send for DescriptorRing {}

impl DescriptorRing {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: VIEWS_PER_SLOT * RING_SLOTS as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let heap: ID3D12DescriptorHeap =
            unsafe { device.CreateDescriptorHeap(&desc) }.map_err(|e| format!("CreateDescriptorHeap: {e}"))?;
        let cpu_start = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        let gpu_start = unsafe { heap.GetGPUDescriptorHandleForHeapStart() };
        let stride = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let tokens = (0..RING_SLOTS).map(|_| Arc::new(())).collect();
        Ok(Self { heap, cpu_start, gpu_start, stride, tokens, next: 0 })
    }

    fn acquire(&mut self) -> Option<(usize, Arc<()>)> {
        for offset in 0..self.tokens.len() {
            let idx = (self.next + offset) % self.tokens.len();
            if Arc::strong_count(&self.tokens[idx]) == 1 {
                self.next = (idx + 1) % self.tokens.len();
                return Some((idx, self.tokens[idx].clone()));
            }
        }
        None
    }

    fn cpu(&self, slot: usize, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let offset = (slot as u32 * VIEWS_PER_SLOT + index) as usize * self.stride as usize;
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu_start.ptr + offset }
    }

    fn gpu(&self, slot: usize, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let offset = (slot as u32 * VIEWS_PER_SLOT + index) as u64 * self.stride as u64;
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu_start.ptr + offset }
    }
}

struct DenoiserContext {
    ctx: ffx::Context,
}

unsafe impl Send for DenoiserContext {}

impl Drop for DenoiserContext {
    fn drop(&mut self) {
        if let Some(api) = ffx::api()
            && !self.ctx.is_null()
        {
            unsafe { (api.destroy)(&mut self.ctx, std::ptr::null()) };
        }
    }
}

struct PoolInner {
    context: DenoiserContext,
    ring: DescriptorRing,
    parity: usize,
    frame_index: u32,
    has_prev_depth: bool,
    prev_cam_pos: Option<[f32; 3]>,
    final_in_uav: bool,
}

struct Pool {
    width: u32,
    height: u32,
    color_format: DXGI_FORMAT,
    provider: String,
    lin_depth: [ID3D12Resource; 2],
    mv_out: ID3D12Resource,
    normals_out: ID3D12Resource,
    albedo_out: ID3D12Resource,
    spec_albedo_out: ID3D12Resource,
    demod_in: ID3D12Resource,
    denoised_lit: ID3D12Resource,
    final_out: ID3D12Resource,
    inner: Mutex<PoolInner>,
}

unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

static POOL: Mutex<Option<Arc<Pool>>> = Mutex::new(None);

fn create_uav_tex(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    initial_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let mut resource: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(&heap_props, D3D12_HEAP_FLAG_NONE, &desc, initial_state, None, &mut resource)
            .map_err(|e| format!("CreateCommittedResource({format:?} {width}x{height}): {e}"))?;
    }
    resource.ok_or_else(|| format!("CreateCommittedResource returned null ({format:?})"))
}

fn srv_format_for_depth(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        other => other,
    }
}

fn srv_format_for_color(resource: &ID3D12Resource, view_fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    let own = unsafe { resource.GetDesc() }.Format;
    match own {
        DXGI_FORMAT_R8G8B8A8_TYPELESS
        | DXGI_FORMAT_B8G8R8A8_TYPELESS
        | DXGI_FORMAT_R16G16B16A16_TYPELESS
        | DXGI_FORMAT_R32G32B32A32_TYPELESS => view_fmt,
        other => other,
    }
}

fn create_srv_2d(
    device: &ID3D12Device,
    resource: &ID3D12Resource,
    format: DXGI_FORMAT,
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    unsafe { device.CreateShaderResourceView(resource, Some(&desc), handle) };
}

fn create_uav_2d(
    device: &ID3D12Device,
    resource: &ID3D12Resource,
    format: DXGI_FORMAT,
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    unsafe { device.CreateUnorderedAccessView(resource, None, Some(&desc), handle) };
}

fn transition_barrier(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

pub fn perspective_row_major(fov_y: f32, aspect: f32, near: f32, far: f32, depth_inverted: bool) -> [f32; 16] {
    let fov = fov_y.clamp(0.05, std::f32::consts::PI - 0.05);
    let y_scale = 1.0 / (0.5 * fov).tan();
    let x_scale = y_scale / aspect.max(0.1);
    let n = near.min(far).max(1e-4);
    let f = near.max(far).max(n + 1.0);
    let (a, b) = if depth_inverted {
        (n / (n - f), (n * f) / (f - n))
    } else {
        (f / (f - n), (-n * f) / (f - n))
    };
    [
        x_scale, 0.0, 0.0, 0.0,
        0.0, y_scale, 0.0, 0.0,
        0.0, 0.0, a, 1.0,
        0.0, 0.0, b, 0.0,
    ]
}

const IDENTITY_4X4: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

fn configure_float(api: &ffx::Api, ctx: &mut ffx::Context, key: u64, value: f32) {
    let desc = ConfigureDenoiserKeyValue {
        header: Header::new(ffx::CONFIGURE_DENOISER_KEYVALUE),
        key,
        count: 1,
        data: (&value as *const f32).cast(),
    };
    unsafe { (api.configure)(ctx, &desc.header) };
}

fn create_pool(device: &ID3D12Device, width: u32, height: u32, color_format: DXGI_FORMAT) -> Result<Arc<Pool>, String> {
    let api = ffx::api().ok_or("FidelityFX loader not initialized")?;
    let mut backend = ffx::backend().ok_or("no host D3D12 backend")?;
    if ffx::versions(ffx::CREATE_DENOISER).is_empty() {
        return Err("amd_fidelityfx_denoiser_dx12.dll not loaded or unsupported on this device".to_owned());
    }
    let mut create = CreateDenoiser {
        header: Header { kind: ffx::CREATE_DENOISER, next: &mut backend.header },
        version: DENOISER_VERSION,
        max_render_size: [width, height],
        signal_flags: SIGNAL_INDIRECT_SPECULAR,
        checkerboard_signal_flags: 0,
        flags: 0,
    };
    let mut ctx: ffx::Context = std::ptr::null_mut();
    let rc = unsafe { (api.create)(&mut ctx, &mut create.header, std::ptr::null()) };
    if rc != ffx::OK || ctx.is_null() {
        return Err(format!("ffxCreateContext(DENOISER INDIRECT_SPECULAR) failed with code {rc}"));
    }

    configure_float(api, &mut ctx, KEY_CROSS_BILATERAL_NORMAL_STRENGTH, 1.5);
    configure_float(api, &mut ctx, KEY_STABILITY_BIAS, 0.35);
    configure_float(api, &mut ctx, KEY_DISOCCLUSION_THRESHOLD, 0.02);

    let provider = ffx::provider(&mut ctx).unwrap_or_else(|| "1.2.1".to_owned());
    let ring = DescriptorRing::new(device)?;
    let lin_depth_0 =
        create_uav_tex(device, width, height, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)?;
    let lin_depth_1 =
        create_uav_tex(device, width, height, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)?;
    let mv_out = create_uav_tex(
        device,
        width,
        height,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    )?;
    let normals_out = create_uav_tex(
        device,
        width,
        height,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    )?;
    let albedo_out = create_uav_tex(
        device,
        width,
        height,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    )?;
    let spec_albedo_out = create_uav_tex(
        device,
        width,
        height,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    )?;
    let demod_in = create_uav_tex(
        device,
        width,
        height,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    )?;
    let denoised_lit = create_uav_tex(
        device,
        width,
        height,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    )?;
    let final_out =
        create_uav_tex(device, width, height, color_format, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    tracing::info!(
        provider,
        width,
        height,
        ?color_format,
        "FSR Ray Regeneration: RT-hit-guided INDIRECT_SPECULAR denoiser context ready"
    );
    Ok(Arc::new(Pool {
        width,
        height,
        color_format,
        provider,
        lin_depth: [lin_depth_0, lin_depth_1],
        mv_out,
        normals_out,
        albedo_out,
        spec_albedo_out,
        demod_in,
        denoised_lit,
        final_out,
        inner: Mutex::new(PoolInner {
            context: DenoiserContext { ctx },
            ring,
            parity: 0,
            frame_index: 0,
            has_prev_depth: false,
            prev_cam_pos: None,
            final_in_uav: true,
        }),
    }))
}

fn get_or_create_pool(device: &ID3D12Device, width: u32, height: u32, color_format: DXGI_FORMAT) -> Result<Arc<Pool>, String> {
    let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pool) = guard.as_ref()
        && pool.width == width
        && pool.height == height
        && pool.color_format == color_format
    {
        return Ok(pool.clone());
    }
    let pool = create_pool(device, width, height, color_format)?;
    *guard = Some(pool.clone());
    Ok(pool)
}

pub(crate) fn denoise(list: &HostList, params: &FrameParams<'_>) -> Option<ID3D12Resource> {
    if !active() {
        return None;
    }
    let api = ffx::api()?;
    let host = crate::host::host()?;
    let device = &host.device;
    let [width, height] = params.render;
    if width < 320 || height < 180 {
        SKIPPED.fetch_add(1, Relaxed);
        return None;
    }

    let gbuf = {
        let guard = GBUFFER.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(g) if g.width == width && g.height == height => CapturedGbuffer {
                albedo: g.albedo.clone(),
                albedo_format: g.albedo_format,
                normals: g.normals.clone(),
                normals_format: g.normals_format,
                specular: g.specular.clone(),
                specular_format: g.specular_format,
                width: g.width,
                height: g.height,
            },
            _ => {
                SKIPPED.fetch_add(1, Relaxed);
                return None;
            }
        }
    };

    let cam = *CAMERA.lock().unwrap_or_else(|e| e.into_inner());
    let hit_tex = HIT_DIST.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let pipe = match pipelines(device) {
        Ok(p) => p,
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!("FSR Ray Regeneration: compute pipelines unavailable: {why}");
            }
            GAVE_UP.store(true, Relaxed);
            return None;
        }
    };

    let color_desc = unsafe { params.color.GetDesc() };
    let color_format = match color_desc.Format {
        DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R11G11B10_FLOAT
        | DXGI_FORMAT_R32G32B32A32_FLOAT
        | DXGI_FORMAT_R10G10B10A2_UNORM
        | DXGI_FORMAT_R8G8B8A8_UNORM => color_desc.Format,
        _ => DXGI_FORMAT_R16G16B16A16_FLOAT,
    };

    let pool = match get_or_create_pool(device, width, height, color_format) {
        Ok(p) => p,
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!("FSR Ray Regeneration: pool init failed: {why}");
            }
            if CONSECUTIVE_FAILURES.fetch_add(1, Relaxed) + 1 >= MAX_CONSECUTIVE_FAILURES {
                GAVE_UP.store(true, Relaxed);
            }
            return None;
        }
    };

    let mut inner = pool.inner.lock().unwrap_or_else(|e| e.into_inner());
    let Some((slot, token)) = inner.ring.acquire() else {
        SKIPPED.fetch_add(1, Relaxed);
        return None;
    };

    let cur_idx = inner.parity & 1;
    let prev_idx = 1 - cur_idx;
    let cur_lin_depth = &pool.lin_depth[cur_idx];
    let prev_lin_depth = &pool.lin_depth[prev_idx];

    let depth_desc = unsafe { params.depth.GetDesc() };
    let mv_desc = unsafe { params.motion_vectors.GetDesc() };
    let albedo_srv_fmt = srv_format_for_color(&gbuf.albedo, gbuf.albedo_format);
    let normals_srv_fmt = srv_format_for_color(&gbuf.normals, gbuf.normals_format);
    let specular_srv_fmt = srv_format_for_color(&gbuf.specular, gbuf.specular_format);
    let depth_srv_fmt = srv_format_for_depth(depth_desc.Format);

    // Table 0 (Convert + Demodulate + EnvBRDF + Hit Distance): 8 SRVs + 6 UAVs (indices 0..14).
    create_srv_2d(device, &gbuf.albedo, albedo_srv_fmt, inner.ring.cpu(slot, 0));
    create_srv_2d(device, &gbuf.normals, normals_srv_fmt, inner.ring.cpu(slot, 1));
    create_srv_2d(device, params.depth, depth_srv_fmt, inner.ring.cpu(slot, 2));
    create_srv_2d(device, params.motion_vectors, mv_desc.Format, inner.ring.cpu(slot, 3));
    create_srv_2d(device, prev_lin_depth, DXGI_FORMAT_R32_FLOAT, inner.ring.cpu(slot, 4));
    create_srv_2d(device, params.color, color_desc.Format, inner.ring.cpu(slot, 5));
    create_srv_2d(device, &gbuf.specular, specular_srv_fmt, inner.ring.cpu(slot, 6));
    let (hit_w, hit_h, has_hit) = if let Some(ref ht) = hit_tex {
        let hd = unsafe { ht.GetDesc() };
        create_srv_2d(device, ht, hd.Format, inner.ring.cpu(slot, 7));
        (hd.Width as u32, hd.Height, 1u32)
    } else {
        create_srv_2d(device, prev_lin_depth, DXGI_FORMAT_R32_FLOAT, inner.ring.cpu(slot, 7));
        (0u32, 0u32, 0u32)
    };

    create_uav_2d(device, cur_lin_depth, DXGI_FORMAT_R32_FLOAT, inner.ring.cpu(slot, 8));
    create_uav_2d(device, &pool.mv_out, DXGI_FORMAT_R16G16B16A16_FLOAT, inner.ring.cpu(slot, 9));
    create_uav_2d(device, &pool.normals_out, DXGI_FORMAT_R16G16B16A16_FLOAT, inner.ring.cpu(slot, 10));
    create_uav_2d(device, &pool.albedo_out, DXGI_FORMAT_R16G16B16A16_FLOAT, inner.ring.cpu(slot, 11));
    create_uav_2d(device, &pool.demod_in, DXGI_FORMAT_R16G16B16A16_FLOAT, inner.ring.cpu(slot, 12));
    create_uav_2d(device, &pool.spec_albedo_out, DXGI_FORMAT_R16G16B16A16_FLOAT, inner.ring.cpu(slot, 13));

    // Table 1 (Remodulate): 4 SRVs + 1 UAV (indices 14..19).
    create_srv_2d(device, params.color, color_desc.Format, inner.ring.cpu(slot, REMOD_TABLE_OFFSET));
    create_srv_2d(
        device,
        &pool.denoised_lit,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        inner.ring.cpu(slot, REMOD_TABLE_OFFSET + 1),
    );
    create_srv_2d(device, &gbuf.albedo, albedo_srv_fmt, inner.ring.cpu(slot, REMOD_TABLE_OFFSET + 2));
    create_srv_2d(device, &gbuf.normals, normals_srv_fmt, inner.ring.cpu(slot, REMOD_TABLE_OFFSET + 3));
    create_uav_2d(device, &pool.final_out, color_format, inner.ring.cpu(slot, REMOD_TABLE_OFFSET + 4));

    let mut pre_barriers = Vec::with_capacity(7);
    pre_barriers.push(transition_barrier(
        cur_lin_depth,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ));
    pre_barriers.push(transition_barrier(
        &pool.mv_out,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ));
    pre_barriers.push(transition_barrier(
        &pool.normals_out,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ));
    pre_barriers.push(transition_barrier(
        &pool.albedo_out,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ));
    pre_barriers.push(transition_barrier(
        &pool.spec_albedo_out,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ));
    pre_barriers.push(transition_barrier(
        &pool.demod_in,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ));
    if !inner.final_in_uav {
        pre_barriers.push(transition_barrier(
            &pool.final_out,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ));
        inner.final_in_uav = true;
    }

    let shader_flags = u32::from(params.depth_inverted) | (u32::from(inner.has_prev_depth && !params.reset) << 1);
    let (cam_right, cam_up, cam_back, scale_x, scale_y, has_cam) = match cam {
        Some(c) => (c.right, c.up, c.back, c.scale[0], c.scale[1], 1u32),
        None => ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 0.0, 0.0, 0u32),
    };
    let constants: [u32; 24] = [
        width,
        height,
        params.planes[0].to_bits(),
        params.planes[1].to_bits(),
        params.vectors_scale[0].to_bits(),
        params.vectors_scale[1].to_bits(),
        shader_flags,
        mv_desc.Width as u32,
        mv_desc.Height,
        hit_w,
        hit_h,
        scale_x.to_bits(),
        cam_right[0].to_bits(),
        cam_right[1].to_bits(),
        cam_right[2].to_bits(),
        scale_y.to_bits(),
        cam_up[0].to_bits(),
        cam_up[1].to_bits(),
        cam_up[2].to_bits(),
        has_cam,
        cam_back[0].to_bits(),
        cam_back[1].to_bits(),
        cam_back[2].to_bits(),
        has_hit,
    ];

    list.note_gpu_work();
    crate::cardzones::own(list, "layer: FSR Ray Regeneration");
    unsafe {
        list.list.ResourceBarrier(&pre_barriers);
        list.list.SetComputeRootSignature(&pipe.convert_root);
        list.list.SetPipelineState(&pipe.convert_pso);
        list.list.SetDescriptorHeaps(&[Some(inner.ring.heap.clone())]);
        list.list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, inner.ring.gpu(slot, 0));
        list.list.Dispatch(width.div_ceil(GROUP), height.div_ceil(GROUP), 1);

        let mid_barriers = [
            transition_barrier(
                cur_lin_depth,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition_barrier(
                &pool.mv_out,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition_barrier(
                &pool.normals_out,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition_barrier(
                &pool.albedo_out,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition_barrier(
                &pool.spec_albedo_out,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition_barrier(
                &pool.demod_in,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
        ];
        list.list.ResourceBarrier(&mid_barriers);
    }

    let near = params.planes[0].min(params.planes[1]).max(0.01);
    let far = params.planes[0].max(params.planes[1]).clamp(near + 1.0, 10000.0);
    let aspect = width as f32 / height as f32;
    let projection = perspective_row_major(params.fov, aspect, near, far, params.depth_inverted);

    let (view_mat, cam_delta) = match cam {
        Some(c) => {
            let delta = match inner.prev_cam_pos {
                Some(prev) if !params.reset => [prev[0] - c.position[0], prev[1] - c.position[1], prev[2] - c.position[2]],
                _ => [0.0, 0.0, 0.0],
            };
            inner.prev_cam_pos = Some(c.position);
            (c.world_to_view, delta)
        }
        None => (IDENTITY_4X4, [0.0, 0.0, 0.0]),
    };

    let mut indirect_spec = DispatchDenoiserIndirectSpecular {
        header: Header::new(ffx::DISPATCH_DENOISER_INDIRECT_SPECULAR),
        signal: DenoiserSignal {
            input: ffx::resource(&pool.demod_in, ffx::STATE_COMPUTE_READ),
            output: ffx::resource(&pool.denoised_lit, ffx::STATE_UNORDERED_ACCESS),
            checkerboard_origin: 0,
        },
    };
    let dispatch_flags =
        DISPATCH_NON_ENCODED_ALBEDO | if params.reset || !inner.has_prev_depth { DISPATCH_RESET } else { 0 };
    let dispatch = DispatchDenoiser {
        header: Header { kind: ffx::DISPATCH_DENOISER, next: &mut indirect_spec.header },
        command_list: list.list.as_raw(),
        linear_depth: ffx::resource(cur_lin_depth, ffx::STATE_COMPUTE_READ),
        motion_vectors: ffx::resource(&pool.mv_out, ffx::STATE_COMPUTE_READ),
        normals: ffx::resource(&pool.normals_out, ffx::STATE_COMPUTE_READ),
        specular_albedo: ffx::resource(&pool.spec_albedo_out, ffx::STATE_COMPUTE_READ),
        diffuse_albedo: ffx::resource(&pool.albedo_out, ffx::STATE_COMPUTE_READ),
        motion_vector_scale: [1.0, 1.0, 1.0],
        jitter_offsets: params.jitter,
        camera_position_delta: cam_delta,
        view: view_mat,
        projection,
        linear_depth_bounds: [near, far * 0.98],
        render_size: [width, height],
        frame_index: inner.frame_index,
        flags: dispatch_flags,
    };

    let rc = unsafe { (api.dispatch)(&mut inner.context.ctx, &dispatch.header) };
    list.hold(Box::new((pool.clone(), token, gbuf.albedo, gbuf.normals, gbuf.specular, hit_tex)));

    if rc != ffx::OK {
        FAILED.fetch_add(1, Relaxed);
        let fails = CONSECUTIVE_FAILURES.fetch_add(1, Relaxed) + 1;
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(rc, "FSR Ray Regeneration: ffxDispatch failed; falling back to plain FSR upscaling");
        }
        if fails >= MAX_CONSECUTIVE_FAILURES {
            GAVE_UP.store(true, Relaxed);
            tracing::warn!("FSR Ray Regeneration: disabled after {fails} consecutive failures");
        }
        return None;
    }

    let remod_consts: [u32; 4] = [width, height, 0.72_f32.to_bits(), 0];
    unsafe {
        let to_srv = [transition_barrier(
            &pool.denoised_lit,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )];
        list.list.ResourceBarrier(&to_srv);
        list.list.SetComputeRootSignature(&pipe.remod_root);
        list.list.SetPipelineState(&pipe.remod_pso);
        list.list.SetDescriptorHeaps(&[Some(inner.ring.heap.clone())]);
        list.list
            .SetComputeRoot32BitConstants(0, remod_consts.len() as u32, remod_consts.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, inner.ring.gpu(slot, REMOD_TABLE_OFFSET));
        list.list.Dispatch(width.div_ceil(GROUP), height.div_ceil(GROUP), 1);

        let post_barriers = [
            transition_barrier(
                &pool.denoised_lit,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
            transition_barrier(
                &pool.final_out,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
        ];
        list.list.ResourceBarrier(&post_barriers);
    }

    inner.final_in_uav = false;
    inner.parity ^= 1;
    inner.frame_index = inner.frame_index.wrapping_add(1);
    inner.has_prev_depth = true;
    CONSECUTIVE_FAILURES.store(0, Relaxed);
    DISPATCHED.fetch_add(1, Relaxed);

    Some(pool.final_out.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoiser_version_matches_sdk_1_2_1() {
        assert_eq!(DENOISER_VERSION, 0x0040_2001);
    }

    #[test]
    fn camera_view_parses_orthonormal_basis_and_translation() {
        let mut words = [0u32; 64];
        let set_f = |w: &mut [u32], i: usize, v: f32| w[i] = v.to_bits();
        // Identity rotation at 0..16 and inverse at 32..48
        for i in 0..4 {
            set_f(&mut words, i * 4 + i, 1.0);
            set_f(&mut words, 32 + i * 4 + i, 1.0);
        }
        set_f(&mut words, 16, 1.2);
        set_f(&mut words, 21, 2.1);
        set_f(&mut words, 48, 10.0);
        set_f(&mut words, 49, -20.0);
        set_f(&mut words, 50, 30.0);
        let cam = CameraView::of_constants(&words).expect("valid camera constants");
        assert_eq!(cam.position, [10.0, -20.0, 30.0]);
        assert_eq!(cam.world_to_view[12], -10.0);
        assert_eq!(cam.world_to_view[13], 20.0);
        assert_eq!(cam.world_to_view[14], -30.0);
        assert_eq!(cam.world_to_view[15], 1.0);
    }

    #[test]
    fn perspective_reversed_z_maps_near_and_far() {
        let m = perspective_row_major(std::f32::consts::FRAC_PI_2, 16.0 / 9.0, 0.1, 1000.0, true);
        let ndc = |z: f32| (z * m[10] + m[14]) / (z * m[11]);
        assert!((ndc(0.1) - 1.0).abs() < 1e-4);
        assert!(ndc(1000.0).abs() < 1e-4);
    }

    #[test]
    fn convert_and_remod_hlsl_compile_cleanly() {
        let c1 = crate::host::compile(CONVERT_HLSL, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .expect("FSR RR convert/EnvBRDF/hit-dist HLSL must compile under cs_5_1");
        let c2 = crate::host::compile(REMOD_HLSL, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .expect("FSR RR remod HLSL must compile under cs_5_1");
        assert!(c1.len() > 64 && c2.len() > 64);
    }
}
