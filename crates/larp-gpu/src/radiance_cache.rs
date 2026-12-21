//! In-frame GI radiance cache (`radiance_cache` / `LARP_RADIANCE_CACHE`),
//! ported from PengVIn (`radiance.rs` + `radiance.comp`).
//!
//! Runs immediately after the title's screen-probe GI evaluation compute shader
//! (`program_id == 0x86e5_0f87`, `Dispatch(count * 4, 1, 1)`). Within each
//! probe's 128-ray direction cell, pending rays bracketed by two already-traced
//! hits whose distances match within 10% and whose decoded RGB9E5 radiance
//! matches within 1% reuse the closer hit's radiance/distance and decrement the
//! tile ray-bin counter (`bins`), eliminating redundant GI ray traces.
//!
//! Zero overhead when disabled (single relaxed `AtomicBool` load).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

/// Console RDNA2 FNV-1a 32-bit program ID of the GI probe ray-binning/evaluate pass.
pub(crate) const EVALUATE_PROGRAM_ID: u32 = 0x86e5_0f87;

const RING_SLOTS: u32 = 256;
const VIEWS_PER_SLOT: u32 = 5; // t0=probes, u0=requests, u1=radiance, u2=distances, u3=bins

const RADIANCE_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint screen_x;
    uint screen_y;
    uint tile_size;
    uint columns;
    uint num_groups;
    uint probes_off;
    uint requests_off;
    uint radiance_off;
    uint distances_off;
    uint bins_off;
};

ByteAddressBuffer g_probes : register(t0);
RWByteAddressBuffer g_requests : register(u0);
RWByteAddressBuffer g_radiance : register(u1);
RWByteAddressBuffer g_distances : register(u2);
RWByteAddressBuffer g_bins : register(u3);

groupshared uint4 gs_masks[16];
groupshared uint2 gs_hits[128];

uint2 unpack_dir(uint r) {
    return uint2(r & 8191u, (r >> 13u) & 8191u);
}

uint cell_of(uint r) {
    uint2 d = unpack_dir(r) >> 11u;
    return d.y * 4u + d.x;
}

float3 decode_rgb9e5(uint v) {
    uint3 m = uint3(v & 511u, (v >> 9u) & 511u, (v >> 18u) & 511u);
    return float3(m) * exp2(float(v >> 27u) - 24.0f);
}

void collect_hit(uint i, uint r, uint dist_bits) {
    if ((r >> 30u) != 1u || dist_bits < 0x3000u || dist_bits >= 0x5800u) return;
    gs_hits[i] = uint2(r, dist_bits);
    uint c = cell_of(r);
    uint bit = 1u << (i & 31u);
    uint w = i >> 5u;
    if (w == 0u) InterlockedOr(gs_masks[c].x, bit);
    else if (w == 1u) InterlockedOr(gs_masks[c].y, bit);
    else if (w == 2u) InterlockedOr(gs_masks[c].z, bit);
    else InterlockedOr(gs_masks[c].w, bit);
}

[numthreads(64, 1, 1)]
void main(uint3 grp : SV_GroupID, uint lane : SV_GroupIndex) {
    uint id = grp.x;
    float depth = asfloat(g_probes.Load(probes_off + (id * 3u + 1u) * 4u));
    if (!(depth > 0.0f && depth < 160.0f)) return;
    uint xy = g_probes.Load(probes_off + (id * 3u) * 4u);
    uint2 pixel = unpack_dir(xy);
    if (pixel.x >= screen_x || pixel.y >= screen_y) return;

    if (lane < 16u) gs_masks[lane] = uint4(0u, 0u, 0u, 0u);
    uint base = id * 128u;
    uint pair = lane * 2u;
    uint2 flags = uint2(
        g_requests.Load(requests_off + (base + pair) * 4u),
        g_requests.Load(requests_off + (base + pair + 1u) * 4u)
    );
    uint dist = g_distances.Load(distances_off + ((base + pair) >> 1u) * 4u);

    GroupMemoryBarrierWithGroupSync();
    collect_hit(pair, flags.x, dist & 65535u);
    collect_hit(pair + 1u, flags.y, dist >> 16u);
    GroupMemoryBarrierWithGroupSync();

    if (pair < 8u || pair >= 120u) return;
    uint side = (flags.x < 0x40000000u) ? 0u : 1u;
    uint r = (side == 0u) ? flags.x : flags.y;
    if (r >= 0x40000000u) return;

    uint4 mask = gs_masks[cell_of(r)];
    if ((mask.x | mask.y | mask.z | mask.w) == 0u) return;

    uint lo = (mask.x != 0u) ? 0u : (mask.y != 0u) ? 1u : (mask.z != 0u) ? 2u : 3u;
    uint hi = (mask.w != 0u) ? 3u : (mask.z != 0u) ? 2u : (mask.y != 0u) ? 1u : 0u;
    uint lo_w = (lo == 0u) ? mask.x : (lo == 1u) ? mask.y : (lo == 2u) ? mask.z : mask.w;
    uint hi_w = (hi == 0u) ? mask.x : (hi == 1u) ? mask.y : (hi == 2u) ? mask.z : mask.w;
    uint first = lo * 32u + firstbitlow(lo_w);
    uint last = hi * 32u + firstbithigh(hi_w);
    if (first == last) return;

    uint2 a = gs_hits[first];
    uint2 b = gs_hits[last];
    if (((a.x ^ r) & 0x1c000000u) != 0u || ((b.x ^ r) & 0x1c000000u) != 0u) return;

    float2 d = float2(unpack_dir(r));
    float2 da = float2(unpack_dir(a.x)) - d;
    float2 db = float2(unpack_dir(b.x)) - d;
    float aa = dot(da, da);
    float bb = dot(db, db);
    if (max(aa, bb) > 1048576.0f || dot(da, db) > 0.0f) return;

    float2 t = float2(f16tof32(a.y), f16tof32(b.y));
    if (abs(t.x - t.y) > 0.1f * min(t.x, t.y)) return;

    uint colorA = g_radiance.Load(radiance_off + (base + first) * 4u);
    uint colorB = g_radiance.Load(radiance_off + (base + last) * 4u);
    float3 ca = decode_rgb9e5(colorA);
    float3 cb = decode_rgb9e5(colorB);
    float3 delta = ca - cb;
    if (dot(delta, delta) > 0.01f * max(dot(ca, ca), dot(cb, cb))) return;

    uint2 tile = pixel / tile_size;
    uint bin = (tile.y * columns + tile.x) * 8u + ((r >> 26u) & 7u);
    uint bin_addr = bins_off + bin * 4u;
    uint count = 0u;
    g_bins.InterlockedAdd(bin_addr, 0u, count);
    [loop]
    for (uint iter = 0u; iter < 64u; ++iter) {
        if (count == 0u || count > num_groups * 128u) return;
        uint seen = 0u;
        g_bins.InterlockedCompareExchange(bin_addr, count, count - 1u, seen);
        if (seen == count) break;
        count = seen;
    }

    bool nearestA = (aa <= bb);
    uint at = base + pair + side;
    g_radiance.Store(radiance_off + at * 4u, nearestA ? colorA : colorB);
    uint chosen_dist = nearestA ? a.y : b.y;
    uint shift = side * 16u;
    uint new_dist = (dist & ~(0xffffu << shift)) | ((chosen_dist & 0xffffu) << shift);
    g_distances.Store(distances_off + (at >> 1u) * 4u, new_dist);
    g_requests.Store(requests_off + at * 4u, r | 0x40000000u);
}
"#;

static ENABLED: AtomicBool = AtomicBool::new(false);
static DISPATCHED: AtomicU64 = AtomicU64::new(0);
static REJECT_LOGGED: AtomicBool = AtomicBool::new(false);

fn log_reject_once(reason: &'static str, groups: u32) {
    if !REJECT_LOGGED.swap(true, Relaxed) {
        tracing::info!(reason, groups, "GI in-frame radiance cache: skipped dispatch (logged once)");
    }
}

fn global_compute_uav_barrier(list: &HostList) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0,
        D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_TYPE_GLOBAL, D3D12_GLOBAL_BARRIER,
    };
    let barrier = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
    };
    // SAFETY: open GraphicsCommandList7 with valid stack-local Enhanced Global Barrier.
    unsafe { list.list7.Barrier(&[group]) };
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

pub fn init_from_env() {
    if let Ok(v) = std::env::var("LARP_RADIANCE_CACHE") {
        let on = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes");
        set_enabled(on);
    }
}

pub fn active() -> bool {
    enabled() && DISPATCHED.load(Relaxed) > 0
}

pub fn status_line() -> String {
    if !enabled() {
        return "Off (title traces all GI screen-probe rays).".to_owned();
    }
    let n = DISPATCHED.load(Relaxed);
    if n > 0 {
        format!("Active ({n} frames cached).")
    } else {
        "On (waiting for GI screen-probe ray binning pass).".to_owned()
    }
}

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    cpu_base: usize,
    gpu_base: u64,
    step: u32,
    next: AtomicU32,
}

// SAFETY: D3D12 device-owned objects are thread-safe.
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match make_pass() {
        Ok(p) => Some(p),
        Err(why) => {
            tracing::warn!(%why, "GI radiance cache: pipeline creation failed; disabled");
            None
        }
    })
    .as_ref()
}

fn make_pass() -> Result<Pass, String> {
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let device = &host.device;
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 4,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 1,
        },
    ];
    let params = [
        crate::host::root_param_constants(0, 10),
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
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let bc = crate::host::compile(RADIANCE_HLSL, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("compile radiance_cache: {e}"))?;
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
            .map_err(|e| format!("D3D12SerializeRootSignature: {e}"))?;
        let blob = blob.ok_or("null root signature blob")?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let root: ID3D12RootSignature = device
            .CreateRootSignature(0, bytes)
            .map_err(|e| format!("CreateRootSignature: {e}"))?;
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bc.as_ptr().cast(),
                BytecodeLength: bc.len(),
            },
            ..Default::default()
        };
        let pso: Result<ID3D12PipelineState, _> = device.CreateComputePipelineState(&pso_desc);
        std::mem::forget(pso_desc.pRootSignature);
        let pso = pso.map_err(|e| format!("CreateComputePipelineState: {e}"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: RING_SLOTS * VIEWS_PER_SLOT,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .map_err(|e| format!("CreateDescriptorHeap: {e}"))?;
        Ok(Pass {
            root,
            pso,
            cpu_base: heap.GetCPUDescriptorHandleForHeapStart().ptr,
            gpu_base: heap.GetGPUDescriptorHandleForHeapStart().ptr,
            step: device.GetDescriptorHandleIncrementSize(kind),
            heap,
            next: AtomicU32::new(0),
        })
    }
}

/// Host shadow buffer binding for one GI buffer.
pub(crate) struct BufSlot {
    pub resource: ID3D12Resource,
    pub byte_offset: u32,
    pub host_bytes: u32,
}

fn resolve_buf(table: u64, slot: u32, min_bytes: u64, need_uav: bool) -> Option<BufSlot> {
    let view = crate::descriptor::view(table + u64::from(slot) * 32)?;
    let (addr, size) = crate::descriptor::host::buffer_range(&view)?;
    if size < min_bytes || (addr & 3) != 0 {
        return None;
    }
    let shadow = crate::shadow::try_found(addr, min_bytes).ok()??;
    let (host_width, flags) = shadow.host_shape();
    if need_uav && !flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        return None;
    }
    let off = shadow.offset(addr);
    if (off & 3) != 0 || off + min_bytes > host_width || host_width > u64::from(u32::MAX) {
        return None;
    }
    Some(BufSlot {
        resource: shadow.buffer.clone(),
        byte_offset: off as u32,
        host_bytes: host_width as u32,
    })
}

fn raw_srv(host_bytes: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: host_bytes / 4,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    }
}

fn raw_uav(host_bytes: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: host_bytes / 4,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            },
        },
    }
}

/// Runs the in-frame radiance cache pass immediately after `0x86e5_0f87`.
/// Returns `true` if the pass was recorded (caller must call `state.after_foreign(list)`).
pub(crate) fn record(
    list: &HostList,
    global_table: u64,
    pass_table: u64,
    groups: u32,
    probe_words: impl Fn(u8, u32, u64, usize) -> Vec<u32>,
) -> bool {
    if !enabled() || groups == 0 || !groups.is_multiple_of(4) {
        if enabled() {
            log_reject_once("groups_not_multiple_of_4", groups);
        }
        return false;
    }
    // Validate dimensions from pass slot 3 (view), global slot 28 (grid), pass slot 16 (layout).
    let view_w = probe_words(1, 3 * 8, 0x44, 2);
    if view_w.len() != 2 {
        log_reject_once("view_probe_failed", groups);
        return false;
    }
    let wf = f32::from_bits(view_w[0]);
    let hf = f32::from_bits(view_w[1]);
    let screen = [wf as u32, hf as u32];
    if [screen[0] as f32, screen[1] as f32] != [wf, hf]
        || !(1..=8192).contains(&screen[0])
        || !(1..=8192).contains(&screen[1])
    {
        log_reject_once("screen_dims_invalid", groups);
        return false;
    }
    let grid_w = probe_words(0, 28 * 8, 0x704, 2);
    let layers_w = probe_words(1, 16 * 8, 0x1f4, 1);
    let pitch_w = probe_words(1, 16 * 8, 0x48, 1);
    let tiles_w = probe_words(1, 16 * 8, 0x90, 2);
    if grid_w.len() != 2 || layers_w.len() != 1 || pitch_w.len() != 1 || tiles_w.len() != 2 {
        log_reject_once("grid_or_layout_probe_failed", groups);
        return false;
    }
    let Some(count) = grid_w[0].checked_mul(grid_w[1]).and_then(|v| v.checked_mul(layers_w[0])) else {
        log_reject_once("probe_count_overflow", groups);
        return false;
    };
    let pitch = pitch_w[0];
    let [columns, rows] = [tiles_w[0], tiles_w[1]];
    if !(1..=65535).contains(&count) || groups != count * 4 || !(1..=8192).contains(&pitch) {
        log_reject_once("groups_count_mismatch", groups);
        return false;
    }
    let tile_size = pitch.saturating_mul(16);
    if tile_size == 0 || [screen[0].div_ceil(tile_size), screen[1].div_ceil(tile_size)] != [columns, rows] {
        log_reject_once("tile_size_mismatch", groups);
        return false;
    }
    // Sanity check: global slot 7 matches pass slot 13 (`requests` buffer).
    let Some((g7_addr, _)) = crate::descriptor::view(global_table + 7 * 32)
        .and_then(|v| crate::descriptor::host::buffer_range(&v))
    else {
        log_reject_once("g7_view_missing", groups);
        return false;
    };
    let Some((p13_addr, _)) = crate::descriptor::view(pass_table + 13 * 32)
        .and_then(|v| crate::descriptor::host::buffer_range(&v))
    else {
        log_reject_once("p13_view_missing", groups);
        return false;
    };
    if g7_addr != p13_addr {
        log_reject_once("g7_p13_addr_mismatch", groups);
        return false;
    }

    let rays = u64::from(count) * 128;
    let Some(probes) = resolve_buf(pass_table, 4, u64::from(count) * 12, false) else {
        log_reject_once("resolve_probes_failed", groups);
        return false;
    };
    let Some(requests) = resolve_buf(pass_table, 13, rays * 4, true) else {
        log_reject_once("resolve_requests_failed", groups);
        return false;
    };
    let Some(radiance) = resolve_buf(pass_table, 12, rays * 4, true) else {
        log_reject_once("resolve_radiance_failed", groups);
        return false;
    };
    let Some(distances) = resolve_buf(pass_table, 11, rays * 2, true) else {
        log_reject_once("resolve_distances_failed", groups);
        return false;
    };
    let Some(bins) = resolve_buf(pass_table, 10, u64::from(columns) * u64::from(rows) * 32, true) else {
        log_reject_once("resolve_bins_failed", groups);
        return false;
    };

    let Some(host) = crate::host::host() else { return false };
    let Some(p) = pass() else { return false };
    let slot = p.next.fetch_add(1, Relaxed) % RING_SLOTS;
    let base_idx = (slot * VIEWS_PER_SLOT) as usize;
    let cpu = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: p.cpu_base + (base_idx + i) * p.step as usize,
    };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: p.gpu_base + (base_idx as u64) * u64::from(p.step),
    };
    let consts = [
        screen[0],
        screen[1],
        tile_size,
        columns,
        count,
        probes.byte_offset,
        requests.byte_offset,
        radiance.byte_offset,
        distances.byte_offset,
        bins.byte_offset,
    ];
    list.note_gpu_work();
    crate::cardzones::own(list, "layer: GI in-frame radiance cache");
    unsafe {
        host.device.CreateShaderResourceView(&probes.resource, Some(&raw_srv(probes.host_bytes)), cpu(0));
        host.device.CreateUnorderedAccessView(&requests.resource, None, Some(&raw_uav(requests.host_bytes)), cpu(1));
        host.device.CreateUnorderedAccessView(&radiance.resource, None, Some(&raw_uav(radiance.host_bytes)), cpu(2));
        host.device.CreateUnorderedAccessView(&distances.resource, None, Some(&raw_uav(distances.host_bytes)), cpu(3));
        host.device.CreateUnorderedAccessView(&bins.resource, None, Some(&raw_uav(bins.host_bytes)), cpu(4));

        global_compute_uav_barrier(list);
        list.list.SetComputeRootSignature(&p.root);
        list.list.SetPipelineState(&p.pso);
        list.list.SetDescriptorHeaps(&[Some(p.heap.clone())]);
        list.list.SetComputeRoot32BitConstants(0, consts.len() as u32, consts.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, gpu);
        list.list.Dispatch(count, 1, 1);
        global_compute_uav_barrier(list);
    }
    list.hold(Box::new((
        probes.resource,
        requests.resource,
        radiance.resource,
        distances.resource,
        bins.resource,
    )));
    if DISPATCHED.fetch_add(1, Relaxed) == 0 {
        tracing::info!(probes = count, screen = ?screen, tile_size, "GI in-frame radiance cache active");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radiance_cache_hlsl_compiles() {
        let bc = crate::host::compile(RADIANCE_HLSL, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .expect("radiance cache HLSL must compile under cs_5_1");
        assert!(bc.len() > 64);
    }
}
