//! FSR 4 neural network selector (`LARP_FSR4_MODEL` / F10 `fsr4_model`),
//! ported from PengVIn (`fidelityfx/models.rs`).
//!
//! `amd_fidelityfx_upscaler_dx12.dll` (FSR 4.1.2) registers four providers under
//! the single version string: FP8 (RDNA 4), INT8 (RDNA 3), INT8 (RDNA 2), and
//! Lite INT8 (APUs). Context creation queries each provider's support check
//! (vtable slot 2) in order and picks the first that returns non-zero.
//!
//! We locate each provider's vtable in `.rdata` via its MSVC x64 RTTI class
//! name and replace slot 2 so `Auto` delegates to AMD's own check, `Fp8` asks
//! AMD's FP8 check, and `Int8` / `Int8Rdna2` / `Lite` select that exact network.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Fsr4Model {
    #[default]
    Auto = 0,
    Fp8 = 1,
    Int8 = 2,
    Int8Rdna2 = 3,
    Lite = 4,
}

impl Fsr4Model {
    pub const ALL: [Self; 5] = [Self::Auto, Self::Fp8, Self::Int8, Self::Int8Rdna2, Self::Lite];

    pub fn from_u8(v: u8) -> Self {
        Self::ALL.get(usize::from(v)).copied().unwrap_or_default()
    }

    pub fn from_env(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "0" | "auto" | "default" => Some(Self::Auto),
            "1" | "fp8" => Some(Self::Fp8),
            "2" | "int8" => Some(Self::Int8),
            "3" | "int8_rdna2" | "rdna2" => Some(Self::Int8Rdna2),
            "4" | "lite" => Some(Self::Lite),
            _ => None,
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fp8 => "fp8",
            Self::Int8 => "int8",
            Self::Int8Rdna2 => "int8_rdna2",
            Self::Lite => "lite",
        }
    }
}

const PROVIDERS: [(Fsr4Model, &[u8]); 4] = [
    (Fsr4Model::Fp8, b".?AVffxProvider_FSR4@@\0"),
    (Fsr4Model::Int8, b".?AVffxProvider_FSR4_Int8@@\0"),
    (Fsr4Model::Int8Rdna2, b".?AVffxProvider_FSR4_Int8_Navi2@@\0"),
    (Fsr4Model::Lite, b".?AVffxProvider_FSR4Lite_Int8@@\0"),
];

/// Vtable slot index of the provider's `CanProvide(desc)` support check.
const CHECK_SLOT: usize = 2;

static STATE: AtomicU32 = AtomicU32::new(Fsr4Model::Auto as u32);
static ORIGINAL: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static HOOKED: AtomicBool = AtomicBool::new(false);
static ACTIVE_MODEL: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static PINNED: Cell<Option<(Fsr4Model, u32)>> = const { Cell::new(None) };
    static SEEN: Cell<Option<Fsr4Model>> = const { Cell::new(None) };
}

pub fn hooked() -> bool {
    HOOKED.load(Ordering::Acquire)
}

fn unpack(word: u32) -> (Fsr4Model, u32) {
    (Fsr4Model::from_u8(word as u8), word >> 8)
}

/// Sets the requested FSR 4 network; bumps generation when changed.
pub fn choose(model: Fsr4Model) {
    let mut cur = STATE.load(Ordering::Acquire);
    loop {
        let (old, generation) = unpack(cur);
        if old == model {
            return;
        }
        let next = (generation.wrapping_add(1) << 8) | (model as u32);
        match STATE.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::Acquire) {
            Ok(_) => return,
            Err(actual) => cur = actual,
        }
    }
}

/// Applies `LARP_FSR4_MODEL` from the environment if set.
pub fn init_from_env() {
    if let Ok(raw) = std::env::var("LARP_FSR4_MODEL")
        && let Some(model) = Fsr4Model::from_env(&raw)
    {
        choose(model);
    }
}

pub fn chosen() -> Fsr4Model {
    unpack(STATE.load(Ordering::Acquire)).0
}

pub fn generation() -> u32 {
    unpack(STATE.load(Ordering::Acquire)).1
}

/// The network the last created FSR 4 context actually picked (None if unhooked or FSR 3.1).
pub fn active_model() -> Option<Fsr4Model> {
    let v = ACTIVE_MODEL.load(Ordering::Acquire);
    (v != 0).then(|| Fsr4Model::from_u8((v - 1) as u8))
}

pub fn status_line() -> String {
    if !HOOKED.load(Ordering::Acquire) {
        return "Waiting for FSR 4 upscaler DLL (auto).".to_owned();
    }
    match active_model() {
        Some(m) => format!("Active FSR 4 network: {}.", m.short()),
        None => format!("Hooked; requested {} (applies on upscaler reset).", chosen().short()),
    }
}

/// Runs context creation with a pinned model choice across all provider checks.
pub(crate) fn making<R>(make: impl FnOnce() -> R) -> (R, u32, Option<Fsr4Model>) {
    let (model, generation) = unpack(STATE.load(Ordering::SeqCst));
    PINNED.set(Some((model, generation)));
    SEEN.set(None);
    let out = make();
    let seen = SEEN.get();
    PINNED.set(None);
    SEEN.set(None);
    if let Some(m) = seen {
        ACTIVE_MODEL.store(m as u32 + 1, Ordering::Release);
    }
    (out, generation, seen)
}

type Check = unsafe extern "win64" fn(this: usize, desc: usize) -> u8;

fn answer(chosen: Fsr4Model, own: Fsr4Model, amd: impl FnOnce() -> bool) -> bool {
    match chosen {
        Fsr4Model::Auto => amd(),
        // FP8 requires native FP8 WMMA support; let AMD's own hardware check gate it.
        Fsr4Model::Fp8 => own == Fsr4Model::Fp8 && amd(),
        other => own == other,
    }
}

fn check(index: usize, this: usize, desc: usize) -> u8 {
    let own = PROVIDERS[index].0;
    let original = ORIGINAL[index].load(Ordering::Acquire);
    // SAFETY: `original` is AMD's original virtual method read from this vtable slot.
    let amd = || original != 0 && unsafe { std::mem::transmute::<usize, Check>(original)(this, desc) } != 0;
    if desc == 0 || !hooked() {
        return u8::from(amd());
    }
    let pinned = PINNED.get().map(|(m, _)| m);
    let yes = answer(pinned.unwrap_or_else(chosen), own, amd);
    if yes && pinned.is_some() && SEEN.get().is_none() {
        SEEN.set(Some(own));
    }
    u8::from(yes)
}

unsafe extern "win64" fn check_fp8(this: usize, desc: usize) -> u8 {
    check(0, this, desc)
}
unsafe extern "win64" fn check_int8(this: usize, desc: usize) -> u8 {
    check(1, this, desc)
}
unsafe extern "win64" fn check_int8_rdna2(this: usize, desc: usize) -> u8 {
    check(2, this, desc)
}
unsafe extern "win64" fn check_lite(this: usize, desc: usize) -> u8 {
    check(3, this, desc)
}

const CHECKS: [Check; 4] = [check_fp8, check_int8, check_int8_rdna2, check_lite];

#[derive(Clone, Copy, Debug)]
struct Section {
    rva: usize,
    size: usize,
}

fn u16_at(image: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(image.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(image: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(image.get(at..at + 4)?.try_into().ok()?))
}
fn u64_at(image: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(image.get(at..at + 8)?.try_into().ok()?))
}

fn section(image: &[u8], name: &[u8]) -> Option<Section> {
    let nt = u32_at(image, 0x3c)? as usize;
    let count = usize::from(u16_at(image, nt + 6)?);
    let optional = usize::from(u16_at(image, nt + 20)?);
    let table = nt + 24 + optional;
    (0..count).map(|i| table + i * 40).find_map(|at| {
        let raw = image.get(at..at + 8)?;
        let len = raw.iter().position(|&b| b == 0).unwrap_or(8);
        (&raw[..len] == name).then(|| Section {
            size: u32_at(image, at + 8).unwrap_or(0) as usize,
            rva: u32_at(image, at + 12).unwrap_or(0) as usize,
        })
    })
}

fn check_slot(image: &[u8], base: u64, rdata: Section, class: &[u8]) -> Option<usize> {
    let rdata_end = (rdata.rva + rdata.size).min(image.len());
    let names = image.windows(class.len()).enumerate().filter(|(_, w)| *w == class).map(|(at, _)| at);
    names.filter_map(|name| u32::try_from(name.checked_sub(0x10)?).ok()).find_map(|descriptor| {
        let locator = (rdata.rva..=rdata_end.checked_sub(0x18)?).step_by(4).find(|&at| {
            u32_at(image, at) == Some(1)
                && u32_at(image, at + 4) == Some(0)
                && u32_at(image, at + 0xc) == Some(descriptor)
                && u32_at(image, at + 0x14) == u32::try_from(at).ok()
        })?;
        let pointer = base + locator as u64;
        let meta = (rdata.rva..=rdata_end.checked_sub(8)?).step_by(8).find(|&at| u64_at(image, at) == Some(pointer))?;
        let slot = meta + 8 + CHECK_SLOT * 8;
        (slot + 8 <= rdata_end).then_some(slot)
    })
}

/// Hooks the already-loaded `amd_fidelityfx_upscaler_dx12.dll` if present in
/// this process. Safe to call once right after `ffx::versions(CREATE_UPSCALE)`.
pub fn hook_loaded_upscaler() {
    init_from_env();
    if HOOKED.load(Ordering::Acquire) {
        return;
    }
    let wide: Vec<u16> = "amd_fidelityfx_upscaler_dx12.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated UTF-16 module name.
    let module = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if module.is_null() {
        tracing::debug!("FSR 4 models: amd_fidelityfx_upscaler_dx12.dll not loaded yet");
        return;
    }
    // SAFETY: `module` is a live mapped PE image in our process.
    match unsafe { hook_module(module as usize) } {
        Ok(()) => tracing::info!(model = chosen().short(), "FSR 4 models: hooked all 4 provider vtable slots"),
        Err(why) => tracing::info!(%why, "FSR 4 models: selector unavailable on this upscaler DLL"),
    }
}

/// # Safety
/// `base` is the mapped `amd_fidelityfx_upscaler_dx12.dll` image and no thread
/// is concurrently dispatching provider support checks while vtable slots are patched.
unsafe fn hook_module(base: usize) -> Result<(), String> {
    // SAFETY: PE headers at base of loaded module.
    let headers = unsafe { std::slice::from_raw_parts(base as *const u8, 0x1000) };
    let nt = u32_at(headers, 0x3c).ok_or("no PE header")? as usize;
    let size = u32_at(headers, nt + 24 + 56).ok_or("no SizeOfImage")? as usize;
    // SAFETY: mapped PE image of `size` bytes.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    let rdata = section(image, b".rdata").ok_or("no .rdata section")?;
    let text = section(image, b".text").ok_or("no .text section")?;
    let mut slots = [0usize; 4];
    for (i, (model, class)) in PROVIDERS.iter().enumerate() {
        slots[i] = check_slot(image, base as u64, rdata, class)
            .ok_or_else(|| format!("missing {model:?} RTTI provider"))?;
        let original = u64_at(image, slots[i]).unwrap_or(0) as usize;
        if !(base + text.rva..base + text.rva + text.size).contains(&original) {
            return Err(format!("{model:?} check slot {original:#x} outside .text"));
        }
        ORIGINAL[i].store(original, Ordering::Release);
    }
    for (i, slot) in slots.into_iter().enumerate() {
        let at = (base + slot) as *mut usize;
        let mut old = 0u32;
        // SAFETY: valid vtable slot in `.rdata`, temporarily made RW then restored.
        unsafe {
            if VirtualProtect(at.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) == 0 {
                // Roll back any already-patched slots so we never leave partial hooks.
                for j in 0..i {
                    let prev = (base + slots[j]) as *mut usize;
                    let mut tmp = 0u32;
                    if VirtualProtect(prev.cast(), size_of::<usize>(), PAGE_READWRITE, &mut tmp) != 0 {
                        prev.write(ORIGINAL[j].load(Ordering::Acquire));
                        VirtualProtect(prev.cast(), size_of::<usize>(), tmp, &mut tmp);
                    }
                }
                return Err(format!("VirtualProtect failed on vtable slot {i}"));
            }
            at.write(CHECKS[i] as usize);
            VirtualProtect(at.cast(), size_of::<usize>(), old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at.cast(), size_of::<usize>());
        }
    }
    HOOKED.store(true, Ordering::Release);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_matrix_matches_expected_network_selection() {
        assert!(answer(Fsr4Model::Auto, Fsr4Model::Fp8, || true));
        assert!(!answer(Fsr4Model::Auto, Fsr4Model::Fp8, || false));
        assert!(answer(Fsr4Model::Fp8, Fsr4Model::Fp8, || true));
        assert!(!answer(Fsr4Model::Fp8, Fsr4Model::Fp8, || false));
        assert!(!answer(Fsr4Model::Fp8, Fsr4Model::Int8, || true));
        assert!(answer(Fsr4Model::Int8, Fsr4Model::Int8, || false));
        assert!(!answer(Fsr4Model::Int8, Fsr4Model::Fp8, || true));
        assert!(answer(Fsr4Model::Lite, Fsr4Model::Lite, || false));
    }

    #[test]
    fn parse_env_accepts_names_and_numbers() {
        assert_eq!(Fsr4Model::from_env("auto"), Some(Fsr4Model::Auto));
        assert_eq!(Fsr4Model::from_env("FP8"), Some(Fsr4Model::Fp8));
        assert_eq!(Fsr4Model::from_env("2"), Some(Fsr4Model::Int8));
        assert_eq!(Fsr4Model::from_env("int8_rdna2"), Some(Fsr4Model::Int8Rdna2));
        assert_eq!(Fsr4Model::from_env("lite"), Some(Fsr4Model::Lite));
        assert_eq!(Fsr4Model::from_env("bogus"), None);
    }
}
