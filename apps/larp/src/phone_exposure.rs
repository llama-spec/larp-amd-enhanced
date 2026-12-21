//! Eliminates the half-stop auto-exposure jump when pulling out or putting away
//! the in-game phone, ported from PengVIn (`phone_exposure.rs`).
//!
//! When the phone opens (`_SET_TIMECYCLE_MODIFIER_BY_HASH`, `0x89fc4a95` via
//! `title+0x3c23680`) or closes (`CLEAR_TIMECYCLE_MODIFIER`, `title+0x3c35f40`),
//! the title writes `3` to the exposure-reset counter (`title+0x7659800`),
//! dropping averaged luminance history for 3 frames. Around phone set/clear
//! only, this detour restores the prior counter value so auto-exposure keeps
//! easing smoothly while leaving camera-cut resets and all other timecycle
//! modifiers untouched. Opt out via `LARP_PHONE_EXPOSURE_FIX=0`.

use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const SET_RVA: usize = 0x3c2_3680;
const SET_HEAD: [u8; 6] = [0x48, 0x83, 0xec, 0x28, 0x89, 0xca];
const CLEAR_RVA: usize = 0x3c3_5f40;
const CLEAR_HEAD: [u8; 10] = [0x48, 0xb8, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x80, 0x3f];

/// Auto-exposure reset counter (`u32`) and active script modifier index (`i32`, `-1` for none).
const COUNTER_RVA: usize = 0x765_9800;
const SCRIPT_MODIFIER_RVA: usize = 0xab4_bb04;
const REQUEST: u32 = 3;
const PHONE_HASH: u32 = 0x89fc_4a95;

static ORIG_SET: AtomicUsize = AtomicUsize::new(0);
static ORIG_CLEAR: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static PHONE_INDEX: AtomicI32 = AtomicI32::new(-1);

fn fnv64(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

fn enabled() -> bool {
    !std::env::var("LARP_PHONE_EXPOSURE_FIX")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn keep_counter(counter: &AtomicU32, phone: bool, call: impl FnOnce()) {
    let before = counter.load(Relaxed);
    call();
    if phone {
        let _ = counter.compare_exchange(REQUEST, before, Relaxed, Relaxed);
    }
}

fn is_phone(current: i32, phone: i32) -> bool {
    current >= 0 && current == phone
}

fn counter(base: usize) -> &'static AtomicU32 {
    // SAFETY: aligned u32 inside the title's mapped image for the process lifetime.
    unsafe { AtomicU32::from_ptr((base + COUNTER_RVA) as *mut u32) }
}

fn script_modifier(base: usize) -> i32 {
    // SAFETY: aligned i32 inside the title's mapped image.
    unsafe { ((base + SCRIPT_MODIFIER_RVA) as *const i32).read_volatile() }
}

unsafe extern "win64" fn set_detour(hash: u32) -> u64 {
    // SAFETY: set to the original trampoline before installation completed.
    let title = unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(u32) -> u64>(ORIG_SET.load(Acquire)) };
    let base = BASE.load(Relaxed);
    let mut out = 0;
    keep_counter(counter(base), hash == PHONE_HASH, || {
        // SAFETY: forwarding the title's own call and argument.
        out = unsafe { title(hash) };
    });
    if hash == PHONE_HASH {
        PHONE_INDEX.store(script_modifier(base), Relaxed);
    }
    out
}

unsafe extern "win64" fn clear_detour() -> u64 {
    // SAFETY: set to the original trampoline before installation completed.
    let title = unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn() -> u64>(ORIG_CLEAR.load(Acquire)) };
    let base = BASE.load(Relaxed);
    let phone = is_phone(script_modifier(base), PHONE_INDEX.load(Relaxed));
    let mut out = 0;
    keep_counter(counter(base), phone, || {
        // SAFETY: forwarding the title's own call.
        out = unsafe { title() };
    });
    out
}

/// Installs the phone auto-exposure smoothing detours on the verified retail build.
///
/// # Safety
/// `base` maps the title image of `size` bytes before title threads start.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    if !enabled() || !BUILD.eq_ignore_ascii_case(blake3_hex) {
        return;
    }
    let regions = [
        (SET_RVA, 0x30, 0x2ed4_31b6_379c_cea2u64),
        (CLEAR_RVA, 0x2c, 0xac2b_57c5_5cde_c7c1u64),
        (0x5b7_d8f0, 7, 0x6479_7bed_5051_5227u64),
        (0x555_30a0, 0x1a5, 0x9e59_3af1_0098_09acu64),
    ];
    for (at, len, expected) in regions {
        // SAFETY: bounds checked against `size` inside mapped title image.
        if at + len > size || fnv64(unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) }) != expected {
            tracing::warn!(rva = format_args!("{at:#x}"), "phone exposure: code signature mismatch; leaving title behavior unchanged");
            return;
        }
    }
    BASE.store(base, Relaxed);
    let hooks: [(usize, &[u8], usize, &AtomicUsize); 2] = [
        (SET_RVA, &SET_HEAD, set_detour as *const () as usize, &ORIG_SET),
        (CLEAR_RVA, &CLEAR_HEAD, clear_detour as *const () as usize, &ORIG_CLEAR),
    ];
    for (at, head, hook, original) in hooks {
        // SAFETY: whole instructions with no RIP-relative operands, verified above, before title start.
        if let Err(error) = unsafe { larp_loader::detour(base + at, head, &[], hook, original) } {
            tracing::warn!(%error, "phone exposure: detour failed; leaving title behavior unchanged");
            return;
        }
    }
    tracing::info!("hook: phone exposure smoothing installed (no exposure step on phone open/close)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_prior_counter_only_when_phone_wrote_request() {
        let cases = [
            ("idle phone", true, 0, REQUEST, 0),
            ("pending cut", true, 2, REQUEST, 2),
            ("other modifier", false, 0, REQUEST, REQUEST),
            ("already decremented", true, 0, 2, 2),
        ];
        for (name, phone, before, after, want) in cases {
            let c = AtomicU32::new(before);
            keep_counter(&c, phone, || c.store(after, Relaxed));
            assert_eq!(c.load(Relaxed), want, "{name}");
        }
    }

    #[test]
    fn matches_only_recorded_phone_modifier_index() {
        assert!(is_phone(3553, 3553));
        assert!(!is_phone(63, 3553));
        assert!(!is_phone(-1, -1));
    }
}
