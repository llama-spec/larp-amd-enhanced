//! Live community ReShade shader-pack catalog & installer (`larp reshade`).
//!
//! Fetches the official `crosire/reshade-shaders` `EffectPackages.ini` manifest
//! from GitHub, lists every community effect pack, and downloads + extracts
//! selected packs into `<exe-dir>\reshade-shaders\` alongside a ready-to-use
//! `ReShade.ini` pointing at them.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

const MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/crosire/reshade-shaders/list/EffectPackages.ini";

#[derive(Debug, Clone)]
pub struct EffectPackage {
    pub id: String,
    pub name: String,
    pub description: String,
    pub download_url: String,
    pub install_path: String,
    pub texture_install_path: String,
    pub deny_files: HashSet<String>,
    pub default_enabled: bool,
    pub required: bool,
}

fn parse_manifest(text: &str) -> Vec<EffectPackage> {
    let mut out = Vec::new();
    let mut cur: Option<EffectPackage> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Some(pkg) = cur.take()
                && !pkg.name.is_empty()
                && !pkg.download_url.is_empty()
            {
                out.push(pkg);
            }
            cur = Some(EffectPackage {
                id: section.trim().to_owned(),
                name: String::new(),
                description: String::new(),
                download_url: String::new(),
                install_path: ".\\reshade-shaders\\Shaders".to_owned(),
                texture_install_path: ".\\reshade-shaders\\Textures".to_owned(),
                deny_files: HashSet::new(),
                default_enabled: false,
                required: false,
            });
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let Some(pkg) = cur.as_mut() else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "PackageName" => pkg.name = val.to_owned(),
            "PackageDescription" => pkg.description = val.to_owned(),
            "DownloadUrl" => pkg.download_url = val.to_owned(),
            "InstallPath" => pkg.install_path = val.to_owned(),
            "TextureInstallPath" => pkg.texture_install_path = val.to_owned(),
            "Enabled" => pkg.default_enabled = val == "1",
            "Required" => pkg.required = val == "1",
            "DenyEffectFiles" => {
                for f in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    pkg.deny_files.insert(f.to_ascii_lowercase());
                }
            }
            _ => {}
        }
    }
    if let Some(pkg) = cur
        && !pkg.name.is_empty()
        && !pkg.download_url.is_empty()
    {
        out.push(pkg);
    }
    out
}

fn fetch_text(url: &str) -> Result<String> {
    let out = Command::new("curl.exe")
        .args(["-fsSL", "--connect-timeout", "15", "--max-time", "30", url])
        .output()
        .context("running curl.exe to fetch ReShade shader manifest")?;
    if !out.status.success() {
        bail!(
            "failed to download {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8(out.stdout).context("manifest is not valid UTF-8")
}

fn download_file(url: &str, dest: &Path) -> Result<()> {
    let status = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "-o",
            &dest.to_string_lossy(),
            url,
        ])
        .status()
        .context("running curl.exe to download shader pack")?;
    if !status.success() {
        bail!("curl.exe exited with {status} downloading {url}");
    }
    Ok(())
}

fn expand_zip(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    fs::create_dir_all(dest_dir)?;
    let script = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        zip_path.display().to_string().replace('\'', "''"),
        dest_dir.display().to_string().replace('\'', "''"),
    );
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .status()
        .context("running PowerShell Expand-Archive")?;
    if !status.success() {
        bail!("Expand-Archive failed for {}", zip_path.display());
    }
    Ok(())
}

fn exe_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("locating larp.exe")?;
    exe.parent()
        .map(Path::to_path_buf)
        .context("larp.exe has no parent directory")
}

fn resolve_rel(base: &Path, rel: &str) -> PathBuf {
    let trimmed = rel.trim_start_matches(".\\").trim_start_matches("./");
    base.join(trimmed.replace('\\', std::path::MAIN_SEPARATOR_STR))
}

fn copy_matching_tree(
    src: &Path,
    dst: &Path,
    deny: &HashSet<String>,
    exts: &[&str],
) -> Result<usize> {
    let mut copied = 0usize;
    if !src.is_dir() {
        return Ok(0);
    }
    fs::create_dir_all(dst)?;
    for entry in walkdir::WalkDir::new(src).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if deny.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let ext_ok = exts.is_empty()
            || path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| exts.iter().any(|want| e.eq_ignore_ascii_case(want)));
        if !ext_ok {
            continue;
        }
        let rel = path.strip_prefix(src).unwrap_or(Path::new(name));
        let target = dst.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(path, &target)?;
        copied += 1;
    }
    Ok(copied)
}

fn find_subdir_ci(root: &Path, wanted: &str) -> Option<PathBuf> {
    for entry in walkdir::WalkDir::new(root).max_depth(3).into_iter().flatten() {
        if entry.file_type().is_dir()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(wanted))
        {
            return Some(entry.into_path());
        }
    }
    None
}

fn ensure_reshade_ini(base: &Path) -> Result<()> {
    let ini = base.join("ReShade.ini");
    if ini.exists() {
        return Ok(());
    }
    let content = "\
[GENERAL]
EffectSearchPaths=.\\reshade-shaders\\Shaders\\**
TextureSearchPaths=.\\reshade-shaders\\Textures\\**
PerformanceMode=0

[INPUT]
KeyOverlay=36,0,0,0
";
    fs::write(&ini, content)?;
    println!("reshade        created {}", ini.display());
    Ok(())
}

/// Lists all community ReShade shader packs from `EffectPackages.ini`.
pub fn list() -> Result<()> {
    let text = fetch_text(MANIFEST_URL)?;
    let packs = parse_manifest(&text);
    println!("Community ReShade shader packs ({} available):", packs.len());
    println!("  Use: larp reshade install <id|name|recommended|all>\n");
    for p in &packs {
        let tag = if p.required {
            " [required]"
        } else if p.default_enabled {
            " [default]"
        } else {
            ""
        };
        println!("  [{}] {}{}", p.id, p.name, tag);
        if !p.description.is_empty() {
            println!("       {}", p.description);
        }
    }
    Ok(())
}

/// Downloads and installs selected community shader packs into `<exe-dir>\reshade-shaders\`.
pub fn install(queries: &[String]) -> Result<()> {
    if queries.is_empty() {
        bail!("specify at least one pack id/name, `recommended`, or `all` (run `larp reshade list` first)");
    }
    let text = fetch_text(MANIFEST_URL)?;
    let packs = parse_manifest(&text);
    let base = exe_dir()?;

    let want_all = queries.iter().any(|q| q.eq_ignore_ascii_case("all"));
    let want_recommended = queries.iter().any(|q| q.eq_ignore_ascii_case("recommended"));

    let mut selected: Vec<&EffectPackage> = Vec::new();
    for p in &packs {
        let matched = want_all
            || (want_recommended
                && (p.required
                    || p.default_enabled
                    || p.name.to_ascii_lowercase().contains("quint")
                    || p.name.to_ascii_lowercase().contains("immerse")
                    || p.name.to_ascii_lowercase().contains("astray")))
            || queries.iter().any(|q| {
                let ql = q.trim().to_ascii_lowercase();
                !ql.is_empty()
                    && (p.id.eq_ignore_ascii_case(&ql)
                        || p.id.trim_start_matches('0') == ql.trim_start_matches('0')
                        || p.name.to_ascii_lowercase().contains(&ql))
            });
        if matched {
            selected.push(p);
        }
    }

    if selected.is_empty() {
        bail!("no community shader packs matched {:?} (run `larp reshade list` to see names/IDs)", queries);
    }

    let tmp_root = std::env::temp_dir().join(format!("larp-reshade-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&tmp_root)?;

    let mut total_shaders = 0usize;
    let mut total_textures = 0usize;
    for p in &selected {
        println!("downloading    [{}] {} ...", p.id, p.name);
        let zip_path = tmp_root.join(format!("pack-{}.zip", p.id));
        let extract_dir = tmp_root.join(format!("pack-{}", p.id));
        download_file(&p.download_url, &zip_path)?;
        expand_zip(&zip_path, &extract_dir)?;

        let shader_dst = resolve_rel(&base, &p.install_path);
        let tex_dst = resolve_rel(&base, &p.texture_install_path);

        let shader_src = find_subdir_ci(&extract_dir, "Shaders").unwrap_or_else(|| extract_dir.clone());
        let s_count = copy_matching_tree(&shader_src, &shader_dst, &p.deny_files, &["fx", "fxh"])?;
        let t_count = if let Some(tex_src) = find_subdir_ci(&extract_dir, "Textures") {
            copy_matching_tree(&tex_src, &tex_dst, &p.deny_files, &[])?
        } else {
            0
        };
        total_shaders += s_count;
        total_textures += t_count;
        println!("installed      [{}] {} ({s_count} shader files, {t_count} textures)", p.id, p.name);
    }

    let _ = fs::remove_dir_all(&tmp_root);
    ensure_reshade_ini(&base)?;
    println!(
        "\nDone: installed {} pack(s) ({total_shaders} shader files, {total_textures} textures) into {}",
        selected.len(),
        base.join("reshade-shaders").display()
    );
    println!("Enable `External ReShade64.dll` in F10 -> [ReShade] (or set LARP_RESHADE=1) and press Home in-game.");
    Ok(())
}

/// Removes downloaded community shader packs (`<exe-dir>\reshade-shaders\`).
pub fn remove() -> Result<()> {
    let dir = exe_dir()?.join("reshade-shaders");
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
        println!("reshade        removed {}", dir.display());
    } else {
        println!("reshade        no shader packs installed at {}", dir.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_effect_packages_ini() {
        let sample = r#"
[00]
Enabled=1
Required=1
PackageName=Standard effects
PackageDescription=Utility effects
InstallPath=.\reshade-shaders\Shaders
TextureInstallPath=.\reshade-shaders\Textures
DownloadUrl=https://github.com/crosire/reshade-shaders/archive/slim.zip
DenyEffectFiles=Template.fx, Foo.fx
"#;
        let packs = parse_manifest(sample);
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].id, "00");
        assert_eq!(packs[0].name, "Standard effects");
        assert!(packs[0].required);
        assert!(packs[0].deny_files.contains("template.fx"));
        assert!(packs[0].deny_files.contains("foo.fx"));
    }
}
