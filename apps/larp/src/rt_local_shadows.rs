//! Title hooks for RT local shadow linear unpack & secondary (hair / non-BVH)
//! shadow composite, ported from PengVIn (`rt_local_shadows.rs`).
//!
//! Hooks `CShadowMask_Denoise` epilogue (`title+0x142bf50`) to record
//! `larp_gpu::rt_shadow_unpack::record_for_hook`, and hooks
//! `CShadowMask_BindGlobalResources` (`title+0x50d09ad`) to bind the unpacked
//! `TraceResolveFormat3ETarget` to `t232` (and the composited tile map to
//! `t231` when secondary hair/non-BVH shadows ran).
//!
//! Zero overhead when RT local shadows are off (`g_CRtShadows_Enabled == 0`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use larp_gpu::rt_shadow_unpack::{Ask, Recorded, Secondary};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

struct Site {
    at: usize,
    what: &'static str,
    bytes: &'static [u8],
}

const DENOISE_END: Site = Site {
    at: 0x142_bef3,
    what: "CShadowMask_Denoise's last transition and epilogue",
    bytes: &[
        0x8b, 0x05, 0x3f, 0x63, 0x91, 0x07, 0x48, 0x8d, 0x0d, 0x90, 0x61, 0x91, 0x07, 0x48, 0x8d, 0x04, 0xc1, 0xeb,
        0x07, 0x48, 0x8d, 0x05, 0xe3, 0x60, 0x91, 0x07, 0x48, 0x8b, 0x00, 0x4c, 0x8b, 0x40, 0x08, 0x41, 0x0f, 0xb7,
        0x48, 0x12, 0xff, 0xc9, 0x66, 0x3b, 0x0d, 0x96, 0x7b, 0x51, 0x09, 0x73, 0x2c, 0x0f, 0xb7, 0x48, 0x1c, 0x4c,
        0x8d, 0x4c, 0x24, 0x30, 0x31, 0xd2, 0x66, 0x41, 0x89, 0x49, 0x04, 0x48, 0x89, 0xf1, 0x8b, 0x40, 0x18, 0x41,
        0x89, 0x01, 0xc6, 0x86, 0xa4, 0x21, 0x01, 0x00, 0x01, 0x66, 0xc7, 0x44, 0x24, 0x20, 0x03, 0x01, 0xe8, 0xb0,
        0x0e, 0x99, 0x03, 0x90, 0x48, 0x83, 0xc4, 0x78, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e,
        0x41, 0x5f, 0xc3,
    ],
};
const EPILOGUE_AT: usize = 0x142_bf50;
const EPILOGUE: [u8; 18] = [
    0x90, 0x48, 0x83, 0xc4, 0x78, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41, 0x5f, 0xc3,
];

// Split around `0x50d09a4..0x50d09ad` (`mov rdx, gs:[0x58]`), which `larp-loader::tls::redirect`
// rewrites to `call thunks[rdx]; nop4` before title hooks install.
const BIND_BEFORE_TLS: Site = Site {
    at: 0x50d_096d,
    what: "CShadowMask_BindGlobalResources' setup before TLS load",
    bytes: &[
        0x8b, 0x05, 0xc5, 0x18, 0xc7, 0x03, 0x83, 0x3d, 0x26, 0x19, 0xc7, 0x03, 0x00, 0x89, 0xcb, 0x48, 0x8d, 0x0d,
        0x2d, 0x17, 0xc7, 0x03, 0x4c, 0x8d, 0x05, 0x96, 0x17, 0xc7, 0x03, 0x48, 0x8d, 0x15, 0xff, 0x16, 0xc7, 0x03,
        0x49, 0x8b, 0x3c, 0xc0, 0x4c, 0x8b, 0x3c, 0xc1, 0x48, 0x8d, 0x04, 0xc2, 0x4c, 0x8d, 0x05, 0x4c, 0x16, 0xc7,
        0x03,
    ],
};
const PICK_AT: usize = 0x50d_09ad;
const PICK: [u8; 17] = [
    0x4c, 0x0f, 0x45, 0xc0, 0x8b, 0x05, 0x75, 0x81, 0xd3, 0x01, 0x4d, 0x8b, 0x30, 0x48, 0x8b, 0x04, 0xc2,
];
const BIND_PICK: Site = Site {
    at: PICK_AT,
    what: "CShadowMask_BindGlobalResources' pick of t232",
    bytes: &PICK,
};

const BIND_SECONDARY: Site = Site {
    at: 0x50d_0b18,
    what: "CShadowMask_BindGlobalResources' secondary shadow pass binds",
    bytes: &[
        0x80, 0x3d, 0x0a, 0x91, 0xc8, 0x03, 0x01, 0x75, 0x09, 0xf6, 0x05, 0xb8, 0x9f, 0xca, 0x03, 0x01, 0x75, 0x69,
        0x84, 0xdb, 0x75, 0x49, 0xe8, 0x2d, 0x01, 0x00, 0x00, 0x0f, 0xb7, 0x15, 0xb8, 0x12, 0xc7, 0x03, 0x48, 0x85,
        0xd2, 0x74, 0x38, 0x89, 0xd7, 0xc1, 0xef, 0x02, 0x48, 0x39, 0x44, 0xfe, 0x40, 0x74, 0x2c, 0x48, 0x89, 0x44,
        0xfe, 0x40, 0x89, 0xd0, 0xb9, 0x01, 0x00, 0x00, 0x00, 0x45, 0x31, 0xc0, 0x24, 0x03, 0xc4, 0xe2, 0xf9, 0xf7,
        0xc1, 0x48, 0x89, 0xf1, 0x48, 0x09, 0x46, 0x20, 0xe8, 0x43, 0xd1, 0xcc, 0xff, 0x66, 0xc7, 0x84, 0x7e, 0x00,
        0x62, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5e, 0x41, 0x5f,
        0xe9, 0xc7, 0x00, 0x00, 0x00, 0xe8, 0x06, 0xae, 0x50, 0x00, 0xe9, 0x38, 0xfe, 0xff, 0xff, 0x0f, 0xb7, 0x15,
        0x8c, 0x12, 0xc7, 0x03, 0x48, 0x85, 0xd2, 0x74, 0x47, 0x48, 0x8b, 0x05, 0x2a, 0x15, 0xc7, 0x03, 0x89, 0xd7,
        0xc1, 0xef, 0x02, 0x48, 0x8b, 0x40, 0x08, 0x48, 0x8b, 0x40, 0x28, 0x48, 0x39, 0x44, 0xfe, 0x40, 0x74, 0x2c,
        0x48, 0x89, 0x44, 0xfe, 0x40, 0x89, 0xd0, 0xb9, 0x01, 0x00, 0x00, 0x00, 0x45, 0x31, 0xc0, 0x24, 0x03, 0xc4,
        0xe2, 0xf9, 0xf7, 0xc1, 0x48, 0x89, 0xf1, 0x48, 0x09, 0x46, 0x20, 0xe8, 0xd4, 0xd0, 0xcc, 0xff, 0x66, 0xc7,
        0x84, 0x7e, 0x00, 0x62, 0x00, 0x00, 0x00, 0x00, 0x0f, 0xb7, 0x15, 0x3b, 0x12, 0xc7, 0x03, 0x48, 0x85, 0xd2,
        0x0f, 0x84, 0x34, 0xff, 0xff, 0xff, 0x48, 0x8b, 0x05, 0x83, 0x14, 0xc7, 0x03,
    ],
};

const ENABLED_WRITE: Site = Site {
    at: 0x5b2_8134,
    what: "g_CRtShadows_Enabled write",
    bytes: &[0x88, 0x0d, 0xef, 0x1a, 0x23, 0x03],
};
const PAIRING_READ: Site = Site {
    at: 0x142_b8d6,
    what: "g_CShadowMask_TracePairingEnabled read",
    bytes: &[0x0f, 0xb6, 0x05, 0x2b, 0x79, 0x72, 0x05],
};
const OPEN_LIST: Site = Site {
    at: 0x003_2147,
    what: "gfx context open list read",
    bytes: &[
        0x48, 0x8b, 0xb9, 0xc8, 0x27, 0x01, 0x00, 0x48, 0x89, 0xd3, 0x48, 0x89, 0xce, 0x4c, 0x8d, 0xb1, 0x80, 0x27,
        0x01, 0x00, 0x48, 0x85, 0xff, 0x75, 0x0f, 0x4c, 0x89, 0xf1, 0xe8, 0xc8, 0x62, 0x15, 0x00, 0x48, 0x8b, 0xbe,
        0xc8, 0x27, 0x01, 0x00,
    ],
};

const RT_SHADOWS_ENABLED: usize = 0x8d5_9c29;
const TRACE_PAIRING: usize = 0x6b5_3208;
const TARGET_INDEX: usize = 0x8d4_2238;
const BANKED: usize = 0x8d4_2090;
const TRACE_RESOLVE: usize = 0x8d4_1ff0;
const CRT_TLS_INDEX: usize = 0x6e0_8b2c;
const CONTEXT_LIST: usize = 0x127c8;
const SECONDARY_PASS: usize = 0x8d7_aae0;
const BANKED_FORMAT2A: usize = 0x8d4_20b0;
const DENOISE_FORMAT2A: usize = 0x8d4_20d0;
const RT_RESOLVE: usize = 0x8d4_2080;

static BASE: AtomicUsize = AtomicUsize::new(0);
static UNPACKED: AtomicU8 = AtomicU8::new(0);
static COMPOSITED: AtomicU8 = AtomicU8::new(0);
static SEEN_UNPACK: OnceLock<()> = OnceLock::new();
static SEEN_COMPOSITE: OnceLock<()> = OnceLock::new();

/// `grcRenderTarget*` -> `ID3D12Resource*` (`target+8` texture, `texture+0x20` resource).
unsafe fn resource(target: usize) -> usize {
    if target == 0 {
        return 0;
    }
    unsafe {
        let texture = *((target + 8) as *const usize);
        if texture == 0 { 0 } else { *((texture + 0x20) as *const usize) }
    }
}

extern "win64" fn denoised(context: usize) {
    let base = BASE.load(Ordering::Acquire);
    let recorded = unsafe {
        let list = *((context + CONTEXT_LIST) as *const usize);
        let index = *((base + TARGET_INDEX) as *const u32) as usize;
        if list == 0 || index >= 2 {
            Recorded::Nothing
        } else {
            let packed = resource(*((base + BANKED + index * 8) as *const usize));
            let target = resource(*((base + TRACE_RESOLVE) as *const usize));
            let secondary = (*((base + SECONDARY_PASS) as *const u8) & 1 != 0)
                .then(|| Secondary {
                    primary_map: resource(*((base + BANKED_FORMAT2A + index * 8) as *const usize)),
                    secondary_map: resource(*((base + DENOISE_FORMAT2A) as *const usize)),
                    secondary_atlas: resource(*((base + RT_RESOLVE) as *const usize)),
                })
                .filter(|s| s.primary_map != 0 && s.secondary_map != 0 && s.secondary_atlas != 0);
            if packed == 0 || target == 0 {
                Recorded::Nothing
            } else {
                larp_gpu::rt_shadow_unpack::record_for_hook(&Ask {
                    list,
                    packed,
                    target,
                    secondary,
                })
            }
        }
    };
    UNPACKED.store(u8::from(recorded != Recorded::Nothing), Ordering::Release);
    COMPOSITED.store(u8::from(recorded == Recorded::Composited), Ordering::Release);
    match recorded {
        Recorded::Unpacked if SEEN_UNPACK.set(()).is_ok() => {
            tracing::info!("RT local shadows: first atlas unpacked to linear; t232 bound to TraceResolve");
        }
        Recorded::Composited if SEEN_COMPOSITE.set(()).is_ok() => {
            tracing::info!("RT local shadows: first secondary hair/non-BVH composite recorded; t231/t232 active");
        }
        _ => {}
    }
}

#[derive(Default)]
struct Code {
    bytes: Vec<u8>,
    jumps: Vec<(usize, &'static str)>,
    labels: Vec<(usize, &'static str)>,
}

impl Code {
    fn put(&mut self, bytes: &[u8]) -> &mut Self {
        self.bytes.extend_from_slice(bytes);
        self
    }
    fn mov_rax(&mut self, value: u64) -> &mut Self {
        self.put(&[0x48, 0xb8]).put(&value.to_le_bytes())
    }
    fn cmp_rax_byte_zero(&mut self) -> &mut Self {
        self.put(&[0x80, 0x38, 0x00])
    }
    fn jump(&mut self, opcode: u8, to: &'static str) -> &mut Self {
        self.put(&[opcode, 0]);
        self.jumps.push((self.bytes.len() - 1, to));
        self
    }
    fn label(&mut self, name: &'static str) -> &mut Self {
        self.labels.push((self.bytes.len(), name));
        self
    }
    fn finish(mut self) -> Vec<u8> {
        for &(at, to) in &self.jumps {
            let (target, _) = *self.labels.iter().find(|(_, n)| *n == to).expect("defined label");
            self.bytes[at] = i8::try_from(target as isize - (at as isize + 1)).expect("short rel8 jump") as u8;
        }
        self.bytes
    }
}

const JE: u8 = 0x74;
const JNE: u8 = 0x75;

fn bind_stub(
    enabled: u64,
    pairing: u64,
    unpacked: u64,
    composited: u64,
    denoise_format2a: u64,
    tls_index: u64,
) -> Vec<u8> {
    let mut c = Code::default();
    c.put(&[0x4d, 0x89, 0xc6]) // mov r14, r8 (&TraceResolve)
        .put(&[0x4c, 0x0f, 0x45, 0xc0]) // cmovne r8, rax
        .mov_rax(enabled)
        .cmp_rax_byte_zero()
        .jump(JE, "load")
        .mov_rax(pairing)
        .cmp_rax_byte_zero()
        .jump(JNE, "load")
        .mov_rax(unpacked)
        .cmp_rax_byte_zero()
        .jump(JE, "load")
        .put(&[0x4d, 0x89, 0xf0]) // mov r8, r14
        .mov_rax(composited)
        .cmp_rax_byte_zero()
        .jump(JE, "load")
        .mov_rax(denoise_format2a)
        .put(&[0x48, 0x8b, 0x00]) // mov rax, [rax]
        .put(&[0x48, 0x85, 0xc0]) // test rax, rax
        .jump(JE, "load")
        .put(&[0x49, 0x89, 0xc7]) // mov r15, rax
        .label("load")
        .mov_rax(tls_index)
        .put(&[0x8b, 0x00]) // mov eax, [rax]
        .put(&[0x4d, 0x8b, 0x30]) // mov r14, [r8]
        .put(&[0x48, 0x8b, 0x04, 0xc2]) // mov rax, [rdx + rax*8]
        .put(&[0xc3]);
    c.finish()
}

fn epilogue_stub(secondary: u64, enabled: u64, pairing: u64, hook: u64) -> Vec<u8> {
    let mut c = Code::default();
    c.put(&[0x50]) // push rax
        .mov_rax(secondary)
        .put(&[0x0f, 0xb6, 0x00]) // movzx eax, byte [rax]
        .put(&[0x83, 0xe0, 0x01]) // and eax, 1
        .put(&[0x40, 0x38, 0xe8]) // cmp al, bpl
        .jump(JNE, "restore")
        .mov_rax(enabled)
        .cmp_rax_byte_zero()
        .jump(JE, "restore")
        .mov_rax(pairing)
        .cmp_rax_byte_zero()
        .jump(JNE, "restore")
        .put(&[0x48, 0x89, 0xf1]) // mov rcx, rsi
        .put(&[0x48, 0x83, 0xec, 0x28]) // sub rsp, 0x28
        .mov_rax(hook)
        .put(&[0xff, 0xd0]) // call rax
        .put(&[0x48, 0x83, 0xc4, 0x28]) // add rsp, 0x28
        .label("restore")
        .put(&[0x58]) // pop rax
        .put(&EPILOGUE[1..]);
    c.finish()
}

/// Installs the RT local shadow unpack + secondary composite hooks on the retail build.
///
/// # Safety
/// `base..base + size` maps the verified title image before any title threads run.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    if !BUILD.eq_ignore_ascii_case(blake3_hex) {
        return;
    }
    for site in [
        &DENOISE_END,
        &BIND_BEFORE_TLS,
        &BIND_PICK,
        &BIND_SECONDARY,
        &ENABLED_WRITE,
        &PAIRING_READ,
        &OPEN_LIST,
    ] {
        if site.at + site.bytes.len() > size {
            tracing::warn!(what = site.what, "RT local shadows: site out of image bounds; skipped");
            return;
        }
        // SAFETY: verified within `base..base + size`.
        let actual = unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) };
        if actual != site.bytes {
            tracing::warn!(what = site.what, rva = format_args!("{:#x}", site.at), "RT local shadows: byte mismatch; skipped");
            return;
        }
    }
    BASE.store(base, Ordering::Release);
    let enabled = (base + RT_SHADOWS_ENABLED) as u64;
    let pairing = (base + TRACE_PAIRING) as u64;
    let epilogue = epilogue_stub(
        (base + SECONDARY_PASS) as u64,
        enabled,
        pairing,
        denoised as *const () as u64,
    );
    // SAFETY: exact bytes checked above; no title threads running.
    if let Err(error) = unsafe { larp_loader::jump_stub(base + EPILOGUE_AT, &EPILOGUE, &epilogue) } {
        tracing::warn!(%error, "RT local shadows: epilogue stub failed");
        return;
    }
    let bind = bind_stub(
        enabled,
        pairing,
        UNPACKED.as_ptr() as u64,
        COMPOSITED.as_ptr() as u64,
        (base + DENOISE_FORMAT2A) as u64,
        (base + CRT_TLS_INDEX) as u64,
    );
    // SAFETY: exact bytes checked above; no title threads running.
    match unsafe { larp_loader::call_stub(base + PICK_AT, &PICK, &bind) } {
        Ok(()) => tracing::info!("hook: RT local shadow linear unpack + hair/non-BVH composite installed"),
        Err(error) => tracing::warn!(%error, "RT local shadows: bind stub failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_and_epilogue_stubs_assemble_cleanly() {
        let bind = bind_stub(0x1111, 0x2222, 0x3333, 0x5555, 0x6666, 0x4444);
        assert_eq!(&bind[..7], &[0x4d, 0x89, 0xc6, 0x4c, 0x0f, 0x45, 0xc0]);
        assert_eq!(*bind.last().unwrap(), 0xc3);
        let epi = epilogue_stub(0x4444, 0x1111, 0x2222, 0x3333);
        assert_eq!(&epi[epi.len() - 17..], &EPILOGUE[1..]);
    }
}
