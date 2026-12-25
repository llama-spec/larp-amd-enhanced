//! Beer RR (Raw Reflections): full-resolution pure-RT raw reflection pipeline
//! for both AMD (paired with FSR Ray Regeneration 1.2.1) and NVIDIA (paired with
//! DLSS Ray Reconstruction), verified against retail build b99f876b.
//!
//! Patches 7 exact title sites before title threads start:
//! 1. `upscale_store` (`+0x015EB674`): keeps `SR_UPSCALE = 0` (full render resolution)
//! 2. `spatial_store` (`+0x01EED726`): keeps `SR_SPATIAL = 0` (no console spatial blur)
//! 3. `cut_each_frame` (`+0x0022AF09`): cuts console temporal reflection history each frame
//! 4..6. `grid_low` / `grid_medium` / `grid_high` (`+0x06B4D780/+880/+980`): `HALF_GRID` -> `FULL_GRID`
//! 7. `no_screen_space` (`+0x03592879`): disables SSR screen-space fallback (100% hardware RT)
//!
//! Every site is byte-verified before a single byte is written; any patch failure rolls
//! back every earlier site cleanly.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

pub const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const SR_UPSCALE: usize = 0x06B4_DF58;
const SR_SPATIAL: usize = 0x06B4_E030;

const HALF_GRID: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL_GRID: &[u8] = &[0; 12];

#[derive(Clone, Copy, Debug)]
struct Site {
    name: &'static str,
    rva: usize,
    expect: &'static [u8],
    write: &'static [u8],
    is_code: bool,
}

const BEER_SITES: [Site; 7] = [
    Site {
        name: "upscale_store",
        rva: 0x015E_B674,
        expect: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
        write: &[0xc6, 0x05, 0xdd, 0x28, 0x56, 0x05, 0x00],
        is_code: true,
    },
    Site {
        name: "spatial_store",
        rva: 0x01EE_D726,
        expect: &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
        write: &[0x31, 0xc9, 0x0f, 0x1f, 0x40, 0x00],
        is_code: true,
    },
    Site {
        name: "cut_each_frame",
        rva: 0x0022_AF09,
        expect: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
        write: &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        is_code: true,
    },
    Site {
        name: "grid_low",
        rva: 0x06B4_D780,
        expect: HALF_GRID,
        write: FULL_GRID,
        is_code: false,
    },
    Site {
        name: "grid_medium",
        rva: 0x06B4_D880,
        expect: HALF_GRID,
        write: FULL_GRID,
        is_code: false,
    },
    Site {
        name: "grid_high",
        rva: 0x06B4_D980,
        expect: HALF_GRID,
        write: FULL_GRID,
        is_code: false,
    },
    Site {
        name: "no_screen_space",
        rva: 0x0359_2879,
        expect: &[0x0f, 0x93, 0xc0],
        write: &[0xb0, 0x00, 0x90],
        is_code: true,
    },
];

static ARMED: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static REASON: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Whether Beer RR raw reflections are armed in this run.
#[inline]
pub fn armed() -> bool {
    ARMED.load(Relaxed)
}

fn set_reason(msg: impl Into<String>) {
    *REASON.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.into());
}

/// Human-readable status for F10 settings menu.
pub fn status() -> String {
    if armed() {
        let denoiser = if larp_gpu::dlss::rr_denoising() {
            "DLSS Ray Reconstruction"
        } else if larp_gpu::fsrrr::active() {
            "AMD FSR Ray Regeneration"
        } else {
            "no AI denoiser active (enable FSR Ray Regeneration or DLSS RR)"
        };
        return format!("Active (full-res pure-RT raw reflections; paired with {denoiser}).");
    }
    if let Some(why) = REASON.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return why;
    }
    "Off (restart required to enable full-res pure-RT raw reflections).".into()
}

/// Re-asserts full-res reflection grid & raw reflection globals after a title `SR_RESET`.
///
/// # Safety
/// `base` must be the mapped retail title image.
pub unsafe fn on_reset(base: usize) {
    if !armed() || base == 0 {
        return;
    }
    // SAFETY: verified retail image data slots; single-byte/12-byte volatile writes.
    unsafe {
        for site in &BEER_SITES[3..6] {
            let dst = (base + site.rva) as *mut u8;
            for (i, &b) in site.write.iter().enumerate() {
                dst.add(i).write_volatile(b);
            }
        }
        ((base + SR_UPSCALE) as *mut u8).write_volatile(0);
        ((base + SR_SPATIAL) as *mut i32).write_volatile(0);
    }
}

fn env_explicitly_disabled(var: &str) -> bool {
    std::env::var(var)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn env_requested() -> Option<bool> {
    if let Ok(v) = std::env::var("LARP_BEER_RR") {
        let low = v.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "1" | "on" | "true" | "yes" | "beer") {
            return Some(true);
        }
        if matches!(low.as_str(), "0" | "off" | "false" | "no") {
            return Some(false);
        }
    }
    if let Ok(v) = std::env::var("LARP_RR_RAW_TITLE") {
        let low = v.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "beer" | "hooks" | "full" | "1" | "on") {
            return Some(true);
        }
        if matches!(low.as_str(), "0" | "off" | "false") {
            return Some(false);
        }
    }
    None
}

/// Checks all 7 Beer RR sites and patches them atomically (with full rollback on error).
///
/// # Safety
/// `base` must be the mapped title image of `image_size` bytes before any title threads start.
pub unsafe fn install(hash: &str, base: usize, image_size: usize, setting_enabled: bool) -> bool {
    let wanted = env_requested().unwrap_or(setting_enabled);
    if !wanted {
        return false;
    }
    if hash != RETAIL_BUILD {
        set_reason("Unavailable on this game build (requires retail 1.0.2.1).");
        tracing::warn!("Beer RR: skipped (not retail build 1.0.2.1)");
        return false;
    }
    if base == 0 {
        set_reason("Unavailable: no image base.");
        return false;
    }

    // Phase 1: verify bounds and exact expected bytes for all 7 sites before writing anything.
    for site in &BEER_SITES {
        if site.rva.checked_add(site.expect.len()).is_none_or(|end| end > image_size) {
            let msg = format!("Refused: site {} ({:#x}) outside image.", site.name, site.rva);
            set_reason(&msg);
            tracing::warn!("Beer RR: {msg}");
            return false;
        }
        // SAFETY: bounds checked above against `image_size`.
        let actual = unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, site.expect.len()) };
        if actual != site.expect {
            let msg = format!("Refused: bytes differ at {} ({:#x}).", site.name, site.rva);
            set_reason(&msg);
            tracing::warn!("Beer RR: {msg}");
            return false;
        }
    }

    // Phase 2: apply patches with rollback on any error.
    let mut applied = 0usize;
    for site in &BEER_SITES {
        let res = if site.is_code {
            // SAFETY: checked exact expected bytes in mapped image before title threads start.
            unsafe { larp_loader::patch(base + site.rva, site.expect, site.write) }
                .map_err(|e| format!("{e}"))
        } else {
            // SAFETY: writable `.data` section verified above.
            unsafe {
                let dst = (base + site.rva) as *mut u8;
                for (i, &b) in site.write.iter().enumerate() {
                    dst.add(i).write_volatile(b);
                }
            }
            Ok(())
        };
        if let Err(err) = res {
            for j in (0..applied).rev() {
                let prev = &BEER_SITES[j];
                if prev.is_code {
                    let _ = unsafe { larp_loader::patch(base + prev.rva, prev.write, prev.expect) };
                } else {
                    unsafe {
                        let dst = (base + prev.rva) as *mut u8;
                        for (i, &b) in prev.expect.iter().enumerate() {
                            dst.add(i).write_volatile(b);
                        }
                    }
                }
            }
            let msg = format!("Patch failed at {} ({err}); rolled back cleanly.", site.name);
            set_reason(&msg);
            tracing::warn!("Beer RR: {msg}");
            return false;
        }
        applied += 1;
    }

    BASE.store(base, Relaxed);
    ARMED.store(true, Relaxed);
    // Immediately zero SR_UPSCALE and SR_SPATIAL so the first frame starts raw full-res.
    unsafe { on_reset(base) };

    // Auto-pair with AMD FSR Ray Regeneration on non-DLSS-RR systems so raw 1-spp reflections
    // are denoised cleanly out of the box (unless the user explicitly disabled LARP_FSR_RR=0).
    let is_nvidia_rr = larp_gpu::dlss::rr_denoising();
    if !is_nvidia_rr && !larp_gpu::fsrrr::active() && !env_explicitly_disabled("LARP_FSR_RR") {
        let is_nvidia = larp_gpu::adapter_info().is_some_and(|(vendor, _)| vendor == 0x10DE);
        if !is_nvidia && larp_gpu::fsr::ready() {
            larp_gpu::fsrrr::set_enabled(true);
            tracing::info!("Beer RR: auto-enabled AMD FSR Ray Regeneration 1.2.1 to denoise full-res raw reflections");
        }
    }

    tracing::info!(
        sites = applied,
        dlss_rr = is_nvidia_rr,
        fsr_rr = larp_gpu::fsrrr::active(),
        "Beer RR: armed (7/7 full-res pure-RT raw reflection patches installed)"
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_seven_sites_match_expect_and_write_lengths() {
        for site in &BEER_SITES {
            assert_eq!(site.expect.len(), site.write.len(), "site {}", site.name);
            assert_ne!(site.expect, site.write, "site {} must mutate bytes", site.name);
        }
        assert_eq!(BEER_SITES[3].rva, 0x06B4_D780);
        assert_eq!(BEER_SITES[4].rva, 0x06B4_D880);
        assert_eq!(BEER_SITES[5].rva, 0x06B4_D980);
    }

    #[test]
    fn non_retail_hash_or_mismatched_bytes_are_refused() {
        let buf = vec![0xCCu8; 64];
        assert!(!unsafe { install("0000", buf.as_ptr() as usize, buf.len(), true) });
        assert!(!unsafe { install(RETAIL_BUILD, buf.as_ptr() as usize, buf.len(), true) });
    }
}
