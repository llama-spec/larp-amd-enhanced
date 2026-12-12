//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source or than any include (`*.hlsli`,
//! `*.h` under `shaders/`); and a `.views` or `.interface` file beside a
//! source is copied beside the output. A file that fails, or is misnamed,
//! fails the build.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path. Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads.
//!
//! The script runs again when anything under `shaders/` changes, and when
//! the output folder does: a compiled file taken out of it (to see a fault
//! go with a replacement) is put back by the next build. A build that
//! wrote into that folder is therefore followed by one more run of the
//! script, which writes nothing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
    }
    replacements();
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            newest_include(&path, newest);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("hlsli" | "h")) {
            *newest = (*newest).max(modified(&path));
        }
    }
}

fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// Strips SPIRV-Cross inlined `v_mul_legacy_f32` zero-guards, `-0`
/// `v_max_f32`/`v_min_f32` sign-bit tie-breakers, and (unless
/// `keep_buf_clamp`) `min(offset, 2147483584u)` (`0x7fffffc0`) raw-buffer
/// offset clamps so dxc/amdxc64 emit native 1-op ALU, contract FMAs, and fold
/// constant offsets directly into RDNA buffer loads.
fn strip_legacy_guards(src: &str, keep_mul_legacy: bool, keep_buf_clamp: bool) -> Option<String> {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    let mut changed = false;

    while i < n {
        if bytes[i] == b'(' && i + 1 < n && bytes[i + 1] == b'(' {
            if !keep_mul_legacy
                && let Some(end) = match_mul_legacy(src, i)
            {
                i = end;
                changed = true;
                continue;
            }
            if let Some(end) = match_neg_zero_guard(src, i) {
                i = end;
                changed = true;
                continue;
            }
        }
        if !keep_buf_clamp
            && bytes[i] == b'm'
            && src[i..].starts_with("min(")
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
            && let Some((inner, end)) = match_buf_clamp(src, i)
        {
            out.push_str("uint(");
            if let Some(nested) = strip_legacy_guards(inner, keep_mul_legacy, keep_buf_clamp) {
                out.push_str(&nested);
            } else {
                out.push_str(inner);
            }
            out.push(')');
            i = end;
            changed = true;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    changed.then_some(out)
}

/// Matches `min(<arg1>, 2147483584u)` (or `0x7fffffc0u`) with balanced
/// parentheses and returns `(<arg1>, end_byte_offset)`.
fn match_buf_clamp<'a>(src: &'a str, start: usize) -> Option<(&'a str, usize)> {
    let bytes = src.as_bytes();
    let mut i = start + 4; // right after "min("
    let mut depth = 1usize;
    let mut comma: Option<usize> = None;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    let c = comma?;
                    let arg2 = src[c + 1..i].trim();
                    if arg2 == "2147483584u" || arg2.eq_ignore_ascii_case("0x7fffffc0u") {
                        return Some((src[start + 4..c].trim(), i + 1));
                    }
                    return None;
                }
            }
            b',' if depth == 1 => {
                if comma.is_some() {
                    return None;
                }
                comma = Some(i);
            }
            b'\n' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

fn match_no_parens_until<'a>(s: &'a str, needle: &str) -> Option<&'a str> {
    let pos = s.find(needle)?;
    let prefix = &s[..pos];
    if prefix.is_empty() || prefix.contains('(') || prefix.contains(')') || prefix.contains('\n') {
        return None;
    }
    Some(&s[pos + needle.len()..])
}

fn match_mul_legacy(src: &str, start: usize) -> Option<usize> {
    let rest = src[start..].strip_prefix("((")?;
    let rest = match_no_parens_until(rest, " == 0.0f) || (")?;
    let rest = match_no_parens_until(rest, " == 0.0f)) ? 0.0f : ")?;
    Some(src.len() - rest.len())
}

fn match_neg_zero_guard(src: &str, start: usize) -> Option<usize> {
    let s = &src[start..];
    let rest = if let Some(r) = s.strip_prefix("(((") {
        let r = match_no_parens_until(r, " | ")?;
        match_no_parens_until(r, ") & 2147483647u) == 0u) ? asfloat(")?
    } else if let Some(r) = s.strip_prefix("((") {
        match_no_parens_until(r, " & 2147483647u) == 0u) ? asfloat(")?
    } else {
        return None;
    };
    let rest = match_no_parens_until(rest, ") : ")?;
    Some(src.len() - rest.len())
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(
    dxc: &Path,
    from: &Path,
    to: &Path,
    profile: &str,
    keep_precise: bool,
    keep_buf_clamp: bool,
    include_dir: &Path,
) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut temp_src: Option<PathBuf> = None;
    let input: &Path = if !keep_precise {
        if let Ok(text) = std::fs::read_to_string(from) {
            // Preserve 0*Inf=0 (v_mul_legacy_f32) on inline ray-tracing and water
            // volumetric shaders where rsqrt(0)/barycentric/t_max products can hit Inf.
            let keep_mul_legacy = text.contains("TraceRayInline") || text.contains("group_sums");
            if let Some(stripped) = strip_legacy_guards(&text, keep_mul_legacy, keep_buf_clamp) {
                let p = to.with_extension("opt.hlsl");
                std::fs::write(&p, stripped).map_err(|e| format!("{}: {e}", p.display()))?;
                temp_src = Some(p);
                temp_src.as_deref().unwrap()
            } else {
                from
            }
        } else {
            from
        }
    } else {
        from
    };
    let mut cmd = Command::new(dxc);
    cmd.args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"]);
    if !keep_precise {
        cmd.arg("-Dprecise=");
    }
    cmd.arg("-I").arg(include_dir);
    let run = cmd
        .arg(input)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if let Some(p) = temp_src {
        let _ = std::fs::remove_file(p);
    }
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

fn replacements() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    let out = repo.join("target").join("shader-replace");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=LARP_REPLACE_PRECISE");
    println!("cargo:rerun-if-env-changed=LARP_REPLACE_BUF_CLAMP");
    let keep_precise = std::env::var_os("LARP_REPLACE_PRECISE").is_some_and(|v| v == "1");
    let keep_buf_clamp = std::env::var_os("LARP_REPLACE_BUF_CLAMP").is_some_and(|v| v == "1");
    let Ok(entries) = std::fs::read_dir(&sources) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut include = modified(&Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs"));
    newest_include(&shaders, &mut include);
    let mut compiler: Option<PathBuf> = None;
    let mut failed: Vec<String> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        let to = out.join(format!("{name}.dxil"));
        if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
            continue;
        }
        if let Err(e) = compile(
            compiler.get_or_insert_with(dxc),
            path,
            &to,
            profile,
            keep_precise,
            keep_buf_clamp,
            &sources,
        ) {
            failed.push(e);
        }
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
}
