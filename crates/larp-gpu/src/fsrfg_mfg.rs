//! Native DX12 FSR 4.0.2 Multi-Frame Generation (2x / 3x / 4x / 5x) interceptor,
//! ported from PengVIn 0.3.2's `shim_vk.c` + `make_pass190_spv.py` to D3D12.
//!
//! AMD's `amd_fidelityfx_framegeneration_dx12.dll` (4.0.2.4555) runs its ML
//! optical-flow network once per title frame (`t = 1/2`), finishing with
//! `mlfi_4k_pass190` or `mlfi_8k_pass190`, which blends the previous and
//! current frames using the network's flows (`s0`, `s1`, `f0`, `f1`) and
//! per-pixel blend weights (`h0..h4`).
//!
//! When generating `N` frames (`N = 2` for 3x, `N = 3` for 4x, `N = 4` for 5x):
//! 1. During `ffxCreateContext(CREATE_FRAMEGENERATION)`, a lightweight
//!    `ID3D12Device::CreateComputePipelineState` hook captures AMD's
//!    `mlfi_{4k,8k}_pass190` PSO and its `ID3D12RootSignature`.
//! 2. During `ffxDispatch(DISPATCH_FRAMEGENERATION)`, we pass `count = 1`
//!    to AMD's DLL so passes 0..189 run once, and our `ID3D12GraphicsCommandList`
//!    `SetPipelineState`/`Dispatch` hook (supporting both `DIRECT` and `COMPUTE`
//!    command-list vtables) intercepts `pass190` and dispatches exact time-`t =
//!    (k+1)/(N+1)` HLSL variants (`k = N-1..0`) with PengVIn 0.3.2's 3-step
//!    fixed-point flow-domain warping (`WARP = 3`), splatted-motion tracking,
//!    disocclusion fallback, lean power `P`, and decisive power `Q`, copying
//!    each extra frame from `outputs[0]` into `outputs[k]`.
//! 3. Outside `ffxCreateContext` / `ffxDispatch`, the hooks pay only one
//!    relaxed `AtomicU32` load (`HOOK_ACTIVE == 0`) with zero locks or TLS.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{ManuallyDrop, offset_of, size_of};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, Interface};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Model {
    K4,
    K8,
}

impl Model {
    const fn row_stride(self) -> u32 {
        match self {
            Model::K4 => 11544,
            Model::K8 => 23064,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Model::K4 => "4k",
            Model::K8 => "8k",
        }
    }
}

/// Valid `lean` powers (matching PengVIn's `LEANS`).
pub const LEANS: &[u32] = &[1, 2, 3, 4, 6, 12];
/// Valid `decisive` powers (matching PengVIn's `DECISIVE`).
pub const DECISIVES: &[u32] = &[1, 2, 3];

static LEAN: AtomicU32 = AtomicU32::new(2);
static DECISIVE: AtomicU32 = AtomicU32::new(1);

/// Non-zero while ANY thread is inside `creating()` or `dispatching()`.
/// Fast-path gate for vtable hooks so title threads pay 1 relaxed load.
static HOOK_ACTIVE: AtomicU32 = AtomicU32::new(0);
static DEVICE_HOOKED: AtomicBool = AtomicBool::new(false);
static LIST_HOOKED: AtomicBool = AtomicBool::new(false);
static CAPTURED_ANY: AtomicBool = AtomicBool::new(false);
static MULTI_DISPATCHES: AtomicUsize = AtomicUsize::new(0);

/// Sets how strongly generated frames lean toward their nearer real frame
/// (`1, 2, 3, 4, 6, 12`; default `2`). Takes effect live on the next dispatch.
pub fn set_lean(lean: u32) {
    let clamped = if LEANS.contains(&lean) { lean } else { 2 };
    LEAN.store(clamped, Ordering::Relaxed);
}

/// Sets blend weight sharpening power (`1, 2, 3`; default `1`). Live.
pub fn set_decisive(decisive: u32) {
    let clamped = decisive.clamp(1, 3);
    DECISIVE.store(clamped, Ordering::Relaxed);
}

pub fn lean() -> u32 {
    LEAN.load(Ordering::Relaxed)
}

pub fn decisive() -> u32 {
    DECISIVE.load(Ordering::Relaxed)
}

pub fn captured() -> bool {
    CAPTURED_ANY.load(Ordering::Acquire)
}

pub fn status_line() -> String {
    let l = lean();
    let d = decisive();
    let n = MULTI_DISPATCHES.load(Ordering::Relaxed);
    if CAPTURED_ANY.load(Ordering::Acquire) {
        if n > 0 {
            format!("FSR 4 ML MFG active (up to 5x, warp=3; lean {l}, decisive {d}, {n} dispatches).")
        } else {
            format!("FSR 4 ML pass190 hooked (up to 5x ready, warp=3; lean {l}, decisive {d}).")
        }
    } else {
        format!("Ready (activates when FSR 4 ML FG context is created; up to 5x, lean {l}, decisive {d}).")
    }
}

/// Compile-time exact vtable slot indices from `windows` crate definitions.
const SLOT_CREATE_COMPUTE_PSO: usize =
    offset_of!(ID3D12Device_Vtbl, CreateComputePipelineState) / size_of::<usize>();
const SLOT_DISPATCH: usize =
    offset_of!(ID3D12GraphicsCommandList_Vtbl, Dispatch) / size_of::<usize>();
const SLOT_SET_PSO: usize =
    offset_of!(ID3D12GraphicsCommandList_Vtbl, SetPipelineState) / size_of::<usize>();

type FnCreateComputePso = unsafe extern "system" fn(
    this: *mut c_void,
    pdesc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    riid: *const GUID,
    pppipelinestate: *mut *mut c_void,
) -> HRESULT;

type FnSetPso = unsafe extern "system" fn(this: *mut c_void, pso: *mut c_void);
type FnDispatch = unsafe extern "system" fn(this: *mut c_void, x: u32, y: u32, z: u32);

static ORIG_CREATE_COMPUTE_PSO: AtomicUsize = AtomicUsize::new(0);

/// Per-vtable original `SetPipelineState` / `Dispatch` pointers (D3D12 `DIRECT`
/// and `COMPUTE` command lists can expose distinct COM vtables).
const MAX_LIST_VTABLES: usize = 8;
static LIST_VTABLE_COUNT: AtomicUsize = AtomicUsize::new(0);
static LIST_VTABLES: [AtomicUsize; MAX_LIST_VTABLES] = [const { AtomicUsize::new(0) }; MAX_LIST_VTABLES];
static ORIG_SET_PSOS: [AtomicUsize; MAX_LIST_VTABLES] = [const { AtomicUsize::new(0) }; MAX_LIST_VTABLES];
static ORIG_DISPATCHES: [AtomicUsize; MAX_LIST_VTABLES] = [const { AtomicUsize::new(0) }; MAX_LIST_VTABLES];

#[inline]
fn lookup_list_orig(this: *mut c_void) -> (usize, usize) {
    let vt = vtable_of(this) as usize;
    let count = LIST_VTABLE_COUNT.load(Ordering::Acquire).min(MAX_LIST_VTABLES);
    for i in 0..count {
        if LIST_VTABLES[i].load(Ordering::Relaxed) == vt {
            return (
                ORIG_SET_PSOS[i].load(Ordering::Acquire),
                ORIG_DISPATCHES[i].load(Ordering::Acquire),
            );
        }
    }
    (
        ORIG_SET_PSOS[0].load(Ordering::Acquire),
        ORIG_DISPATCHES[0].load(Ordering::Acquire),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct VariantKey {
    num: u32,
    den: u32,
    lean: u32,
    decisive: u32,
}

struct Pass190Entry {
    model: Model,
    device: ID3D12Device,
    root: ID3D12RootSignature,
    node_mask: u32,
    variants: HashMap<VariantKey, Option<ID3D12PipelineState>>,
}

// SAFETY: D3D12 device, root signature and PSOs are free-threaded COM objects.
unsafe impl Send for Pass190Entry {}

static PASS190: OnceLock<Mutex<HashMap<usize, Pass190Entry>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<usize, Pass190Entry>> {
    PASS190.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Copy, Default)]
struct ActiveDispatch {
    cmd_raw: usize,
    count: usize,
    outputs: [usize; 4],
    bound_pso: usize,
    done: i8,
}

thread_local! {
    static IN_CREATE: Cell<bool> = const { Cell::new(false) };
    static IN_DISPATCH: Cell<Option<ActiveDispatch>> = const { Cell::new(None) };
}

struct ActiveGuard;
impl ActiveGuard {
    fn enter() -> Self {
        HOOK_ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self
    }
}
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        HOOK_ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Installs the `ID3D12Device::CreateComputePipelineState` vtable hook once.
pub(crate) fn install_device_hook(device: &ID3D12Device) {
    if DEVICE_HOOKED.load(Ordering::Acquire) {
        return;
    }
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if DEVICE_HOOKED.load(Ordering::Acquire) {
        return;
    }
    let mut vtables = vec![vtable_of(device.as_raw())];
    if let Ok(d5) = device.cast::<ID3D12Device5>() {
        let vt5 = vtable_of(d5.as_raw());
        if !vtables.contains(&vt5) {
            vtables.push(vt5);
        }
    }
    let mut patched = false;
    for vt in vtables {
        // SAFETY: `SLOT_CREATE_COMPUTE_PSO` is derived via `offset_of!` from `ID3D12Device_Vtbl`.
        match unsafe {
            patch_vtable_slot(
                vt,
                SLOT_CREATE_COMPUTE_PSO,
                hook_create_compute_pso as *const () as usize,
            )
        } {
            Ok(orig) => {
                let _ = ORIG_CREATE_COMPUTE_PSO.compare_exchange(
                    0,
                    orig,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                patched = true;
            }
            Err(why) => {
                tracing::warn!(%why, "FSR MFG: failed to hook ID3D12Device::CreateComputePipelineState");
            }
        }
    }
    if patched {
        DEVICE_HOOKED.store(true, Ordering::Release);
    }
}

/// Installs the `ID3D12GraphicsCommandList::{SetPipelineState, Dispatch}` hooks
/// on `list`'s vtable if not already patched (supports both `DIRECT` and `COMPUTE`
/// command list vtables simultaneously).
pub(crate) fn install_list_hook(list: &ID3D12GraphicsCommandList) {
    let vt = vtable_of(list.as_raw());
    let vt_addr = vt as usize;
    let count = LIST_VTABLE_COUNT.load(Ordering::Acquire).min(MAX_LIST_VTABLES);
    for i in 0..count {
        if LIST_VTABLES[i].load(Ordering::Relaxed) == vt_addr {
            return;
        }
    }
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let count = LIST_VTABLE_COUNT.load(Ordering::Acquire).min(MAX_LIST_VTABLES);
    for i in 0..count {
        if LIST_VTABLES[i].load(Ordering::Relaxed) == vt_addr {
            return;
        }
    }
    if count >= MAX_LIST_VTABLES {
        tracing::warn!("FSR MFG: command-list vtable table full");
        return;
    }
    // SAFETY: `SLOT_SET_PSO` and `SLOT_DISPATCH` are derived via `offset_of!` from `ID3D12GraphicsCommandList_Vtbl`.
    let set_res = unsafe { patch_vtable_slot(vt, SLOT_SET_PSO, hook_set_pso as *const () as usize) };
    let Ok(orig_set) = set_res else {
        tracing::warn!("FSR MFG: failed to hook ID3D12GraphicsCommandList::SetPipelineState");
        return;
    };
    let disp_res = unsafe { patch_vtable_slot(vt, SLOT_DISPATCH, hook_dispatch as *const () as usize) };
    let Ok(orig_disp) = disp_res else {
        // Roll back SetPipelineState if Dispatch patching failed.
        let _ = unsafe { patch_vtable_slot(vt, SLOT_SET_PSO, orig_set) };
        tracing::warn!("FSR MFG: failed to hook ID3D12GraphicsCommandList::Dispatch");
        return;
    };
    ORIG_SET_PSOS[count].store(orig_set, Ordering::Release);
    ORIG_DISPATCHES[count].store(orig_disp, Ordering::Release);
    LIST_VTABLES[count].store(vt_addr, Ordering::Release);
    LIST_VTABLE_COUNT.store(count + 1, Ordering::Release);
    LIST_HOOKED.store(true, Ordering::Release);
}

/// Runs `f` while capturing any `mlfi_{4k,8k}_pass190` compute PSOs created by AMD's DLL.
pub(crate) fn creating<R>(device: &ID3D12Device, f: impl FnOnce() -> R) -> R {
    install_device_hook(device);
    let _guard = ActiveGuard::enter();
    struct CreateReset(bool);
    impl Drop for CreateReset {
        fn drop(&mut self) {
            IN_CREATE.set(self.0);
        }
    }
    let prev = IN_CREATE.replace(true);
    let _reset = CreateReset(prev);
    f()
}

/// Runs `ffxDispatch` with `outputs` (`len` in `1..=4`). For `len > 1` (or `decisive > 1`),
/// intercepts `mlfi_{4k,8k}_pass190` on `list` and synthesizes each frame `t = (k+1)/(N+1)`.
/// If the provider did not run the ML compositor (e.g. FSR 3.1 fallback or reset frame),
/// duplicates `outputs[0]` to `outputs[1..len]` so every slot holds a valid picture.
pub(crate) fn dispatching<R>(
    list: &ID3D12GraphicsCommandList,
    outputs: &[ID3D12Resource],
    ok: impl Fn(&R) -> bool,
    f: impl FnOnce() -> R,
) -> R {
    let n = outputs.len().min(4);
    let need_hook = n > 1 || (n == 1 && decisive() > 1);
    if !need_hook || !CAPTURED_ANY.load(Ordering::Acquire) {
        let out = f();
        if ok(&out) && n > 1 {
            // Non-ML provider fallback: copy outputs[0] into outputs[1..n].
            duplicate_outputs(list, outputs);
        }
        return out;
    }
    install_list_hook(list);
    if !LIST_HOOKED.load(Ordering::Acquire) {
        let out = f();
        if ok(&out) && n > 1 {
            duplicate_outputs(list, outputs);
        }
        return out;
    }
    let mut raw_outputs = [0usize; 4];
    for (dst, src) in raw_outputs.iter_mut().zip(outputs.iter()) {
        *dst = src.as_raw() as usize;
    }
    let _guard = ActiveGuard::enter();
    struct DispatchReset(Option<ActiveDispatch>);
    impl Drop for DispatchReset {
        fn drop(&mut self) {
            IN_DISPATCH.set(self.0);
        }
    }
    let prev = IN_DISPATCH.replace(Some(ActiveDispatch {
        cmd_raw: list.as_raw() as usize,
        count: n,
        outputs: raw_outputs,
        bound_pso: 0,
        done: 0,
    }));
    let _reset = DispatchReset(prev);
    let out = f();
    let state = IN_DISPATCH.get().unwrap_or_default();
    if ok(&out) && n > 1 && state.done <= 0 {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            tracing::info!("FSR MFG: pass190 did not run on this frame; duplicating outputs[0] to extra slots");
        }
        duplicate_outputs(list, outputs);
    } else if ok(&out) && n > 1 && state.done > 0 {
        MULTI_DISPATCHES.fetch_add(1, Ordering::Relaxed);
    }
    out
}

fn duplicate_outputs(list: &ID3D12GraphicsCommandList, outputs: &[ID3D12Resource]) {
    if outputs.len() <= 1 {
        return;
    }
    let src = &outputs[0];
    for dst in &outputs[1..] {
        // SAFETY: all output textures are in `D3D12_RESOURCE_STATE_UNORDERED_ACCESS`
        // for the duration of `fsrfg::Context::generate`.
        unsafe { copy_uav_texture(list, src, dst) };
    }
}

unsafe fn copy_uav_texture(
    list: &ID3D12GraphicsCommandList,
    src: &ID3D12Resource,
    dst: &ID3D12Resource,
) {
    let before = [
        res_transition(src, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
        res_transition(dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST),
    ];
    let after = [
        res_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        res_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
    ];
    unsafe {
        list.ResourceBarrier(&before);
        list.CopyResource(dst, src);
        list.ResourceBarrier(&after);
    }
}

fn uav_barrier(res: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: transient barrier referencing a live resource for the duration of ResourceBarrier.
                pResource: unsafe { std::mem::transmute_copy(res) },
            }),
        },
    }
}

fn res_transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn detect_pass190_model(bytecode: &[u8]) -> Option<Model> {
    // AMD's FSR 4.0.2 DX12 DLL embeds DXBC containers with entry names
    // `mlfi_4k_pass190` and `mlfi_8k_pass190` in the DXIL/RDEF chunks.
    if bytecode.len() < 64 || &bytecode[..4] != b"DXBC" {
        return None;
    }
    if find_subslice(bytecode, b"mlfi_4k_pass190") {
        Some(Model::K4)
    } else if find_subslice(bytecode, b"mlfi_8k_pass190") {
        Some(Model::K8)
    } else {
        None
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

unsafe extern "system" fn hook_create_compute_pso(
    this: *mut c_void,
    pdesc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    riid: *const GUID,
    pppipelinestate: *mut *mut c_void,
) -> HRESULT {
    let orig_addr = ORIG_CREATE_COMPUTE_PSO.load(Ordering::Acquire);
    let orig: FnCreateComputePso = unsafe { std::mem::transmute(orig_addr) };
    let hr = unsafe { orig(this, pdesc, riid, pppipelinestate) };
    if HOOK_ACTIVE.load(Ordering::Relaxed) == 0 || hr.is_err() || pdesc.is_null() || pppipelinestate.is_null() {
        return hr;
    }
    if !IN_CREATE.get() {
        return hr;
    }
    let pso_raw = unsafe { *pppipelinestate } as usize;
    if pso_raw == 0 {
        return hr;
    }
    let desc = unsafe { &*pdesc };
    if desc.CS.pShaderBytecode.is_null() || desc.CS.BytecodeLength == 0 {
        return hr;
    }
    let bc = unsafe { std::slice::from_raw_parts(desc.CS.pShaderBytecode.cast::<u8>(), desc.CS.BytecodeLength) };
    let Some(model) = detect_pass190_model(bc) else {
        return hr;
    };
    let Some(root) = desc.pRootSignature.as_ref().cloned() else {
        return hr;
    };
    // SAFETY: `this` is a valid `ID3D12Device` pointer; `from_raw_borrowed` does not take ownership,
    // and `.clone()` calls `AddRef`.
    let Some(device) = (unsafe { ID3D12Device::from_raw_borrowed(&this) }).cloned() else {
        return hr;
    };
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.insert(
        pso_raw,
        Pass190Entry {
            model,
            device,
            root,
            node_mask: desc.NodeMask,
            variants: HashMap::new(),
        },
    );
    CAPTURED_ANY.store(true, Ordering::Release);
    tracing::info!(
        model = model.name(),
        pso = format_args!("{pso_raw:#x}"),
        lean = lean(),
        decisive = decisive(),
        "FSR MFG: captured pass190 compute pipeline (3x/4x/5x warped multi-frame generation enabled)"
    );
    hr
}

unsafe extern "system" fn hook_set_pso(this: *mut c_void, pso: *mut c_void) {
    if HOOK_ACTIVE.load(Ordering::Relaxed) != 0 {
        if let Some(mut st) = IN_DISPATCH.get()
            && st.cmd_raw == this as usize
        {
            st.bound_pso = pso as usize;
            IN_DISPATCH.set(Some(st));
        }
    }
    let (orig_set_addr, _) = lookup_list_orig(this);
    let orig: FnSetPso = unsafe { std::mem::transmute(orig_set_addr) };
    unsafe { orig(this, pso) };
}

unsafe extern "system" fn hook_dispatch(this: *mut c_void, x: u32, y: u32, z: u32) {
    let (orig_set_addr, orig_disp_addr) = lookup_list_orig(this);
    let orig_disp: FnDispatch = unsafe { std::mem::transmute(orig_disp_addr) };
    if HOOK_ACTIVE.load(Ordering::Relaxed) == 0 {
        unsafe { orig_disp(this, x, y, z) };
        return;
    }
    let Some(mut st) = IN_DISPATCH.get() else {
        unsafe { orig_disp(this, x, y, z) };
        return;
    };
    if st.done != 0 || st.cmd_raw != this as usize || st.bound_pso == 0 {
        unsafe { orig_disp(this, x, y, z) };
        return;
    }
    let n = st.count;
    let den = (n + 1) as u32;
    let l = lean();
    let q = decisive();
    let mid = if den % 2 == 0 { Some((den / 2 - 1) as usize) } else { None };
    let own_mid = mid.is_some() && q > 1;

    // Look up `st.bound_pso` and build any needed time-t variant PSOs lazily.
    let mut variant_psos: [Option<ID3D12PipelineState>; 4] = [None, None, None, None];
    let matched = {
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = reg.get_mut(&st.bound_pso) {
            let mut all_ok = true;
            for (k, slot) in variant_psos.iter_mut().enumerate().take(n) {
                if Some(k) == mid && !own_mid {
                    continue;
                }
                let key = VariantKey {
                    num: (k + 1) as u32,
                    den,
                    lean: if Some(k) == mid { 1 } else { l },
                    decisive: q,
                };
                match get_or_build_variant(entry, key) {
                    Some(pso) => *slot = Some(pso),
                    None => all_ok = false,
                }
            }
            Some(all_ok)
        } else {
            None
        }
    };

    let Some(all_ok) = matched else {
        unsafe { orig_disp(this, x, y, z) };
        return;
    };
    if !all_ok {
        unsafe { orig_disp(this, x, y, z) };
        st.done = -1;
        IN_DISPATCH.set(Some(st));
        return;
    }

    let orig_set: FnSetPso = unsafe { std::mem::transmute(orig_set_addr) };
    let Some(list) = (unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&this) }) else {
        unsafe { orig_disp(this, x, y, z) };
        return;
    };
    let out0_ptr = st.outputs[0] as *mut c_void;
    let Some(out0) = (unsafe { ID3D12Resource::from_raw_borrowed(&out0_ptr) }) else {
        unsafe { orig_disp(this, x, y, z) };
        return;
    };

    // Frame at t = 1/2 (e.g. k = 1 for 4x) uses AMD's stock dispatch when decisive == 1.
    if let Some(m) = mid
        && !own_mid
    {
        unsafe { orig_disp(this, x, y, z) };
        if m > 0 {
            let dst_ptr = st.outputs[m] as *mut c_void;
            if let Some(dst) = unsafe { ID3D12Resource::from_raw_borrowed(&dst_ptr) } {
                unsafe { copy_uav_texture(list, out0, dst) };
            }
        }
    }

    // Run extra time-t variants in reverse order so k = 0 ends up in outputs[0] last.
    for k in (0..n).rev() {
        let Some(ref vpso) = variant_psos[k] else {
            continue;
        };
        unsafe {
            list.ResourceBarrier(&[uav_barrier(out0)]);
            orig_set(this, vpso.as_raw());
            orig_disp(this, x, y, z);
        }
        if k > 0 {
            let dst_ptr = st.outputs[k] as *mut c_void;
            if let Some(dst) = unsafe { ID3D12Resource::from_raw_borrowed(&dst_ptr) } {
                unsafe { copy_uav_texture(list, out0, dst) };
            }
        }
    }

    // Restore AMD's original pass190 PSO so command-list state stays identical.
    unsafe { orig_set(this, st.bound_pso as *mut c_void) };
    st.done = 1;
    IN_DISPATCH.set(Some(st));
}

fn get_or_build_variant(entry: &mut Pass190Entry, key: VariantKey) -> Option<ID3D12PipelineState> {
    if let Some(cached) = entry.variants.get(&key) {
        return cached.clone();
    }
    let src = pass190_hlsl(entry.model.row_stride(), key.num, key.den, key.lean, key.decisive);
    let built = build_variant_pso(&entry.device, &entry.root, entry.node_mask, &src);
    match &built {
        Ok(_) => {
            tracing::info!(
                model = entry.model.name(),
                t = format_args!("{}/{}", key.num, key.den),
                lean = key.lean,
                decisive = key.decisive,
                "FSR MFG: compiled pass190 time-t variant PSO"
            );
        }
        Err(why) => {
            tracing::warn!(
                %why,
                model = entry.model.name(),
                t = format_args!("{}/{}", key.num, key.den),
                lean = key.lean,
                decisive = key.decisive,
                "FSR MFG: failed to compile pass190 variant PSO"
            );
        }
    }
    let pso = built.ok();
    entry.variants.insert(key, pso.clone());
    pso
}

fn build_variant_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    node_mask: u32,
    hlsl: &str,
) -> Result<ID3D12PipelineState, String> {
    let bc = crate::host::compile(hlsl, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("compile pass190 variant: {e}"))?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: bc.as_ptr().cast(),
            BytecodeLength: bc.len(),
        },
        NodeMask: node_mask,
        ..Default::default()
    };
    let orig_addr = ORIG_CREATE_COMPUTE_PSO.load(Ordering::Acquire);
    let pso: Result<ID3D12PipelineState, String> = if orig_addr != 0 {
        let orig: FnCreateComputePso = unsafe { std::mem::transmute(orig_addr) };
        let mut raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { orig(device.as_raw(), &desc, &ID3D12PipelineState::IID, &mut raw) };
        if hr.is_err() || raw.is_null() {
            Err(format!("CreateComputePipelineState failed ({hr:?})"))
        } else {
            // SAFETY: COM returned a new owning reference to `ID3D12PipelineState`.
            Ok(unsafe { ID3D12PipelineState::from_raw(raw) })
        }
    } else {
        unsafe { device.CreateComputePipelineState(&desc) }
            .map_err(|e| format!("CreateComputePipelineState: {e}"))
    };
    // Drop our cloned root signature reference cleanly.
    let mut desc = desc;
    unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
    pso
}

fn vtable_of(obj: *mut c_void) -> *mut usize {
    // SAFETY: COM object pointer's first word is its vtable pointer.
    unsafe { *(obj as *const *mut usize) }
}

unsafe fn patch_vtable_slot(vtable: *mut usize, slot: usize, replacement: usize) -> Result<usize, String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let entry = unsafe { vtable.add(slot) };
    let original = unsafe { entry.read() };
    if original == replacement {
        return Ok(original);
    }
    let mut old = 0u32;
    let ok = unsafe { VirtualProtect(entry.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) };
    if ok == 0 {
        return Err(format!("VirtualProtect failed on vtable slot {slot}"));
    }
    unsafe {
        entry.write(replacement);
        VirtualProtect(entry.cast(), size_of::<usize>(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), entry.cast(), size_of::<usize>());
    }
    Ok(original)
}

/// Generates the exact 1:1 HLSL (`cs_5_1`) equivalent of AMD's `mlfi_{4k,8k}_pass190`
/// compositor shader for interpolation time `t = num / den`, lean power `lean`, and
/// decisive power `decisive`, incorporating PengVIn 0.3.2's `WARP = 3` fixed-point
/// flow-domain warping (`make_pass190_spv.py`) for `t != 1/2`.
///
/// Resource layout matches `mlfi_4k_pass190.ll` / `mlfi_8k_pass190.ll` from
/// `amd_fidelityfx_framegeneration_dx12.dll` (v4.0.2.4555):
/// - `b0`: `CsFrameInterpolationConstants` (80 B)
/// - `b1`: `CsTensorSizes` (`uint4 tensorSizes[92]`)
/// - `s0`: `g_sampler_linear`
/// - `t1`: `r_input_rgb0`, `t2`: `r_input_rgb1`
/// - `t3`: `rw_output_flow_0to05`, `t4`: `rw_output_flow_1to05`
/// - `t5`: `r_input_packed_splatted0to05`, `t6`: `r_input_packed_splatted1to05`
/// - `t7`: `r_hudless_ui`
/// - `u0`: `ScratchBuffer` (`RWByteAddressBuffer`)
/// - `u1`: `rw_prediction` (`RWTexture2D<float4>`)
pub fn pass190_hlsl(row_stride: u32, num: u32, den: u32, lean: u32, decisive: u32) -> String {
    let t = f64::from(num) / f64::from(den);
    let use_warp = num * 2 != den;
    let lean_f = f64::from(lean.max(1));
    let a0 = (1.0 - t).powf(lean_f);
    let a1 = t.powf(lean_f);
    let k0 = 2.0 * t;
    let k1 = 2.0 * (1.0 - t);
    let guard = if lean <= 1 { 1e-6 } else { 1e-6 * a0.min(a1) };
    let m0 = 2.0 * a0 / (a0 + a1);
    let m1 = 2.0 * a1 / (a0 + a1);
    // PengVIn 0.3.2 WARP=3 constants (make_pass190_spv.py).
    let c_warp = t - 0.5;
    let c_near = if t < 0.5 { -t } else { 1.0 - t };
    let c_big = (t - 0.5).abs();
    let near_tex = if t < 0.5 { "r_input_rgb0" } else { "r_input_rgb1" };

    let decisive_pow = match decisive.clamp(1, 3) {
        1 => "float2(a_t, b_t)",
        2 => "float2(a_t * a_t, b_t * b_t)",
        _ => "float2(a_t * a_t * a_t, b_t * b_t * b_t)",
    };

    let warp_block = if use_warp {
        format!(
            r#"
        uint sw, sh;
        r_input_packed_splatted0to05.GetDimensions(sw, sh);
        float2 sdim = float2((float)sw, (float)sh);
        float2 shalf = (sdim / fdim) * 0.5;

        float2 q = uv;
        float2 m_net0 = float2(0.0, 0.0);
        float2 m_net_last = float2(0.0, 0.0);
        float2 m_prev = float2(0.0, 0.0);
        float2 m_last = float2(0.0, 0.0);
        float2 q_prev = uv;

        [unroll]
        for (int wi = 0; wi < 4; ++wi) {{
            float2 wf0 = rw_output_flow_0to05.SampleLevel(g_sampler_linear, q, 0.0);
            float2 wf1 = rw_output_flow_1to05.SampleLevel(g_sampler_linear, q, 0.0);
            float2 m_net = wf1 - wf0;
            if (wi == 0) m_net0 = m_net;
            m_net_last = m_net;

            int2 sc = int2(q * sdim - shalf);
            uint pk0 = r_input_packed_splatted0to05.Load(int3(sc, 0)).x;
            uint pk1 = r_input_packed_splatted1to05.Load(int3(sc, 0)).x;
            float2 sp0 = float2(f16tof32(pk0 & 0xFFFFu), f16tof32(pk0 >> 16u));
            float2 sp1 = float2(f16tof32(pk1 & 0xFFFFu), f16tof32(pk1 >> 16u));
            bool both_valid = (sp0.x != 65504.0) && (sp1.x != 65504.0);
            float2 wm = both_valid ? (sp0 - sp1) : m_net;

            if (wi == 2) m_prev = wm;
            if (wi == 3) {{
                m_last = wm;
                q_prev = q;
            }}
            q = saturate(uv - wm * C_WARP);
        }}

        float rl = length((q - q_prev) * fdim);
        float rw = saturate((rl - WARP_TOL) * WARP_IRAMP);
        float bl = length((m_net0 - m_net_last) * fdim) * C_BIG;
        float bw = saturate((bl - WARP_BIG) * WARP_IBIGR);
        float qw = max(rw, bw);
        float cw = rw * (1.0 - bw);
        float2 sample_uv = lerp(q, uv, qw);
        float2 tensor_px = sample_uv * fdim;

        float2 m_bg = (length(m_prev) < length(m_last)) ? m_prev : m_last;
        float2 fb_uv = clamp(uv + m_bg * C_NEAR, generationRectMinUV, generationRectMaxUV);
        float3 fb_col = {near_tex}.SampleLevel(g_sampler_linear, fb_uv, 0.0).rgb;
"#
        )
    } else {
        r#"
        float2 sample_uv = uv;
        float2 tensor_px = px;
        float cw = 0.0;
        float3 fb_col = float3(0.0, 0.0, 0.0);
"#
        .to_owned()
    };

    let flow_sample_block = if use_warp {
        r#"
        float3 rgb1_s = r_input_rgb1.SampleLevel(g_sampler_linear, clamp(sample_uv - s1, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
        float3 rgb0_s = r_input_rgb0.SampleLevel(g_sampler_linear, clamp(sample_uv - s0, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
        float3 rgb0_f = r_input_rgb0.SampleLevel(g_sampler_linear, clamp(sample_uv + f0, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
        float3 rgb1_f = r_input_rgb1.SampleLevel(g_sampler_linear, clamp(sample_uv + f1, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
"#
    } else {
        r#"
        float3 rgb1_s = r_input_rgb1.SampleLevel(g_sampler_linear, clamp(uv - s1 * K1, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
        float3 rgb0_s = r_input_rgb0.SampleLevel(g_sampler_linear, clamp(uv - s0 * K0, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
        float3 rgb0_f = r_input_rgb0.SampleLevel(g_sampler_linear, clamp(uv + f0 * K0, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
        float3 rgb1_f = r_input_rgb1.SampleLevel(g_sampler_linear, clamp(uv + f1 * K1, generationRectMinUV, generationRectMaxUV), 0.0).rgb;
"#
    };

    format!(
        r#"
cbuffer CsFrameInterpolationConstants : register(b0) {{
    uint2 renderSize;
    uint2 displaySize;
    int reset;
    uint backBufferTransferFunction;
    int hudlessAttachedFactor;
    int dispatchFlags;
    float2 minMaxLuminance;
    float2 generationRectMinUV;
    float2 generationRectMaxUV;
    uint2 _pad1;
    float3 debugBarColor;
    uint _pad2;
}};

cbuffer CsTensorSizes : register(b1) {{
    uint4 tensorSizes[92];
}};

SamplerState g_sampler_linear : register(s0);
Texture2D<float4> r_input_rgb0 : register(t1);
Texture2D<float4> r_input_rgb1 : register(t2);
Texture2D<float2> rw_output_flow_0to05 : register(t3);
Texture2D<float2> rw_output_flow_1to05 : register(t4);
Texture2D<uint2> r_input_packed_splatted0to05 : register(t5);
Texture2D<uint2> r_input_packed_splatted1to05 : register(t6);
Texture2D<float4> r_hudless_ui : register(t7);
RWByteAddressBuffer ScratchBuffer : register(u0);
RWTexture2D<float4> rw_prediction : register(u1);

static const uint ROW_STRIDE = {row_stride}u;
static const float K0 = {k0:.9e};
static const float K1 = {k1:.9e};
static const float W0 = {a0:.9e};
static const float W1 = {a1:.9e};
static const float GUARD = {guard:.9e};
static const float M0 = {m0:.9e};
static const float M1 = {m1:.9e};
static const float DGUARD = 1.0e-20;
static const float C_WARP = {c_warp:.9e};
static const float C_NEAR = {c_near:.9e};
static const float C_BIG = {c_big:.9e};
static const float WARP_TOL = 0.25;
static const float WARP_IRAMP = 1.33333337;
static const float WARP_BIG = 12.0;
static const float WARP_IBIGR = 0.083333336;

float2 tilt_pair(float a, float b) {{
    float s = a + b;
    float wa = a * W0;
    float wb = b * W1;
    float n = max(wa + wb, GUARD);
    float r = s / n;
    float a_t = wa * r;
    float b_t = wb * r;
    float2 q = {decisive_pow};
    float d = max(q.x + q.y, DGUARD);
    float k = s / d;
    return q * k;
}}

float sample_validity(Texture2D<uint2> tex, float2 uv) {{
    uint4 g0 = tex.GatherRed(g_sampler_linear, uv);
    uint4 g1 = tex.GatherGreen(g_sampler_linear, uv);
    float4 v0 = float4(
        g0.x != 2080340991u ? 1.0 : 0.0,
        g0.y != 2080340991u ? 1.0 : 0.0,
        g0.z != 2080340991u ? 1.0 : 0.0,
        g0.w != 2080340991u ? 1.0 : 0.0
    );
    float4 v1 = float4(
        g1.x >= 1u ? 1.0 : 0.0,
        g1.y >= 1u ? 1.0 : 0.0,
        g1.z >= 1u ? 1.0 : 0.0,
        g1.w >= 1u ? 1.0 : 0.0
    );
    float4 m = v0 * v1;
    uint w, h;
    tex.GetDimensions(w, h);
    float2 f = frac(float2(w, h) * uv + 0.5);
    float top = lerp(m.w, m.z, f.x);
    float bot = lerp(m.x, m.y, f.x);
    return lerp(top, bot, f.y);
}}

float2 load_splat_flow(Texture2D<uint2> tex, float2 uv, float out_w) {{
    uint w, h;
    tex.GetDimensions(w, h);
    float half_step = ((float)w / out_w) * 0.5;
    int2 c = int2(float2(w, h) * uv - half_step);
    uint packed = tex.Load(int3(c, 0)).x;
    float2 v = float2(f16tof32(packed & 0xFFFFu), f16tof32(packed >> 16u));
    return (v.x == 65504.0) ? float2(0.0, 0.0) : v;
}}

void load_h6(uint byte_off, out float2 p0, out float2 p1, out float2 p2) {{
    uint3 w = ScratchBuffer.Load3(byte_off);
    p0 = float2(f16tof32(w.x & 0xFFFFu), f16tof32(w.x >> 16u));
    p1 = float2(f16tof32(w.y & 0xFFFFu), f16tof32(w.y >> 16u));
    p2 = float2(f16tof32(w.z & 0xFFFFu), f16tof32(w.z >> 16u));
}}

float3 srgb_to_linear(float3 c) {{
    float3 hi = pow(max(c * 0.9478672986 + 0.0521327014, 0.0), 2.4);
    float3 lo = c * (1.0 / 12.92);
    return (c <= 0.04045) ? lo : hi;
}}

float3 pq_to_linear(float3 c, float max_lum) {{
    float3 p = pow(max(c, 0.0), 1.0 / 78.84375);
    float3 num = saturate(p - 0.8359375);
    float3 den = 18.8515625 - 18.6875 * p;
    float3 lin = pow(max(num / max(den, 1e-6), 0.0), 1.0 / 0.1593017578);
    return lin * (10000.0 / max(max_lum, 1e-4));
}}

[numthreads(8, 8, 1)]
void main(uint3 gid : SV_DispatchThreadID) {{
    uint out_w, out_h;
    r_input_rgb0.GetDimensions(out_w, out_h);
    if (gid.x >= out_w || gid.y >= out_h) return;

    float2 fdim = float2((float)out_w, (float)out_h);
    float2 px = float2(gid.xy) + 0.5;
    float2 uv = px / fdim;

    bool outside = uv.x > generationRectMaxUV.x || uv.y > generationRectMaxUV.y ||
                   uv.x < generationRectMinUV.x || uv.y < generationRectMinUV.y;
    float3 color;
    if (outside || reset != 0) {{
        color = r_input_rgb1.Load(int3(gid.xy, 0)).rgb;
    }} else {{
{warp_block}
        uint tw = tensorSizes[90].x;
        uint th = tensorSizes[90].y;
        float2 pc = max(tensor_px * 0.25 - 0.5, 0.0);
        uint x0 = min((uint)floor(pc.x), tw - 1u);
        uint y0 = min((uint)floor(pc.y), th - 1u);
        uint x1 = min(x0 + 1u, tw - 1u);
        uint y1 = min(y0 + 1u, th - 1u);
        float fx = saturate(pc.x - (float)x0);
        float fy = saturate(pc.y - (float)y0);

        uint col0 = x0 * 12u + 12u;
        uint col1 = x1 * 12u + 12u;
        uint row0 = (y0 + 1u) * ROW_STRIDE;
        uint row1 = (y1 + 1u) * ROW_STRIDE;

        float2 a00_0, a00_1, a00_2;
        float2 a10_0, a10_1, a10_2;
        float2 a01_0, a01_1, a01_2;
        float2 a11_0, a11_1, a11_2;
        load_h6(row0 + col0, a00_0, a00_1, a00_2);
        load_h6(row0 + col1, a10_0, a10_1, a10_2);
        load_h6(row1 + col0, a01_0, a01_1, a01_2);
        load_h6(row1 + col1, a11_0, a11_1, a11_2);
        float2 v01 = lerp(lerp(a00_0, a10_0, fx), lerp(a01_0, a11_0, fx), fy);
        float2 v23 = lerp(lerp(a00_1, a10_1, fx), lerp(a01_1, a11_1, fx), fy);
        float2 v45 = lerp(lerp(a00_2, a10_2, fx), lerp(a01_2, a11_2, fx), fy);
        float h[6] = {{ v01.x, v01.y, v23.x, v23.y, v45.x, v45.y }};

        float v1 = sample_validity(r_input_packed_splatted1to05, sample_uv);
        float v0 = sample_validity(r_input_packed_splatted0to05, sample_uv);
        float2 s0 = load_splat_flow(r_input_packed_splatted0to05, sample_uv, fdim.x);
        float2 s1 = load_splat_flow(r_input_packed_splatted1to05, sample_uv, fdim.x);

        float2 f0 = rw_output_flow_0to05.SampleLevel(g_sampler_linear, sample_uv, 0.0);
        float2 f1 = rw_output_flow_1to05.SampleLevel(g_sampler_linear, sample_uv, 0.0);
{flow_sample_block}
        float3 blend0 = lerp(rgb0_s, rgb1_s, v1);
        float3 blend1 = lerp(rgb1_s, rgb0_s, v0);

        // Tilt pairs (h1:h0) and (h2:h3) to time t, keeping pair sum invariant.
        float2 pAB = tilt_pair(h[1], h[0]);
        float2 qAB = tilt_pair(h[2], h[3]);
        float h4_half = h[4] * 0.5;

        float3 rgb0_px = r_input_rgb0.Load(int3(gid.xy, 0)).rgb;
        float3 rgb1_px = r_input_rgb1.Load(int3(gid.xy, 0)).rgb;

        float3 col = pAB.y * blend0 + pAB.x * blend1 + qAB.x * rgb0_f + qAB.y * rgb1_f
                   + h4_half * (M0 * rgb0_px + M1 * rgb1_px);
        color = lerp(col, fb_col, cw);
    }}

    if (hudlessAttachedFactor != 0) {{
        float3 ui = r_hudless_ui.Load(int3(gid.xy, 0)).rgb;
        if (outside) {{
            color = ui;
        }} else {{
            float3 cur = r_input_rgb1.Load(int3(gid.xy, 0)).rgb;
            if (any(abs(cur - ui) > 0.0)) {{
                float3 l_cur = cur;
                float3 l_ui = ui;
                if (backBufferTransferFunction == 0u) {{
                    l_cur = srgb_to_linear(cur);
                    l_ui = srgb_to_linear(ui);
                }} else if (backBufferTransferFunction == 1u) {{
                    l_cur = pq_to_linear(cur, minMaxLuminance.y);
                    l_ui = pq_to_linear(ui, minMaxLuminance.y);
                }} else if (backBufferTransferFunction == 2u) {{
                    float lo = minMaxLuminance.x * 0.0125;
                    float span = max((minMaxLuminance.y - minMaxLuminance.x) * 0.0125, 1e-6);
                    l_cur = (cur - lo) / span;
                    l_ui = (ui - lo) / span;
                }}
                float3 hi = max(l_cur, l_ui);
                float3 lo = min(l_cur, l_ui);
                float3 ratio = float3(
                    hi.x != 0.0 ? lo.x / hi.x : 0.0,
                    hi.y != 0.0 ? lo.y / hi.y : 0.0,
                    hi.z != 0.0 ? lo.z / hi.z : 0.0
                );
                float3 diff = saturate((1.0 - ratio) * 10.0);
                float alpha = max(diff.x, max(diff.y, diff.z));
                if (alpha > 0.001) {{
                    color = lerp(color, ui, alpha);
                }}
            }}
        }}
    }}

    if ((dispatchFlags & 1) != 0) {{
        if (gid.x < 16u) {{
            color.g = 1.0;
        }} else if (gid.x > displaySize.x - 16u) {{
            color += debugBarColor;
        }}
    }}
    if ((dispatchFlags & 2) != 0) {{
        uint bar_h = (uint)max(32.0, (float)displaySize.x * 0.015);
        if (gid.y < bar_h && reset == 1) {{
            color.r = 1.0;
        }}
    }}

    rw_prediction[gid.xy] = float4(color, 0.0);
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vtable_slot_indices_match_d3d12_abi() {
        assert_eq!(SLOT_CREATE_COMPUTE_PSO, 11);
        assert_eq!(SLOT_DISPATCH, 14);
        assert_eq!(SLOT_SET_PSO, 25);
    }

    #[test]
    fn detects_4k_and_8k_pass190_dxbc_containers() {
        let mut fake4k = b"DXBC".to_vec();
        fake4k.resize(80, 0);
        fake4k[32..47].copy_from_slice(b"mlfi_4k_pass190");
        assert_eq!(detect_pass190_model(&fake4k), Some(Model::K4));

        let mut fake8k = b"DXBC".to_vec();
        fake8k.resize(80, 0);
        fake8k[32..47].copy_from_slice(b"mlfi_8k_pass190");
        assert_eq!(detect_pass190_model(&fake8k), Some(Model::K8));

        let mut other = b"DXBC".to_vec();
        other.resize(80, 0);
        other[32..47].copy_from_slice(b"mlfi_4k_pass189");
        assert_eq!(detect_pass190_model(&other), None);
    }

    #[test]
    fn pass190_hlsl_variants_compile_with_d3dcompiler() {
        for &(model, num, den, lean, decisive) in &[
            (Model::K4, 1, 2, 1, 2),
            (Model::K4, 1, 3, 2, 1),
            (Model::K4, 2, 3, 2, 1),
            (Model::K4, 1, 4, 2, 2),
            (Model::K4, 1, 5, 2, 1),
            (Model::K4, 2, 5, 2, 1),
            (Model::K4, 3, 5, 2, 1),
            (Model::K8, 4, 5, 4, 3),
        ] {
            let hlsl = pass190_hlsl(model.row_stride(), num, den, lean, decisive);
            let bc = crate::host::compile(&hlsl, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("pass190 {model:?} {num}/{den} lean={lean} dec={decisive} failed: {e}"));
            assert!(bc.len() > 256);
        }
    }
}
