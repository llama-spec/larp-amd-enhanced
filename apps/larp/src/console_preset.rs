//! Console graphics preset override (`presets.zmt`), ported from PengVIn.
//!
//! `CSystemSettings_SelectConsolePreset` (`title+0x5b56bc0`, retail build
//! `b99f876b74d4a77f...`) loads either the Series X (`0xBEEFBABE`) or
//! Series S (`0xDEADBEEF`) preset key from `presets.zmt`. Patching both
//! immediates at `+0x5b56bd1` selects any preset shipped in `presets.zmt`,
//! including **PS5 Pro** (`0xCAFEBABE`: Ultra BVH, High GI, RT Sun Shadows,
//! RT Local Shadows, RT Distant Light Shadows, High Alpha Shadows).
//!
//! Pool 2 (`3840 MiB` demand-committed) and the alias/RT transient pool
//! (`2048 MiB`) are already enlarged by `hooks::capacities` for PS5 Pro.

/// Preset keys shipped inside `presets.zmt`.
pub const SERIES_S: u32 = 0xDEAD_BEEF;
pub const SERIES_X: u32 = 0xBEEF_BABE;
pub const PS5: u32 = 0xCAFE_D00D;
pub const PS5_PRO: u32 = 0xCAFE_BABE;

/// Retail build `1.0.2.1` BLAKE3 hash this RVA/signature was verified on.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `cmp eax, 2; mov eax, 0xbeefbabe; mov edx, 0xdeadbeef; mov rcx, rdi;
/// mov r8, rsi; cmove edx, eax; mov [rsi+0x6f0], edx` at `title+0x5b56bd1`.
const SELECT_RVA: usize = 0x5b5_6bd1;
const SELECT_BYTES: [u8; 28] = [
    0x83, 0xf8, 0x02, 0xb8, 0xbe, 0xba, 0xef, 0xbe, 0xba, 0xef, 0xbe, 0xad, 0xde, 0x48, 0x89,
    0xf9, 0x49, 0x89, 0xf0, 0x0f, 0x44, 0xd0, 0x89, 0x96, 0xf0, 0x06, 0x00, 0x00,
];

/// Maps a numeric setting / env value (`1..=4`) to its `presets.zmt` key and label.
pub fn preset_key(choice: u32) -> Option<(u32, &'static str)> {
    match choice {
        1 => Some((SERIES_S, "Series S")),
        2 => Some((SERIES_X, "Series X")),
        3 => Some((PS5, "PS5")),
        4 => Some((PS5_PRO, "PS5 Pro")),
        _ => None,
    }
}

/// Builds the 28-byte patched sequence with both immediate preset keys set to `key`.
pub(crate) fn patched_bytes(key: u32) -> [u8; 28] {
    let mut out = SELECT_BYTES;
    out[4..8].copy_from_slice(&key.to_le_bytes());
    out[9..13].copy_from_slice(&key.to_le_bytes());
    out
}

/// Patches `CSystemSettings_SelectConsolePreset` before the title runs when a
/// non-default console graphics preset is selected.
///
/// # Safety
/// `base` maps the verified title executable and no title threads are running yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let Some(choice) = larp_hle::settings::graphics_preset() else {
        return;
    };
    let Some((key, label)) = preset_key(choice) else {
        return;
    };
    if !BUILD.eq_ignore_ascii_case(blake3_hex) {
        tracing::warn!(preset = label, "console preset: unsupported title build; leaving console default");
        return;
    }
    let patched = patched_bytes(key);
    // SAFETY: `SELECT_BYTES` are compared in full by `larp_loader::patch` before writing.
    match unsafe { larp_loader::patch(base + SELECT_RVA, &SELECT_BYTES, &patched) } {
        Ok(()) => {
            tracing::info!(preset = label, key = format_args!("{key:#x}"), "console preset: patched presets.zmt selection");
            println!("preset         {label} ({key:#x})");
        }
        Err(error) => {
            tracing::warn!(preset = label, %error, "console preset: site mismatch; leaving console default");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patched_bytes_replace_both_console_keys_only() {
        assert_eq!(SELECT_BYTES[4..8], SERIES_X.to_le_bytes());
        assert_eq!(SELECT_BYTES[9..13], SERIES_S.to_le_bytes());
        let out = patched_bytes(PS5_PRO);
        assert_eq!(out[4..8], PS5_PRO.to_le_bytes());
        assert_eq!(out[9..13], PS5_PRO.to_le_bytes());
        assert_eq!(&out[..4], &SELECT_BYTES[..4]);
        assert_eq!(&out[8..9], &SELECT_BYTES[8..9]);
        assert_eq!(&out[13..], &SELECT_BYTES[13..]);
    }
}
