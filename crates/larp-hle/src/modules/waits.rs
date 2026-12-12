//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! The optional `LARP_WAIT_SPIN_US` setting (off by default) lets title-imported
//! non-alertable single-object waits poll briefly before blocking in the kernel,
//! reducing wake latency on short worker-job handoffs.
#![allow(non_snake_case)]

use std::hint::spin_loop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};

use crate::{HleModule, hle_export, runtime};

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image().and_then(|base| caller.checked_sub(base)).unwrap_or(0);
    let ms = caps().iter().find(|c| c.0 == place).map_or(ms, |c| ms.min(c.1));
    // SAFETY: plain wait.
    larp_gpu::framewaits::title_sleep(place, ms, || unsafe { windows_sys::Win32::System::Threading::Sleep(ms) });
}

/// Test switch `LARP_SLEEP_CAP=0x25a595c:0,0x1e951bb:1`: the most milliseconds
/// a `Sleep` from each listed place in the title waits, to find which of the
/// title's sleeps hold its frame back.
fn caps() -> &'static [(usize, u32)] {
    static CAPS: std::sync::OnceLock<Vec<(usize, u32)>> = std::sync::OnceLock::new();
    CAPS.get_or_init(|| {
        std::env::var("LARP_SLEEP_CAP")
            .unwrap_or_default()
            .split(',')
            .filter_map(|e| {
                let (at, ms) = e.trim().split_once(':')?;
                Some((usize::from_str_radix(at.trim().trim_start_matches("0x"), 16).ok()?, ms.trim().parse().ok()?))
            })
            .collect()
    })
}

/// Default spin window (50 us) when `LARP_WAIT_SPIN_US` is unset.
const DEFAULT_WAIT_SPIN_US: u32 = 50;

/// Maximum spin window accepted from `LARP_WAIT_SPIN_US`. Longer windows
/// show diminishing returns and can steal CPU time from worker threads.
const MAX_WAIT_SPIN_US: u32 = 200;

/// Poll cadence while a title wait is in its short spin window.
const WAIT_POLL_INTERVAL: Duration = Duration::from_micros(1);

/// Parses `LARP_WAIT_SPIN_US`. Defaults to [`DEFAULT_WAIT_SPIN_US`] (50 us);
/// set `0`/`off` to disable. Malformed values fall back to 0.
fn parse_wait_spin_us(raw: Option<&str>) -> u32 {
    let Some(raw) = raw else {
        return DEFAULT_WAIT_SPIN_US;
    };
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("false") {
        return 0;
    }
    trimmed
        .parse::<u32>()
        .unwrap_or(0)
        .min(MAX_WAIT_SPIN_US)
}

/// Reads the spin window once before title imports are resolved.
fn wait_spin_us() -> u32 {
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let raw = std::env::var("LARP_WAIT_SPIN_US").ok();
        let trimmed = raw.as_deref().map(str::trim);
        let requested = trimmed.and_then(|value| value.parse::<u32>().ok());
        let spin_us = parse_wait_spin_us(raw.as_deref());
        if let Some(requested) = requested {
            if requested > MAX_WAIT_SPIN_US {
                tracing::warn!(
                    requested_us = requested,
                    max_us = MAX_WAIT_SPIN_US,
                    "LARP_WAIT_SPIN_US was clamped"
                );
            }
        } else if let Some(value) = trimmed
            && !value.eq_ignore_ascii_case("off")
            && !value.eq_ignore_ascii_case("false")
        {
            tracing::warn!("invalid LARP_WAIT_SPIN_US; wait polling remains disabled");
        }
        if spin_us != 0 {
            tracing::info!(
                spin_us,
                "title wait polling enabled (LARP_WAIT_SPIN_US; 0 disables)"
            );
        } else {
            tracing::info!("title wait polling disabled (LARP_WAIT_SPIN_US=0)");
        }
        spin_us
    })
}

/// Polls a waitable object briefly before falling back to the blocking wait.
/// A zero-timeout poll acquires/auto-resets the object when signaled, so any
/// non-`WAIT_TIMEOUT` result belongs to the caller and is returned at once.
#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, mut wait: impl FnMut(u32) -> u32) -> u32 {
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }
    let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
    let mut first_poll = true;
    loop {
        if !first_poll && Instant::now() >= deadline {
            break;
        }
        first_poll = false;
        let result = wait(0);
        if result != WAIT_TIMEOUT {
            return result;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let next_poll = now + WAIT_POLL_INTERVAL;
        while {
            let now = Instant::now();
            now < next_poll && now < deadline
        } {
            spin_loop();
        }
    }
    wait(timeout_ms)
}

/// Alertable waits bypass spin polling so APC delivery stays with the host API.
#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }
    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

/// Title `WaitForSingleObject` with opt-in spin polling before blocking.
extern "system" fn WaitForSingleObject(handle: HANDLE, timeout_ms: u32) -> u32 {
    wait_with_spin(timeout_ms, wait_spin_us(), |timeout| {
        // SAFETY: forwards the title's handle and timeout to the host API.
        unsafe { host_wait_for_single_object(handle, timeout) }
    })
}

/// Title `WaitForSingleObjectEx`; alertable waits are never spin-polled.
extern "system" fn WaitForSingleObjectEx(handle: HANDLE, timeout_ms: u32, alertable: i32) -> u32 {
    wait_ex_with_spin(timeout_ms, wait_spin_us(), alertable, |timeout, alertable| {
        // SAFETY: forwards the title's handle, timeout, and alertable flag.
        unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) }
    })
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![hle_export!(Sleep)];
    // Export wait hooks only when explicitly enabled so the default path
    // adds zero per-wait overhead.
    if wait_spin_us() != 0 {
        exports.push(hle_export!(WaitForSingleObject));
        exports.push(hle_export!(WaitForSingleObjectEx));
    }
    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

    #[test]
    fn spin_setting_defaults_to_50_and_is_bounded() {
        assert_eq!(parse_wait_spin_us(None), DEFAULT_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("0")), 0);
        assert_eq!(parse_wait_spin_us(Some("off")), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 ")), 50);
        assert_eq!(parse_wait_spin_us(Some("200")), 200);
        assert_eq!(parse_wait_spin_us(Some("201")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("bad")), 0);
    }

    #[test]
    fn signaled_poll_returns_immediately() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });
        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn alertable_waits_bypass_spin() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });
        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_consumed_once() {
        // SAFETY: local auto-reset event created and closed within this test.
        unsafe {
            let ev = CreateEventW(std::ptr::null(), 0, 1, std::ptr::null());
            assert!(!ev.is_null());
            let r1 = wait_with_spin(100, 50, |t| host_wait_for_single_object(ev, t));
            assert_eq!(r1, WAIT_OBJECT_0);
            let r2 = host_wait_for_single_object(ev, 0);
            assert_eq!(r2, WAIT_TIMEOUT);
            let _ = SetEvent(ev);
            let _ = CloseHandle(ev);
        }
    }
}
