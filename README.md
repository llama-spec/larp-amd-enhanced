# larp-amd-enhanced

A high-performance **Xbox Series X|S → Windows 11 x64 compatibility and translation layer** built in Rust on top of Direct3D 12, with an AMD RDNA 4–focused shader optimizer, GPU submission pipeline improvements, and 1:1 HLSL shader replacements.

> **Disclaimer:** This repository is strictly a translation layer. It contains **no proprietary binaries, game code, or assets**. Users must supply their own legally obtained Xbox Series X|S executable and data files.

---

## 1. About the Project

`larp-amd-enhanced` is an AMD-tuned fork of `larp` (derived from [VIctory](https://github.com/Marvisak/VIctory), `GPL-3.0-or-later`) focused on closing the GPU and CPU overhead gap between console binaries and native Windows 11 Direct3D 12 hardware — without sacrificing visual fidelity.

### Key Enhancements Over Stock `larp`
- **DXIL Shader Compiler & Optimizer (`crates/larp-shader`)**
  - **Loop-Invariant Code Motion (`LICM`, `LARP_SHADER_OPT`)**: Identifies reducible natural loops innermost-first and hoists invariant pure ALU, `cb0` loads, uniform descriptor handle creation/annotation, read-only host-table loads (`t252`/`t253`), and must-execute read-only buffer loads to the loop preheader, followed by CSE/DCE cleanup.
  - **Hardware FP16 & Native ALU Lowering (`LARP_FAST_F16`, `LARP_FAST_ALU`, `LARP_FAST_FP`)**: Emits hardware `dx.op.legacyF32ToF16`, 1-op `FMax`/`FMin`/`Ibfe`/`Ubfe`/`FMad`, 4-op `med3`, and LLVM 3.7 `FastMathFlags`.
  - **Dominator-Based Descriptor Hoisting (`LARP_HOIST_DESCRIPTORS`)**: Hoists descriptor table/shift/stride/CBV setup out of hot inner paths.
- **RDNA 4 & GPU Submission Pipeline (`crates/larp-gpu`)**
  - **RDNA 4 BVH Fence Default (`bvh_fences=false`)**: Removes redundant per-build ray-tracing structure fences on RDNA 4, cutting BVH build time from `1.1–1.4 ms` down to `0.30–0.53 ms`.
  - **Higher In-Flight Late-Submit Headroom (`LARP_LATE_MOST=512`)**: Eliminates multi-millisecond submission stalls during heavy draw-call spikes.
  - **Single-Sort Connected-Component Copy Trimming & Direct Emission (`host.rs`)**: Replaced leaking per-buffer `BTreeMap` tracking and redundant sorts in `copy_send_refs` with a single-sort connected-component overlap trimmer and zero-allocation `CopyBufferRegion` emission — cutting `copy_trim` by **8×** (`3.94 ms` → `0.45–0.51 ms`) and `copy_send` by **3.3×** (`5.12 ms` → `1.36–1.58 ms`) at 11k+ draws.
  - **Parallel Background Texture Streaming (`texevents.rs`, `mips.rs`)**: Upgraded `larp-textures` from 1 CCD-pinned thread to a 4-worker pool (`LARP_TEXTURE_WORKERS`, default `4`) on unrestricted cores, and moved mip-handle D3D12 resource creation onto background streaming threads — cutting heavy-streaming `texture_send` in half (`4.39 ms` → `0.4–1.6 ms`) and reducing total heavy-scene CPU submit `prep` by **3.3×** (`11.78 ms` → `3.62 ms`).
  - **AMD `amdxc64` Stability Fixes**: Automatic exclusion of known problematic compiler triggers on RX 9000 series and clean `size_view_handle` handling.
  - **Profiler & Telemetry Additions**: Separate `layer: upscaler (FSR)` / `layer: upscaler (DLSS)` GPU timing zones (`LARP_CARD_TIMES=1`) and opt-in per-stage + sub-stage CPU submission profiling (`LARP_SUBMIT_PROFILE=1`).
- **1:1 HLSL Shader Replacements (`shaders/replace/`, `apps/larp/build.rs`)**
  - Exact, bit-accurate HLSL reconstructions of hot translated console shaders (depth-of-field CoC/bicubic upsample, 64×64 tile auto-exposure histogram, and alpha-tested foliage G-buffer shading with early cutout discard) compiled cleanly through `dxc.exe` with zero visual changes.
  - Compiles all 89 replacement shaders with `-Dprecise=` by default (override at build time with `LARP_REPLACE_PRECISE=1`), strips 5,829 SPIRV-Cross inlined `mul_legacy`/`-0` tie-breaker guards across 68 replacement shaders, and replaces software `mul_legacy`/ALU wrappers with native 1-op HLSL so `dxc` and `amdxc64` contract FMAs and cut register pressure.

---

## 2. Tested Hardware & Compatibility

### Verified Testbed
| Component | Specification |
|---|---|
| **CPU** | AMD Ryzen 9 9950X3D (16 cores / 32 threads, 3D V-Cache CCD `0–15`) |
| **GPU** | AMD Radeon RX 9070 XT (16 GB VRAM, RDNA 4, PCI `1002:7550`) |
| **GPU Driver** | AMD Adrenalin `32.0.32029.2010` |
| **RAM** | 32 GB DDR5 |
| **OS** | Windows 11 Pro 24H2 (Build `26100`, x64) |

### Most Compatible Hardware
- **Best Match (Primary Target):** **AMD Radeon RX 9000 Series (RDNA 4)** — RX 9070 XT, RX 9070, RX 9060 XT (16 GB VRAM recommended for full Series X profile; 8–12 GB for Series S profile). Native Wave64 scheduling, DXR 1.1 hardware ray tracing, and FSR 4 upscaling are tuned specifically around this architecture.
- **Also Supported:**
  - **AMD RDNA 3 (RX 7000 Series)** — 16 GB+ cards for Series X profile, 8–12 GB for Series S profile.
  - **NVIDIA RTX 30 / 40 / 50 Series** — supported via DLSS and the built-in `larp nv-profile --mb 2048` shader heap configuration.
  - **Minimum Requirements:** Windows 10/11 x64, D3D12 Feature Level 12_2 / Shader Model 6.6 + DXR 1.1 capable dedicated GPU, 16 GB+ system RAM (32 GB recommended).

---

## 3. Measured Performance & Settings

All measurements below were captured on the **RX 9070 XT + Ryzen 9 9950X3D** testbed with **1:1 console visual parity** (no visual downgrades).

### Test Configuration
| Setting | Value |
|---|---|
| **Internal → Output Resolution** | `2560×1440` → `3840×2160` (4K) |
| **Upscaler** | AMD FSR 4.1.2 Quality (`1.50×`) |
| **Hardware Ray Tracing** | **ON** (DXR 1.1 `RayQuery` + TLAS/BLAS builds) |
| **Frame Generation** | **OFF** |
| **Anti-Lag 2** | **OFF** |
| **Target Frame Rate** | `60 FPS` (`16.67 ms/frame`) |
| **Pipeline Wait Budget** | `LARP_PIPELINE_HOLD=all`, `LARP_PIPELINE_WAIT_MS=8` |

### Measured Results (RX 9070 XT)
| Build / Stage | Typical Scene (3.5k–6.5k draws) | Dense Scene (8k–11k+ draws) | CPU `prep` (11k draws) | Stability / Visuals |
|---|---:|---:|---:|---|
| **Baseline (Stock `4.5`)** | `33–35 FPS` (`26.6 ms` GPU) | `~28–31 FPS` | — | Baseline reference |
| **Enhanced (`v26`, current)** | **`50–56 FPS`** (`16.0–20.2 ms`, peaks **`57–60 FPS`**) | **`41–47 FPS`** (peaks **`51.7 FPS`** at 8.3k draws) | **`3.62 ms`** (down from `11.78 ms`) | **0 crashes, 0 dropped draws, 1:1 visuals** |

### Per-Pass Highlights (Measured via `LARP_CARD_TIMES=1` & `LARP_SUBMIT_PROFILE=1`)
- **BVH Builds (`layer: ray-tracing structure builds`)**: `1.1–1.4 ms` → **`0.30–0.53 ms`**
- **Foliage G-buffer Pixel Shader (`43fc2af1f70920f1`)**: `0.402 ms` → **`0.081–0.084 ms`** (**5× faster**)
- **Compute Passes (`39f0e9aeb156a61c`, `940c2635dc1312f4`, `87df99711607dd60`)**: **−50% to −75%** GPU time from `LICM` + native ALU/FP16 lowering.
- **CPU Copy Trimming (`copy_trim`)**: `3.94 ms` → **`0.45–0.51 ms`** (**8× faster**), cutting `copy_send` from `5.12 ms` → **`1.36–1.58 ms`**.
- **CPU Texture Streaming (`texture_send`)**: `4.39 ms` → **`0.4–1.6 ms`** via 4-worker `larp-textures` pool + background mip-handle D3D12 allocation.

---

## 4. How the Project Works

The translation layer maps an Xbox Series X|S user-mode environment onto native Windows 11 x64 and Direct3D 12 across a modular Rust workspace:

```text
Xbox Series X|S Binary (.exe + title DLLs)
        │
        ▼
┌───────────────────┐   Maps PE image into host address space, resolves
│   larp-loader     │   imports, applies binary patches & thread expansion
└────────┬──────────┘
         ▼
┌───────────────────┐   High-Level Emulation of Xbox/GDK OS APIs: memory,
│    larp-hle       │   threading, storage/DirectStorage, audio (XMA2/Opus),
└────────┬──────────┘   input (Raw Input M&K, DualSense/XInput HID)
         ▼
┌───────────────────┐   Translates console D3D12X command lists, heaps,
│    larp-gpu       │   descriptors, barriers, BVH builds, copy/graphics/
└────────┬──────────┘   compute queues, and FSR/DLSS upscaling to PC D3D12
         ▼
┌───────────────────┐   Decodes console shader bytecode → SSA IR →
│   larp-shader     │   optimization passes (DCE, CSE, LICM, descriptor
└────────┬──────────┘   hoisting, fast ALU/FP16) → valid DXIL 6.6 bitcode
         ▼
  Windows 11 D3D12 Driver (AMD amdxc64 / NVIDIA / Intel) → GPU
```

### Core Components
1. **Binary Loader & Runtime (`apps/larp`, `crates/larp-loader`)**: Loads the console PE executable and title DLLs into native x64 memory, binds HLE/host imports, manages persistent shader/DirectStorage caches, and coordinates multi-threaded render-list recording (`LARP_SUBRENDER_WORKERS`).
2. **OS & GDK High-Level Emulation (`crates/larp-hle`)**: Implements console memory management, synchronization primitives, DirectStorage decompression/caching, audio decoding/DSP reverb, and native Windows input (Raw Input mouse/keyboard + DualSense/DualShock 4 HID).
3. **D3D12X → PC D3D12 Translation (`crates/larp-gpu`)**: Reconstructs host resources, placed heaps, descriptor tables, resource-state barriers, and ray-tracing acceleration structures (`TLAS`/`BLAS`). Schedules uploads onto a dedicated copy queue, tracks cross-queue fences, supports 1:1 HLSL shader replacements (`shaders/replace/`), and hooks native FSR 4 / DLSS upscalers.
4. **Shader Translator & Optimizer (`crates/larp-shader`)**: Lifts console shader binaries into an internal IR, lowers instructions to native DXIL operations, runs multi-pass SSA optimizations (`DEAD`, `FOLD`, `REUSE`, `FACTS`, `LOADS`, `FIXED`, `FIRST`, `LICM`), and emits validated DXIL bitcode cached on disk for fast subsequent boots.

---

## 5. Recommended Launch Commands & What Each Option Does

### Best Performance Launch (Windows PowerShell)
Replace `<larp-dir>` with your `larp` runtime folder and `<title-dir>\title.exe` with your Xbox Series X|S executable:

```powershell
$env:LARP_FRAME_RATE="60"
$env:LARP_FSR_PATH="<larp-dir>\bin\fsr"
$env:LARP_DLSS_PATH="<larp-dir>\bin\dlss"
$env:LARP_PIPELINE_HOLD="all"
$env:LARP_PIPELINE_WAIT_MS="8"
$env:LARP_CACHE_DIR="<larp-dir>\cache"
$env:LARP_DATA_DIR="<larp-dir>\data"
$env:LARP_SHADER_REPLACE="<larp-dir>\bin\shader-replace"
& "<larp-dir>\bin\larp.exe" run --execute "<title-dir>\title.exe"
```

*(If running directly from a source build, point `LARP_SHADER_REPLACE` to `target\shader-replace` and run `target\release\larp.exe`.)*

### Optional: Save a Log File
Append `2>&1 | Tee-Object -FilePath "play.log"` to the final command to record console output while playing:

```powershell
& "<larp-dir>\bin\larp.exe" run --execute "<title-dir>\title.exe" 2>&1 | Tee-Object -FilePath "play.log"
```

### What Each Command & Variable Does

| Command / Variable | Value | What It Does |
|---|---|---|
| `larp.exe run` | Subcommand | Loads the console PE image and title DLLs, binds HLE/host imports, and prepares the D3D12 runtime. |
| `--execute` | Flag | Actually starts execution after binding (omitting `--execute` performs a dry-run loader/import check). |
| `LARP_FRAME_RATE` | `"60"` | Sets the target frame-rate cap (`60` = 60 FPS target). |
| `LARP_FSR_PATH` | `<larp-dir>\bin\fsr` | Points the layer to the AMD FidelityFX / FSR 4 upscaler DLL folder. |
| `LARP_DLSS_PATH` | `<larp-dir>\bin\dlss` | Points the layer to the NVIDIA DLSS upscaler DLL folder (for RTX GPUs). |
| `LARP_PIPELINE_HOLD` | `"all"` | Compiles cached/initial D3D12 pipelines up front before releasing input so startup traversal is stutter-free. |
| `LARP_PIPELINE_WAIT_MS` | `"8"` | Caps per-frame runtime pipeline compilation stalls to `8 ms` when new shaders are encountered. |
| `LARP_CACHE_DIR` | `<larp-dir>\cache` | Persistent disk cache for translated DXIL shaders and DirectStorage data (cuts warm boots to ~7 seconds). |
| `LARP_DATA_DIR` | `<larp-dir>\data` | Directory where virtual console storage and user save data are kept. |
| `LARP_SHADER_REPLACE` | `<larp-dir>\bin\shader-replace` | Directory of compiled 1:1 HLSL replacement `.dxil` shaders loaded in place of slow translated paths. |

### Built-In Tuning Defaults & Diagnostic Flags

These optimizations are **already enabled by default** in `larp-amd-enhanced` (no need to set them unless troubleshooting or benchmarking):

| Variable | Default | Purpose / Override |
|---|---|---|
| `LARP_SUBRENDER_WORKERS` | `8` | Parallel command-list recording worker threads (`8` is recommended on modern high-core CPUs; `5` matches native console count). |
| `LARP_TEXTURE_WORKERS` | `4` | Background texture detiling & D3D12 creation worker pool size (`1..=8`), running on unrestricted cores off the V-Cache CCD. |
| `LARP_SHADER_OPT` | `ALL` (`255`) | Bitmask of SSA shader passes (`DEAD`, `FOLD`, `REUSE`, `FACTS`, `LOADS`, `FIXED`, `FIRST`, `LICM=128`). Set `127` to disable `LICM` only. |
| `LARP_FAST_F16` / `LARP_FAST_ALU` / `LARP_FAST_FP` / `LARP_HOIST_DESCRIPTORS` | `1` (ON) | Hardware FP16 conversion, native 1-op ALU lowering, LLVM fast-math flags, and dominator-based descriptor hoisting. Set `0` to A/B test individually. |
| `LARP_LATE_MOST` | `512` | Max in-flight late-submission queue depth to prevent submission stalls during draw-call spikes. |
| `LARP_CARD_TIMES` | `0` (OFF) | Set `"1"` to log per-pass GPU timestamps (`~0.5 ms` profiling overhead — disable for normal play). |
| `LARP_SUBMIT_PROFILE` | `0` (OFF) | Set `"1"` to log per-stage CPU submission timings. |
| `LARP_REPLACE_PRECISE` | `0` (OFF) | Build-time flag (`cargo build`): set `"1"` to compile `shaders/replace/*.hlsl` with strict `precise` qualifiers instead of `-Dprecise=`. |

---

## Building from Source

### Requirements
- Windows 10/11 x64
- Rust toolchain (`rustup` / `cargo`, edition 2024 — `rustc 1.98+` / `stable`)
- Visual Studio 2022 C++ Build Tools (MSVC x64)
- Windows 10/11 SDK (`dxc.exe` for compiling `shaders/replace/*.hlsl`)

### Build
```powershell
cargo build --release -p larp
```

The compiled executable is written to `target\release\larp.exe`.

### Running Tests
```powershell
cargo test -p larp-shader --lib
```

---

## Credits & License

- Built on **[VIctory](https://github.com/Marvisak/VIctory)** and **`larp`** community work.
- Licensed under **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** — see [LICENSE](LICENSE).
