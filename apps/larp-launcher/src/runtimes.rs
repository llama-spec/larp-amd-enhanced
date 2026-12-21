//! Automatic runtime downloader for LARP Launcher:
//! - Microsoft DirectX 12 Agility SDK 1.620.2 (`D3D12\D3D12Core.dll`, `D3D12SDKLayers.dll`)
//! - AMD FidelityFX SDK 2.x DX12 signed DLLs (`fsr\amd_fidelityfx_*_dx12.dll`)
//! - NVIDIA DLSS 3/4 + Ray Reconstruction (`dlss\nvngx_dlss.dll`, `nvngx_dlssd.dll`)
//!   + NVIDIA Streamline (`streamline\sl.interposer.dll`, `sl.dlss_g.dll`, `nvngx_dlssg.dll`, ...)
//!
//! Uses Windows built-in `curl.exe` and `tar.exe` (bsdtar) with `CREATE_NO_WINDOW`
//! so the launcher needs zero extra Rust networking/archive crates.

use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::guide::RuntimeConfig;
use crate::hw::{GpuVendor, PcSpecs};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Official Microsoft NuGet v3 flatcontainer package for D3D12 Agility SDK 1.620.2
/// (matches `apps/larp/src/agility.rs` `D3D12SDKVersion = 620`).
const D3D12_NUPKG_URL: &str =
    "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/1.620.2/microsoft.direct3d.d3d12.1.620.2.nupkg";

/// Official AMD FidelityFX-SDK signed DX12 redistributables.
const FSR_FILES: &[(&str, &str)] = &[
    (
        "amd_fidelityfx_loader_dx12.dll",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/main/Kits/FidelityFX/signedbin/amd_fidelityfx_loader_dx12.dll",
    ),
    (
        "amd_fidelityfx_upscaler_dx12.dll",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/main/Kits/FidelityFX/signedbin/amd_fidelityfx_upscaler_dx12.dll",
    ),
    (
        "amd_fidelityfx_framegeneration_dx12.dll",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/main/Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_dx12.dll",
    ),
    (
        "amd_fidelityfx_denoiser_dx12.dll",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/main/Kits/FidelityFX/signedbin/amd_fidelityfx_denoiser_dx12.dll",
    ),
];

/// Official NVIDIA DLSS signed redistributables (`NVIDIA/DLSS`).
const DLSS_FILES: &[(&str, &str)] = &[
    (
        "nvngx_dlss.dll",
        "https://raw.githubusercontent.com/NVIDIA/DLSS/main/lib/Windows_x86_64/rel/nvngx_dlss.dll",
    ),
    (
        "nvngx_dlssd.dll",
        "https://raw.githubusercontent.com/NVIDIA/DLSS/main/lib/Windows_x86_64/rel/nvngx_dlssd.dll",
    ),
];

const DLSSG_URL: &str =
    "https://raw.githubusercontent.com/NVIDIA/DLSS/main/lib/Windows_x86_64/rel/nvngx_dlssg.dll";

/// Fallback x64 NVIDIA Streamline SDK zip if GitHub latest-release lookup fails.
const STREAMLINE_FALLBACK_URL: &str =
    "https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip";

const STREAMLINE_DLLS: &[&str] = &[
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeKind {
    D3d12,
    Fsr,
    Dlss,
}

impl RuntimeKind {
    pub const fn label(self) -> &'static str {
        match self {
            RuntimeKind::D3d12 => "D3D12 Agility SDK 1.620.2",
            RuntimeKind::Fsr => "AMD FidelityFX FSR 4 + FG + Ray Regen",
            RuntimeKind::Dlss => "NVIDIA DLSS + Ray Recon + Streamline",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeStatus {
    pub d3d12_ok: bool,
    pub fsr_ok: bool,
    pub dlss_ok: bool,
    pub streamline_ok: bool,
}

impl RuntimeStatus {
    /// Inspects `<base_dir>` (beside `larp.exe`) and configured `fsr_path`/`dlss_path`.
    pub fn scan(base_dir: &Path, rt: &RuntimeConfig) -> Self {
        let d3d12_ok = base_dir.join("D3D12").join("D3D12Core.dll").is_file();

        let fsr_dir = if !rt.fsr_path.trim().is_empty() {
            PathBuf::from(rt.fsr_path.trim())
        } else {
            base_dir.join("fsr")
        };
        let fsr_ok = fsr_dir.join("amd_fidelityfx_loader_dx12.dll").is_file()
            && fsr_dir.join("amd_fidelityfx_upscaler_dx12.dll").is_file();

        let dlss_dir = if !rt.dlss_path.trim().is_empty() {
            PathBuf::from(rt.dlss_path.trim())
        } else {
            base_dir.join("dlss")
        };
        let dlss_ok = dlss_dir.join("nvngx_dlss.dll").is_file();
        let streamline_ok = base_dir.join("streamline").join("sl.interposer.dll").is_file();

        Self {
            d3d12_ok,
            fsr_ok,
            dlss_ok,
            streamline_ok,
        }
    }

    pub fn missing_for(&self, plan: &RuntimePlan) -> Vec<RuntimeKind> {
        let mut out = Vec::new();
        for &k in &plan.kinds {
            let ok = match k {
                RuntimeKind::D3d12 => self.d3d12_ok,
                RuntimeKind::Fsr => self.fsr_ok,
                RuntimeKind::Dlss => self.dlss_ok && self.streamline_ok,
            };
            if !ok {
                out.push(k);
            }
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimePlan {
    pub kinds: Vec<RuntimeKind>,
    pub summary: String,
}

impl RuntimePlan {
    /// Chooses the exact runtimes needed for this PC's GPU.
    pub fn for_specs(specs: &PcSpecs) -> Self {
        match specs.gpu_vendor {
            GpuVendor::Nvidia if specs.is_rtx() => Self {
                kinds: vec![RuntimeKind::D3d12, RuntimeKind::Dlss],
                summary: "D3D12 Agility SDK 1.620.2 + NVIDIA DLSS / Ray Recon / Streamline".to_owned(),
            },
            GpuVendor::Amd => Self {
                kinds: vec![RuntimeKind::D3d12, RuntimeKind::Fsr],
                summary: "D3D12 Agility SDK 1.620.2 + AMD FidelityFX FSR 4 / FG / Ray Regen".to_owned(),
            },
            _ => Self {
                kinds: vec![RuntimeKind::D3d12, RuntimeKind::Fsr],
                summary: "D3D12 Agility SDK 1.620.2 + AMD FidelityFX FSR (universal DX12)".to_owned(),
            },
        }
    }
}

/// Shared state polled by the egui UI loop while a background download runs.
#[derive(Clone, Debug, Default)]
pub struct DownloadState {
    pub busy: bool,
    pub progress: f32,
    pub current_step: String,
    pub log: Vec<String>,
    pub finished_ok: Option<bool>,
    pub configured_fsr: Option<String>,
    pub configured_dlss: Option<String>,
}

/// Folder where `larp.exe` lives (so `D3D12\`, `fsr\`, `dlss\`, `streamline\` sit right beside it).
pub fn runtime_base_dir(rt: &RuntimeConfig) -> PathBuf {
    let trimmed = rt.larp_exe.trim();
    if !trimmed.is_empty() {
        let p = Path::new(trimmed);
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            return parent.to_path_buf();
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Spawns a background thread to download & install the requested `kinds` into `base_dir`.
pub fn start_download(
    state: Arc<Mutex<DownloadState>>,
    base_dir: PathBuf,
    kinds: Vec<RuntimeKind>,
    force: bool,
) {
    {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        if s.busy {
            return;
        }
        s.busy = true;
        s.progress = 0.02;
        s.current_step = "Starting runtime download...".to_owned();
        s.log.clear();
        s.finished_ok = None;
        s.configured_fsr = None;
        s.configured_dlss = None;
    }

    std::thread::spawn(move || {
        let total = kinds.len().max(1) as f32;
        let mut all_ok = true;

        for (idx, kind) in kinds.iter().enumerate() {
            let base_prog = idx as f32 / total;
            let span = 1.0 / total;
            let res = match kind {
                RuntimeKind::D3d12 => install_d3d12(&state, &base_dir, force, base_prog, span),
                RuntimeKind::Fsr => install_fsr(&state, &base_dir, force, base_prog, span),
                RuntimeKind::Dlss => install_dlss(&state, &base_dir, force, base_prog, span),
            };
            match res {
                Ok(msg) => push_log(&state, format!("OK: {msg}")),
                Err(err) => {
                    all_ok = false;
                    push_log(&state, format!("ERROR ({}): {err}", kind.label()));
                }
            }
        }

        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.busy = false;
        s.progress = 1.0;
        s.finished_ok = Some(all_ok);
        s.current_step = if all_ok {
            "All selected runtimes installed and configured.".to_owned()
        } else {
            "Completed with errors — check the download log below.".to_owned()
        };
    });
}

fn set_step(state: &Arc<Mutex<DownloadState>>, prog: f32, step: impl Into<String>) {
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    s.progress = prog.clamp(0.0, 1.0);
    s.current_step = step.into();
}

fn push_log(state: &Arc<Mutex<DownloadState>>, line: impl Into<String>) {
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    s.log.push(line.into());
}

fn has_magic(path: &Path, expected: &[u8; 2]) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 2];
    f.read_exact(&mut buf).is_ok() && &buf == expected
}

fn curl_download(url: &str, dest: &Path, magic: &[u8; 2]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let part = dest.with_extension("part");
    let _ = fs::remove_file(&part);

    let out = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "-A",
            "LARP-Launcher/1.0",
            "-o",
        ])
        .arg(&part)
        .arg(url)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("failed to start curl.exe: {e}"))?;

    if !out.status.success() {
        let _ = fs::remove_file(&part);
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("curl failed ({}): {}", out.status, stderr.trim()));
    }
    let meta = fs::metadata(&part).map_err(|e| format!("stat download: {e}"))?;
    if meta.len() < 4096 || !has_magic(&part, magic) {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "downloaded file failed validation ({} bytes, bad header)",
            meta.len()
        ));
    }
    let _ = fs::remove_file(dest);
    fs::rename(&part, dest).map_err(|e| format!("rename into {}: {e}", dest.display()))?;
    Ok(())
}

fn extract_zip(archive: &Path, dest_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dest_dir).map_err(|e| format!("create extract dir: {e}"))?;
    let out = Command::new("tar.exe")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("failed to start tar.exe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("tar.exe extract failed: {}", stderr.trim()));
    }
    Ok(())
}

fn find_file_recursive(root: &Path, filename_ci: &str) -> Option<PathBuf> {
    let target = filename_ci.to_ascii_lowercase();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(&target))
            {
                return Some(p);
            }
        }
    }
    None
}

fn install_d3d12(
    state: &Arc<Mutex<DownloadState>>,
    base_dir: &Path,
    force: bool,
    base_prog: f32,
    span: f32,
) -> Result<String, String> {
    let out_dir = base_dir.join("D3D12");
    if !force && out_dir.join("D3D12Core.dll").is_file() {
        set_step(state, base_prog + span, "D3D12 Agility SDK 1.620.2 already installed.");
        return Ok(format!("D3D12 Agility SDK already present at {}", out_dir.display()));
    }

    let tmp_dir = base_dir.join(".larp_tmp_d3d12");
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("create tmp dir: {e}"))?;
    let nupkg = tmp_dir.join("Microsoft.Direct3D.D3D12.1.620.2.nupkg");

    set_step(state, base_prog + span * 0.15, "Downloading D3D12 Agility SDK 1.620.2 (35 MB)...");
    push_log(state, "Downloading Microsoft.Direct3D.D3D12 1.620.2 from NuGet...");
    curl_download(D3D12_NUPKG_URL, &nupkg, b"PK")?;

    set_step(state, base_prog + span * 0.75, "Extracting D3D12Core.dll...");
    let extracted = tmp_dir.join("extracted");
    extract_zip(&nupkg, &extracted)?;

    fs::create_dir_all(&out_dir).map_err(|e| format!("create D3D12 dir: {e}"))?;
    let x64_dir = extracted.join("build").join("native").join("bin").join("x64");
    let core_src = x64_dir.join("D3D12Core.dll");
    if !core_src.is_file() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err("D3D12Core.dll not found inside NuGet package".to_owned());
    }
    fs::copy(&core_src, out_dir.join("D3D12Core.dll"))
        .map_err(|e| format!("copy D3D12Core.dll: {e}"))?;
    let layers_src = x64_dir.join("d3d12SDKLayers.dll");
    if layers_src.is_file() {
        let _ = fs::copy(&layers_src, out_dir.join("d3d12SDKLayers.dll"));
    }

    let _ = fs::remove_dir_all(&tmp_dir);
    set_step(state, base_prog + span, "D3D12 Agility SDK 1.620.2 installed.");
    Ok(format!("Installed D3D12 Agility SDK 1.620.2 -> {}", out_dir.display()))
}

fn install_fsr(
    state: &Arc<Mutex<DownloadState>>,
    base_dir: &Path,
    force: bool,
    base_prog: f32,
    span: f32,
) -> Result<String, String> {
    let out_dir = base_dir.join("fsr");
    fs::create_dir_all(&out_dir).map_err(|e| format!("create fsr dir: {e}"))?;

    let count = FSR_FILES.len() as f32;
    for (i, &(name, url)) in FSR_FILES.iter().enumerate() {
        let dst = out_dir.join(name);
        if !force && dst.is_file() {
            push_log(state, format!("Skipping {name} (already present)"));
            continue;
        }
        set_step(
            state,
            base_prog + span * ((i as f32 + 0.2) / count),
            format!("Downloading {name}..."),
        );
        push_log(state, format!("Downloading {name} from AMD FidelityFX-SDK..."));
        curl_download(url, &dst, b"MZ")?;
    }

    {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.configured_fsr = Some(out_dir.display().to_string());
    }
    set_step(state, base_prog + span, "AMD FidelityFX FSR 4 + FG + Ray Regen installed.");
    Ok(format!("Installed AMD FSR DX12 DLLs -> {}", out_dir.display()))
}

fn resolve_streamline_url() -> String {
    let out = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "-A",
            "LARP-Launcher/1.0",
            "https://api.github.com/repos/NVIDIA-RTX/Streamline/releases/latest",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    if let Ok(o) = out
        && o.status.success()
    {
        let body = String::from_utf8_lossy(&o.stdout);
        for token in body.split('"') {
            if token.starts_with("https://github.com/NVIDIA-RTX/Streamline/releases/download/")
                && token.ends_with(".zip")
                && !token.contains("aarch64")
                && !token.contains("arm64")
            {
                return token.to_owned();
            }
        }
    }
    STREAMLINE_FALLBACK_URL.to_owned()
}

fn install_dlss(
    state: &Arc<Mutex<DownloadState>>,
    base_dir: &Path,
    force: bool,
    base_prog: f32,
    span: f32,
) -> Result<String, String> {
    let dlss_dir = base_dir.join("dlss");
    let sl_dir = base_dir.join("streamline");
    fs::create_dir_all(&dlss_dir).map_err(|e| format!("create dlss dir: {e}"))?;
    fs::create_dir_all(&sl_dir).map_err(|e| format!("create streamline dir: {e}"))?;

    for (i, &(name, url)) in DLSS_FILES.iter().enumerate() {
        let dst = dlss_dir.join(name);
        if !force && dst.is_file() {
            push_log(state, format!("Skipping {name} (already present)"));
            continue;
        }
        set_step(
            state,
            base_prog + span * (0.1 + 0.2 * i as f32),
            format!("Downloading {name}..."),
        );
        push_log(state, format!("Downloading {name} from NVIDIA/DLSS..."));
        curl_download(url, &dst, b"MZ")?;
    }

    let dlssg_dst = sl_dir.join("nvngx_dlssg.dll");
    if force || !dlssg_dst.is_file() {
        set_step(state, base_prog + span * 0.50, "Downloading nvngx_dlssg.dll...");
        push_log(state, "Downloading nvngx_dlssg.dll from NVIDIA/DLSS...");
        curl_download(DLSSG_URL, &dlssg_dst, b"MZ")?;
    }

    if force || !sl_dir.join("sl.interposer.dll").is_file() {
        let sl_url = resolve_streamline_url();
        let tmp_dir = base_dir.join(".larp_tmp_streamline");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).map_err(|e| format!("create tmp dir: {e}"))?;
        let zip_path = tmp_dir.join("streamline.zip");

        set_step(state, base_prog + span * 0.65, "Downloading NVIDIA Streamline SDK...");
        push_log(state, format!("Downloading NVIDIA Streamline from {sl_url}..."));
        curl_download(&sl_url, &zip_path, b"PK")?;

        set_step(state, base_prog + span * 0.85, "Extracting Streamline DLLs...");
        let extracted = tmp_dir.join("extracted");
        extract_zip(&zip_path, &extracted)?;

        for &dll in STREAMLINE_DLLS {
            if let Some(found) = find_file_recursive(&extracted, dll) {
                fs::copy(&found, sl_dir.join(dll))
                    .map_err(|e| format!("copy {dll}: {e}"))?;
            }
        }
        let _ = fs::remove_dir_all(&tmp_dir);
        if !sl_dir.join("sl.interposer.dll").is_file() {
            return Err("sl.interposer.dll not found inside Streamline archive".to_owned());
        }
    }

    {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.configured_dlss = Some(dlss_dir.display().to_string());
    }
    set_step(state, base_prog + span, "NVIDIA DLSS + Streamline installed.");
    Ok(format!(
        "Installed NVIDIA DLSS -> {} & Streamline -> {}",
        dlss_dir.display(),
        sl_dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_specs(vendor: GpuVendor, name: &str) -> PcSpecs {
        PcSpecs {
            gpu_name: name.to_owned(),
            gpu_vendor: vendor,
            vram_gb: 16.0,
            cpu_name: "Test CPU".to_owned(),
            logical_cores: 16,
            ram_gb: 32.0,
            display_w: 3840,
            display_h: 2160,
            refresh_hz: 144,
        }
    }

    #[test]
    fn plan_selects_fsr_for_amd_intel_and_gtx() {
        let amd = RuntimePlan::for_specs(&sample_specs(GpuVendor::Amd, "AMD Radeon RX 9070 XT"));
        assert_eq!(amd.kinds, vec![RuntimeKind::D3d12, RuntimeKind::Fsr]);

        let intel = RuntimePlan::for_specs(&sample_specs(GpuVendor::Intel, "Intel Arc B580"));
        assert_eq!(intel.kinds, vec![RuntimeKind::D3d12, RuntimeKind::Fsr]);

        let gtx = RuntimePlan::for_specs(&sample_specs(GpuVendor::Nvidia, "NVIDIA GeForce GTX 1080 Ti"));
        assert_eq!(gtx.kinds, vec![RuntimeKind::D3d12, RuntimeKind::Fsr]);
    }

    #[test]
    fn plan_selects_dlss_for_nvidia_rtx() {
        let rtx = RuntimePlan::for_specs(&sample_specs(GpuVendor::Nvidia, "NVIDIA GeForce RTX 4090"));
        assert_eq!(rtx.kinds, vec![RuntimeKind::D3d12, RuntimeKind::Dlss]);
    }
}
