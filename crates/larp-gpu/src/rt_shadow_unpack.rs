//! RT local shadow atlas linear unpack and secondary (hair / non-BVH) pass
//! composite on D3D12, ported from PengVIn (`rt_shadow_unpack.rs` &
//! `rt_shadow_composite/{scan,resolve}.comp`).
//!
//! Under PS5 Pro / High RT local shadows, `CS_DenoiseShadowMaskPoissonDisc`
//! writes `BankedFormat3ETargets[idx]` (`R8_UINT`) in LARP's swizzled layout
//! `(round(63 * sqrt(shadow)) << 2) | min(class, 3)` (so history reads in the
//! 7 replaced + 2 translated shadow shaders stay consistent), while the 240
//! `TL_PS_*` lighting shaders read `t232` as linear `byte / 255`.
//!
//! Right after `CShadowMask_Denoise` finishes:
//! - Plain unpack writes exact linear `round(((s / 63)^2) * 255)` (`s = (b >> 2) & 63`)
//!   into the otherwise-unused `TraceResolveFormat3ETarget` (`t232`).
//! - When the secondary (hair / non-BVH) pass is active (PS5 Pro turns it on),
//!   the two-stage composite scans `BankedFormat2ATargets[idx]` against
//!   `DenoiseFormat2ATarget` (`t231`), writes `min(primary, secondary)` per
//!   tile, and resolves per-texel `min(linear_primary, secondary)` into
//!   `TraceResolveFormat3ETarget`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::object::This;
use crate::resource::HostTexture;

/// Compute-safe Enhanced Global Barrier (valid on both DIRECT and COMPUTE lists,
/// never conflicts with intra-list title texture layouts).
unsafe fn global_barrier(
    list: &ID3D12GraphicsCommandList,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
) {
    let Ok(list7) = list.cast::<ID3D12GraphicsCommandList7>() else {
        let uav = [D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        }];
        unsafe { list.ResourceBarrier(&uav) };
        return;
    };
    let gb = D3D12_GLOBAL_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &gb },
    };
    unsafe { list7.Barrier(&[group]) };
}

/// Inputs for the secondary (hair / non-BVH) shadow composite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Secondary {
    pub primary_map: usize,
    pub secondary_map: usize,
    pub secondary_atlas: usize,
}

/// Request from the title's `CShadowMask_Denoise` epilogue hook.
#[derive(Clone, Copy, Debug)]
pub struct Ask {
    pub list: usize,
    pub packed: usize,
    pub target: usize,
    pub secondary: Option<Secondary>,
}

/// Outcome returned to the loader's bind hook (`t231`/`t232`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    Nothing,
    /// `target` holds the linear unpacked primary atlas; `t231` stays primary.
    Unpacked,
    /// `target` holds composited texels and `secondary_map` holds the composited tile map.
    Composited,
}

/// Exact integer unpack of LARP's `(round(63 * sqrt(v)) << 2) | class` byte
/// into linear 8-bit visibility `round(((s / 63)^2) * 255)`.
pub const fn unpacked_larp(packed: u32) -> u32 {
    let s = (packed >> 2) & 63;
    (s * s * 510 + 3969) / 7938
}

const UNPACK_GROUP: u32 = 16;
const SCAN_GROUP: u32 = 16;
const TILE: u32 = 8;
const WORK_ITEMS: u32 = 1 << 20;
const RESOLVE_GROUPS: u32 = 4096;
/// Ring of 256 descriptor sets x 8 descriptors = 2048 shader-visible slots.
const RING_SLOTS: u32 = 256;
const VIEWS_PER_SLOT: u32 = 8;

const UNPACK_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint width;
    uint height;
    uint _pad0;
    uint _pad1;
};
Texture2D<uint> g_packed : register(t0);
RWTexture2D<uint> g_target : register(u0);

[numthreads(16, 16, 1)]
void main(uint3 gid : SV_DispatchThreadID) {
    if (gid.x >= width || gid.y >= height) return;
    uint raw = (g_packed.Load(int3(gid.xy, 0)) >> 2u) & 63u;
    uint lin = (raw * raw * 510u + 3969u) / 7938u;
    g_target[gid.xy] = lin;
}
"#;

const SCAN_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint tile_w;
    uint tile_h;
    uint max_slots;
    uint prim_slots;
    uint sec_slots;
    uint _pad0;
};
Texture2D<uint> g_prim_map : register(t0);
RWTexture2D<uint> g_sec_map : register(u0);
RWStructuredBuffer<uint> g_counters : register(u1);
RWStructuredBuffer<uint2> g_work : register(u2);

[numthreads(16, 16, 1)]
void main(uint3 gid : SV_DispatchThreadID) {
    if (gid.x >= tile_w || gid.y >= tile_h) return;
    int2 at = int2(gid.xy);
    uint p = g_prim_map.Load(int3(at, 0));
    if (p >= 256u + prim_slots) {
        g_sec_map[at] = 0xffffffffu;
        return;
    }
    uint s = g_sec_map[at];
    if (s >= 256u + sec_slots) {
        s = 255u;
    }
    uint out_value;
    if (p == 0u || s == 0u) {
        out_value = 0u;
    } else if (p < 256u && s < 256u) {
        out_value = min(p, s);
    } else {
        uint wi = 0u;
        InterlockedAdd(g_counters[0], 1u, wi);
        if (wi < max_slots) {
            out_value = 256u + wi;
            g_work[wi] = uint2(p, s);
        } else {
            out_value = min(min(p, s), 255u);
        }
    }
    g_sec_map[at] = out_value;
}
"#;

const RESOLVE_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint prim_pitch;
    uint sec_pitch;
    uint dst_pitch;
    uint dst_w;
    uint dst_h;
    uint max_slots;
    uint num_groups;
    uint _pad0;
};
Texture2D<uint> g_prim_atlas : register(t0);
Texture2D<uint> g_sec_atlas : register(t1);
StructuredBuffer<uint2> g_work : register(t2);
StructuredBuffer<uint> g_counters : register(t3);
RWTexture2D<uint> g_dst_atlas : register(u0);

int2 slot_origin(uint slot, uint pitch) {
    uint row = slot / pitch;
    return int2((slot - row * pitch) * 8u, row * 8u);
}

[numthreads(8, 8, 1)]
void main(uint3 gtid : SV_GroupThreadID, uint3 grp : SV_GroupID) {
    uint n = min(g_counters[0], max_slots);
    int2 lid = int2(gtid.xy);
    for (uint wi = grp.x; wi < n; wi += num_groups) {
        uint2 item = g_work[wi];
        uint p_val;
        if (item.x >= 256u) {
            int2 src = slot_origin(item.x - 256u, prim_pitch) + lid;
            uint raw = (g_prim_atlas.Load(int3(src, 0)) >> 2u) & 63u;
            p_val = (raw * raw * 510u + 3969u) / 7938u;
        } else {
            p_val = item.x;
        }
        uint s_val;
        if (item.y >= 256u) {
            int2 src = slot_origin(item.y - 256u, sec_pitch) + lid;
            s_val = g_sec_atlas.Load(int3(src, 0));
        } else {
            s_val = item.y;
        }
        int2 dst = slot_origin(wi, dst_pitch) + lid;
        if (dst.x < int(dst_w) && dst.y < int(dst_h)) {
            g_dst_atlas[dst] = min(p_val, s_val);
        }
    }
}
"#;

const CLEAR_HLSL: &str = r#"
RWStructuredBuffer<uint> g_counters : register(u0);
[numthreads(1, 1, 1)]
void main() { g_counters[0] = 0u; }
"#;

struct Pipelines {
    heap: ID3D12DescriptorHeap,
    cpu_base: usize,
    gpu_base: u64,
    step: u32,
    next: AtomicU32,
    // 8 root constants + descriptor table (t0..t3, u0..u2)
    root: ID3D12RootSignature,
    unpack_pso: ID3D12PipelineState,
    clear_pso: ID3D12PipelineState,
    scan_pso: ID3D12PipelineState,
    resolve_pso: ID3D12PipelineState,
    counters: ID3D12Resource,
    work: ID3D12Resource,
}

// SAFETY: D3D12 device-owned resources and pipelines are thread-safe.
unsafe impl Send for Pipelines {}
unsafe impl Sync for Pipelines {}

fn pipelines() -> Result<&'static Pipelines, String> {
    static MADE: OnceLock<Result<Pipelines, String>> = OnceLock::new();
    MADE.get_or_init(make_pipelines).as_ref().map_err(Clone::clone)
}

fn create_uav_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: valid default-heap buffer description.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut out,
            )
            .map_err(|e| format!("create buffer ({bytes} B): {e}"))?;
    }
    out.ok_or_else(|| "CreateCommittedResource returned null".to_owned())
}

fn make_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    source: &str,
    label: &str,
) -> Result<ID3D12PipelineState, String> {
    let bc = crate::host::compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("compile {label}: {e}"))?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: unsafe { std::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: bc.as_ptr().cast(),
            BytecodeLength: bc.len(),
        },
        ..Default::default()
    };
    // SAFETY: `root` and `bc` stay alive across `CreateComputePipelineState`.
    let pso: Result<ID3D12PipelineState, _> = unsafe { device.CreateComputePipelineState(&desc) };
    std::mem::forget(desc.pRootSignature);
    pso.map_err(|e| format!("CreateComputePipelineState {label}: {e}"))
}

fn make_pipelines() -> Result<Pipelines, String> {
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let device = &host.device;
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 4,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 3,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 4,
        },
    ];
    let params = [
        crate::host::root_param_constants(0, 8),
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
    let (root, heap, cpu_base, gpu_base, step) = unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
            .map_err(|e| format!("D3D12SerializeRootSignature: {e}"))?;
        let blob = blob.ok_or("null root signature blob")?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let root: ID3D12RootSignature = device
            .CreateRootSignature(0, bytes)
            .map_err(|e| format!("CreateRootSignature: {e}"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: RING_SLOTS * VIEWS_PER_SLOT,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .map_err(|e| format!("CreateDescriptorHeap: {e}"))?;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr;
        let step = device.GetDescriptorHandleIncrementSize(kind);
        (root, heap, cpu, gpu, step)
    };
    let unpack_pso = make_pso(device, &root, UNPACK_HLSL, "rt_shadow_unpack")?;
    let clear_pso = make_pso(device, &root, CLEAR_HLSL, "rt_shadow_clear")?;
    let scan_pso = make_pso(device, &root, SCAN_HLSL, "rt_shadow_scan")?;
    let resolve_pso = make_pso(device, &root, RESOLVE_HLSL, "rt_shadow_resolve")?;
    let counters = create_uav_buffer(device, 16)?;
    let work = create_uav_buffer(device, u64::from(WORK_ITEMS) * 8)?;
    Ok(Pipelines {
        heap,
        cpu_base,
        gpu_base,
        step,
        next: AtomicU32::new(0),
        root,
        unpack_pso,
        clear_pso,
        scan_pso,
        resolve_pso,
        counters,
        work,
    })
}

impl Pipelines {
    fn alloc_slot(&self) -> (usize, u64) {
        let slot = self.next.fetch_add(1, Relaxed) % RING_SLOTS;
        let offset = (slot * VIEWS_PER_SLOT) as usize;
        (
            self.cpu_base + offset * self.step as usize,
            self.gpu_base + (offset as u64) * u64::from(self.step),
        )
    }

    fn cpu_at(&self, base: usize, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: base + (index as usize) * self.step as usize,
        }
    }
}

fn tex_srv_desc(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

fn tex_uav_desc(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    }
}

fn buf_srv_desc(count: u32, stride: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: count,
                StructureByteStride: stride,
                Flags: D3D12_BUFFER_SRV_FLAG_NONE,
            },
        },
    }
}

fn buf_uav_desc(count: u32, stride: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: count,
                StructureByteStride: stride,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_NONE,
            },
        },
    }
}

fn uav_barrier(res: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(res) },
            }),
        },
    }
}

fn buf_transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn resolve_tex(ptr: usize, expected_fmt: DXGI_FORMAT, need_uav: bool, what: &str) -> Result<(Arc<HostTexture>, u32, u32), String> {
    let this = ptr as This;
    if !crate::resource::is_resource(this) {
        return Err(format!("{what}: not a LARP resource"));
    }
    let host = crate::resource::host_copy(this).ok_or_else(|| format!("{what}: no host texture"))?;
    // SAFETY: live D3D12 texture.
    let desc = unsafe { host.texture.GetDesc() };
    let fmt_ok = desc.Format == expected_fmt
        || (expected_fmt == DXGI_FORMAT_R8_UINT && desc.Format == DXGI_FORMAT_R8_TYPELESS)
        || (expected_fmt == DXGI_FORMAT_R32_UINT && desc.Format == DXGI_FORMAT_R32_TYPELESS);
    if !fmt_ok {
        return Err(format!("{what}: unexpected DXGI format {:?}", desc.Format));
    }
    if need_uav && !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        return Err(format!("{what}: missing ALLOW_UNORDERED_ACCESS flag"));
    }
    Ok((host, desc.Width as u32, desc.Height))
}

static ENABLED: AtomicBool = AtomicBool::new(true);
static FAILED: AtomicBool = AtomicBool::new(false);
static COMPOSITE_FAILED: AtomicBool = AtomicBool::new(false);
static PASSES: AtomicU64 = AtomicU64::new(0);

pub fn status_line() -> String {
    if !ENABLED.load(Relaxed) {
        return "Off (title's raw packed shadow atlas bound).".to_owned();
    }
    if FAILED.load(Relaxed) {
        return "Disabled after D3D12 error (see log).".to_owned();
    }
    let n = PASSES.load(Relaxed);
    if n > 0 {
        format!("Active ({n} RT shadow passes unpacked).")
    } else {
        "On (activates under High / PS5 Pro RT local shadows).".to_owned()
    }
}

/// Enables or disables the RT local shadow linear unpack / secondary composite pass.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

fn record_plain(ask: &Ask) -> Result<(), String> {
    let (src, sw, sh) = resolve_tex(ask.packed, DXGI_FORMAT_R8_UINT, false, "packed atlas")?;
    let (dst, dw, dh) = resolve_tex(ask.target, DXGI_FORMAT_R8_UINT, true, "unpacked target")?;
    if src.texture.as_raw() == dst.texture.as_raw() {
        return Err("packed atlas and target are identical".into());
    }
    if dw < sw || dh < sh {
        return Err(format!("target {dw}x{dh} smaller than atlas {sw}x{sh}"));
    }
    let p = pipelines()?;
    let host = crate::host::host().ok_or("no host device")?;
    let mut ran = false;
    crate::list::with_state(ask.list as This, |list, state| {
        ran = true;
        let (cpu, gpu) = p.alloc_slot();
        let consts = [sw, sh, 0u32, 0u32];
        list.note_gpu_work();
        crate::cardzones::own(list, "layer: RT local shadow linear unpack");
        unsafe {
            host.device.CreateShaderResourceView(&src.texture, Some(&tex_srv_desc(DXGI_FORMAT_R8_UINT)), p.cpu_at(cpu, 0));
            host.device.CreateUnorderedAccessView(&dst.texture, None, Some(&tex_uav_desc(DXGI_FORMAT_R8_UINT)), p.cpu_at(cpu, 4));
            global_barrier(
                &list.list,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            );
            list.list.SetComputeRootSignature(&p.root);
            list.list.SetPipelineState(&p.unpack_pso);
            list.list.SetDescriptorHeaps(&[Some(p.heap.clone())]);
            list.list.SetComputeRoot32BitConstants(0, 4, consts.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu });
            list.list.Dispatch(sw.div_ceil(UNPACK_GROUP), sh.div_ceil(UNPACK_GROUP), 1);
            global_barrier(
                &list.list,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            );
        }
        crate::resource::note_host_written(ask.target as This);
        list.hold(Box::new((src.clone(), dst.clone())));
        state.after_foreign(list);
    });
    if !ran {
        return Err("command list not open".into());
    }
    PASSES.fetch_add(1, Relaxed);
    Ok(())
}

fn record_composite(ask: &Ask, sec: &Secondary) -> Result<(), String> {
    let (prim_at, pw, ph) = resolve_tex(ask.packed, DXGI_FORMAT_R8_UINT, false, "packed atlas")?;
    let (dst_at, dw, dh) = resolve_tex(ask.target, DXGI_FORMAT_R8_UINT, true, "unpacked target")?;
    let (prim_map, tw, th) = resolve_tex(sec.primary_map, DXGI_FORMAT_R32_UINT, false, "primary tile map")?;
    let (sec_map, sw, sh) = resolve_tex(sec.secondary_map, DXGI_FORMAT_R32_UINT, true, "secondary tile map")?;
    let (sec_at, aw, ah) = resolve_tex(sec.secondary_atlas, DXGI_FORMAT_R8_UINT, false, "secondary atlas")?;

    let ptrs = [
        prim_at.texture.as_raw(),
        dst_at.texture.as_raw(),
        prim_map.texture.as_raw(),
        sec_map.texture.as_raw(),
        sec_at.texture.as_raw(),
    ];
    for i in 0..ptrs.len() {
        if ptrs[i + 1..].contains(&ptrs[i]) {
            return Err("composite resources alias one another".into());
        }
    }
    if dw < pw || dh < ph || sw != tw || sh != th || pw < TILE || ph < TILE || aw < TILE || ah < TILE {
        return Err(format!(
            "sizes: atlas {pw}x{ph}, target {dw}x{dh}, tile maps {tw}x{th}/{sw}x{sh}, secondary {aw}x{ah}"
        ));
    }
    let (prim_pitch, sec_pitch, dst_pitch) = (pw / TILE, aw / TILE, dw / TILE);
    let max_slots = dst_pitch.saturating_mul(dh / TILE);
    if max_slots == 0 || max_slots > WORK_ITEMS {
        return Err(format!("atlas slot count {max_slots} exceeds work buffer {WORK_ITEMS}"));
    }

    let p = pipelines()?;
    let host = crate::host::host().ok_or("no host device")?;
    let mut ran = false;
    crate::list::with_state(ask.list as This, |list, state| {
        ran = true;
        let (cpu_scan, gpu_scan) = p.alloc_slot();
        let (cpu_res, gpu_res) = p.alloc_slot();

        let scan_consts = [tw, th, max_slots, prim_pitch * (ph / TILE), sec_pitch * (ah / TILE), 0, 0, 0];
        let groups = RESOLVE_GROUPS.min(max_slots);
        let res_consts = [prim_pitch, sec_pitch, dst_pitch, dw, dh, max_slots, groups, 0];

        list.note_gpu_work();
        crate::cardzones::own(list, "layer: RT local shadow composite (hair/non-BVH)");
        unsafe {
            // Slot 1: clear + scan descriptors (t0=prim_map, u0=sec_map, u1=counters, u2=work)
            // Note: clear_pso uses u0=counters, so give clear its own tiny slot below.
            let (cpu_clr, gpu_clr) = p.alloc_slot();
            host.device.CreateUnorderedAccessView(&p.counters, None, Some(&buf_uav_desc(4, 4)), p.cpu_at(cpu_clr, 4));

            host.device.CreateShaderResourceView(&prim_map.texture, Some(&tex_srv_desc(DXGI_FORMAT_R32_UINT)), p.cpu_at(cpu_scan, 0));
            host.device.CreateUnorderedAccessView(&sec_map.texture, None, Some(&tex_uav_desc(DXGI_FORMAT_R32_UINT)), p.cpu_at(cpu_scan, 4));
            host.device.CreateUnorderedAccessView(&p.counters, None, Some(&buf_uav_desc(4, 4)), p.cpu_at(cpu_scan, 5));
            host.device.CreateUnorderedAccessView(&p.work, None, Some(&buf_uav_desc(WORK_ITEMS, 8)), p.cpu_at(cpu_scan, 6));

            // Slot 2: resolve descriptors (t0=prim_at, t1=sec_at, t2=work, t3=counters, u0=dst_at)
            host.device.CreateShaderResourceView(&prim_at.texture, Some(&tex_srv_desc(DXGI_FORMAT_R8_UINT)), p.cpu_at(cpu_res, 0));
            host.device.CreateShaderResourceView(&sec_at.texture, Some(&tex_srv_desc(DXGI_FORMAT_R8_UINT)), p.cpu_at(cpu_res, 1));
            host.device.CreateShaderResourceView(&p.work, Some(&buf_srv_desc(WORK_ITEMS, 8)), p.cpu_at(cpu_res, 2));
            host.device.CreateShaderResourceView(&p.counters, Some(&buf_srv_desc(4, 4)), p.cpu_at(cpu_res, 3));
            host.device.CreateUnorderedAccessView(&dst_at.texture, None, Some(&tex_uav_desc(DXGI_FORMAT_R8_UINT)), p.cpu_at(cpu_res, 4));

            global_barrier(
                &list.list,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            );
            let to_uav = [
                buf_transition(&p.counters, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                buf_transition(&p.work, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ];
            list.list.ResourceBarrier(&to_uav);

            list.list.SetComputeRootSignature(&p.root);
            list.list.SetDescriptorHeaps(&[Some(p.heap.clone())]);

            // 1. Zero counters[0]
            list.list.SetPipelineState(&p.clear_pso);
            list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_clr });
            list.list.Dispatch(1, 1, 1);
            let b_clr = [uav_barrier(&p.counters)];
            list.list.ResourceBarrier(&b_clr);

            // 2. Tile scan
            list.list.SetPipelineState(&p.scan_pso);
            list.list.SetComputeRoot32BitConstants(0, 8, scan_consts.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_scan });
            list.list.Dispatch(tw.div_ceil(SCAN_GROUP), th.div_ceil(SCAN_GROUP), 1);

            let to_srv = [
                buf_transition(&p.counters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                buf_transition(&p.work, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ];
            list.list.ResourceBarrier(&to_srv);

            // 3. Per-texel resolve
            list.list.SetPipelineState(&p.resolve_pso);
            list.list.SetComputeRoot32BitConstants(0, 8, res_consts.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_res });
            list.list.Dispatch(groups, 1, 1);

            let to_common = [
                buf_transition(&p.counters, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                buf_transition(&p.work, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
            ];
            list.list.ResourceBarrier(&to_common);
            global_barrier(
                &list.list,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            );
        }
        crate::resource::note_host_written(ask.target as This);
        crate::resource::note_host_written(sec.secondary_map as This);
        list.hold(Box::new((
            prim_at.clone(),
            dst_at.clone(),
            prim_map.clone(),
            sec_map.clone(),
            sec_at.clone(),
        )));
        state.after_foreign(list);
    });
    if !ran {
        return Err("command list not open".into());
    }
    PASSES.fetch_add(1, Relaxed);
    Ok(())
}

/// Entry point invoked from the title's `CShadowMask_Denoise` epilogue hook.
pub fn record_for_hook(ask: &Ask) -> Recorded {
    if !enabled() {
        return Recorded::Nothing;
    }
    if let Some(sec) = &ask.secondary {
        match record_composite(ask, sec) {
            Ok(()) => return Recorded::Composited,
            Err(why) => {
                if !COMPOSITE_FAILED.swap(true, Relaxed) {
                    tracing::warn!(%why, "RT local shadow composite failed; falling back to plain unpack");
                }
            }
        }
    }
    match record_plain(ask) {
        Ok(()) => Recorded::Unpacked,
        Err(why) => {
            if !FAILED.swap(true, Relaxed) {
                tracing::warn!(%why, "RT local shadow unpack not recorded");
            }
            Recorded::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpacked_larp_matches_exact_linear_curve() {
        for raw6 in 0..=63u32 {
            let s = raw6 as f32 / 63.0;
            let expected = ((s * s) * 255.0 + 0.5) as u32;
            for class in 0..=3u32 {
                let encoded = (raw6 << 2) | class;
                assert_eq!(unpacked_larp(encoded), expected, "raw6={raw6} class={class}");
            }
        }
        assert_eq!(unpacked_larp(63 << 2), 255);
        assert_eq!(unpacked_larp(3), 0);
    }

    #[test]
    fn rt_shadow_hlsl_shaders_compile() {
        for (name, src) in [
            ("unpack", UNPACK_HLSL),
            ("clear", CLEAR_HLSL),
            ("scan", SCAN_HLSL),
            ("resolve", RESOLVE_HLSL),
        ] {
            let bc = crate::host::compile(src, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("{name} failed to compile: {e}"));
            assert!(bc.len() > 64, "{name} bytecode too short");
        }
    }
}
