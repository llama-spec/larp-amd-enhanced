//! Bounded cache-line lookahead (`prefetcht0`) for Scarlett's serial RT scene collector.
//!
//! Default ON (`LARP_RT_COLLECTOR_PREFETCH=0` disables). Pure read-only prefetch hint
//! guarded by the retail build hash and all 5 exact machine-code fingerprints.

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SELECT_RVA: usize = 0x0326_26dd;
const INDEX_RVA: usize = 0x0326_26fb;
const SITE: usize = 0x0326_2703;
const INDEX_LOAD: [u8; 8] = [
    0x4c, 0x8d, 0x34, 0x52, // lea r14, [rdx + rdx*2]
    0x4a, 0x8b, 0x0c, 0xf7, // mov rcx, [rdi + r14*8]
];
const LOOKAHEAD: usize = 4;
const RECORD_BYTES: usize = 24;

// Fingerprint the count initialization, segment selection and loop back edge.
const COUNTS: [u8; 16] = [
    0x8b, 0xae, 0xac, 0, 0, 0, // mov ebp, [rsi + 0xac]
    0x44, 0x8b, 0xbe, 0x9c, 0, 0, 0, // mov r15d, [rsi + 0x9c]
    0x41, 0x01, 0xef, // add r15d, ebp
];
const SELECT: [u8; 30] = [
    0x31, 0xc0, 0x41, 0x39, 0xed, 0x89, 0xe9, 0x44, 0x89, 0xea, 0x0f, 0x92, 0xc0, 0x41, 0x0f, 0x42,
    0xca, 0xc1, 0xe0, 0x04, 0x29, 0xca, 0x48, 0x8b, 0xbc, 0x06, 0xa0, 0, 0, 0,
];
const ADVANCE: [u8; 12] = [
    0x41, 0xff, 0xc5, // inc r13d
    0x45, 0x39, 0xfd, // cmp r13d, r15d
    0x0f, 0x85, 0xd6, 0xfd, 0xff, 0xff, // jne 0x32626dd
];
const ORIGINAL: [u8; 11] = [
    0x48, 0x89, 0x8c, 0x24, 0xa0, 0, 0, 0, // mov [rsp + 0xa0], rcx
    0x48, 0x85, 0xc9, // test rcx, rcx
];

core::arch::global_asm!(
    r"
    .text
    .globl larp_rt_collector_prefetch_begin
    .globl larp_rt_collector_prefetch_end
larp_rt_collector_prefetch_begin:
    mov [rsp + 0xa8], rcx
    mov ecx, r15d
    sub ecx, ebp
    test eax, eax
    cmovne ecx, ebp
    sub ecx, edx
    jbe 2f
    cmp ecx, {lookahead}
    jbe 2f
    prefetcht0 [rdi + r14*8 + {lookahead_bytes}]
2:
    mov rcx, [rsp + 0xa8]
    test rcx, rcx
    ret
larp_rt_collector_prefetch_end:
    ",
    lookahead = const LOOKAHEAD,
    lookahead_bytes = const LOOKAHEAD * RECORD_BYTES,
);

unsafe extern "C" {
    static larp_rt_collector_prefetch_begin: u8;
    static larp_rt_collector_prefetch_end: u8;
}

fn stub() -> &'static [u8] {
    let begin = &raw const larp_rt_collector_prefetch_begin;
    let end = &raw const larp_rt_collector_prefetch_end;
    // SAFETY: both symbols delimit the single immutable assembly routine above.
    unsafe { std::slice::from_raw_parts(begin, end.addr() - begin.addr()) }
}

fn verify_loop(base: usize, info: &larp_pe::ImageInfo) -> Result<(), String> {
    let guards: [(usize, &[u8]); 5] = [
        (0x0326_25eb, &COUNTS),
        (SELECT_RVA, &SELECT),
        (INDEX_RVA, &INDEX_LOAD),
        (SITE, &ORIGINAL),
        (0x0326_28fb, &ADVANCE),
    ];
    for (rva, expected) in guards {
        if !info.sections.iter().any(|section| {
            section.characteristics & 0x2000_0000 != 0
                && rva >= section.rva as usize
                && rva + expected.len() <= section.rva as usize + section.virtual_size as usize
        }) {
            return Err(format!("guard at {rva:#x} outside executable image"));
        }
        // SAFETY: checked executable section of the matching mapped image.
        let actual =
            unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if actual != expected {
            return Err(format!("loop bytes changed at {rva:#x}"));
        }
    }
    Ok(())
}

/// Installs the bounded `prefetcht0` lookahead into Scarlett's RT scene collector on the retail build.
pub fn install(hash: &str, base: usize, info: &larp_pe::ImageInfo) {
    if hash != RETAIL_BUILD {
        return;
    }
    if std::env::var("LARP_RT_COLLECTOR_PREFETCH").is_ok_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    }) {
        tracing::info!("RT collector prefetch disabled (LARP_RT_COLLECTOR_PREFETCH=0)");
        return;
    }
    if let Err(e) = verify_loop(base, info) {
        tracing::warn!("RT collector prefetch skipped: {e}");
        return;
    }
    // SAFETY: retail title hash and all 5 executable guards verified; `call_stub` re-checks `ORIGINAL`
    // before patching, and no title threads run yet.
    match unsafe { larp_loader::call_stub(base + SITE, &ORIGINAL, stub()) } {
        Ok(()) => tracing::info!(
            rva = format_args!("{SITE:#x}"),
            lookahead = LOOKAHEAD,
            "RT collector prefetch installed (4-record prefetcht0 lookahead)"
        ),
        Err(e) => tracing::warn!("RT collector prefetch skipped: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_is_nonempty_and_ends_in_ret() {
        let code = stub();
        assert!(code.len() >= 24);
        assert_eq!(*code.last().unwrap(), 0xc3);
    }

    #[test]
    fn original_site_is_eleven_bytes_after_index_load() {
        assert_eq!(INDEX_RVA + INDEX_LOAD.len(), SITE);
        assert_eq!(ORIGINAL.len(), 11);
    }
}
