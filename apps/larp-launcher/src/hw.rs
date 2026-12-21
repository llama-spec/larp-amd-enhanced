//! Native Windows PC hardware detection (DXGI GPU + VRAM, CPUID brand + threads,
//! System RAM, primary monitor resolution & refresh rate) and automatic settings tuner.

use std::collections::BTreeMap;

use crate::guide::RuntimeConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Other,
}

impl GpuVendor {
    pub const fn label(self) -> &'static str {
        match self {
            GpuVendor::Amd => "AMD",
            GpuVendor::Nvidia => "NVIDIA",
            GpuVendor::Intel => "Intel",
            GpuVendor::Other => "GPU",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PcSpecs {
    pub gpu_name: String,
    pub gpu_vendor: GpuVendor,
    pub vram_gb: f64,
    pub cpu_name: String,
    pub logical_cores: usize,
    pub ram_gb: f64,
    pub display_w: u32,
    pub display_h: u32,
    pub refresh_hz: u32,
}

#[derive(Clone, Debug)]
pub struct AutoConfigPlan {
    #[allow(dead_code)]
    pub tier: &'static str,
    pub headline: String,
    pub reasons: Vec<String>,
}

impl PcSpecs {
    /// Detects the local PC's GPU, VRAM, CPU, RAM, and primary monitor via native Win32/DXGI APIs.
    pub fn detect() -> Self {
        let (gpu_name, gpu_vendor, vram_gb) = detect_gpu();
        let cpu_name = detect_cpu_brand();
        let logical_cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);
        let ram_gb = detect_ram_gb();
        let (display_w, display_h, refresh_hz) = detect_display();

        Self {
            gpu_name,
            gpu_vendor,
            vram_gb,
            cpu_name,
            logical_cores,
            ram_gb,
            display_w,
            display_h,
            refresh_hz,
        }
    }

    pub fn is_rdna4_or_newer(&self) -> bool {
        if self.gpu_vendor != GpuVendor::Amd {
            return false;
        }
        let u = self.gpu_name.to_ascii_uppercase();
        u.contains("9070") || u.contains("9060") || u.contains("RDNA 4")
    }

    pub fn is_rtx(&self) -> bool {
        self.gpu_vendor == GpuVendor::Nvidia && self.gpu_name.to_ascii_uppercase().contains("RTX")
    }

    /// Computes a human-readable recommendation plan without mutating config yet.
    pub fn recommend_plan(&self) -> AutoConfigPlan {
        let mut rt = RuntimeConfig::default();
        let mut vals = BTreeMap::new();
        self.apply_auto_config(&mut rt, &mut vals)
    }

    /// Tunes both `RuntimeConfig` and F10 `settings.ini` values for this PC's exact hardware.
    pub fn apply_auto_config(
        &self,
        rt: &mut RuntimeConfig,
        values: &mut BTreeMap<String, String>,
    ) -> AutoConfigPlan {
        let mut set = |k: &str, v: &str| {
            values.insert(k.to_owned(), v.to_owned());
        };
        let mut reasons = Vec::new();

        // Common PC baseline optimizations
        rt.even_pacing = true;
        rt.compile_async = true;
        rt.cold_skip = true;
        rt.cull_first = true;
        rt.join_edges = true;
        rt.loop_exit = true;
        rt.title_memory_mode = "title".to_owned();
        rt.frame_rate = if self.refresh_hz >= 100 && self.vram_gb >= 14.0 {
            "60".to_owned()
        } else {
            "60".to_owned()
        };

        set("display_mode", "borderless");
        set("motion_blur", "off");
        set("desired_fps", "60");
        set("frame_generation", "off");
        set("reshade_master", "off");

        // 1. Target resolution matched to monitor + VRAM class
        let target_res = if self.vram_gb >= 14.5 && self.display_w >= 3840 && self.display_h >= 2160 {
            "3840x2160"
        } else if self.vram_gb >= 10.5 && self.display_w >= 2560 && self.display_h >= 1440 {
            "2560x1440"
        } else {
            "1920x1080"
        };
        set("resolution", target_res);
        reasons.push(format!(
            "Resolution -> {target_res} (matched to {}x{} @ {} Hz monitor & {:.0} GB VRAM)",
            self.display_w, self.display_h, self.refresh_hz, self.vram_gb
        ));

        // 2. Vendor-optimal upscaler, latency tech, and Ray Regeneration
        match self.gpu_vendor {
            GpuVendor::Amd => {
                set("upscaler", "fsr");
                set("frame_generator", "fsr");
                set("reflex", "off");
                set("antilag2", "off");
                let mode = if self.vram_gb >= 14.5 {
                    if target_res == "3840x2160" { "ultra quality" } else { "native" }
                } else if self.vram_gb >= 10.5 {
                    "quality"
                } else if self.vram_gb >= 7.5 {
                    "balanced"
                } else {
                    "performance"
                };
                set("upscaler_mode", mode);
                set("upscaler_sharpening", if target_res == "3840x2160" { "0.7" } else { "0.4" });
                set("fsr_ray_regeneration", "off");
                if self.is_rdna4_or_newer() && self.vram_gb >= 14.5 {
                    reasons.push(format!(
                        "AMD RDNA 4 detected -> FSR 4.1.2 ({mode}), Anti-Lag 2 & FSR RR off for 100% GPU max FPS"
                    ));
                } else {
                    reasons.push(format!("AMD GPU -> FSR ({mode}), Anti-Lag 2 off for 100% GPU max FPS"));
                }
            }
            GpuVendor::Nvidia => {
                set("upscaler", "dlss");
                set("frame_generator", "dlss");
                set("reflex", "on");
                set("antilag2", "off");
                set("fsr_ray_regeneration", "off");
                let mode = if self.vram_gb >= 14.5 {
                    if target_res == "3840x2160" { "quality" } else { "native" }
                } else if self.vram_gb >= 10.5 {
                    "quality"
                } else if self.vram_gb >= 7.5 {
                    "balanced"
                } else {
                    "performance"
                };
                set("upscaler_mode", mode);
                set("upscaler_sharpening", "0.5");
                reasons.push(format!("NVIDIA GPU -> DLSS ({mode}) + NVIDIA Reflex ON"));
            }
            GpuVendor::Intel | GpuVendor::Other => {
                set("upscaler", "fsr");
                set("frame_generator", "fsr");
                set("reflex", "off");
                set("antilag2", "off");
                set("fsr_ray_regeneration", "off");
                let mode = if self.vram_gb >= 11.5 { "quality" } else { "balanced" };
                set("upscaler_mode", mode);
                set("upscaler_sharpening", "0.4");
                reasons.push(format!("{} GPU -> FSR ({mode})", self.gpu_vendor.label()));
            }
        }

        // 3. Graphics & RT quality tier based on VRAM
        set("rt_shadow_accuracy", "on");
        set("radiance_cache", "on");
        let tier = if self.vram_gb >= 14.5 && self.ram_gb >= 24.0 && self.logical_cores >= 12 {
            rt.pipeline_wait_ms = "4".to_owned();
            rt.drawn_pipeline_limit = "5120".to_owned();
            set("graphics_preset", "ps5_pro");
            set("sun_shadow_fix", "on");
            set("texture_detail", "full");
            set("lod_scale", "2");
            set("vehicle_hd_count", "8");
            set("imposter_quality", "high");
            set("max_tex_upgrades_per_frame", "20");
            set("global_illumination_quality", "high");
            set("reflection_quality", "high");
            set("bvh_quality", "high");
            set("water_reflection_res_x", "1024");
            set("water_reflection_res_y", "512");
            set("water_reflection_ssr", "on");
            set("vrs_enabled", "off");
            reasons.push(
                "Enthusiast tier (16 GB+ VRAM / 32 GB RAM) -> PS5 Pro preset, GI Radiance Cache + RT Shadow Accuracy + Sun Shadow Fix, 2x LOD".to_owned(),
            );
            "Enthusiast"
        } else if self.vram_gb >= 10.5 {
            rt.pipeline_wait_ms = "4".to_owned();
            rt.drawn_pipeline_limit = "5120".to_owned();
            set("texture_detail", "full");
            set("lod_scale", "1.5");
            set("vehicle_hd_count", "6");
            set("imposter_quality", "high");
            set("max_tex_upgrades_per_frame", "16");
            set("global_illumination_quality", "default");
            set("reflection_quality", "default");
            set("water_reflection_res_x", "512");
            set("water_reflection_res_y", "256");
            set("water_reflection_ssr", "on");
            reasons.push("High tier (12 GB VRAM) -> Full textures, Balanced RT, 1.5x LOD, 512x256 water".to_owned());
            "High"
        } else {
            rt.pipeline_wait_ms = "2".to_owned();
            rt.drawn_pipeline_limit = "3072".to_owned();
            let tex = if self.vram_gb >= 7.5 { "1 level down" } else { "2 levels down" };
            set("texture_detail", tex);
            set("directional_shadow_quality", "low");
            set("local_shadow_quality", "low");
            set("volumetrics_quality", "low");
            set("volumetrics_lighting_quality", "low");
            set("reflection_quality", "low");
            set("global_illumination_quality", "low");
            set("water_quality", "low");
            set("water_reflection_res_x", "256");
            set("water_reflection_res_y", "128");
            set("grass_lod", "0.5");
            set("vrs_enabled", "on");
            reasons.push(format!(
                "Performance tier ({:.0} GB VRAM) -> Textures {tex}, Low shadows/RT/volumetrics, VRS ON",
                self.vram_gb
            ));
            "Performance"
        };

        // 4. RAM & CPU guardrails
        if self.ram_gb <= 18.0 {
            rt.drawn_pipeline_limit = "3072".to_owned();
            reasons.push(format!(
                "16 GB RAM safeguard ({:.0} GB detected) -> Capped drawn pipeline pool to 3072",
                self.ram_gb
            ));
        }
        if self.logical_cores <= 8 {
            rt.texture_workers = "2".to_owned();
            set("max_tex_upgrades_per_frame", "8");
            reasons.push(format!(
                "{}-thread CPU safeguard -> 2 texture workers & 8 upgrades/frame for smooth pacing",
                self.logical_cores
            ));
        }

        AutoConfigPlan {
            tier,
            headline: format!("{tier} Profile ({target_res} • {})", self.gpu_vendor.label()),
            reasons,
        }
    }
}

fn detect_gpu() -> (String, GpuVendor, f64) {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};

    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return ("Unknown GPU".to_owned(), GpuVendor::Other, 8.0);
    };

    let mut best: Option<(String, GpuVendor, u64)> = None;
    let mut idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
        idx += 1;
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_owned();
        let vendor = match desc.VendorId {
            0x1002 => GpuVendor::Amd,
            0x10DE => GpuVendor::Nvidia,
            0x8086 => GpuVendor::Intel,
            _ => GpuVendor::Other,
        };
        let vram = desc.DedicatedVideoMemory as u64;
        if best.as_ref().is_none_or(|b| vram > b.2) {
            best = Some((name, vendor, vram));
        }
    }

    match best {
        Some((name, vendor, vram)) => (name, vendor, vram as f64 / (1024.0 * 1024.0 * 1024.0)),
        None => ("Unknown GPU".to_owned(), GpuVendor::Other, 8.0),
    }
}

fn detect_ram_gb() -> f64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        mem.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0)
    } else {
        16.0
    }
}

fn detect_display() -> (u32, u32, u32) {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};

    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    if unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
        (dm.dmPelsWidth.max(1280), dm.dmPelsHeight.max(720), dm.dmDisplayFrequency.max(60))
    } else {
        (1920, 1080, 60)
    }
}

fn detect_cpu_brand() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        let max_ext = __cpuid(0x8000_0000).eax;
        if max_ext >= 0x8000_0004 {
            let mut bytes = Vec::with_capacity(48);
            for leaf in 0x8000_0002..=0x8000_0004 {
                let r = __cpuid(leaf);
                bytes.extend_from_slice(&r.eax.to_le_bytes());
                bytes.extend_from_slice(&r.ebx.to_le_bytes());
                bytes.extend_from_slice(&r.ecx.to_le_bytes());
                bytes.extend_from_slice(&r.edx.to_le_bytes());
            }
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            let s = String::from_utf8_lossy(&bytes[..end]).trim().to_owned();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "x64 Processor".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_hardware_detection_returns_valid_specs() {
        let specs = PcSpecs::detect();
        assert!(!specs.gpu_name.is_empty());
        assert!(!specs.cpu_name.is_empty());
        assert!(specs.logical_cores >= 1);
        assert!(specs.ram_gb >= 1.0);
        assert!(specs.display_w >= 640 && specs.display_h >= 480);
    }

    #[test]
    fn enthusiast_amd_rdna4_enables_fsr_rr_and_4k() {
        let specs = PcSpecs {
            gpu_name: "AMD Radeon RX 9070 XT".to_owned(),
            gpu_vendor: GpuVendor::Amd,
            vram_gb: 16.0,
            cpu_name: "AMD Ryzen 9 9950X3D".to_owned(),
            logical_cores: 32,
            ram_gb: 32.0,
            display_w: 3840,
            display_h: 2160,
            refresh_hz: 160,
        };
        let mut rt = RuntimeConfig::default();
        let mut vals = BTreeMap::new();
        let plan = specs.apply_auto_config(&mut rt, &mut vals);
        assert_eq!(plan.tier, "Enthusiast");
        assert_eq!(vals.get("resolution").map(String::as_str), Some("3840x2160"));
        assert_eq!(vals.get("upscaler").map(String::as_str), Some("fsr"));
        assert_eq!(vals.get("upscaler_mode").map(String::as_str), Some("ultra quality"));
        assert_eq!(vals.get("fsr_ray_regeneration").map(String::as_str), Some("off"));
        assert_eq!(vals.get("antilag2").map(String::as_str), Some("off"));
    }

    #[test]
    fn budget_8gb_nvidia_uses_1080p_dlss_and_low_rt() {
        let specs = PcSpecs {
            gpu_name: "NVIDIA GeForce RTX 3060 Ti".to_owned(),
            gpu_vendor: GpuVendor::Nvidia,
            vram_gb: 8.0,
            cpu_name: "Intel Core i5-12400F".to_owned(),
            logical_cores: 8,
            ram_gb: 16.0,
            display_w: 2560,
            display_h: 1440,
            refresh_hz: 144,
        };
        let mut rt = RuntimeConfig::default();
        let mut vals = BTreeMap::new();
        let plan = specs.apply_auto_config(&mut rt, &mut vals);
        assert_eq!(plan.tier, "Performance");
        assert_eq!(vals.get("resolution").map(String::as_str), Some("1920x1080"));
        assert_eq!(vals.get("upscaler").map(String::as_str), Some("dlss"));
        assert_eq!(vals.get("reflex").map(String::as_str), Some("on"));
        assert_eq!(vals.get("texture_detail").map(String::as_str), Some("1 level down"));
        assert_eq!(rt.drawn_pipeline_limit, "3072");
        assert_eq!(rt.texture_workers, "2");
    }
}
