//! Script-thread tick detour on `PLAYER_PED_ID`.
//!
//! Game scripts run on RAGE job-system worker threads and call `PLAYER_PED_ID` every frame.
//! Detouring its entry lets us run [`crate::cheats::tick`] at ~33 Hz directly on a live game
//! script thread (never re-entrant, never during negative-argc ID probes, guarded by `catch_unwind`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
#[cfg(windows)]
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::native::NativeCtx;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TICKING: AtomicBool = AtomicBool::new(false);
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Minimum wall-clock ms between cheat engine ticks (~33 Hz).
const TICK_MS: u64 = 30;

/// `cmp dword [rcx+10h], 0`.
const CMP_ARGC: [u8; 4] = [0x83, 0x79, 0x10, 0x00];

pub fn stop(why: &str) {
    if !STOPPED.swap(true, Ordering::SeqCst) {
        tracing::warn!("cheats: script-thread tick stopped: {why}");
    }
}

pub fn is_stopped() -> bool {
    STOPPED.load(Ordering::Relaxed)
}

#[cfg(windows)]
unsafe extern "C" fn detour(ctx: *mut NativeCtx) {
    // SAFETY: title passes a valid `NativeCtx`; negative argc is an internal ID probe.
    let argc = unsafe { (*ctx).argc };
    if argc >= 0 && !STOPPED.load(Ordering::Relaxed) {
        // SAFETY: no arguments.
        let now = unsafe { GetTickCount64() };
        if now.wrapping_sub(LAST_TICK.load(Ordering::Relaxed)) >= TICK_MS
            && TICKING.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok()
        {
            LAST_TICK.store(now, Ordering::Relaxed);
            if catch_unwind(AssertUnwindSafe(|| crate::cheats::tick(now))).is_err() {
                stop("panic inside cheat tick");
            }
            TICKING.store(false, Ordering::Release);
        }
    }
    let orig = ORIGINAL.load(Ordering::Acquire);
    // SAFETY: executable trampoline built by `install` matching the native handler signature.
    let f: unsafe extern "C" fn(*mut NativeCtx) = unsafe { std::mem::transmute(orig) };
    unsafe { f(ctx) };
}

/// Checks for `cmp dword [rcx+10h], 0` + `js rel8/rel32` at the handler entry.
pub fn entry_shape(bytes: &[u8]) -> Option<(usize, i64)> {
    if bytes.len() < 10 || bytes[..4] != CMP_ARGC {
        return None;
    }
    match bytes[4] {
        0x78 => Some((6, 6 + bytes[5] as i8 as i64)),
        0x0F if bytes[5] == 0x88 => Some((10, 10 + i32::from_le_bytes(bytes[6..10].try_into().ok()?) as i64)),
        _ => None,
    }
}

/// Rebuilt trampoline for a compare-and-branch entry using absolute RIP-indirect jumps.
pub fn original_code(cold: u64, resume: u64) -> Vec<u8> {
    let mut code = Vec::with_capacity(34);
    code.extend_from_slice(&CMP_ARGC);
    code.extend_from_slice(&[0x79, 0x0E]); // jns over the 14-byte jump to cold
    code.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    code.extend_from_slice(&cold.to_le_bytes());
    code.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    code.extend_from_slice(&resume.to_le_bytes());
    code
}

/// Checks for register pushes + `sub rsp, imm8` preceding `cmp dword [rcx+10h], ...`.
pub fn prologue_len(bytes: &[u8]) -> Option<usize> {
    let mut at = 0;
    let mut sub = false;
    while at < bytes.len() && !sub {
        match bytes[at] {
            0x50..=0x57 => at += 1,
            0x41 if matches!(bytes.get(at + 1), Some(0x50..=0x57)) => at += 2,
            0x48 if bytes.get(at + 1..at + 3) == Some(&[0x83, 0xEC]) && at + 4 <= bytes.len() => {
                at += 4;
                sub = true;
            }
            _ => break,
        }
    }
    (at >= 5 && at <= 12 && bytes.get(at..at + 3) == Some(&CMP_ARGC[..3])).then_some(at)
}

/// Computes the relocated trampoline bytes for one of the three supported entry shapes:
/// compare+`js`, push/sub prologue before compare, or an existing `jmp rel32` mod hook.
pub fn moved_entry(entry: &[u8], target: u64) -> Option<(usize, Vec<u8>, &'static str)> {
    if let Some((len, cold)) = entry_shape(entry) {
        return Some((
            len,
            original_code(target.wrapping_add_signed(cold), target + len as u64),
            "compare and branch",
        ));
    }
    if let Some(len) = prologue_len(entry) {
        let mut code = entry[..len].to_vec();
        code.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
        code.extend_from_slice(&(target + len as u64).to_le_bytes());
        return Some((len, code, "prologue"));
    }
    if entry.len() >= 5 && entry[0] == 0xE9 {
        let to = target.wrapping_add_signed(5 + i32::from_le_bytes(entry[1..5].try_into().ok()?) as i64);
        let mut code = vec![0xFF, 0x25, 0, 0, 0, 0];
        code.extend_from_slice(&to.to_le_bytes());
        return Some((5, code, "chained hook"));
    }
    None
}

/// Installs the script-thread detour on `PLAYER_PED_ID` before title threads start.
#[cfg(windows)]
pub fn install(target: usize) -> Result<(), String> {
    // SAFETY: `target` is a verified `.text` native handler in the mapped title image.
    let entry: [u8; 16] = unsafe { std::ptr::read_unaligned(target as *const [u8; 16]) };
    let Some((len, code, shape)) = moved_entry(&entry, target as u64) else {
        return Err(format!("unrecognized PLAYER_PED_ID entry ({:02x?})", &entry[..10]));
    };
    tracing::info!(shape, "cheats: PLAYER_PED_ID entry shape verified");
    // SAFETY: private executable page for the trampoline, protected RX and icache-flushed.
    let copy = unsafe {
        let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if page.is_null() {
            return Err("VirtualAlloc failed for trampoline".into());
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
        let mut old = 0u32;
        if VirtualProtect(page, 0x1000, PAGE_EXECUTE_READ, &raw mut old) == 0 {
            return Err("VirtualProtect RX failed for trampoline".into());
        }
        FlushInstructionCache(GetCurrentProcess(), page, code.len());
        page as usize
    };
    ORIGINAL.store(copy, Ordering::Release);
    // SAFETY: `entry[..len]` covers complete instructions and no title threads are running yet.
    unsafe { larp_loader::replace(target, &entry[..len], detour as *const () as usize) }
        .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
pub fn install(_target: usize) -> Result<(), String> {
    Err("Windows only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trampoline_handles_all_three_entry_shapes() {
        // Short js
        assert_eq!(entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x78, 0x20, 0, 0, 0, 0]), Some((6, 0x26)));
        // Near js
        assert_eq!(
            entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x0F, 0x88, 0x00, 0x01, 0x00, 0x00]),
            Some((10, 0x10A))
        );
        // Push/sub prologue before compare
        let pro = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x83, 0x79, 0x10, 0x00, 0x78, 0x20, 0, 0, 0];
        let (len, code, shape) = moved_entry(&pro, 0x2000).unwrap();
        assert_eq!((len, shape), (7, "prologue"));
        assert_eq!(u64::from_le_bytes(code[13..21].try_into().unwrap()), 0x2007);
        // Chained jmp rel32
        let jmp = [0xE9, 0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0];
        let (len, code, shape) = moved_entry(&jmp, 0x1000).unwrap();
        assert_eq!((len, shape), (5, "chained hook"));
        assert_eq!(u64::from_le_bytes(code[6..14].try_into().unwrap()), 0x1105);
        // Unrecognized entry refused
        assert!(moved_entry(&[0x90; 16], 0x1000).is_none());
    }
}
