//! Surgical native Rust recompilation hooks (prologue-verified before patching).
//!
//! Currently hosts [`occlusion`] (`CPreScanGraph` AVX-512 with AVX2+FMA fallback,
//! ON by default; set `LARP_OCCLUSION_AVX512=0` or `LARP_RECOMP=0` to disable).

#[allow(clippy::too_many_arguments, clippy::manual_is_multiple_of)]
pub mod occlusion;

/// Result of attempting to detour one title function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecompStatus {
    /// Prologue matched and tail-jump detour installed.
    Done,
    /// The title's bytes at the target offset did not match (another build).
    Differs,
    /// Outside the image, out of reach, or Windows refused protection change.
    Failed(&'static str),
}

/// Target title function to replace with a native Rust implementation.
#[cfg(windows)]
pub struct FunctionTarget {
    pub name: &'static str,
    pub offset: usize,
    pub prologue: &'static [u8],
    pub replacement: usize,
}

#[cfg(windows)]
const STUBS_LEN: usize = 64 * 1024;

/// Builds a 14-byte zero-clobber indirect absolute tail jump:
/// `jmp qword ptr [rip + 0]` followed by the 64-bit destination address.
#[cfg(windows)]
fn tail_jump_stub(target: usize) -> [u8; 14] {
    let mut out = [0u8; 14];
    out[..6].copy_from_slice(&[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
    out[6..14].copy_from_slice(&(target as u64).to_le_bytes());
    out
}

#[cfg(windows)]
fn encode_jmp_rel32(from: usize, to: usize) -> Option<[u8; 5]> {
    let rel = (to as i128) - (from as i128 + 5);
    let disp = i32::try_from(rel).ok()?;
    let mut out = [0xe9u8; 5];
    out[1..5].copy_from_slice(&disp.to_le_bytes());
    Some(out)
}

#[cfg(windows)]
fn near_exec(near_addr: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    let step = 64 * 1024usize;
    let base_aligned = near_addr & !(step - 1);
    for i in 1..16_384usize {
        let delta = i * step;
        for candidate in [
            base_aligned.wrapping_add(delta),
            base_aligned.wrapping_sub(delta),
        ] {
            if candidate < 0x1_0000 {
                continue;
            }
            if encode_jmp_rel32(near_addr, candidate).is_none() {
                continue;
            }
            // SAFETY: requesting fresh anonymous RWX stub memory near the title image.
            let p = unsafe {
                VirtualAlloc(
                    candidate as *const _,
                    STUBS_LEN,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            };
            if !p.is_null() {
                return Some(p as usize);
            }
        }
    }
    None
}

#[cfg(windows)]
unsafe fn write_code_bytes(at: usize, bytes: &[u8]) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old: u32 = 0;
    // SAFETY: caller guarantees `[at, at + bytes.len())` is mapped title code and no thread executes it yet.
    if unsafe { VirtualProtect(at as *const _, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err("VirtualProtect failed");
    }
    // SAFETY: page is now writable and owned before title threads start.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        let _ = FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len());
        let _ = VirtualProtect(at as *const _, bytes.len(), old, &mut old);
    }
    Ok(())
}

/// Pool of executable stub memory within ±2 GiB of the title image.
#[cfg(windows)]
pub(crate) struct DetourPool {
    base: usize,
    used: usize,
}

#[cfg(windows)]
impl DetourPool {
    pub(crate) fn new(near_addr: usize) -> Option<Self> {
        Some(Self {
            base: near_exec(near_addr)?,
            used: 0,
        })
    }

    pub(crate) fn emit_tail_jump(&mut self, replacement: usize) -> Option<usize> {
        let stub = tail_jump_stub(replacement);
        let align_len = stub.len().next_multiple_of(16);
        if self.used + align_len > STUBS_LEN {
            return None;
        }
        let addr = self.base + self.used;
        // SAFETY: `self.base` is RWX memory of length `STUBS_LEN`, exclusively owned here.
        unsafe {
            std::ptr::copy_nonoverlapping(stub.as_ptr(), addr as *mut u8, stub.len());
        }
        self.used += align_len;
        Some(addr)
    }
}

#[cfg(windows)]
pub(crate) unsafe fn install_detour(
    base: usize,
    size: usize,
    pool: &mut DetourPool,
    target: &FunctionTarget,
) -> RecompStatus {
    if target.prologue.len() < 5 {
        return RecompStatus::Failed("prologue signature shorter than 5-byte jump");
    }
    if target
        .offset
        .checked_add(target.prologue.len())
        .is_none_or(|end| end > size)
    {
        return RecompStatus::Failed("target prologue extends past mapped image");
    }
    // SAFETY: range verified inside `[base, base + size)`.
    let live = unsafe {
        std::slice::from_raw_parts((base + target.offset) as *const u8, target.prologue.len())
    };
    if live != target.prologue {
        return RecompStatus::Differs;
    }
    let at = base + target.offset;
    let Some(stub_addr) = pool.emit_tail_jump(target.replacement) else {
        return RecompStatus::Failed("no room in detour pool");
    };
    let Some(jump) = encode_jmp_rel32(at, stub_addr) else {
        return RecompStatus::Failed("detour stub out of rel32 reach");
    };
    match unsafe { write_code_bytes(at, &jump) } {
        Ok(()) => RecompStatus::Done,
        Err(why) => RecompStatus::Failed(why),
    }
}

fn env_disabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Applies the AVX-512 / AVX2+FMA `CPreScanGraph` software occlusion hooks
/// unless disabled by `LARP_OCCLUSION_AVX512=0`, `LARP_RECOMP_OCCLUSION=0`, or `LARP_RECOMP=0`.
///
/// # Safety
/// Must be called once on the mapped title image before any title thread executes.
#[cfg(windows)]
pub unsafe fn apply_occlusion(base: usize, size: usize) -> (usize, &'static str) {
    if env_disabled("LARP_RECOMP")
        || env_disabled("LARP_RECOMP_OCCLUSION")
        || env_disabled("LARP_OCCLUSION_AVX512")
    {
        tracing::info!("surgical recomp [occlusion]: disabled by environment");
        return (0, "disabled");
    }
    let Some(mut pool) = DetourPool::new(base) else {
        tracing::warn!("surgical recomp [occlusion]: failed to allocate nearby detour stub pool");
        return (0, "no_pool");
    };
    // SAFETY: caller guarantees mapped image before title execution.
    unsafe { occlusion::apply(base, size, &mut pool) }
}
