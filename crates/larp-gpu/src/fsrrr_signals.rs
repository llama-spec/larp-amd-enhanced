//! Multi-signal AMD FidelityFX Ray Regeneration (`amd_fidelityfx_denoiser_dx12.dll` 1.2.1):
//! Indirect Diffuse GI (`FFX_DENOISER_SIGNAL_INDIRECT_DIFFUSE`, quarter-res) and
//! Distant Shadows / Visibility (`FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION`, half-res),
//! ported from PengVIn (`external/rr.rs` + `setup/rr/{diffuse,shadow,visibility,surface,light}`).
//!
//! Runs alongside [`crate::fsrrr`]'s Indirect Specular / Reflections pass whenever
//! `fsrrr::active()` is true. Each signal owns its own independent FFX denoiser
//! context, failure guard, and D3D12 scratch resources, and uses compute-safe
//! Enhanced Global Barriers around title textures.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

/// Console RDNA2 FNV-1a 32-bit program IDs (matched from PengVIn `external/rr.rs`).
pub(crate) const DIFFUSE_PROGRAM_ID: u32 = 0x845c_3237;
pub(crate) const DIFFUSE_NO_HALF_PROGRAM_ID: u32 = 0x20bf_e5a6;
pub(crate) const DISTANT_SHADOWS_PROGRAM_ID: u32 = 0x3a87_e43f;

/// `FfxApiDenoiserSignalFlags` (verified against FidelityFX SDK `ffx_denoiser.h`).
const SIGNAL_AMBIENT_OCCLUSION: u32 = 1 << 0;
const SIGNAL_INDIRECT_DIFFUSE: u32 = 1 << 4;

const DISPATCH_RESET: u32 = 1 << 0;
const DISPATCH_NON_ENCODED_ALBEDO: u32 = 1 << 1;

const FRAME_JITTER: u64 = 2;
const GROUP: u32 = 8;
const RING_SLOTS: u32 = 128;
const VIEWS_PER_SLOT: u32 = 12; // t0..t5 (6 SRVs), u0..u5 (6 UAVs)
const MAX_FAILURES: u32 = 12;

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

#[repr(C)]
#[derive(Clone, Copy)]
struct DenoiserSignal {
    input: ffx::Resource,
    output: ffx::Resource,
    checkerboard_origin: u32,
}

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

#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchSignal {
    header: Header,
    signal: DenoiserSignal,
}

// --------------------------------------------------------------------------- HLSL Shaders

const SHADOW_PREP_HLSL: &str = r#"
cbuffer Params : register(b0) {
    float4 proj_params; // (1/proj[0], 1/proj[5], proj[10], proj[14])
    float4 prev_z;
    uint out_w;
    uint out_h;
    uint full_w;
    uint full_h;
};

Texture2D<uint> g_shadow : register(t0);
Texture2D<float> g_depth : register(t1);
Texture2D<float2> g_motion : register(t2);
Texture2D<float4> g_normal_gloss : register(t3);

RWTexture2D<float> g_lin_depth : register(u0);
RWTexture2D<float4> g_mv_out : register(u1);
RWTexture2D<float4> g_norm_out : register(u2);
RWTexture2D<float> g_noisy : register(u3);

float2 surface_normal(float4 mat) {
    uint3 bytes = uint3(round(saturate(mat.gba) * 255.0f));
    uint bits = bytes.x | (bytes.y << 8u) | (bytes.z << 16u);
    return float2(bits & 4095u, bits >> 12u) / 4095.0f;
}

[numthreads(8, 8, 1)]
void main(uint3 gid : SV_DispatchThreadID) {
    if (gid.x >= out_w || gid.y >= out_h) return;
    int2 p = int2(gid.xy);
    int2 q = min(p * 2, int2(full_w - 1u, full_h - 1u));
    float2 inv_size = 1.0f / float2(full_w, full_h);
    float d = g_depth.Load(int3(q, 0));
    float denom = d - proj_params.z;
    float z = (d > 0.0f && abs(denom) > 1e-6f) ? (proj_params.w / denom) : 0.0f;
    if (!isfinite(z) || z < 0.0f || z > 65504.0f) z = 0.0f;
    float2 xy = ((float2(q) + 0.5f) * inv_size * 2.0f - 1.0f) * float2(1.0f, -1.0f) * proj_params.xy;
    float dz = dot(prev_z, float4(xy * z, z, 1.0f)) - z;
    if (!isfinite(dz) || abs(dz) >= 65504.0f) dz = 0.0f;
    float2 mv = g_motion.Load(int3(q, 0)) * inv_size;
    if (!all(isfinite(mv))) mv = float2(0.0f, 0.0f);
    float4 mat = g_normal_gloss.Load(int3(q, 0));
    g_lin_depth[p] = z;
    g_mv_out[p] = float4(mv, dz, 0.0f);
    g_norm_out[p] = float4(surface_normal(mat), saturate(1.0f - mat.r), 0.0f);
    uint mask = g_shadow.Load(int3(p, 0));
    float vis = float(mask & 255u) / 255.0f;
    g_noisy[p] = vis * vis;
}
"#;

const SHADOW_COMPOSE_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint out_w;
    uint out_h;
    uint _p0;
    uint _p1;
};

Texture2D<float> g_filtered : register(t0);
Texture2D<float> g_noisy : register(t1);
RWTexture2D<uint> g_shadow : register(u0);

[numthreads(8, 8, 1)]
void main(uint3 gid : SV_DispatchThreadID) {
    if (gid.x >= out_w || gid.y >= out_h) return;
    int2 p = int2(gid.xy);
    uint mask = g_shadow[p];
    if ((mask & 0xf00u) == 0u) return;
    float source = g_noisy.Load(int3(p, 0));
    float clean = g_filtered.Load(int3(p, 0));
    if (!isfinite(clean)) return;
    float light = clamp(clean, max(0.0f, source - 0.2f), min(1.0f, source + 0.2f));
    uint encoded = uint(round(sqrt(saturate(light)) * 255.0f));
    g_shadow[p] = (mask & 0xff00u) | min(encoded, 255u);
}
"#;

const DIFFUSE_PREP_HLSL: &str = r#"
cbuffer Params : register(b0) {
    float4 proj_params; // (1/proj[0], 1/proj[5], proj[10], proj[14])
    float4 prev_z;
    uint out_w;
    uint out_h;
    uint full_w;
    uint full_h;
};

Texture2D<uint> g_radiance : register(t0);
Texture2D<float> g_depth : register(t1);
Texture2D<float2> g_motion : register(t2);
Texture2D<float4> g_normal_gloss : register(t3);
Texture2D<float4> g_albedo : register(t4);

RWTexture2D<float> g_lin_depth : register(u0);
RWTexture2D<float4> g_mv_out : register(u1);
RWTexture2D<float4> g_norm_out : register(u2);
RWTexture2D<float4> g_albedo_out : register(u3);
RWTexture2D<float4> g_noisy : register(u4);

float3 unpack_rgb9e5(uint packed_light) {
    uint3 m = uint3(packed_light & 511u, (packed_light >> 9u) & 511u, (packed_light >> 18u) & 511u);
    return float3(m) * exp2(float(packed_light >> 27u) - 24.0f);
}

float2 surface_normal(float4 mat) {
    uint3 bytes = uint3(round(saturate(mat.gba) * 255.0f));
    uint bits = bytes.x | (bytes.y << 8u) | (bytes.z << 16u);
    return float2(bits & 4095u, bits >> 12u) / 4095.0f;
}

[numthreads(8, 8, 1)]
void main(uint3 gid : SV_DispatchThreadID) {
    if (gid.x >= out_w || gid.y >= out_h) return;
    int2 p = int2(gid.xy);
    int2 q = min(p * 4, int2(full_w - 1u, full_h - 1u));
    float2 inv_size = 1.0f / float2(full_w, full_h);
    float d = g_depth.Load(int3(q, 0));
    float denom = d - proj_params.z;
    float z = (d > 0.0f && abs(denom) > 1e-6f) ? (proj_params.w / denom) : 0.0f;
    if (!isfinite(z) || z < 0.0f || z > 65504.0f) z = 0.0f;
    float2 xy = ((float2(q) + 0.5f) * inv_size * 2.0f - 1.0f) * float2(1.0f, -1.0f) * proj_params.xy;
    float dz = dot(prev_z, float4(xy * z, z, 1.0f)) - z;
    if (!isfinite(dz) || abs(dz) >= 65504.0f) dz = 0.0f;
    float2 mv = g_motion.Load(int3(q, 0)) * inv_size;
    if (!all(isfinite(mv))) mv = float2(0.0f, 0.0f);
    float4 mat = g_normal_gloss.Load(int3(q, 0));
    float4 alb = g_albedo.Load(int3(q, 0));
    float3 col = unpack_rgb9e5(g_radiance.Load(int3(q, 0)));
    if (!all(isfinite(col))) col = float3(0.0f, 0.0f, 0.0f);
    g_lin_depth[p] = z;
    g_mv_out[p] = float4(mv, dz, 0.0f);
    g_norm_out[p] = float4(surface_normal(mat), saturate(1.0f - mat.r), 0.0f);
    g_albedo_out[p] = alb;
    g_noisy[p] = float4(col, 65504.0f);
}
"#;

const DIFFUSE_COMPOSE_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint full_w;
    uint full_h;
    uint low_w;
    uint low_h;
};

Texture2D<float4> g_filtered : register(t0);
Texture2D<float4> g_noisy : register(t1);
Texture2D<float> g_depth : register(t2);
Texture2D<float> g_low_depth : register(t3);
RWTexture2D<uint> g_radiance : register(u0);

float3 unpack_rgb9e5(uint packed_light) {
    uint3 m = uint3(packed_light & 511u, (packed_light >> 9u) & 511u, (packed_light >> 18u) & 511u);
    return float3(m) * exp2(float(packed_light >> 27u) - 24.0f);
}

uint pack_rgb9e5(float3 rgb) {
    float3 c = clamp(rgb, 0.0f, 65408.0f);
    float max_c = max(c.r, max(c.g, c.b));
    if (max_c < 1e-7f) return 0u;
    int exp_shared = max(-15, int(floor(log2(max_c))) + 1) + 15;
    exp_shared = clamp(exp_shared, 0, 31);
    float denom = exp2(float(exp_shared - 24));
    uint3 m = min(uint3(round(c / denom)), uint3(511u, 511u, 511u));
    return m.r | (m.g << 9u) | (m.b << 18u) | (uint(exp_shared) << 27u);
}

[numthreads(8, 8, 1)]
void main(uint3 gid : SV_DispatchThreadID) {
    if (gid.x >= full_w || gid.y >= full_h) return;
    int2 q = int2(gid.xy);
    int2 lo = min(q / 4, int2(low_w - 1u, low_h - 1u));
    float3 clean = g_filtered.Load(int3(lo, 0)).rgb;
    float3 low_src = g_noisy.Load(int3(lo, 0)).rgb;
    if (!all(isfinite(clean)) || !all(isfinite(low_src))) return;
    float3 full_src = unpack_rgb9e5(g_radiance[q]);
    if (!all(isfinite(full_src))) return;
    // Preserve high-frequency detail while applying the denoised ratio/delta smoothly.
    float3 delta = clean - low_src;
    float3 peak = max(full_src, clean) + 0.05f;
    float3 clamped = clamp(full_src + delta * 0.75f, max(0.0f, full_src * 0.4f), peak * 1.4f);
    g_radiance[q] = pack_rgb9e5(clamped);
}
"#;

// --------------------------------------------------------------------------- Math helpers

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn follows(last: u64, next: u64) -> bool {
    next.checked_sub(last).is_some_and(|gap| gap <= FRAME_JITTER)
}

#[derive(Clone, Copy)]
struct Camera {
    frame: u64,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
    scale: [f32; 2],
    near: f32,
    far: f32,
    jitter: [f32; 2],
}

fn view_matrix(cam: &Camera) -> [f32; 16] {
    let r = cam.right;
    let u = cam.up;
    let f = cam.forward;
    let p = cam.position;
    [
        r[0], u[0], -f[0], 0.0,
        r[1], u[1], -f[1], 0.0,
        r[2], u[2], -f[2], 0.0,
        -dot3(r, p), -dot3(u, p), dot3(f, p), 1.0,
    ]
}

fn projection_matrix(cam: &Camera) -> [f32; 16] {
    let sx = 1.0 / cam.scale[0];
    let sy = 1.0 / cam.scale[1];
    let n = cam.near;
    let f = cam.far;
    let a = n / (f - n);
    let b = (f * n) / (f - n);
    [
        sx, 0.0, 0.0, 0.0,
        0.0, sy, 0.0, 0.0,
        0.0, 0.0, a, -1.0,
        0.0, 0.0, b, 0.0,
    ]
}

// --------------------------------------------------------------------------- Pipelines & Pool

struct SignalPipelines {
    root: ID3D12RootSignature,
    shadow_prep: ID3D12PipelineState,
    shadow_compose: ID3D12PipelineState,
    diffuse_prep: ID3D12PipelineState,
    diffuse_compose: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    cpu_base: usize,
    gpu_base: u64,
    step: u32,
    next: AtomicU32,
}

unsafe impl Send for SignalPipelines {}
unsafe impl Sync for SignalPipelines {}

fn make_pso(device: &ID3D12Device, root: &ID3D12RootSignature, src: &str, name: &str) -> Result<ID3D12PipelineState, String> {
    let bc = crate::host::compile(src, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("FSR RR {name} compile: {e}"))?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: unsafe { std::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: bc.as_ptr().cast(),
            BytecodeLength: bc.len(),
        },
        ..Default::default()
    };
    let pso: Result<ID3D12PipelineState, _> = unsafe { device.CreateComputePipelineState(&desc) };
    std::mem::forget(desc.pRootSignature);
    pso.map_err(|e| format!("FSR RR {name} PSO: {e}"))
}

fn pipelines() -> Result<&'static SignalPipelines, String> {
    static PIPE: OnceLock<Result<SignalPipelines, String>> = OnceLock::new();
    PIPE.get_or_init(|| {
        let host = crate::host::host().ok_or("no host D3D12 device")?;
        let device = &host.device;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 6,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 6,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 6,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, 12),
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
            let cpu_start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu_start = heap.GetGPUDescriptorHandleForHeapStart().ptr;
            (
                root,
                heap,
                cpu_start,
                gpu_start,
                device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        Ok(SignalPipelines {
            shadow_prep: make_pso(device, &root, SHADOW_PREP_HLSL, "shadow_prep")?,
            shadow_compose: make_pso(device, &root, SHADOW_COMPOSE_HLSL, "shadow_compose")?,
            diffuse_prep: make_pso(device, &root, DIFFUSE_PREP_HLSL, "diffuse_prep")?,
            diffuse_compose: make_pso(device, &root, DIFFUSE_COMPOSE_HLSL, "diffuse_compose")?,
            root,
            heap,
            cpu_base,
            gpu_base,
            step,
            next: AtomicU32::new(0),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

impl SignalPipelines {
    fn alloc_slot(&self) -> (usize, u64) {
        let slot = self.next.fetch_add(1, Relaxed) % RING_SLOTS;
        let base = (slot * VIEWS_PER_SLOT) as usize;
        (
            self.cpu_base + base * self.step as usize,
            self.gpu_base + (base as u64) * u64::from(self.step),
        )
    }

    fn cpu_at(&self, base: usize, idx: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: base + (idx as usize) * self.step as usize,
        }
    }
}

fn create_tex(device: &ID3D12Device, w: u32, h: u32, format: DXGI_FORMAT, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
            .map_err(|e| format!("create {w}x{h} {format:?}: {e}"))?;
    }
    out.ok_or_else(|| "null texture".into())
}

fn transition(res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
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

fn srv_2d(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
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

fn uav_2d(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    }
}

fn depth_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        other => other,
    }
}

fn motion_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        other => other,
    }
}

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

struct SignalContext {
    ctx: ffx::Context,
    size: [u32; 2],
    depth: ID3D12Resource,
    motion: ID3D12Resource,
    normals: ID3D12Resource,
    albedo: Option<ID3D12Resource>,
    noisy: ID3D12Resource,
    filtered: ID3D12Resource,
    frame_index: u32,
    previous: Option<Camera>,
}

unsafe impl Send for SignalContext {}

impl Drop for SignalContext {
    fn drop(&mut self) {
        if !self.ctx.is_null()
            && let Some(api) = ffx::api()
        {
            unsafe { (api.destroy)(&mut self.ctx, std::ptr::null()) };
        }
    }
}

impl SignalContext {
    fn new(size: [u32; 2], signal_flag: u32, with_albedo: bool, signal_fmt: DXGI_FORMAT) -> Result<Self, String> {
        let api = ffx::api().ok_or("no FFX API")?;
        let host = crate::host::host().ok_or("no host device")?;
        let mut backend = ffx::backend().ok_or("no FFX backend")?;
        let mut create = CreateDenoiser {
            header: Header {
                kind: ffx::CREATE_DENOISER,
                next: &mut backend.header,
            },
            version: crate::fsrrr::DENOISER_VERSION,
            max_render_size: size,
            signal_flags: signal_flag,
            checkerboard_signal_flags: 0,
            flags: 0,
        };
        let mut ctx: ffx::Context = std::ptr::null_mut();
        let rc = unsafe { (api.create)(&mut ctx, &mut create.header, std::ptr::null()) };
        if rc != ffx::OK || ctx.is_null() {
            return Err(format!("ffxCreateContext(signal={signal_flag:#x}) failed: {rc}"));
        }
        let d = &host.device;
        let depth = create_tex(d, size[0], size[1], DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let motion = create_tex(d, size[0], size[1], DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let normals = create_tex(d, size[0], size[1], DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let albedo = if with_albedo {
            Some(create_tex(d, size[0], size[1], DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?)
        } else {
            None
        };
        let noisy = create_tex(d, size[0], size[1], signal_fmt, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let filtered = create_tex(d, size[0], size[1], signal_fmt, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        Ok(Self {
            ctx,
            size,
            depth,
            motion,
            normals,
            albedo,
            noisy,
            filtered,
            frame_index: 0,
            previous: None,
        })
    }
}

struct SignalSlot {
    state: Mutex<Option<Arc<Mutex<SignalContext>>>>,
    gave_up: AtomicBool,
    failures: AtomicU32,
    dispatched: AtomicU64,
}

impl SignalSlot {
    const fn new() -> Self {
        Self {
            state: Mutex::new(None),
            gave_up: AtomicBool::new(false),
            failures: AtomicU32::new(0),
            dispatched: AtomicU64::new(0),
        }
    }

    fn reset(&self) {
        if let Ok(mut g) = self.state.lock() {
            *g = None;
        }
        self.gave_up.store(false, Relaxed);
        self.failures.store(0, Relaxed);
        self.dispatched.store(0, Relaxed);
    }
}

static SHADOWS: SignalSlot = SignalSlot::new();
static DIFFUSE: SignalSlot = SignalSlot::new();

pub(crate) fn reset() {
    SHADOWS.reset();
    DIFFUSE.reset();
}

pub(crate) fn active_tags() -> String {
    let mut parts = Vec::new();
    if DIFFUSE.dispatched.load(Relaxed) > 0 && !DIFFUSE.gave_up.load(Relaxed) {
        parts.push("GI");
    }
    if SHADOWS.dispatched.load(Relaxed) > 0 && !SHADOWS.gave_up.load(Relaxed) {
        parts.push("S");
    }
    parts.join("+")
}

fn resolve_table_tex(table: u64, slot: u32) -> Option<(usize, Arc<HostTexture>)> {
    let view = crate::descriptor::view(table + u64::from(slot) * 32)?;
    let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
    let r = match view {
        crate::descriptor::View::Shader(r, _) | crate::descriptor::View::Unordered(r, ..) => r,
        _ => return None,
    };
    let host = crate::resource::host_copy(r as This)?;
    Some((r, host))
}

fn parse_camera(
    cb: &[u32],
    view_w: &[u32],
    size: [u32; 2],
    position: [f32; 3],
) -> Option<Camera> {
    if cb.len() < 19 || view_w.len() < 12 {
        return None;
    }
    let cb: Vec<f32> = cb.iter().copied().map(f32::from_bits).collect();
    let v: Vec<f32> = view_w.iter().copied().map(f32::from_bits).collect();
    if !cb[0..=14].iter().chain(v.iter()).chain(position.iter()).all(|x| x.is_finite()) {
        return None;
    }
    if !(cb[0] > 0.0 && cb[1] > 0.0 && cb[13] > 0.0 && cb[14] > cb[13]) {
        return None;
    }
    let right = [v[0], v[4], v[8]];
    let up = [v[1], v[5], v[9]];
    let forward = [-v[2], -v[6], -v[10]];
    let ray = [cb[6], cb[9], cb[12]];
    let jitter = [
        -dot3(ray, right) * (size[0] as f32) * 0.5 / cb[0],
        dot3(ray, up) * (size[1] as f32) * 0.5 / cb[1],
    ];
    if !jitter.iter().all(|j| j.is_finite()) {
        return None;
    }
    Some(Camera {
        frame: crate::frame::current(),
        position,
        up,
        right,
        forward,
        scale: [cb[0], cb[1]],
        near: cb[13],
        far: cb[14],
        jitter,
    })
}

fn compute_prev_and_delta(curr: &Camera, prev: Option<&Camera>) -> ([f32; 3], [f32; 4], bool) {
    let valid_prev = prev.filter(|p| {
        let d = [p.position[0] - curr.position[0], p.position[1] - curr.position[1], p.position[2] - curr.position[2]];
        follows(p.frame, curr.frame)
            && (curr.near / p.near - 1.0).abs() < 0.01
            && (curr.far / p.far - 1.0).abs() < 0.01
            && dot3(d, d) < 25.0
            && dot3(p.forward, curr.forward) > 0.94
            && dot3(p.up, curr.up) > 0.94
            && (curr.scale[0] / p.scale[0] - 1.0).abs() < 0.05
            && (curr.scale[1] / p.scale[1] - 1.0).abs() < 0.05
    });
    let base = valid_prev.unwrap_or(curr);
    let delta = [
        base.position[0] - curr.position[0],
        base.position[1] - curr.position[1],
        base.position[2] - curr.position[2],
    ];
    let z = base.forward;
    let prev_z = [
        dot3(curr.right, z),
        dot3(curr.up, z),
        dot3(curr.forward, z),
        -dot3(delta, z),
    ];
    (delta, prev_z, valid_prev.is_none())
}

/// Signal 1: Denoise Distant Shadows / Visibility (`0x3a87_e43f`) right AFTER its dispatch.
pub(crate) fn record_shadows(
    list: &HostList,
    pass_table: u64,
    probe_words: impl Fn(u8, u32, u64, usize) -> Vec<u32>,
) -> bool {
    if !crate::fsrrr::active() || SHADOWS.gave_up.load(Relaxed) || ffx::device_removed() {
        return false;
    }
    let Some(api) = ffx::api() else { return false };
    let Some(host) = crate::host::host() else { return false };
    let Some(gbuf) = crate::fsrrr::latest_gbuffer() else { return false };
    let Some(cam_pos) = crate::fsrrr::latest_camera_pos() else { return false };

    let cb = probe_words(1, 4 * 8, 0, 19);
    let view_w = probe_words(1, 12 * 8, 0, 12);
    if cb.len() < 19 || view_w.len() < 12 {
        return false;
    }
    let wf = f32::from_bits(cb[17]);
    let hf = f32::from_bits(cb[18]);
    let full = [wf as u32, hf as u32];
    if [full[0] as f32, full[1] as f32] != [wf, hf]
        || full[0] < 320
        || full[1] < 180
        || !full[0].is_multiple_of(2)
        || !full[1].is_multiple_of(2)
    {
        return false;
    }
    let size = [full[0] / 2, full[1] / 2];
    let Some(cam) = parse_camera(&cb, &view_w, size, cam_pos) else { return false };

    let Some((shadow_r, shadow_tex)) = resolve_table_tex(pass_table, 10) else { return false };
    let Some((_, depth_tex)) = resolve_table_tex(pass_table, 7) else { return false };
    let Some((_, motion_tex)) = resolve_table_tex(pass_table, 9) else { return false };
    let s_desc = unsafe { shadow_tex.texture.GetDesc() };
    let d_desc = unsafe { depth_tex.texture.GetDesc() };
    let m_desc = unsafe { motion_tex.texture.GetDesc() };
    if s_desc.Width as u32 != size[0]
        || s_desc.Height != size[1]
        || !s_desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        || !matches!(s_desc.Format, DXGI_FORMAT_R16_UINT | DXGI_FORMAT_R16_TYPELESS)
        || d_desc.Width as u32 != full[0]
        || d_desc.Height != full[1]
        || m_desc.Width as u32 != full[0]
        || m_desc.Height != full[1]
        || gbuf.width != full[0]
        || gbuf.height != full[1]
    {
        return false;
    }

    let Ok(pipe) = pipelines() else {
        SHADOWS.gave_up.store(true, Relaxed);
        return false;
    };

    let ctx_arc = {
        let Ok(mut slot) = SHADOWS.state.lock() else { return false };
        let need_new = slot
            .as_ref()
            .and_then(|c| c.lock().ok().map(|s| s.size != size))
            .unwrap_or(true);
        if need_new {
            match SignalContext::new(size, SIGNAL_AMBIENT_OCCLUSION, false, DXGI_FORMAT_R16_FLOAT) {
                Ok(c) => {
                    tracing::info!(?size, "FSR Ray Regeneration: Distant Shadows (AO) signal initialized");
                    *slot = Some(Arc::new(Mutex::new(c)));
                }
                Err(why) => {
                    tracing::warn!(%why, "FSR Ray Regeneration: Distant Shadows signal disabled");
                    SHADOWS.gave_up.store(true, Relaxed);
                    return false;
                }
            }
        }
        slot.clone()
    };
    let Some(ctx_arc) = ctx_arc else { return false };
    let Ok(mut ctx) = ctx_arc.lock() else { return false };

    let (cam_delta, prev_z, is_reset) = compute_prev_and_delta(&cam, ctx.previous.as_ref());
    let view = view_matrix(&cam);
    let proj = projection_matrix(&cam);

    let (cpu_prep, gpu_prep) = pipe.alloc_slot();
    let (cpu_comp, gpu_comp) = pipe.alloc_slot();
    let prep_consts: [u32; 12] = [
        (1.0 / proj[0]).to_bits(),
        (1.0 / proj[5]).to_bits(),
        proj[10].to_bits(),
        proj[14].to_bits(),
        prev_z[0].to_bits(),
        prev_z[1].to_bits(),
        prev_z[2].to_bits(),
        prev_z[3].to_bits(),
        size[0],
        size[1],
        full[0],
        full[1],
    ];
    let comp_consts: [u32; 4] = [size[0], size[1], 0, 0];

    list.note_gpu_work();
    crate::cardzones::own(list, "layer: FSR Ray Regeneration (Distant Shadows)");
    unsafe {
        let d = &host.device;
        d.CreateShaderResourceView(&shadow_tex.texture, Some(&srv_2d(DXGI_FORMAT_R16_UINT)), pipe.cpu_at(cpu_prep, 0));
        d.CreateShaderResourceView(&depth_tex.texture, Some(&srv_2d(depth_srv_format(d_desc.Format))), pipe.cpu_at(cpu_prep, 1));
        d.CreateShaderResourceView(&motion_tex.texture, Some(&srv_2d(motion_srv_format(m_desc.Format))), pipe.cpu_at(cpu_prep, 2));
        d.CreateShaderResourceView(&gbuf.normals, Some(&srv_2d(gbuf.normals_format)), pipe.cpu_at(cpu_prep, 3));
        d.CreateUnorderedAccessView(&ctx.depth, None, Some(&uav_2d(DXGI_FORMAT_R32_FLOAT)), pipe.cpu_at(cpu_prep, 6));
        d.CreateUnorderedAccessView(&ctx.motion, None, Some(&uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_prep, 7));
        d.CreateUnorderedAccessView(&ctx.normals, None, Some(&uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_prep, 8));
        d.CreateUnorderedAccessView(&ctx.noisy, None, Some(&uav_2d(DXGI_FORMAT_R16_FLOAT)), pipe.cpu_at(cpu_prep, 9));

        d.CreateShaderResourceView(&ctx.filtered, Some(&srv_2d(DXGI_FORMAT_R16_FLOAT)), pipe.cpu_at(cpu_comp, 0));
        d.CreateShaderResourceView(&ctx.noisy, Some(&srv_2d(DXGI_FORMAT_R16_FLOAT)), pipe.cpu_at(cpu_comp, 1));
        d.CreateUnorderedAccessView(&shadow_tex.texture, None, Some(&uav_2d(DXGI_FORMAT_R16_UINT)), pipe.cpu_at(cpu_comp, 6));

        global_barrier(
            &list.list,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        list.list.SetComputeRootSignature(&pipe.root);
        list.list.SetPipelineState(&pipe.shadow_prep);
        list.list.SetDescriptorHeaps(&[Some(pipe.heap.clone())]);
        list.list.SetComputeRoot32BitConstants(0, prep_consts.len() as u32, prep_consts.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_prep });
        list.list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);

        let to_srv = [
            transition(&ctx.depth, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&ctx.motion, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&ctx.normals, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&ctx.noisy, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        ];
        list.list.ResourceBarrier(&to_srv);
    }

    let mut sig = DispatchSignal {
        header: Header::new(ffx::DISPATCH_DENOISER_AMBIENT_OCCLUSION),
        signal: DenoiserSignal {
            input: ffx::resource(&ctx.noisy, ffx::STATE_COMPUTE_READ),
            output: ffx::resource(&ctx.filtered, ffx::STATE_UNORDERED_ACCESS),
            checkerboard_origin: 0,
        },
    };
    let dispatch = DispatchDenoiser {
        header: Header {
            kind: ffx::DISPATCH_DENOISER,
            next: &mut sig.header,
        },
        command_list: list.list.as_raw(),
        linear_depth: ffx::resource(&ctx.depth, ffx::STATE_COMPUTE_READ),
        motion_vectors: ffx::resource(&ctx.motion, ffx::STATE_COMPUTE_READ),
        normals: ffx::resource(&ctx.normals, ffx::STATE_COMPUTE_READ),
        specular_albedo: ffx::Resource::NONE,
        diffuse_albedo: ffx::Resource::NONE,
        motion_vector_scale: [1.0, 1.0, 1.0],
        jitter_offsets: cam.jitter,
        camera_position_delta: cam_delta,
        view,
        projection: proj,
        linear_depth_bounds: [0.01, 5000.0],
        render_size: size,
        frame_index: ctx.frame_index,
        flags: DISPATCH_NON_ENCODED_ALBEDO | if is_reset || ctx.frame_index == 0 { DISPATCH_RESET } else { 0 },
    };
    let rc = unsafe { (api.dispatch)(&mut ctx.ctx, &dispatch.header) };

    unsafe {
        if rc == ffx::OK {
            let f_srv = [transition(&ctx.filtered, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)];
            list.list.ResourceBarrier(&f_srv);
            list.list.SetComputeRootSignature(&pipe.root);
            list.list.SetPipelineState(&pipe.shadow_compose);
            list.list.SetDescriptorHeaps(&[Some(pipe.heap.clone())]);
            list.list.SetComputeRoot32BitConstants(0, comp_consts.len() as u32, comp_consts.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_comp });
            list.list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
            let f_uav = [transition(&ctx.filtered, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)];
            list.list.ResourceBarrier(&f_uav);
        }
        let back_uav = [
            transition(&ctx.depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&ctx.motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&ctx.normals, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&ctx.noisy, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ];
        list.list.ResourceBarrier(&back_uav);
        global_barrier(
            &list.list,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
    }

    list.hold(Box::new((Arc::clone(&ctx_arc), shadow_tex, depth_tex, motion_tex, gbuf.normals)));
    if rc != ffx::OK {
        let n = SHADOWS.failures.fetch_add(1, Relaxed) + 1;
        if n >= MAX_FAILURES {
            SHADOWS.gave_up.store(true, Relaxed);
            tracing::warn!(rc, "FSR Ray Regeneration: Distant Shadows signal disabled after {n} failures");
        }
        ctx.previous = None;
        return true;
    }
    crate::resource::note_host_written(shadow_r as This);
    ctx.previous = Some(cam);
    ctx.frame_index = ctx.frame_index.wrapping_add(1);
    SHADOWS.failures.store(0, Relaxed);
    if SHADOWS.dispatched.fetch_add(1, Relaxed) == 0 {
        tracing::info!(?size, "FSR Ray Regeneration: Distant Shadows (AO) signal active");
    }
    true
}

/// Signal 2: Denoise Indirect Diffuse GI (`0x845c_3237` / `0x20bf_e5a6`) right BEFORE its dispatch,
/// writing denoised RGB9E5 radiance back into `pass` slot 15 so temporal resolve consumes clean GI.
pub(crate) fn record_diffuse(
    list: &HostList,
    global_table: u64,
    pass_table: u64,
    probe_words: impl Fn(u8, u32, u64, usize) -> Vec<u32>,
) -> bool {
    if !crate::fsrrr::active() || DIFFUSE.gave_up.load(Relaxed) || ffx::device_removed() {
        return false;
    }
    let Some(api) = ffx::api() else { return false };
    let Some(host) = crate::host::host() else { return false };
    let Some(gbuf) = crate::fsrrr::latest_gbuffer() else { return false };
    let Some(motion_res) = crate::fsrrr::latest_motion() else { return false };
    let Some(cam_pos) = crate::fsrrr::latest_camera_pos() else { return false };

    let cb = probe_words(1, 0, 0, 19);
    let view_w = probe_words(1, 27 * 8, 0, 12);
    if cb.len() < 19 || view_w.len() < 12 {
        return false;
    }
    let wf = f32::from_bits(cb[17]);
    let hf = f32::from_bits(cb[18]);
    let full = [wf as u32, hf as u32];
    if [full[0] as f32, full[1] as f32] != [wf, hf]
        || full[0] < 320
        || full[1] < 180
        || !full[0].is_multiple_of(2)
        || !full[1].is_multiple_of(2)
    {
        return false;
    }
    let half = [full[0] / 2, full[1] / 2];
    let size = [half[0].div_ceil(2), half[1].div_ceil(2)];
    let Some(mut cam) = parse_camera(&cb, &view_w, half, cam_pos) else { return false };
    cam.jitter = [cam.jitter[0] * 0.5, cam.jitter[1] * 0.5];

    let Some((rad_r, rad_tex)) = resolve_table_tex(pass_table, 15) else { return false };
    let Some((_, depth_tex)) = resolve_table_tex(global_table, 86) else { return false };
    let r_desc = unsafe { rad_tex.texture.GetDesc() };
    let d_desc = unsafe { depth_tex.texture.GetDesc() };
    let m_desc = unsafe { motion_res.GetDesc() };
    if r_desc.Width as u32 != full[0]
        || r_desc.Height != full[1]
        || !r_desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        || !matches!(r_desc.Format, DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS)
        || d_desc.Width as u32 != full[0]
        || d_desc.Height != full[1]
        || m_desc.Width as u32 != full[0]
        || m_desc.Height != full[1]
        || gbuf.width != full[0]
        || gbuf.height != full[1]
    {
        return false;
    }

    let Ok(pipe) = pipelines() else {
        DIFFUSE.gave_up.store(true, Relaxed);
        return false;
    };

    let ctx_arc = {
        let Ok(mut slot) = DIFFUSE.state.lock() else { return false };
        let need_new = slot
            .as_ref()
            .and_then(|c| c.lock().ok().map(|s| s.size != size))
            .unwrap_or(true);
        if need_new {
            match SignalContext::new(size, SIGNAL_INDIRECT_DIFFUSE, true, DXGI_FORMAT_R16G16B16A16_FLOAT) {
                Ok(c) => {
                    tracing::info!(?size, "FSR Ray Regeneration: Indirect Diffuse GI signal initialized");
                    *slot = Some(Arc::new(Mutex::new(c)));
                }
                Err(why) => {
                    tracing::warn!(%why, "FSR Ray Regeneration: Indirect Diffuse GI signal disabled");
                    DIFFUSE.gave_up.store(true, Relaxed);
                    return false;
                }
            }
        }
        slot.clone()
    };
    let Some(ctx_arc) = ctx_arc else { return false };
    let Ok(mut ctx) = ctx_arc.lock() else { return false };
    let Some(albedo_tex) = ctx.albedo.clone() else { return false };

    let (cam_delta, prev_z, is_reset) = compute_prev_and_delta(&cam, ctx.previous.as_ref());
    let view = view_matrix(&cam);
    let proj = projection_matrix(&cam);

    let (cpu_prep, gpu_prep) = pipe.alloc_slot();
    let (cpu_comp, gpu_comp) = pipe.alloc_slot();
    let prep_consts: [u32; 12] = [
        (1.0 / proj[0]).to_bits(),
        (1.0 / proj[5]).to_bits(),
        proj[10].to_bits(),
        proj[14].to_bits(),
        prev_z[0].to_bits(),
        prev_z[1].to_bits(),
        prev_z[2].to_bits(),
        prev_z[3].to_bits(),
        size[0],
        size[1],
        full[0],
        full[1],
    ];
    let comp_consts: [u32; 4] = [full[0], full[1], size[0], size[1]];

    list.note_gpu_work();
    crate::cardzones::own(list, "layer: FSR Ray Regeneration (Indirect Diffuse GI)");
    unsafe {
        let d = &host.device;
        d.CreateShaderResourceView(&rad_tex.texture, Some(&srv_2d(DXGI_FORMAT_R32_UINT)), pipe.cpu_at(cpu_prep, 0));
        d.CreateShaderResourceView(&depth_tex.texture, Some(&srv_2d(depth_srv_format(d_desc.Format))), pipe.cpu_at(cpu_prep, 1));
        d.CreateShaderResourceView(&motion_res, Some(&srv_2d(motion_srv_format(m_desc.Format))), pipe.cpu_at(cpu_prep, 2));
        d.CreateShaderResourceView(&gbuf.normals, Some(&srv_2d(gbuf.normals_format)), pipe.cpu_at(cpu_prep, 3));
        d.CreateShaderResourceView(&gbuf.albedo, Some(&srv_2d(gbuf.albedo_format)), pipe.cpu_at(cpu_prep, 4));
        d.CreateUnorderedAccessView(&ctx.depth, None, Some(&uav_2d(DXGI_FORMAT_R32_FLOAT)), pipe.cpu_at(cpu_prep, 6));
        d.CreateUnorderedAccessView(&ctx.motion, None, Some(&uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_prep, 7));
        d.CreateUnorderedAccessView(&ctx.normals, None, Some(&uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_prep, 8));
        d.CreateUnorderedAccessView(&albedo_tex, None, Some(&uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_prep, 9));
        d.CreateUnorderedAccessView(&ctx.noisy, None, Some(&uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_prep, 10));

        d.CreateShaderResourceView(&ctx.filtered, Some(&srv_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_comp, 0));
        d.CreateShaderResourceView(&ctx.noisy, Some(&srv_2d(DXGI_FORMAT_R16G16B16A16_FLOAT)), pipe.cpu_at(cpu_comp, 1));
        d.CreateShaderResourceView(&depth_tex.texture, Some(&srv_2d(depth_srv_format(d_desc.Format))), pipe.cpu_at(cpu_comp, 2));
        d.CreateShaderResourceView(&ctx.depth, Some(&srv_2d(DXGI_FORMAT_R32_FLOAT)), pipe.cpu_at(cpu_comp, 3));
        d.CreateUnorderedAccessView(&rad_tex.texture, None, Some(&uav_2d(DXGI_FORMAT_R32_UINT)), pipe.cpu_at(cpu_comp, 6));

        global_barrier(
            &list.list,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        list.list.SetComputeRootSignature(&pipe.root);
        list.list.SetPipelineState(&pipe.diffuse_prep);
        list.list.SetDescriptorHeaps(&[Some(pipe.heap.clone())]);
        list.list.SetComputeRoot32BitConstants(0, prep_consts.len() as u32, prep_consts.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_prep });
        list.list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);

        let to_srv = [
            transition(&ctx.depth, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&ctx.motion, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&ctx.normals, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&albedo_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&ctx.noisy, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        ];
        list.list.ResourceBarrier(&to_srv);
    }

    let mut sig = DispatchSignal {
        header: Header::new(ffx::DISPATCH_DENOISER_INDIRECT_DIFFUSE),
        signal: DenoiserSignal {
            input: ffx::resource(&ctx.noisy, ffx::STATE_COMPUTE_READ),
            output: ffx::resource(&ctx.filtered, ffx::STATE_UNORDERED_ACCESS),
            checkerboard_origin: 0,
        },
    };
    let dispatch = DispatchDenoiser {
        header: Header {
            kind: ffx::DISPATCH_DENOISER,
            next: &mut sig.header,
        },
        command_list: list.list.as_raw(),
        linear_depth: ffx::resource(&ctx.depth, ffx::STATE_COMPUTE_READ),
        motion_vectors: ffx::resource(&ctx.motion, ffx::STATE_COMPUTE_READ),
        normals: ffx::resource(&ctx.normals, ffx::STATE_COMPUTE_READ),
        specular_albedo: ffx::Resource::NONE,
        diffuse_albedo: ffx::resource(&albedo_tex, ffx::STATE_COMPUTE_READ),
        motion_vector_scale: [1.0, 1.0, 1.0],
        jitter_offsets: cam.jitter,
        camera_position_delta: cam_delta,
        view,
        projection: proj,
        linear_depth_bounds: [0.01, 5000.0],
        render_size: size,
        frame_index: ctx.frame_index,
        flags: DISPATCH_NON_ENCODED_ALBEDO | if is_reset || ctx.frame_index == 0 { DISPATCH_RESET } else { 0 },
    };
    let rc = unsafe { (api.dispatch)(&mut ctx.ctx, &dispatch.header) };

    unsafe {
        if rc == ffx::OK {
            let f_srv = [transition(&ctx.filtered, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)];
            list.list.ResourceBarrier(&f_srv);
            list.list.SetComputeRootSignature(&pipe.root);
            list.list.SetPipelineState(&pipe.diffuse_compose);
            list.list.SetDescriptorHeaps(&[Some(pipe.heap.clone())]);
            list.list.SetComputeRoot32BitConstants(0, comp_consts.len() as u32, comp_consts.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_comp });
            list.list.Dispatch(full[0].div_ceil(GROUP), full[1].div_ceil(GROUP), 1);
            let f_uav = [transition(&ctx.filtered, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)];
            list.list.ResourceBarrier(&f_uav);
        }
        let back_uav = [
            transition(&ctx.depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&ctx.motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&ctx.normals, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&albedo_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&ctx.noisy, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ];
        list.list.ResourceBarrier(&back_uav);
        global_barrier(
            &list.list,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
    }

    list.hold(Box::new((
        Arc::clone(&ctx_arc),
        rad_tex,
        depth_tex,
        motion_res,
        gbuf.normals,
        gbuf.albedo,
    )));
    if rc != ffx::OK {
        let n = DIFFUSE.failures.fetch_add(1, Relaxed) + 1;
        if n >= MAX_FAILURES {
            DIFFUSE.gave_up.store(true, Relaxed);
            tracing::warn!(rc, "FSR Ray Regeneration: Indirect Diffuse GI signal disabled after {n} failures");
        }
        ctx.previous = None;
        return true;
    }
    crate::resource::note_host_written(rad_r as This);
    ctx.previous = Some(cam);
    ctx.frame_index = ctx.frame_index.wrapping_add(1);
    DIFFUSE.failures.store(0, Relaxed);
    if DIFFUSE.dispatched.fetch_add(1, Relaxed) == 0 {
        tracing::info!(?size, "FSR Ray Regeneration: Indirect Diffuse GI signal active");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_signal_rr_hlsl_shaders_compile() {
        for (name, src) in [
            ("shadow_prep", SHADOW_PREP_HLSL),
            ("shadow_compose", SHADOW_COMPOSE_HLSL),
            ("diffuse_prep", DIFFUSE_PREP_HLSL),
            ("diffuse_compose", DIFFUSE_COMPOSE_HLSL),
        ] {
            let bc = crate::host::compile(src, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("{name} failed to compile: {e}"));
            assert!(bc.len() > 64, "{name} bytecode too short");
        }
    }

    #[test]
    fn frame_jitter_gate_matches_pengvin() {
        assert!(follows(100, 100));
        assert!(follows(100, 101));
        assert!(follows(100, 102));
        assert!(!follows(100, 103));
        assert!(!follows(100, 99));
    }
}
