//! Generates our custom MISTY dark-indigo + periwinkle-violet 'L' icon (`larp.ico`)
//! and embeds it as the Windows executable icon resource of `larp-launcher.exe`
//! using MSVC's `rc.exe` (zero external crates).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write_ico_64(path: &Path) -> std::io::Result<()> {
    const W: usize = 64;
    const H: usize = 64;
    let pixel_bytes = W * H * 4;
    let mask_row_bytes = (W / 8).next_multiple_of(4);
    let mask_bytes = mask_row_bytes * H;
    let dib_size = 40 + pixel_bytes + mask_bytes;

    let mut out = Vec::with_capacity(6 + 16 + dib_size);
    // ICONDIR header
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    out.extend_from_slice(&1u16.to_le_bytes()); // count = 1

    // ICONDIRENTRY
    out.push(W as u8);
    out.push(H as u8);
    out.push(0); // color count
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bit count
    out.extend_from_slice(&(dib_size as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes()); // offset = 6 + 16

    // BITMAPINFOHEADER (height = 2 * H for XOR + AND masks)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(W as i32).to_le_bytes());
    out.extend_from_slice(&((H * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((pixel_bytes + mask_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    // Bottom-up BGRA pixels matching `make_larp_icon()` in main.rs
    for y_inv in 0..H {
        let y = H - 1 - y_inv;
        for x in 0..W {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = (fx - 32.0).abs() - 16.0;
            let dy = (fy - 32.0).abs() - 16.0;
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - 16.0;
            if dist > 0.5 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let alpha = ((0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
            let mut r = 20.0 + (fy / 64.0) * 10.0;
            let mut g = 20.0 + (fy / 64.0) * 8.0;
            let mut b = 32.0 + (fx / 64.0) * 16.0;
            if dist > -2.2 {
                r = 138.0;
                g = 124.0;
                b = 255.0;
            }
            let in_vert = (19.0..=29.0).contains(&fx) && (14.0..=50.0).contains(&fy);
            let in_horiz = (19.0..=47.0).contains(&fx) && (40.0..=50.0).contains(&fy);
            if in_vert || in_horiz {
                r = 138.0;
                g = 124.0;
                b = 255.0;
            }
            out.push(b.clamp(0.0, 255.0) as u8);
            out.push(g.clamp(0.0, 255.0) as u8);
            out.push(r.clamp(0.0, 255.0) as u8);
            out.push(alpha);
        }
    }

    // AND mask (all 0s since alpha channel carries transparency)
    out.resize(out.len() + mask_bytes, 0);
    fs::write(path, out)
}

fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut candidates: Vec<PathBuf> = fs::read_dir(kits)
        .ok()?
        .flatten()
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out_dir.join("larp.ico");
    let rc_path = out_dir.join("larp.rc");
    let res_path = out_dir.join("larp.res");

    if let Err(e) = write_ico_64(&ico_path) {
        println!("cargo:warning=Could not write larp.ico: {e}");
        return;
    }
    let escaped = ico_path.display().to_string().replace('\\', "\\\\");
    if let Err(e) = fs::write(&rc_path, format!("1 ICON \"{escaped}\"\r\n")) {
        println!("cargo:warning=Could not write larp.rc: {e}");
        return;
    }

    let Some(rc) = find_rc_exe() else {
        println!("cargo:warning=rc.exe not found; skipping embedded .ico resource");
        return;
    };
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();
    match status {
        Ok(s) if s.success() && res_path.is_file() => {
            println!("cargo:rustc-link-arg-bin=larp-launcher={}", res_path.display());
        }
        Ok(s) => println!("cargo:warning=rc.exe exited with {s}"),
        Err(e) => println!("cargo:warning=Could not run rc.exe: {e}"),
    }
}
