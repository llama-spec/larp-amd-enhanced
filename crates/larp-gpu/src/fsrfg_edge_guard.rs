//! FSR 2x SDR midpoint edge guard (ported from PengVIn `edge_guard.comp` /
//! `edge_guard.rs` Standard mode to HLSL `cs_5_1` for D3D12).
//!
//! Runs in-place on `pictures.generated[0]` on our FSR async compute queue
//! right after `ffxDispatch` (when `each == 1`, SDR `RGBA8`/`BGRA8`, and not
//! on a reset frame). Standard mode (`correction = 1`) requires zero extra
//! history textures / zero extra VRAM, skips the center 56% of pixels in 4
//! instructions, and clamps fast-panning border/road/tail-light excursions
//! using the current real frame, motion vectors, and scene depth.
//!
//! Default ON; set `LARP_FSR_EDGE_GUARD=0|off|false|no` to disable.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;

use windows::core::s;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::Host;

/// Default ON; `LARP_FSR_EDGE_GUARD=0|off|false|no` disables the pass.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_FSR_EDGE_GUARD").is_ok_and(|v| {
            let v = v.trim();
            v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no")
        });
        tracing::info!(on, "perf: FSR 2x SDR edge-guard compute pass (LARP_FSR_EDGE_GUARD)");
        on
    })
}

#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq)]
struct DepthParams {
    active: [u32; 2],
    near_over_far: f32,
    inverted: u32,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) struct Params {
    active: [u32; 2],
    scale: [f32; 2],
    depth: DepthParams,
    correction: u32, // 1 = standard (zero history VRAM)
    old_scale: [f32; 2],
}

const PARAMS_DWORDS: u32 = (size_of::<Params>() / 4) as u32;
const _: () = assert!(size_of::<Params>() == 44);
const _: () = assert!(PARAMS_DWORDS == 11);

fn ordered_planes(planes: [f32; 2]) -> Option<(f32, f32, bool)> {
    let [a, b] = planes;
    if !a.is_finite() || !b.is_finite() || a < 0.0 || b < 0.0 {
        return None;
    }
    if a == 0.0 || b == 0.0 {
        // Infinite far plane encoded as 0 with positive near plane.
        let near = a.max(b);
        return (near > 0.0).then_some((near, 0.0, true));
    }
    let (near, far) = if a < b { (a, b) } else { (b, a) };
    (near > 0.0 && near < far).then_some((near, far, false))
}

fn depth_srv_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        | DXGI_FORMAT_R32G8X24_TYPELESS
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
            Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS)
        }
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        _ => None,
    }
}

fn vectors_srv_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R32G32_TYPELESS => Some(DXGI_FORMAT_R32G32_FLOAT),
        _ => None,
    }
}

fn sdr_color_supported(format: DXGI_FORMAT) -> bool {
    matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM)
}

impl Params {
    pub(crate) fn build(
        mv_allocated: [u32; 2],
        depth_allocated: [u32; 2],
        render: [u32; 2],
        vectors_size: [u32; 2],
        vectors_scale: [f32; 2],
        planes: [f32; 2],
        depth_inverted: bool,
    ) -> Option<Self> {
        if (0..2).any(|i| {
            vectors_size[i] == 0
                || vectors_size[i] > mv_allocated[i]
                || render[i] == 0
                || render[i] > depth_allocated[i]
                || !vectors_scale[i].is_finite()
                || vectors_scale[i] == 0.0
        }) {
            return None;
        }
        let (near, far, infinite) = ordered_planes(planes)?;
        let near_over_far = if infinite { 0.0 } else { near / far };
        if !near_over_far.is_finite() {
            return None;
        }
        Some(Self {
            active: vectors_size,
            scale: [
                vectors_scale[0] / vectors_size[0] as f32,
                vectors_scale[1] / vectors_size[1] as f32,
            ],
            depth: DepthParams {
                active: render,
                near_over_far,
                inverted: u32::from(depth_inverted),
            },
            correction: 1,
            old_scale: [0.0, 0.0],
        })
    }
}

const SOURCE: &str = r#"
RWTexture2D<float4> midpoint : register(u0);
Texture2D<float4> realFrame : register(t0);
Texture2D<float2> motion : register(t1);
Texture2D<float> sceneDepth : register(t2);

cbuffer Params : register(b0) {
    uint2 mvSize;
    float2 uvScale;
    uint2 depthSize;
    float nearOverFar;
    uint inverted;
    uint correction;
    float oldScaleX;
    float oldScaleY;
};

float2 displacement(float2 uv) {
    int2 mvMax = int2(mvSize) - int2(1, 1);
    int2 p = clamp(int2(uv * float2(mvSize)), int2(0, 0), mvMax);
    return motion.Load(int3(p, 0)).xy * uvScale;
}

bool validVec(float2 v) {
    return all(abs(v) < float2(0.35, 0.35));
}

float peak(float3 rgb) {
    return max(max(rgb.r, rgb.g), rgb.b);
}

bool insideUv(float2 uv) {
    return all(uv >= float2(0.0, 0.0)) && all(uv < float2(1.0, 1.0));
}

float inverseDepth(float2 uv) {
    int2 dMax = int2(depthSize) - int2(1, 1);
    int2 p = clamp(int2(uv * float2(depthSize)), int2(0, 0), dMax);
    float d = sceneDepth.Load(int3(p, 0)).r;
    if (!(d > 0.0 && d < 1.0)) return 0.0;
    return lerp(nearOverFar, 1.0, inverted != 0u ? d : (1.0 - d));
}

float separation(float a, float b) {
    return abs(a - b) / max(a, b);
}

static const int2 crossOffsets[4] = {
    int2(-1, 0),
    int2(1, 0),
    int2(0, -1),
    int2(0, 1)
};

void includePatch(int2 q, int2 last, inout float3 lo, inout float3 hi) {
    [unroll]
    for (int j = -2; j <= 2; ++j) {
        [unroll]
        for (int i = -2; i <= 2; ++i) {
            int2 tap = clamp(q + int2(i, j), int2(0, 0), last);
            float3 c = realFrame.Load(int3(tap, 0)).rgb;
            lo = min(lo, c);
            hi = max(hi, c);
        }
    }
}

float minChannel(float3 rgb) {
    return min(min(rgb.r, rgb.g), rgb.b);
}

bool followsRoad(float2 at, float2 expected, float z, float2 size, float travel) {
    float2 flow = displacement(at);
    return validVec(flow)
        && length((flow - expected) * size) <= 0.06 * (2.0 * travel)
        && separation(z, inverseDepth(at)) <= 0.04;
}

float roadWeight(float3 lo, float3 hi) {
    return (1.0 - smoothstep(0.52, 0.65, peak(hi)))
        * (1.0 - smoothstep(0.12, 0.18, peak(hi - lo)));
}

float shadowRamp(float2 uv, float2 road, float2 size, float3 localHi) {
    float2 span = (uv - road) * size;
    float distancePx = length(span);
    if (distancePx < 12.0) return 0.0;
    float2 delta = span * (3.0 / distancePx);
    float2 q = road * size;
    int2 last = int2(size) - int2(1, 1);
    float3 outer = realFrame.Load(int3(clamp(int2(q), int2(0, 0), last), 0)).rgb;
    float3 middle = realFrame.Load(int3(clamp(int2(q + delta), int2(0, 0), last), 0)).rgb;
    float3 inner = realFrame.Load(int3(clamp(int2(q + 2.0 * delta), int2(0, 0), last), 0)).rgb;
    float rise = minChannel(min(outer - middle, middle - inner));
    float err = peak(abs(middle - 0.5 * (inner + outer)));
    return smoothstep(0.005, 0.025, rise)
        * (1.0 - smoothstep(0.015, 0.04, err))
        * smoothstep(0.02, 0.06, minChannel(outer - localHi))
        * (1.0 - smoothstep(0.12, 0.18, peak(outer) - minChannel(outer)));
}

bool limitBorderLeak(
    int2 p, float2 uv, float2 size, float4 fg, float2 mv,
    float2 probe, float travel, float z, float nearZ, inout float3 result
) {
    float3 here = realFrame.Load(int3(p, 0)).rgb;
    float high = peak(fg.rgb);
    if (peak(here) >= 0.32 || high - peak(here) <= 0.075) return false;
    float2 slow = displacement(probe);
    if (!validVec(slow) || !insideUv(probe + slow)) return false;
    float ratio = length(slow * size * 0.5) / travel;
    float weight = smoothstep(12.0, 22.0, travel) * (1.0 - smoothstep(0.35, 0.55, ratio));
    weight *= smoothstep(0.015, 0.055, separation(z, nearZ));
    float2 anchor = uv - 0.5 * slow;
    float2 source = uv - 0.5 * mv;
    float2 border = clamp(source, 0.5 / size, 1.0 - 0.5 / size);
    if (weight <= 0.0 || !insideUv(anchor)) return false;
    float borderZ = inverseDepth(border);
    float dz = max(separation(z, inverseDepth(anchor)), separation(z, borderZ));
    float2 a = displacement(anchor);
    float2 b = displacement(border);
    if (!validVec(a) || !validVec(b)) return false;
    float residual = max(length((a - mv) * size), length((b - mv) * size)) / (2.0 * travel);
    weight *= 1.0 - smoothstep(0.08, 0.16, dz);
    weight *= 1.0 - smoothstep(0.15, 0.30, residual);
    if (weight <= 0.0) return false;

    float3 localHi = here;
    float3 localLo = here;
    int2 last = int2(size) - int2(1, 1);
    includePatch(p, last, localLo, localHi);
    includePatch(int2(anchor * size), last, localLo, localHi);
    if (peak(localHi) >= 0.32 || peak(localHi - localLo) >= 0.18) return false;
    float3 roadLo = float3(1.0, 1.0, 1.0);
    float3 roadHi = float3(0.0, 0.0, 0.0);
    includePatch(int2(border * size), last, roadLo, roadHi);

    float3 hi = max(localHi, roadHi);
    float3 lo = min(localLo, roadLo);
    float uniformWeight = weight * (1.0 - smoothstep(0.22, 0.32, peak(hi)));
    uniformWeight *= 1.0 - smoothstep(0.075, 0.18, peak(hi - lo));
    uniformWeight *= smoothstep(0.075, 0.16, high - peak(hi));

    float shade = 0.8 * weight * roadWeight(roadLo, roadHi);
    shade *= smoothstep(0.06, 0.13, minChannel(fg.rgb - localHi));
    shade *= 1.0 - smoothstep(0.24, 0.30, peak(localHi));
    shade *= 1.0 - smoothstep(0.06, 0.10, peak(localHi - localLo));
    shade *= 1.0 - smoothstep(0.12, 0.18, high - minChannel(fg.rgb));
    shade *= 1.0 - smoothstep(0.52, 0.65, high);
    if (peak(roadHi) <= peak(localHi) + 0.02) shade = 0.0;
    if (shade > 0.0) {
        float2 halfway = lerp(uv, border, 0.5);
        if (!followsRoad(halfway, 0.5 * (mv + b), 0.5 * (z + borderZ), size, travel)) shade = 0.0;
        float3 mid = realFrame.Load(int3(clamp(int2(halfway * size), int2(0, 0), last), 0)).rgb;
        shade *= 1.0 - smoothstep(0.04, 0.10, peak(abs(mid - localHi)));
        float2 refined = uv - 0.5 * b;
        float2 road = border;
        if (shade > 0.0 && insideUv(source) && insideUv(refined)) {
            road = refined;
            if (!followsRoad(road, b, borderZ, size, travel)) shade = 0.0;
            if (any(int2(road * size) != int2(border * size))) {
                float3 refinedLo = float3(1.0, 1.0, 1.0);
                float3 refinedHi = float3(0.0, 0.0, 0.0);
                includePatch(int2(road * size), last, refinedLo, refinedHi);
                shade *= roadWeight(refinedLo, refinedHi);
            }
        }
        shade *= shadowRamp(uv, road, size, localHi);
    }
    if (max(uniformWeight, shade) <= 0.0) return false;
    float3 limited = lerp(fg.rgb, min(fg.rgb, hi + float3(0.035, 0.035, 0.035)), uniformWeight);
    float3 shaded = lerp(fg.rgb, min(fg.rgb, localHi + float3(0.035, 0.035, 0.035)), shade);
    result = min(limited, shaded);
    return true;
}

bool roadSeam(
    int2 p, float2 uv, float2 size, float4 fg, float2 mv,
    float2 probe, float travel, float z, float nearZ, inout float3 result
) {
    if (z <= 0.0 || nearZ <= 0.0 || any(size < float2(2.0, 2.0))) return false;
    float2 room = (mv > float2(0.0, 0.0)) ? uv : (1.0 - uv);
    float2 frames = room / max(abs(mv), float2(1e-7, 1e-7));
    float reach = min(frames.x, frames.y);
    float weight = smoothstep(0.28, 0.48, reach) * (1.0 - smoothstep(0.60, 0.81, reach));
    weight *= smoothstep(12.0, 24.0, travel) * (1.0 - smoothstep(80.0, 96.0, travel));
    weight *= smoothstep(0.20, 0.27, peak(fg.rgb));
    if (weight <= 0.0) return false;

    float3 here = realFrame.Load(int3(p, 0)).rgb;
    float high = peak(max(here, fg.rgb));
    float chroma = max(peak(abs(here - here.gbr)), peak(abs(fg.rgb - fg.gbr)));
    float lit = smoothstep(0.30, 0.42, high);
    float excess = smoothstep(0.06, 0.12, peak(fg.rgb) - peak(here));
    weight *= max(lit, excess);
    if (weight <= 0.0 || high >= 0.92 || chroma >= 0.19) return false;

    float2 margin = 0.5 / size;
    float2 at = clamp(uv - 0.5 * mv, margin, 1.0 - margin);
    float2 refined = displacement(at);
    float2 inward = displacement(probe);
    if (!validVec(refined) || !validVec(inward)) return false;
    float2 source = clamp(uv - 0.5 * refined, margin, 1.0 - margin);
    float dz = max(separation(z, nearZ), separation(z, inverseDepth(at)));
    float err = max(length((refined - mv) * size), length((inward - mv) * size));
    weight *= 1.0 - smoothstep(0.09, 0.15, dz);
    weight *= 1.0 - smoothstep(0.17, 0.26, err / (2.0 * travel));
    if (weight <= 0.0) return false;

    float spread = 0.0;
    float3 ends[2];
    [unroll]
    for (int i = 0; i < 2; ++i) {
        float2 centre = (i == 0) ? source : probe;
        float2 flow = (i == 0) ? displacement(source) : inward;
        float2 middle = lerp(uv, centre, 0.5);
        float2 midFlow = displacement(middle);
        float depth = (i == 0) ? inverseDepth(source) : nearZ;
        if (!validVec(flow) || !validVec(midFlow) || depth <= 0.0 || !insideUv(centre + flow)) return false;
        dz = separation(0.5 * (z + depth), inverseDepth(middle));
        err = length((midFlow - 0.5 * (mv + flow)) * size);
        if (i == 0) {
            float2 delta = mv / max(abs(mv.x), abs(mv.y));
            float2 other = displacement(centre + delta / float2(mvSize));
            if (!validVec(other)) return false;
            err = max(err, length((other - flow) * size));
            dz = max(dz, separation(depth, inverseDepth(centre + delta / float2(depthSize))));
        }
        weight *= 1.0 - smoothstep(0.015, 0.045, dz);
        weight *= 1.0 - smoothstep(1.0, 3.0, err);
        if (weight <= 0.0) return false;

        float2 pos = clamp(centre * size - 0.5, float2(0.0, 0.0), size - 1.0);
        int2 q = min(int2(pos), int2(size) - int2(2, 2));
        float2 f = pos - float2(q);
        float3 a = realFrame.Load(int3(q, 0)).rgb;
        float3 b = realFrame.Load(int3(q + int2(1, 0), 0)).rgb;
        float3 c = realFrame.Load(int3(q + int2(0, 1), 0)).rgb;
        float3 d = realFrame.Load(int3(q + int2(1, 1), 0)).rgb;
        spread = max(spread, peak(max(max(a, b), max(c, d)) - min(min(a, b), min(c, d))));
        ends[i] = lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
        chroma = max(chroma, peak(abs(ends[i] - ends[i].gbr)));
    }

    float3 lo = here;
    float3 hi = here;
    int2 last = int2(size) - int2(1, 1);
    [unroll]
    for (int i = 0; i < 4; ++i) {
        float2 delta = float2(crossOffsets[i]);
        float2 other = displacement(uv + delta / float2(mvSize));
        if (!validVec(other)) return false;
        weight *= 1.0 - smoothstep(1.0, 3.0, length((other - mv) * size));
        float diff = separation(z, inverseDepth(uv + delta / float2(depthSize)));
        weight *= 1.0 - smoothstep(0.015, 0.045, diff);
        int2 q = clamp(p + crossOffsets[i], int2(0, 0), last);
        float3 tap = realFrame.Load(int3(q, 0)).rgb;
        lo = min(lo, tap);
        hi = max(hi, tap);
    }
    weight *= 1.0 - smoothstep(0.06, 0.14, max(spread, peak(hi - lo)));
    lo = min(ends[0], ends[1]);
    hi = max(ends[0], ends[1]);
    weight *= 1.0 - smoothstep(0.82, 0.92, max(high, peak(hi)));
    weight *= 1.0 - smoothstep(0.10, 0.19, chroma);
    weight *= 1.0 - smoothstep(0.10, 0.21, peak(ends[1] - ends[0]));
    weight *= 1.0 - smoothstep(0.07, 0.16, peak(abs(here - clamp(here, lo, hi))));
    weight *= 1.0 - smoothstep(0.05, 0.095, peak(abs(fg.rgb - clamp(fg.rgb, lo, hi))));
    if (weight <= 0.0) return false;

    float mismatch = smoothstep(0.0, 0.12, peak(abs(fg.rgb - ends[0])));
    float3 limited = min(lerp(ends[0], ends[1], 0.2), ends[1] + 0.05);
    float3 target = lerp(ends[0], limited, mismatch);
    float drop = lerp(0.25, 0.06, smoothstep(0.28, 0.50, peak(here)));
    float3 change = clamp(target - fg.rgb, float3(-drop, -drop, -drop), float3(0.05, 0.05, 0.05));
    result = fg.rgb + change * (0.78 * weight);
    return true;
}

void ordinary(int2 p, int2 size, float2 uv, float edge, float2 mv, float4 fg, inout float3 result) {
    float high = peak(fg.rgb);
    if (high <= 0.20) return;
    if (correction != 0u && !insideUv(uv - mv)) {
        float travel = length(mv * float2(size) * 0.5);
        float2 probe = uv + mv * 0.5;
        if (travel > 12.0 && travel < 96.0 && insideUv(probe)) {
            float z = inverseDepth(uv);
            float nearZ = inverseDepth(probe);
            if (z > 0.0 && nearZ > z
                && limitBorderLeak(p, uv, float2(size), fg, mv, probe, travel, z, nearZ, result)) {
                return;
            }
            if (roadSeam(p, uv, float2(size), fg, mv, probe, travel, z, nearZ, result)) {
                return;
            }
        }
    }
    float speed = smoothstep(0.006, 0.045, length(mv));
    float band = smoothstep(lerp(0.88, 0.56, speed), 1.0, edge);
    if (speed * band <= 0.0) return;

    float2 at = uv - mv * 0.5;
    if (any(at < float2(0.0, 0.0)) || any(at >= float2(1.0, 1.0))) return;
    float2 refined = displacement(at);
    if (!validVec(refined)) return;
    float disagreement = length(refined - mv) / max(length(mv), 1e-5);
    float confidence = 1.0 - smoothstep(0.12, 0.45, disagreement);
    if (confidence <= 0.0) return;
    int2 q = int2(floor((uv - refined * 0.5) * float2(size)));
    if (any(q < int2(1, 1)) || any(q >= size - int2(1, 1))) return;

    float3 reference = realFrame.Load(int3(q, 0)).rgb;
    float supported = peak(reference);
    if (high - supported <= 0.10) return;
    [unroll]
    for (int j = -1; j <= 1; ++j) {
        [unroll]
        for (int i = -1; i <= 1; ++i) {
            supported = max(supported, peak(realFrame.Load(int3(q + int2(i, j), 0)).rgb));
        }
    }
    float excess = smoothstep(0.10, 0.38, high - supported);
    float weight = 0.86 * speed * band * confidence * excess * smoothstep(0.20, 0.50, high);
    if (weight <= 0.0) return;
    result = lerp(fg.rgb, min(fg.rgb, reference), weight);
}

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    uint outW, outH;
    midpoint.GetDimensions(outW, outH);
    int2 size = int2(outW, outH);
    int2 p = int2(tid.xy);
    if (any(p >= size)) return;
    float2 uv = (float2(p) + 0.5) / float2(size);
    float2 eccentricity = abs(uv * 2.0 - 1.0);
    float edge = max(eccentricity.x, eccentricity.y);
    if (edge <= 0.56) return;
    float4 fg = midpoint[p];
    if (peak(fg.rgb) <= 0.20) return;
    float2 mv = displacement(uv);
    if (!validVec(mv)) return;
    float3 result = fg.rgb;
    ordinary(p, size, uv, edge, mv, fg, result);
    if (any(result != fg.rgb)) {
        midpoint[p] = float4(result, fg.a);
    }
}
"#;

/// Ring of shader-visible descriptor slots (4 views per dispatch: u0, t0..t2).
const SLOTS: u32 = 32;
const VIEWS_PER_SLOT: u32 = 4;

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 device-owned resources are free-threaded; slot selection is atomic.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: plain feature query on a live device.
        unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut opts).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
            )?;
        }
        if !opts.TypedUAVLoadAdditionalFormats.as_bool() {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_NOTIMPL,
                "GPU lacks TypedUAVLoadAdditionalFormats for RGBA8/BGRA8 RWTexture2D load",
            ));
        }
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 3,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 1,
            },
        ];
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: PARAMS_DWORDS,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let cs = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: live descriptors, compiled shader bytecode, plain D3D12 object creation.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: cs.as_ptr().cast(),
                    BytecodeLength: cs.len(),
                },
                ..Default::default()
            };
            let pso_res = device.CreateComputePipelineState::<ID3D12PipelineState>(&pso_desc);
            let mut pso_desc = pso_desc;
            ManuallyDrop::drop(&mut pso_desc.pRootSignature);
            let pso = pso_res?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: SLOTS * VIEWS_PER_SLOT,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Self {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pso,
            })
        }
    }
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(p) => {
            tracing::info!("FSR 2x edge guard: compute pipeline ready (PengVIn standard mode)");
            Some(p)
        }
        Err(error) => {
            tracing::warn!(%error, "FSR 2x edge guard: unavailable; leaving FSR midpoint untouched");
            None
        }
    })
    .as_ref()
}

/// Runs the FSR 2x SDR midpoint edge guard in place on `midpoint`.
///
/// Preconditions (caller guarantees):
/// - `midpoint` is in `D3D12_RESOURCE_STATE_UNORDERED_ACCESS` (UAV barrier emitted inside).
/// - `real`, `vectors`, and `depth` are in `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    midpoint: &ID3D12Resource,
    real: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    vectors: &ID3D12Resource,
    depth: &ID3D12Resource,
    made_for: &[D3D12_RESOURCE_DESC; 2],
    render: [u32; 2],
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    planes: [f32; 2],
    depth_inverted: bool,
) {
    if !enabled() || !sdr_color_supported(format) || size[0] == 0 || size[1] == 0 {
        return;
    }
    let (Some(depth_fmt), Some(mv_fmt)) = (depth_srv_format(made_for[0].Format), vectors_srv_format(made_for[1].Format)) else {
        return;
    };
    let depth_alloc = [made_for[0].Width as u32, made_for[0].Height];
    let mv_alloc = [made_for[1].Width as u32, made_for[1].Height];
    let Some(params) = Params::build(mv_alloc, depth_alloc, render, vectors_size, vectors_scale, planes, depth_inverted) else {
        return;
    };
    let Some(p) = pass(&host.device) else {
        return;
    };

    let slot = p.next.fetch_add(1, Ordering::Relaxed) % SLOTS;
    let base_index = slot * VIEWS_PER_SLOT;
    let step = p.step as usize;
    let cpu = |offset: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: p.cpu + (base_index + offset) as usize * step,
    };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: p.gpu + u64::from(base_index) * u64::from(p.step),
    };

    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    let srv_desc = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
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
    let real_srv = srv_desc(format);
    let mv_srv = srv_desc(mv_fmt);
    let depth_srv = srv_desc(depth_fmt);

    // SAFETY: live device, open compute/direct command list, resources in required states
    // and retained by caller's `retire` list until fence completion.
    unsafe {
        host.device.CreateUnorderedAccessView(midpoint, None, Some(&uav_desc), cpu(0));
        host.device.CreateShaderResourceView(real, Some(&real_srv), cpu(1));
        host.device.CreateShaderResourceView(vectors, Some(&mv_srv), cpu(2));
        host.device.CreateShaderResourceView(depth, Some(&depth_srv), cpu(3));

        // Ensure FSR's UAV write into `midpoint` is visible before our in-place read/write.
        let mut barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: ManuallyDrop::new(Some(midpoint.clone())),
                }),
            },
        };
        list.ResourceBarrier(std::slice::from_ref(&barrier));
        ManuallyDrop::drop(&mut (*barrier.Anonymous.UAV).pResource);
        ManuallyDrop::drop(&mut barrier.Anonymous.UAV);

        list.SetDescriptorHeaps(&[Some(p.views.clone())]);
        list.SetComputeRootSignature(&p.root);
        list.SetPipelineState(&p.pso);
        list.SetComputeRootDescriptorTable(0, gpu);
        list.SetComputeRoot32BitConstants(1, PARAMS_DWORDS, (&raw const params).cast(), 0);
        list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
    }

    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            size = format_args!("{}x{}", size[0], size[1]),
            format = format.0,
            mv = format_args!("{}x{}", params.active[0], params.active[1]),
            depth = format_args!("{}x{}", params.depth.active[0], params.depth.active[1]),
            inverted = params.depth.inverted,
            "FSR 2x edge guard: first frame dispatched"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_guard_hlsl_compiles_cleanly() {
        let bytecode = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1")).expect("edge_guard cs_5_1 compile");
        assert!(!bytecode.is_empty());
    }

    #[test]
    fn edge_guard_params_validate_ranges_and_planes() {
        let p = Params::build(
            [2560, 1440],
            [2560, 1440],
            [2560, 1440],
            [2560, 1440],
            [-2560.0, -1440.0],
            [10000.0, 0.1],
            true,
        )
        .expect("valid params");
        assert_eq!(p.correction, 1);
        assert_eq!(p.depth.inverted, 1);
        assert!((p.scale[0] + 1.0).abs() < 1e-6);
        assert!((p.depth.near_over_far - 1e-5).abs() < 1e-8);

        // Infinite far plane encoded as 0.0 -> near_over_far == 0.0.
        let inf = Params::build([2560, 1440], [2560, 1440], [2560, 1440], [2560, 1440], [1.0, 1.0], [0.1, 0.0], true)
            .expect("infinite far plane");
        assert_eq!(inf.depth.near_over_far, 0.0);

        // Reject invalid scales / out-of-bounds active rects / NaN planes.
        assert!(Params::build([1920, 1080], [2560, 1440], [2560, 1440], [2560, 1440], [1.0, 1.0], [0.1, 100.0], false).is_none());
        assert!(Params::build([2560, 1440], [2560, 1440], [2560, 1440], [2560, 1440], [0.0, 1.0], [0.1, 100.0], false).is_none());
        assert!(Params::build([2560, 1440], [2560, 1440], [2560, 1440], [2560, 1440], [1.0, 1.0], [f32::NAN, 100.0], false).is_none());
    }

    #[test]
    fn edge_guard_format_mapping() {
        assert_eq!(depth_srv_format(DXGI_FORMAT_D32_FLOAT), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R32_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(
            depth_srv_format(DXGI_FORMAT_D32_FLOAT_S8X24_UINT),
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        );
        assert_eq!(vectors_srv_format(DXGI_FORMAT_R16G16_FLOAT), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert!(sdr_color_supported(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert!(sdr_color_supported(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert!(!sdr_color_supported(DXGI_FORMAT_R16G16B16A16_FLOAT));
    }
}
