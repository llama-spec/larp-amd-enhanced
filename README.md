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
  - **Native Wave32 Metadata for High-VGPR Console Compute Shaders (`LARP_NATIVE_WAVE32`)**: Emits `WaveSize(32)` for high-VGPR (`>= 64` VGPR) Wave32 console compute programs so RDNA 4 avoids unnecessary Wave64 occupancy collapse while keeping low-VGPR compute passes at Wave64.
- **RDNA 4 & GPU Submission / Frame-Pacing Pipeline (`crates/larp-gpu`, `crates/larp-hle`)**
  - **RDNA 4 BVH Fence Default (`bvh_fences=false`)**: Removes redundant per-build ray-tracing structure fences on RDNA 4, cutting BVH build time from `1.1–1.4 ms` down to `0.30–0.53 ms`.
  - **Higher In-Flight Late-Submit Headroom (`LARP_LATE_MOST=512`)**: Eliminates multi-millisecond submission stalls during heavy draw-call spikes.
  - **Single-Sort Connected-Component Copy Trimming & Direct Emission (`host.rs`)**: Replaced leaking per-buffer `BTreeMap` tracking and redundant sorts in `copy_send_refs` with a single-sort connected-component overlap trimmer and zero-allocation `CopyBufferRegion` emission — cutting `copy_trim` by **8×** (`3.94 ms` → `0.45–0.51 ms`) and `copy_send` by **3.3×** (`5.12 ms` → `1.36–1.58 ms`) at 11k+ draws.
  - **Parallel Background Texture Streaming (`texevents.rs`, `mips.rs`)**: Upgraded `larp-textures` from 1 CCD-pinned thread to a 4-worker pool (`LARP_TEXTURE_WORKERS`, default `4`) on unrestricted cores, moved mip-handle D3D12 resource creation onto background streaming threads, and reused per-slice detile scratch buffers — cutting heavy-streaming `texture_send` in half (`4.39 ms` → `0.4–1.6 ms`) and reducing total heavy-scene CPU submit `prep` by **3.3×** (`11.78 ms` → `3.62 ms`).
  - **Gradual VRAM Heap Shedding & Kept-Mip Ceiling (`d3d12ma/`, `texheap.rs`, `cardmem.rs`, `mips.rs`)**: Dynamically scales kept empty D3D12MA heaps (`2..=12` blocks with `256 MiB` hysteresis, shedding at most `2` oldest empty heaps per tick via `SetSpareBlocks`), uses `8 MiB` blocks for the 4 KiB small-texture pool, and caps unused kept mip textures (`target/24`, `128..512 MiB` at `>= 11 GiB`, overridable via `LARP_KEPT_MIPS_MB`) to prevent VRAM overflow and PCIe shared-RAM paging. Includes opt-in 4-stage `LARP_DYNAMIC_VRAM=1` governor for 8–10 GB cards.
  - **Smooth 1% Lows & Frame Pacing (`frame.rs`, `slotfree.rs`, `pipeline/make.rs`, `host.rs`, `kernel.rs`)**: Sub-millisecond `sleep_then_spin` (`250 µs` spin tail) frame pacing, `O(1)` monotonic cursor in `slotfree.rs`, non-blocking quad-mask pipeline fallback (`LARP_QUAD_VARIANT_WAIT=1` to restore waiting), in-world `THREAD_PRIORITY_LOWEST` pipeline workers, default-on `LARP_COMPILE_ASYNC` (`=0` to disable; with `screen_pass()` guard), default-on untouched empty title command-list skipping (`LARP_SKIP_EMPTY_LISTS`), `64 KiB` command-list container cap (`LARP_LIST_KEEP_KB`), and `SetThreadPriority` clamping (`LARP_TITLE_PRIORITY_MAX=1`).
  - **AMD `amdxc64` Stability Fixes**: Automatic exclusion of known problematic compiler triggers on RX 9000 series and clean `size_view_handle` handling.
  - **Cold-Page Skip, Cull-First Sync & RAM Trimming (`cold_skip.rs`, `cullfirst.rs`, `xmem.rs`, `host.rs`, `allocators.rs`, `pipeline/make.rs`, `pager.rs`)**: Per-2 MiB chunk `O(1)` cold-page skipping in `copy_stale`, synchronous depth-pyramid/`BatchCull` compilation (`LARP_CULL_FIRST`), lazy `SEC_RESERVE` physical-page sections, `LARP_TITLE_MEMORY=title` working-set reporting, periodic idle aux-list/scratch/allocator trimming, resident warmup PSO cap (`LARP_DRAWN_PIPELINE_LIMIT`, default `5120`), and non-texture streaming category budget protection (`>= 85%`).
  - **Ray-Tracing Lifetime Quarantine & Water NaN Guards (`rt.rs`, `shaders/replace/`, `apps/larp/build.rs`)**: GPU-finish quarantine on RT triangle-positions pool ranges and prebuilt BLAS slabs (`RetiredRange`, `Slab::quarantined`), `TRIANGLES` transform-load hoisting, preserved `v_mul_legacy_f32` (`0 * Inf = 0`) on inline-RT/water replacements, and finite-sum guards on water compute passes.
  - **Xbox Fluent GUI Launcher (`apps/larp-launcher`)**: Standalone Windows GUI with a 4-step first-time setup walkthrough, 4 one-click GPU presets, all 103 F10 settings + all `LARP_*` engine switches, and a live setting inspector with FPS/VRAM/RAM impact meters.
  - **Profiler & Telemetry Additions**: Separate `layer: upscaler (FSR)` / `layer: upscaler (DLSS)` GPU timing zones (`LARP_CARD_TIMES=1`), live bottleneck `Limit` (`CPU`/`GPU`/`VRAM`) in the F9 overlay, and opt-in per-stage CPU submission profiling (`LARP_SUBMIT_PROFILE=1`).
- **1:1 HLSL Shader Replacements (`shaders/replace/`, `apps/larp/build.rs`)**
  - Exact, bit-accurate HLSL reconstructions of hot translated console shaders (depth-of-field CoC/bicubic upsample, 64×64 tile auto-exposure histogram, and alpha-tested foliage G-buffer shading with early cutout discard) compiled cleanly through `dxc.exe` with zero visual changes.
  - Compiles all 89 replacement shaders with `-Dprecise=` and strips SPIRV-Cross inlined `mul_legacy` / `-0` `min`/`max` software guards (`strip_legacy_guards()`, toggleable at build time via `LARP_REPLACE_PRECISE=1`), replaces software ALU wrappers in 6 compute shaders with native 1-op HLSL, and optimizes `191ecaed66eea3b1.compute.hlsl` (`[WaveSize(32)]`, hoisted static descriptor handles, and fused `Load4`/`Load2` buffer reads).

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
| **Pipeline Wait / Async** | `LARP_PIPELINE_HOLD=all`, `LARP_COMPILE_ASYNC=1`, `LARP_PIPELINE_WAIT_MS=1`, `LARP_EVEN_PACING=1` |

### Measured Results (RX 9070 XT)
| Build / Stage | Medium Scene (4.5k–7k draws) | Heavy Scene (7k–9.5k draws) | Extreme Scene (9.5k–12k+ draws) | Frame Pacing (`P99` / median Δframe) |
|---|---:|---:|---:|---|
| **Baseline (Stock `4.5`)** | `33–35 FPS` (`26.6 ms` GPU) | `~28–31 FPS` | `~25–28 FPS` | Baseline reference |
| **Enhanced (`v29`)** | `53.1 FPS` avg (`54.1` peak) | `46.5 FPS` avg (`51.6` peak) | `41.4 FPS` avg (`46.0` peak) | `P99 22.9–29.1 ms`, `0` dropped PSOs |
| **Enhanced (`v33`, current)** | **`53.5 FPS`** avg (`1.79 ms` prep) | **`50.5 FPS`** avg (`2.22 ms` prep) | **`46.7 FPS`** avg (`2.71 ms` prep; `41.1` at 10k+) | **`0/72` `prep>=4.5ms` spikes**, **`0` errors**, **`0` dropped PSOs** |

### Per-Pass Highlights (Measured via `LARP_CARD_TIMES=1` & `LARP_SUBMIT_PROFILE=1`)
- **BVH Builds (`layer: ray-tracing structure builds`)**: `1.1–1.4 ms` → **`0.30–0.53 ms`**
- **Foliage G-buffer Pixel Shader (`43fc2af1f70920f1`)**: `0.402 ms` → **`0.081–0.084 ms`** (**5× faster**)
- **Final 4K Pass (`7c649c422f6208e4`)**: `0.383 ms` → **`0.158–0.316 ms`** (`strip_legacy_guards` −468 LLVM ops, −41% `fcmp`)
- **Compute Passes (`191ecaed66eea3b1`, `2dc364df5d3278b8`, `39f0e9aeb156a61c`, `940c2635dc1312f4`)**: **−50% to −75%** GPU time from `LICM`, native ALU/FP16 lowering, `LARP_NATIVE_WAVE32`, and hoisted handles/`Load4` vectorization.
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

## 5. How to Start (Quick Start Guide)

### Option A: GUI Launcher (Recommended for All Users)

`larp-launcher.exe` gives you a clean Xbox-themed desktop dashboard with every F10 graphics option, every engine performance switch, plain-English explanations, and one-click presets — no PowerShell commands required.

1. **Download the release EXEs** (`larp.exe` and `larp-launcher.exe`) from the **Releases** page.
   - If you already have an existing runtime folder (with `data`, `cache`, `bin\fsr`, `bin\dlss`, `bin\shader-replace`), drop both EXEs right into that folder (or its `bin\` folder) — the launcher auto-detects everything automatically.
   - If you are starting fresh, drop both EXEs into any empty folder — the launcher will automatically create `.\data` and `.\cache` beside itself.
2. **Double-click `larp-launcher.exe`**. On first launch, the **4-Step Guided Setup** opens automatically:
   - **Step 1 — Select Your Game Executable**: Click **Browse** and pick your Xbox Series X|S `.exe` (all other folders are auto-detected or optional).
   - **Step 2 — Choose a Performance Preset**:
     - **Max FPS (8–12 GB GPU)**: FSR Performance, 1-level-down textures, low shadows/volumetrics/water, low RAM pipeline cap (`3072`).
     - **Balanced 60 FPS (Recommended)**: FSR Quality + `0.3` sharpening, 60 FPS even pacing, `LARP_TITLE_MEMORY=title`, `5120` pipeline cap, reduced pop-in.
     - **1:1 Console Fidelity**: Native console defaults across all 103 F10 options + FSR Quality and 60 FPS cap.
     - **Ultra + Low Pop-In (16 GB+ GPU)**: `2x` LOD distance, 8 HD vehicles, ultra imposters, high RT reflections, and `1024×512` water reflections.
   - **Step 3 — In-Game Hotkeys**:
     - **`F9`**: Toggle Performance Overlay (FPS, 1% low, RAM, VRAM, and live `Limit: GPU / CPU / VRAM` bottleneck indicator).
     - **`F10`**: Open the live in-game Graphics Menu.
     - **`Alt + Enter`**: Toggle Borderless Fullscreen / Windowed.
   - **Step 4 — Finish & PLAY**: Saves `launcher.ini` and `settings.ini` and launches immediately.
3. **Fine-Tuning Anytime**: Hover over any option in **Performance**, **Display & Upscaling**, or **Graphics & RT** to view its **FPS / VRAM / RAM impact meters** and tuning advice in the right-hand inspector panel. You can also click **Copy PowerShell** on the Home screen to export your exact CLI command.

---

### Option B: Command-Line Launch (Windows PowerShell)
Replace `<larp-dir>` with your `larp` runtime folder and `<title-dir>\title.exe` with your Xbox Series X|S executable:

```powershell
$env:LARP_FRAME_RATE="60"
$env:LARP_EVEN_PACING="1"
$env:LARP_PERF_OVERLAY="1"
$env:LARP_TITLE_MEMORY="title"
$env:LARP_FSR_PATH="<larp-dir>\bin\fsr"
$env:LARP_DLSS_PATH="<larp-dir>\bin\dlss"
$env:LARP_PIPELINE_HOLD="all"
$env:LARP_COMPILE_ASYNC="1"
$env:LARP_PIPELINE_WAIT_MS="4"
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
| `LARP_EVEN_PACING` | `"1"` | Enforces even inter-frame spacing (paired with sub-millisecond `sleep_then_spin`) so late frames never trigger short catch-up judder. |
| `LARP_FSR_PATH` | `<larp-dir>\bin\fsr` | Points the layer to the AMD FidelityFX / FSR 4 upscaler DLL folder. |
| `LARP_DLSS_PATH` | `<larp-dir>\bin\dlss` | Points the layer to the NVIDIA DLSS upscaler DLL folder (for RTX GPUs). |
| `LARP_PIPELINE_HOLD` | `"all"` | Compiles cached/initial D3D12 pipelines up front before releasing input so startup traversal is stutter-free. |
| `LARP_COMPILE_ASYNC` | default on, `"0"` to disable | Compiles in-world non-screen, non-lasting graphics PSOs asynchronously on lowest-priority workers (`0 ms` draw stall; compute/screen/bake passes stay synchronous). |
| `LARP_PIPELINE_WAIT_MS` | `"1"` or `"8"` | Per-frame worker-only wait cap (ms) for non-screen graphics PSOs (`"1"` minimizes hitches; `"8"` reduces pop-in; unset/`"0"` blocks until compiled). |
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
| `LARP_FAST_F16` / `LARP_FAST_ALU` / `LARP_FAST_FP` / `LARP_HOIST_DESCRIPTORS` / `LARP_NATIVE_WAVE32` | `1` (ON) | Hardware FP16 conversion, native 1-op ALU lowering, LLVM fast-math flags, dominator-based descriptor hoisting, and native `WaveSize(32)` metadata for high-VGPR Wave32 compute shaders. Set `0` to A/B test individually. |
| `LARP_SKIP_EMPTY_LISTS` | `1` (ON) | Skips submitting untouched empty title-owned command lists (never internal layer lists). Set `0` to disable. |
| `LARP_LIST_KEEP_KB` | `64` | Retained per-container capacity ceiling (KiB) across host command-list resets. |
| `LARP_TITLE_PRIORITY_MAX` | `1` | Clamps non-`TIME_CRITICAL` title `SetThreadPriority` requests to `<= ABOVE_NORMAL` so title workers cannot preempt GPU submit/pacing threads (`off` disables). |
| `LARP_QUAD_VARIANT_WAIT` | `0` (OFF) | Non-lasting quad-mask variants fall back to their base pipeline while compiling in the background (`1` restores blocking waits). |
| `LARP_KEPT_MIPS_MB` | auto (`128..512`) | Override kept unused mip texture ceiling in MiB (`0` disables keeping unused mips). |
| `LARP_DYNAMIC_VRAM` | `0` (OFF) | Opt-in (`1`) 4-stage DXGI VRAM pressure governor for tighter 8–10 GB GPUs. |
| `LARP_LATE_MOST` | `512` | Max in-flight late-submission queue depth to prevent submission stalls during draw-call spikes. |
| `LARP_CARD_TIMES` | `0` (OFF) | Set `"1"` to log per-pass GPU timestamps (`~0.5 ms` profiling overhead — disable for normal play). |
| `LARP_SUBMIT_PROFILE` | `0` (OFF) | Set `"1"` to log per-stage CPU submission timings. |
| `LARP_REPLACE_PRECISE` | `0` (OFF) | Build-time flag (`cargo build`): set `"1"` to compile `shaders/replace/*.hlsl` with strict `precise` qualifiers and keep SPIRV-Cross `mul_legacy` / `-0` guards. |

---

## Building from Source

### Requirements
- Windows 10/11 x64
- Rust toolchain (`rustup` / `cargo`, edition 2024 — `rustc 1.98+` / `stable`)
- Visual Studio 2022 C++ Build Tools (MSVC x64)
- Windows 10/11 SDK (`dxc.exe` for compiling `shaders/replace/*.hlsl`)

### Build
```powershell
cargo build --release -p larp -p larp-launcher
```

The compiled executables are written to `target\release\larp.exe` and `target\release\larp-launcher.exe`.

### Running Tests
```powershell
cargo test -p larp-gpu --lib
cargo test -p larp-hle --lib
cargo test -p larp-shader --lib
cargo test -p larp-launcher
```

---

## Credits & License

- Built on **[VIctory](https://github.com/Marvisak/VIctory)**, **`larp`**, and **[MiniXS](https://github.com/Androtim/MiniXS)** community work (`GPL-3.0-or-later`).
- Licensed under **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** — see [LICENSE](LICENSE).
