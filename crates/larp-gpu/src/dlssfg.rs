//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, through NVIDIA Streamline
//! ([`crate::streamline`]), or AMD's FSR frame generation
//! ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where Streamline is loaded
//! and offers it, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! The two differ in who shows the frames. With DLSS, Streamline does: the
//! swap chain is its proxy, a frame's camera and inputs are given to it
//! ([`streamline_frame`]) and the title's present, made as it always is,
//! becomes the generated frames and the title's own, each shown at its time
//! by Streamline's pacing. With FSR the layer does: the context is made and
//! driven through AMD's runtime ([`crate::ffx`]), it writes into pictures of
//! ours, and a thread of ours shows them (below). Both need the same three
//! things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! With FSR, at a present the frames between the last picture and this one
//! are generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! An early next present waits for the kept picture before reusing its textures.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - FSR on: the presenting side ([`Presenting`]) is made there and the
//!   pacer started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the context is
//!   made at the first frame with inputs;
//! - FSR off: what waits of the last frame is caught up with, our lists are
//!   retired as their fences complete, and the presenting side, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]); it keeps its resources
//!   while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE, D3D12_COMMAND_QUEUE_PRIORITY_NORMAL,
    D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12CommandQueue,
    ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, THREAD_PRIORITY_HIGHEST, WaitForSingleObject,
};
use windows::core::Interface;

use crate::host::{Host, HostList, transition};
use crate::object::This;

/// The most frames generated to one of the title's (5x on FSR 4 ML MFG).
const MOST_GENERATED: u32 = 4;

/// The most frames DLSS (Streamline) generates to one of the title's (4x).
const DLSS_MOST_GENERATED: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state DLSS-side pictures rest in between lists.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state FSR pictures rest in between lists so graphics copy, async compute
/// generation, and graphics presentation share one D3D12-valid cross-queue state.
const FSR_PICTURE_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;

/// The state our copies of the planes over the picture rest in between
/// graphics-queue copy and `present_queue` UI composition (`COMMON` so both
/// queues share a D3D12-valid cross-queue resting state).
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: up to 4 (5x) via our native
/// DX12 `mlfi_{4k,8k}_pass190` warped multi-frame generation hook (`crate::fsrfg_mfg`).
const FSR_MOST: u32 = MOST_GENERATED;

/// Whether FSR FG runs its 191-pass MLFI compute workload on a dedicated
/// D3D12 `COMPUTE` queue overlapping the title's next frame on `GRAPHICS`
/// (PengVIn 0.3.2 `AsyncFsr` architecture). Defaults ON; set
/// `LARP_FSR_FG_ASYNC=0` to force synchronous graphics-queue execution.
fn fsr_async_compute_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_FSR_FG_ASYNC")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through Streamline ([`crate::streamline`]), which also
    /// shows the frames.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
}

impl Generator {
    const BOTH: [Generator; 2] = [Generator::Dlss, Generator::Fsr];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 XeSS,
/// 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 2] = [OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 2] = [OnceLock::new(), OnceLock::new()];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's, the highest
/// Streamline has said with its frame generation on (0: not said yet).
/// [`prepare`] asks before the swap chain is made, when Streamline may not
/// know. Only ever raised ([`raise_most`]), while an explicit driver step-down
/// cap (`streamline::stepped_down_max`) acts as a hard ceiling.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// Takes `most`, a count Streamline just said, into `known` only where it
/// is more: a transient 1 (or 0) on resume or on a first poll never lowers
/// a 4x it said before.
fn raise_most(known: &AtomicU32, most: u32) {
    known.fetch_max(most, Relaxed);
}

/// `offered`, what [`prepare`] found for `generator`, or for DLSS what
/// Streamline has said since (capped only if Streamline explicitly stepped down).
fn most_now(generator: Generator, offered: u32) -> u32 {
    let base = most_for(generator, offered, DLSS_MOST.load(Relaxed));
    match (generator, crate::streamline::stepped_down_max()) {
        (Generator::Dlss, Some(cap)) => base.min(cap),
        _ => base,
    }
}

/// For DLSS the more of `offered` and `said` (what Streamline has said,
/// 0 not yet), held to [`DLSS_MOST_GENERATED`]: a later lower report never takes
/// back an offered multiplier. For FSR `offered` (up to 5x).
fn most_for(generator: Generator, offered: u32, said: u32) -> u32 {
    match generator {
        Generator::Dlss => offered.max(said).min(DLSS_MOST_GENERATED),
        Generator::Fsr => offered.min(FSR_MOST),
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, no Streamline, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 XeSS; `None`: the default, DLSS
/// where it can generate, else FSR), from any thread at any time; taken at the
/// title's next present (XeSS is picked up at startup by [`crate::xefg`]).
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=3)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// Multiplier (`2..=4`) requested via `settings.ini` when `frame_generator = xess`
/// (`3`) and `frame_generation` is non-zero (`1..=4` generated frames, clamped to XeSS's 4x max), else `0`.
pub(crate) fn asked_xess_multiplier() -> u32 {
    if ASKED_GENERATOR.load(Relaxed) != 3 {
        return 0;
    }
    let generated = ASKED.load(Relaxed);
    if generated >= 1 { generated.min(3) + 1 } else { 0 }
}

fn unavailable_status(why: &str) -> String {
    if let Some(reason) = why
        .strip_prefix("DLSS: ")
        .and_then(|s| s.strip_prefix(crate::streamline::SUPPORT_RESULT))
    {
        return format!("DLSS error {reason}.");
    }
    format!("Not there: {why}.")
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if crate::xefg::presents() {
        let cap_note = match crate::xefg::capped() {
            Some((req, cap)) => format!(" ({req}x requested; Intel caps XeSS FG at {cap}x on non-Intel GPUs — 3x/4x require Intel Arc)"),
            None => String::new(),
        };
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen at startup){cap_note}; these entries count in a run without it.")
            }
            None => format!("Intel XeSS frame generation is on (chosen at startup){cap_note}, waiting for the upscaler's frames; these entries count in a run without it."),
        };
    }
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        return "XeSS frame generation is unavailable. Enable it at startup with libxess_fg.dll and libxell.dll installed.".to_owned();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return unavailable_status(&why),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = asked.min(most);
    let active = (running(), generated_each()) == (Some(generator), count);
    if generator == Generator::Dlss {
        return dlss_status(asked, most, active.then(|| SL_PRESENTS.load(Relaxed)));
    }
    let mut said = if active {
        format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version())
    } else {
        format!("{}: taken at the title's next present.", generator.name())
    };
    if asked > most {
        said.push_str(&format!(" Its most is {}x.", most + 1));
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
/// For XeSS, 0 (FSR's, which turns the layer's generation off): that is
/// Intel's swap chain (`crate::xefg`), taken at startup, and the layer's
/// own generators never stand in for it.
fn wanted() -> (Generator, u32) {
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        return (Generator::Fsr, 0);
    }
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(most_now(generator, *most))),
        _ => (generator, 0),
    }
}

/// Whether DLSS Frame Generation through Streamline is currently requested.
pub(crate) fn dlss_wanted() -> bool {
    !crate::xefg::on() && {
        let (generator, count) = wanted();
        generator == Generator::Dlss && count != 0
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off). A stopped side
/// can still own in-flight submissions.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::BOTH {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames DLSS generates to one of the title's, or why it is not
/// there: Streamline with its frame generation, which it loads only on a
/// card and driver that support it.
fn available_dlss() -> Result<u32, String> {
    if !crate::streamline::active() {
        return Err(crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned()));
    }
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    // The MFG Unlocker generates up to 4x whatever Streamline reports (#198).
    if crate::streamline::mfg_unlocker_loaded() {
        return Ok(DLSS_MOST_GENERATED);
    }
    // One until Streamline says more ([`DLSS_MOST`]).
    Ok(crate::streamline::dlssg_state().map_or(1, |(_, _, most)| most.clamp(1, DLSS_MOST_GENERATED)))
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    made_for: [D3D12_RESOURCE_DESC; 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
    consumed: crate::framewarp::ConsumedInput,
    // An NR activation and its dispatch. Zero means NR was inactive.
    serial: u64,
    nr_epoch: u64,
}

/// A slot with no references outside the pool is safe to write again.
/// Sized with headroom for record-ahead lists, submitted inputs, and pacer/SL holds.
const COPY_SLOTS: usize = 12;
static COPIES: Mutex<Vec<Arc<InputCopies>>> = Mutex::new(Vec::new());

#[derive(Debug, PartialEq, Eq)]
enum CopySlot {
    Reuse(usize),
    Replace(usize),
    New,
}

fn copy_slot<T>(pool: &[Arc<T>], fits: impl Fn(&T) -> bool) -> Option<CopySlot> {
    let mut idle = None;
    for (index, copies) in pool.iter().enumerate() {
        if Arc::strong_count(copies) == 1 {
            if fits(copies) {
                return Some(CopySlot::Reuse(index));
            }
            idle = Some(index);
        }
    }
    idle.map(CopySlot::Replace).or_else(|| (pool.len() < COPY_SLOTS).then_some(CopySlot::New))
}

/// Inputs by title list until submission, or `None` if the upscale or
/// the input copy failed.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

// Deferred retirement and capture epochs adapted from @fantastic-candy, #2918.
// PENDING serializes queue changes and pose publication, in that order.
// COPIES never nests with PENDING. A recorder may outlive a generator switch.
static INPUT_EPOCH: AtomicU64 = AtomicU64::new(0);
static CAPTURE_DIRTY: AtomicBool = AtomicBool::new(false);
static TRIM: AtomicBool = AtomicBool::new(false);

fn current_inputs<'a, T>(lock: &'a Mutex<T>, epoch: &AtomicU64, captured: u64) -> Option<MutexGuard<'a, T>> {
    let guard = held(lock);
    (epoch.load(Acquire) == captured).then_some(guard)
}

/// The last submitted dispatch, until present. Some(None) is an explicit
/// miss: a recovery before that same present cannot reuse pre-miss history.
static SUBMITTED: Mutex<Option<Option<Inputs>>> = Mutex::new(None);

fn take_submitted() -> Option<Inputs> {
    let submitted = held(&SUBMITTED).take();
    if matches!(submitted, Some(None)) && crate::framewarp::active() {
        crate::framewarp::missed_present();
    }
    submitted.flatten()
}

/// `None` means no earlier dispatch. A failed copy, like an explicit cut,
/// breaks continuity even if a later dispatch supplies usable resources.
fn carry_reset<T>(
    previous: Option<&mut Option<T>>,
    next: &mut Option<T>,
    reset: impl Fn(&mut T) -> &mut bool,
) {
    if let (Some(prior), Some(input)) = (previous, next) {
        *reset(input) |= prior.as_mut().is_none_or(|earlier| *reset(earlier));
    }
}

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static GENERATED_PRESENTED: AtomicU64 = AtomicU64::new(0);
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static CANCELED: AtomicU64 = AtomicU64::new(0);
static UNDELIVERED: AtomicU64 = AtomicU64::new(0);
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: AtomicU64 = AtomicU64::new(0);
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Reuses idle copies of the same shape, or makes a pair in a free slot.
/// If all slots are held by lists or presents, this frame skips generation.
fn input_copies(epoch: u64, depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made_for = [like(depth_desc), like(vectors_desc)];
    let mut pool = current_inputs(&COPIES, &INPUT_EPOCH, epoch)?;
    if !wants_inputs() {
        return None;
    }
    // Arm before allocation, including reuse and failed or stale recordings.
    TRIM.store(true, Release);
    // Steady-state idle InputCopies budget (bursts still grow up to COPY_SLOTS).
    const INPUT_COPIES_KEEP: usize = 3;
    let replace = match copy_slot(&pool, |copies| copies.made_for == made_for)? {
        CopySlot::Reuse(index) => {
            let chosen = pool[index].clone();
            let mut excess: smallvec::SmallVec<[Arc<InputCopies>; COPY_SLOTS]> = smallvec::SmallVec::new();
            if pool.len() > INPUT_COPIES_KEEP {
                let mut i = pool.len();
                while i > 0 && pool.len() > INPUT_COPIES_KEEP {
                    i -= 1;
                    if i != index && Arc::strong_count(&pool[i]) == 1 {
                        excess.push(pool.swap_remove(i));
                    }
                }
            }
            drop(pool);
            drop(excess);
            return Some(chosen);
        }
        CopySlot::Replace(index) => Some(index),
        CopySlot::New => None,
    };
    let made = Arc::new(InputCopies {
        depth: texture(&made_for[0], INPUT_REST)?,
        vectors: texture(&made_for[1], INPUT_REST)?,
        made_for,
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    if let Some(index) = replace {
        pool[index] = made.clone();
    } else {
        pool.push(made.clone());
    }
    Some(made)
}

fn wants_inputs() -> bool {
    generated_each() != 0 || shared_inputs()
}

fn shared_inputs() -> bool {
    crate::xefg::presents() || crate::framewarp::wants_inputs() || crate::dlss::nr::epoch() != 0
}

fn capture_epoch() -> Option<u64> {
    let epoch = INPUT_EPOCH.load(Acquire);
    if !wants_inputs() {
        return None;
    }
    CAPTURE_DIRTY.store(true, Release);
    Some(epoch)
}

// CopyResource reads every mip, slice and plane. The submitted layout alone
// can be stale at this dispatch, even when it covers the whole texture.
fn guide_transitions(
    [mips, slices, planes]: [u32; 3],
    mut layout_now: impl FnMut(u32) -> Option<u32>,
    mut transition: impl FnMut([u32; 6], u32),
) -> Option<()> {
    for index in 0..mips.checked_mul(slices)?.checked_mul(planes)? {
        let layout = layout_now(index)?;
        if !crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE) {
            transition([index, 0, 0, 0, 0, 0], layout);
        }
    }
    Some(())
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    let Some(epoch) = capture_epoch() else { return };
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_copy(d.depth), crate::resource::host_copy(d.vectors)) else {
        missed_upscale_for(epoch, Some(title_list));
        return;
    };
    let Some(copies) = input_copies(epoch, &depth.texture, &vectors.texture) else {
        missed_upscale_for(epoch, Some(title_list));
        return;
    };
    use crate::barriers::{ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, around, holds, record_textures};
    let (mut read, mut restore) = (Vec::new(), Vec::new());
    let distinct_vectors = (depth.texture != vectors.texture).then_some(&vectors);
    for source in std::iter::once(&depth).chain(distinct_vectors) {
        // HostList::uses manages legacy states for layer-owned resources.
        if source.rest().is_some() {
            continue;
        }
        let result = guide_transitions(source.shape(), |i| list.layout_of_now(source, i), |sub, layout| {
            let [mut to, mut back] = around(&source.texture, sub, layout, ACCESS_COPY_SOURCE);
            if holds(layout, ACCESS_SHADER_RESOURCE) {
                to.access[0] = ACCESS_SHADER_RESOURCE;
                back.access[1] = ACCESS_SHADER_RESOURCE;
            }
            read.push(to);
            restore.push(back);
        });
        if result.is_none() {
            missed_upscale_for(epoch, Some(title_list));
            return;
        }
    }
    list.uses(d.depth, &depth, ACCESS_COPY_SOURCE);
    list.uses(d.vectors, &vectors, ACCESS_COPY_SOURCE);
    list.flush_pending_barriers();
    record_textures(&list.list, &read);
    // SAFETY: both guides are copy-readable here. Every list returns our
    // destinations to their resting state and restores the guides below.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, &depth.texture);
        list.list.CopyResource(&copies.vectors, &vectors.texture);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    record_textures(&list.list, &restore);
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    // COPIED resets at each diagnostics report and cannot identify a frame.
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let nr_epoch = crate::dlss::nr::epoch();
    let serial = if nr_epoch == 0 { 0 } else { SERIAL.fetch_add(1, Relaxed) + 1 };
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
        consumed: crate::framewarp::snapshot_consumed(),
        serial,
        nr_epoch,
    };
    let warp = crate::framewarp::active().then(|| {
        let view = inputs.camera.as_ref().filter(|_| !inputs.reset).and_then(|c| View::of(c, &inputs));
        (view, inputs.consumed)
    });
    pending_input(epoch, Some(title_list), Some(inputs), warp);
}

/// A miss replaces only this recording. An abandoned list cannot erase
/// a previous submission, and a missing list publishes no queue entry.
pub(crate) fn missed_upscale(title_list: Option<This>) {
    if let Some(epoch) = capture_epoch() {
        missed_upscale_for(epoch, title_list);
    }
}

fn missed_upscale_for(epoch: u64, title_list: Option<This>) {
    let warp = crate::framewarp::active().then(|| (None, crate::framewarp::snapshot_consumed()));
    pending_input(epoch, title_list, None, warp);
}

#[derive(Debug, PartialEq, Eq)]
enum Publication {
    Stale,
    Accepted { cut: bool },
}

fn pending_input(
    epoch: u64,
    title_list: Option<This>,
    mut inputs: Option<Inputs>,
    warp: Option<(Option<View>, crate::framewarp::ConsumedInput)>,
) -> Publication {
    let key = title_list.filter(|list| !list.is_null()).map_or(0, |list| crate::list::submitted_as(list) as usize);
    publish_current(&PENDING, &INPUT_EPOCH, epoch, wants_inputs, |pending| {
        CAPTURE_DIRTY.store(true, Release);
        let cut = if key == 0 {
            true
        } else {
            let prior = pending.iter_mut().find(|(k, _)| *k == key).map(|(_, item)| item);
            carry_reset(prior, &mut inputs, |i| &mut i.reset);
            let cut = inputs.as_ref().is_none_or(|i| i.reset);
            record_pending(pending, key, inputs);
            PENDING_ANY.store(true, Relaxed);
            cut
        };
        if let Some((view, consumed)) = warp {
            crate::framewarp::publish_view(view.filter(|_| !cut), consumed);
        }
        cut
    })
}

fn publish_current<T>(
    lock: &Mutex<T>,
    epoch: &AtomicU64,
    captured: u64,
    demand: impl FnOnce() -> bool,
    publish: impl FnOnce(&mut T) -> bool,
) -> Publication {
    let Some(mut pending) = current_inputs(lock, epoch, captured) else {
        return Publication::Stale;
    };
    if !demand() {
        return Publication::Stale;
    }
    let cut = publish(&mut pending);
    Publication::Accepted { cut }
}

fn discard_pending<T>(pending: &mut Vec<(usize, Option<T>)>, key: usize) {
    pending.retain(|(k, _)| *k != key);
}

/// A discarded recording never reaches submitted(). Its pointer can be
/// reused for a list with no upscale at all, including a recycled back list.
pub(crate) fn discard_recording(list: This) {
    if PENDING_ANY.load(Relaxed) {
        let mut pending = held(&PENDING);
        let before = pending.len();
        discard_pending(&mut pending, list as usize);
        if pending.len() < before {
            UNSUBMITTED.fetch_add(1, Relaxed);
        }
        PENDING_ANY.store(!pending.is_empty(), Relaxed);
    }
}

fn record_pending<T>(pending: &mut Vec<(usize, Option<T>)>, key: usize, inputs: Option<T>) {
    // One entry per live recording, removed at submit, list reset or drop.
    // The copy pool limits the GPU resources. Misses still need their list
    // identity, since other recordings can be submitted first or abandoned.
    discard_pending(pending, key);
    pending.push((key, inputs));
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    submit_pending(&mut pending, lists, |mut inputs| {
        let mut submitted = held(&SUBMITTED);
        // A dispatch no present took: its reset still counts.
        carry_reset(submitted.as_mut(), &mut inputs, |i| &mut i.reset);
        *submitted = Some(inputs);
    });
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

fn submit_pending<T>(pending: &mut Vec<(usize, Option<T>)>, lists: &[This], mut submit: impl FnMut(Option<T>)) {
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            submit(pending.remove(i).1);
        }
    }
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// What neural rendering ([`crate::dlss::nr`]) reads of the frame the title
/// presents next.
pub(crate) struct NrInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    /// The part of the depth texture the frame uses.
    pub(crate) render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    /// Which dispatch they are of ([`Inputs::serial`]).
    pub(crate) serial: u64,
    /// The share of the copies: kept until the list that names them has
    /// run, or the pool writes them again.
    pub(crate) hold: Box<dyn std::any::Any + Send>,
}

/// The inputs of the last frame submitted, for neural rendering, which
/// runs at the present before any generator or Frame Warp: left where they
/// are, for the generator or warp that takes them at the same present, and
/// taken where none will (so a reset no present took is not counted
/// twice). Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn peek_for_nr(epoch: u64) -> Option<NrInputs> {
    let taken_later = crate::xefg::presents()
        || wanted().1 != 0
        || generated_each() != 0
        || crate::framewarp::active();
    read_nr(&mut held(&SUBMITTED), taken_later, |i| {
        if i.nr_epoch != epoch {
            return None;
        }
        Some(NrInputs {
            depth: i.copies.depth.clone(),
            vectors: i.copies.vectors.clone(),
            render: i.render,
            vectors_size: i.vectors_size,
            vectors_scale: i.vectors_scale,
            reset: i.reset,
            depth_inverted: i.depth_inverted,
            serial: i.serial,
            hold: Box::new(i.copies.clone()),
        })
    })
}

// Preserve both the input and an explicit miss for a later consumer.
// In particular take_submitted must still notify Frame Warp on a miss.
fn read_nr<T, R>(submitted: &mut Option<Option<T>>, shared: bool, read: impl FnOnce(&T) -> Option<R>) -> Option<R> {
    let result = submitted.as_ref().and_then(Option::as_ref).and_then(read);
    if !shared {
        *submitted = None;
    }
    result
}

pub(crate) fn release_nr_inputs() {
    TRIM.store(true, Release);
    clean_idle_inputs();
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = take_submitted()?;
    let camera = i
        .camera
        .as_ref()
        .and_then(|c| View::of(c, &i))
        .map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// Takes the submitted upscaler depth + camera inputs for Reflex 2 Frame Warp
/// when frame generation is not consuming them.
pub(crate) fn take_for_framewarp() -> Option<crate::framewarp::WarpFrameInputs> {
    let i = take_submitted()?;
    let view = i.camera.as_ref().and_then(|c| View::of(c, &i))?;
    Some(crate::framewarp::WarpFrameInputs {
        depth: i.copies.depth.clone(),
        depth_size: i.render,
        depth_inverted: i.depth_inverted,
        reset: i.reset,
        view,
        consumed: i.consumed,
    })
}

/// Warped HUDless texture produced inside `streamline_frame` when Frame Warp is
/// active alongside DLSS FG / MFG-Unlocker, consumed immediately by `host::present`
/// so Streamline's `HUDLessColor` tag and the swapchain backbuffer stay identical.
static SL_WARPED: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

pub(crate) fn take_streamline_warped() -> Option<ID3D12Resource> {
    held(&SL_WARPED).take()
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
pub(crate) struct View {
    /// Camera space to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(inputs.planes[0].min(inputs.planes[1])), f64::from(inputs.planes[0].max(inputs.planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(inputs.fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if inputs.depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    // On a reset both transforms must use the current camera, even if a
    // previous present left a view behind (vaststudios #672, e52c97c1).
    fn set_history(&self, constants: &mut crate::streamline::Constants, earlier: Option<&View>, reset: bool) -> bool {
        let previous = earlier.filter(|_| !reset);
        let before = previous.unwrap_or(self);
        constants.clip_to_prev_clip = single(&self.clip_to_clip_of(before));
        constants.prev_clip_to_clip = single(&before.clip_to_clip_of(self));
        constants.reset = u8::from(previous.is_none());
        previous.is_none()
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

/// FSR's context, AMD's runtime's, and what it was made for.
struct Feature {
    context: crate::fsrfg::Context,
    made_for: Made,
}

/// One of our pictures to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// Owned Win32 auto-reset event wrapped in `Arc` so the pacer thread can safely
/// wait on GPU fence completion without holding any lock.
struct FenceEvent(HANDLE);

// SAFETY: Win32 event handles are thread-safe kernel objects.
unsafe impl Send for FenceEvent {}
unsafe impl Sync for FenceEvent {}

impl Drop for FenceEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: valid handle owned exclusively by this wrapper.
            unsafe { let _ = CloseHandle(self.0); }
        }
    }
}

/// Private D3D12 `COMPUTE` command queue for FSR frame generation so the
/// 191-pass MLFI network overlaps the title's next frame on `GRAPHICS`
/// (ported from PengVIn 0.3.2's `AsyncFsr`).
struct AsyncCompute {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
    lists: Vec<OwnList>,
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
}

// SAFETY: D3D12 command queues, fences, and allocators/lists are free-threaded
// when serialized by `PRESENTING`.
unsafe impl Send for AsyncCompute {}

impl AsyncCompute {
    fn new(host: &Host) -> Option<Self> {
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: plain D3D12 compute queue + fence creation.
        let queue: ID3D12CommandQueue = unsafe { host.device.CreateCommandQueue(&desc) }.ok()?;
        let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        tracing::info!("FSR frame generation: dedicated async compute queue enabled (PengVIn overlap)");
        Some(Self {
            queue,
            fence,
            sent: 0,
            lists: Vec::new(),
            retiring: Vec::new(),
        })
    }

    fn observe(&self) -> u64 {
        // SAFETY: live fence.
        unsafe { self.fence.GetCompletedValue() }
    }

    fn reap(&mut self) -> u64 {
        let value = self.observe();
        let Some(done) = completion(value) else {
            crate::host::fail(format_args!("FSR async compute reap: device removed, sent {}, observed {value}", self.sent));
        };
        retire_completed(&mut self.retiring, done);
        done.0
    }

    fn run_after(
        &mut self,
        host: &Host,
        wait_fence: &ID3D12Fence,
        wait_value: u64,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> Option<u64> {
        let finished = self.reap();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain compute allocator + list creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator =
                            host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "FSR async compute: could not create compute command list");
                        return None;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished and `record` records into an open compute list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "FSR async compute: command list recording failed");
            return None;
        }
        let Some(next) = next_signal(self.sent) else {
            crate::host::fail(format_args!("FSR async compute signal exhausted at {}", self.sent));
        };
        // SAFETY: closed compute list, live fences, GPU-side wait for graphics copy before compute runs.
        let exec = unsafe {
            (|| -> windows::core::Result<()> {
                self.queue.Wait(wait_fence, wait_value)?;
                let cmd = own.list.cast()?;
                self.queue.ExecuteCommandLists(&[Some(cmd)]);
                self.queue.Signal(&self.fence, next)?;
                Ok(())
            })()
        };
        if let Err(error) = exec {
            tracing::warn!(%error, "FSR async compute: queue execution failed");
            return None;
        }
        self.sent = next;
        own.sent = next;
        Some(next)
    }

    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }
}

/// PengVIn 0.3.2 pacing math: 10% EMA title frame interval with 250 ms loading-gap
/// ignore and 1.5x single-frame hitch clamp.
const REFRESH_MARGIN: Duration = Duration::from_micros(300);
const LOADING_GAP: Duration = Duration::from_millis(250);

struct BatchTiming {
    last_present: Option<Instant>,
    interval: f64,
    slow_for: Duration,
}

impl Default for BatchTiming {
    fn default() -> Self {
        Self {
            last_present: None,
            interval: 1.0 / 60.0,
            slow_for: Duration::ZERO,
        }
    }
}

impl BatchTiming {
    fn suspend(&mut self) {
        self.last_present = None;
        self.slow_for = Duration::ZERO;
    }

    fn step(&mut self, now: Instant, shown: usize) -> Duration {
        if let Some(last) = self.last_present.replace(now) {
            self.interval = smooth_frame_interval(self.interval, now.saturating_duration_since(last), &mut self.slow_for);
        }
        Duration::from_secs_f64((self.interval / shown.max(1) as f64).clamp(0.0, 0.05))
    }
}

/// Smoothed title frame interval in seconds (ported from PengVIn `dlssg.rs`).
fn smooth_frame_interval(previous: f64, elapsed: Duration, slow_for: &mut Duration) -> f64 {
    if elapsed >= LOADING_GAP {
        return previous;
    }
    let mut sample = elapsed.as_secs_f64().max(0.004);
    let limit = previous * 1.5;
    *slow_for = if sample > limit { *slow_for + elapsed } else { Duration::ZERO };
    if *slow_for < LOADING_GAP {
        sample = sample.min(limit);
    }
    previous + (sample - previous) * 0.1
}

/// Maximum per-step shrink (7%) allowed when a batch waited behind an earlier batch,
/// without violating `min_gap`.
fn catch_up_spare(step: Duration, min_gap: Duration) -> Duration {
    (step * 7 / 100).min(step.saturating_sub(min_gap))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kept {
    frames: usize,
    step: Duration,
    late: Duration,
}

/// How many of a title frame's `shown` frames fit the display refresh `min_gap`
/// without leaving the real frame more than one refresh late (ported from PengVIn).
fn kept_frames(interval: Duration, min_gap: Duration, shown: usize, late: Duration) -> Kept {
    if min_gap.is_zero() {
        return Kept { frames: shown, step: interval / shown.max(1) as u32, late: Duration::ZERO };
    }
    if interval <= min_gap {
        return Kept { frames: 1, step: interval, late: late.min(min_gap) };
    }
    let frames = (1..=shown).rev().find(|&k| late + min_gap * (k as u32) < interval + min_gap).unwrap_or(1);
    let span = (min_gap * frames as u32).max(interval.saturating_sub(late));
    Kept {
        frames,
        step: span / frames as u32,
        late: (late + span).saturating_sub(interval).min(min_gap),
    }
}

/// Which of `kept` evenly spread refreshes frame `k` of `shown` goes out on.
fn kept_slot(k: usize, shown: usize, kept: usize) -> usize {
    ((k + 1) * kept).div_ceil(shown) - 1
}

/// Queries the monitor refresh period for `swap_chain`'s window via GDI.
fn display_refresh_period(swap_chain: &IDXGISwapChain3) -> Option<Duration> {
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
        MONITORINFOEXW, MonitorFromWindow,
    };
    use windows::core::PCWSTR;
    // SAFETY: read-only monitor & display mode queries on a live window handle.
    unsafe {
        let hwnd = swap_chain.GetHwnd().ok()?;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.0.is_null() {
            return None;
        }
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, (&raw mut info.monitorInfo)).as_bool() {
            return None;
        }
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return None;
        }
        let hz = dm.dmDisplayFrequency;
        if (24..=1000).contains(&hz) {
            Some(Duration::from_secs_f64(1.0 / f64::from(hz)))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainMode {
    /// Present the newest queued real (`Kept`) frame and drop earlier generated ones.
    KeepReal,
    /// Drop all queued frames and wait for the pacer's own GPU fence (before `ResizeBuffers`).
    DropAll,
}

#[derive(Clone)]
struct PacedFrame {
    swap_chain: IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    pictures: Arc<Pictures>,
    which: Shown,
    /// When `Some((fence, val))`, GPU generation has not yet been observed complete.
    ready: Option<(ID3D12Fence, u64)>,
    delay: Duration,
    step: Duration,
    spare: Duration,
    due: Instant,
}

// SAFETY: `IDXGISwapChain3` and `ID3D12Fence` are free-threaded COM objects.
unsafe impl Send for PacedFrame {}

#[derive(Default)]
struct PacerQueueState {
    queue: VecDeque<PacedFrame>,
    next_due: Option<Instant>,
    apart: Option<Instant>,
    late: Duration,
    refresh: Option<(usize, Duration)>,
    unread: u32,
    shown: usize,
    timing: BatchTiming,
    drain: Option<DrainMode>,
    in_present: bool,
    fence_event: Option<Arc<FenceEvent>>,
}

impl PacerQueueState {
    fn min_gap(&self, swap_chain_raw: usize) -> Duration {
        self.refresh
            .filter(|&(sc, _)| sc == swap_chain_raw)
            .map_or(Duration::ZERO, |(_, r)| r + REFRESH_MARGIN)
    }

    fn wake_fence(&self) {
        if let Some(ev) = &self.fence_event {
            // SAFETY: live event handle.
            unsafe { let _ = SetEvent(ev.0); }
        }
    }

    fn schedule_ready(&mut self, fence_raw: usize, target: u64, now: Instant) {
        let Some((front_delay, spare)) = self
            .queue
            .iter()
            .find(|p| p.ready.as_ref().is_some_and(|(f, v)| f.as_raw() as usize == fence_raw && *v == target))
            .map(|p| (p.delay, p.spare))
        else {
            return;
        };
        let earliest = now + front_delay;
        let front_due = self.next_due.map_or(earliest, |next| earliest.max(next));
        let waited = front_due.saturating_duration_since(earliest);
        let shown = self
            .queue
            .iter()
            .filter(|p| p.ready.as_ref().is_some_and(|(f, v)| f.as_raw() as usize == fence_raw && *v == target))
            .count() as u32;
        let cut = if shown > 0 { spare.min(waited / (2 * shown)) } else { Duration::ZERO };
        for (k, p) in (0u32..).zip(
            self.queue
                .iter_mut()
                .filter(|p| p.ready.as_ref().is_some_and(|(f, v)| f.as_raw() as usize == fence_raw && *v == target)),
        ) {
            p.ready = None;
            p.due = front_due + p.delay.saturating_sub(front_delay + cut * k);
            p.step = p.step.saturating_sub(cut);
        }
    }
}

static PACER_QUEUE: Mutex<PacerQueueState> = Mutex::new(PacerQueueState {
    queue: VecDeque::new(),
    next_due: None,
    apart: None,
    late: Duration::ZERO,
    refresh: None,
    unread: 0,
    shown: 2,
    timing: BatchTiming {
        last_present: None,
        interval: 1.0 / 60.0,
        slow_for: Duration::ZERO,
    },
    drain: None,
    in_present: false,
    fence_event: None,
});
static PACER_WAKE: Condvar = Condvar::new();
static PACER_IDLE: Condvar = Condvar::new();
static PACER_RUNNING: AtomicBool = AtomicBool::new(false);

/// Dedicated GPU presenter owned exclusively by `larp-frame-pacer` so the
/// title thread NEVER blocks behind `IDXGISwapChain::Present()`.
struct PacerPresenter {
    fence: ID3D12Fence,
    sent: u64,
    lists: Vec<OwnList>,
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    kept_failures: u32,
}

impl PacerPresenter {
    fn new(host: &Host) -> Option<Self> {
        // SAFETY: plain fence creation.
        let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Self {
            fence,
            sent: 0,
            lists: Vec::new(),
            retiring: Vec::new(),
            kept_failures: 0,
        })
    }

    fn observe(&self) -> u64 {
        // SAFETY: live fence.
        unsafe { self.fence.GetCompletedValue() }
    }

    fn reap(&mut self) -> u64 {
        let value = self.observe();
        let Some(done) = completion(value) else {
            crate::host::fail(format_args!("FSR pacer reap: device removed, sent {}, observed {value}", self.sent));
        };
        retire_completed(&mut self.retiring, done);
        done.0
    }

    fn wait_idle(&mut self) {
        let target = self.sent;
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.reap() < target && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(200));
        }
        let _ = self.reap();
    }

    fn run_unpaced(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        let finished = self.reap();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain direct allocator + list creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator =
                            host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "FSR pacer: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: finished allocator/list; recording fresh commands.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "FSR pacer: command list did not record");
            return false;
        }
        let Some(next) = next_signal(self.sent) else {
            crate::host::fail(format_args!("FSR pacer signal exhausted at {}", self.sent));
        };
        if let Err(error) = host.run_present_unpaced(&own.list, &self.fence, next) {
            crate::host::fail(format_args!("FSR pacer: submitted list could not be tracked ({error})"));
        }
        self.sent = next;
        own.sent = next;
        true
    }

    fn show_from(
        &mut self,
        host: &Host,
        swap_chain: &IDXGISwapChain3,
        window: ([u32; 2], DXGI_FORMAT),
        pictures: &Arc<Pictures>,
        shown: Shown,
    ) -> Show {
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: live swap chain.
        let back = unsafe {
            let index = swap_chain.GetCurrentBackBufferIndex();
            swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return Show::NotSubmitted };
        let (size, format) = window;
        let whole = [pictures.made_for.0, pictures.made_for.1] == size;
        let grade_base = crate::planes::exposure_active();
        let direct_copy = whole && !grade_base;
        let mut panel = None;
        let ran = self.run_unpaced(host, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: live swap chain back buffer in tracked state.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: open list; FSR pictures rest in `FSR_PICTURE_REST` (`COMMON`) and return to `COMMON`.
            unsafe {
                if direct_copy {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.ResourceBarrier(&[transition(source, FSR_PICTURE_REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.CopyResource(&back, source);
                    list.ResourceBarrier(&[transition(source, D3D12_RESOURCE_STATE_COPY_SOURCE, FSR_PICTURE_REST)]);
                }
                if !direct_copy || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !direct_copy {
                        list.ResourceBarrier(&[transition(
                            source,
                            FSR_PICTURE_REST,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        )]);
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                        list.ResourceBarrier(&[transition(
                            source,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                            FSR_PICTURE_REST,
                        )]);
                    }
                    for (plane, viewed) in &pictures.over {
                        list.ResourceBarrier(&[transition(
                            plane,
                            OVER_REST,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        )]);
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                        list.ResourceBarrier(&[transition(
                            plane,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                            OVER_REST,
                        )]);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if let Some(panel) = panel {
            self.retiring.push((self.sent, Box::new(panel)));
        }
        if !ran {
            return Show::NotSubmitted;
        }
        self.retiring.push((self.sent, Box::new(pictures.clone())));
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        let (sync_interval, flags) = crate::host::present_params();
        let entered = Instant::now();
        // SAFETY: submitted list filled the current back buffer of this swap chain.
        let hr = unsafe { swap_chain.Present(sync_interval, flags) };
        let returned = Instant::now();
        crate::host::presented(hr);
        ATTEMPTS.fetch_add(1, Relaxed);
        if hr.0 == 0 && matches!(shown, Shown::Generated(_)) {
            GENERATED_PRESENTED.fetch_add(1, Relaxed);
        }
        match hr.0 {
            0 => &PRESENTED,
            n if n > 0 => &STATUS,
            _ => &ERRORS,
        }
        .fetch_add(1, Relaxed);
        if shown == Shown::Kept {
            self.kept_failures = if hr.0 < 0 { self.kept_failures.saturating_add(1) } else { 0 };
            if self.kept_failures >= FAILURES_TO_GIVE_UP {
                give_up(Generator::Fsr, format_args!("repeated real Present failures ({})", hr.0));
            }
            if hr.0 != 0 {
                UNDELIVERED.fetch_add(1, Relaxed);
            }
        }
        tracing::trace!(?entered, ?returned, kept = shown == Shown::Kept, hr = hr.0, "FSR Present");
        Show::Called { entered, returned, hr: hr.0 }
    }
}

/// Drains the FSR pacer queue and waits until `larp-frame-pacer` is completely idle.
fn pacer_drain(mode: DrainMode) {
    if !PACER_RUNNING.load(Acquire) {
        let mut q = held(&PACER_QUEUE);
        q.queue.clear();
        q.next_due = None;
        q.apart = None;
        q.late = Duration::ZERO;
        q.timing.suspend();
        return;
    }
    let mut q = held(&PACER_QUEUE);
    if q.queue.is_empty() && !q.in_present && mode == DrainMode::KeepReal {
        q.next_due = None;
        q.apart = None;
        q.late = Duration::ZERO;
        q.timing.suspend();
        return;
    }
    q.drain = Some(mode);
    q.wake_fence();
    PACER_WAKE.notify_all();
    let deadline = Instant::now() + Duration::from_secs(2);
    while q.drain.is_some() || !q.queue.is_empty() || q.in_present {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            q.drain = None;
            break;
        };
        q = PACER_IDLE.wait_timeout(q, rem).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Hands a title frame's `each` generated pictures + its real (`Kept`) picture to
/// `larp-frame-pacer` with PengVIn's continuous `next_due`, refresh `min_gap`,
/// and smooth 7% `catch_up`. Holds `PACER_QUEUE` for microseconds only.
fn pacer_enqueue(
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    pictures: Arc<Pictures>,
    each: u32,
    gen_fence: (ID3D12Fence, u64),
    now: Instant,
) {
    let mut state = held(&PACER_QUEUE);
    let shown = (each as usize) + 1;
    let sc_raw = swap_chain.as_raw() as usize;
    if state.refresh.is_none_or(|(sc, _)| sc != sc_raw) {
        if let Some(period) = display_refresh_period(swap_chain) {
            tracing::info!(
                refresh_hz = format!("{:.1}", 1.0 / period.as_secs_f64()),
                "FSR frame generation: monitor refresh period learned for smooth pacing"
            );
            state.refresh = Some((sc_raw, period));
        }
    }
    let step = state.timing.step(now, shown);
    let min_gap = state.min_gap(sc_raw);
    let Kept { frames: kept, step: kept_step, late } = kept_frames(step * shown as u32, min_gap, shown, state.late);
    let spare = if shown > 1 && kept == shown {
        catch_up_spare(kept_step, min_gap)
    } else {
        Duration::ZERO
    };
    state.late = late;
    state.shown = shown;

    // Catastrophic backpressure guard only (>=4 title frames backed up).
    // Normal pipelining holds 1-2 batches in flight (`shown * 2`), which
    // `pacer()` drains smoothly via `ahead` acceleration without deleting
    // generated frames.
    let max_queued = shown * 4;
    if state.queue.len() >= max_queued {
        let mut to_drop = state.queue.len() - max_queued + shown;
        state.queue.retain(|item| {
            if to_drop > 0 && matches!(item.which, Shown::Generated(_)) {
                to_drop -= 1;
                DROPPED.fetch_add(1, Relaxed);
                false
            } else {
                true
            }
        });
    }

    let base = state.next_due.map_or(now, |d| now.max(d));
    for k in 0..shown {
        let which = if k < each as usize { Shown::Generated(k) } else { Shown::Kept };
        let slot = kept_slot(k, shown, kept);
        let own = k + 1 == shown || kept_slot(k + 1, shown, kept) != slot;
        // Skip generated frames that would be squeezed into the same refresh as a later frame.
        if !own && matches!(which, Shown::Generated(_)) {
            DROPPED.fetch_add(1, Relaxed);
            continue;
        }
        let delay = kept_step * slot as u32;
        state.queue.push_back(PacedFrame {
            swap_chain: swap_chain.clone(),
            window,
            pictures: pictures.clone(),
            which,
            ready: Some(gen_fence.clone()),
            delay,
            step: if own { kept_step } else { Duration::ZERO },
            spare,
            due: base + delay,
        });
    }
    drop(state);
    PACER_WAKE.notify_one();
}

// As in dlss/nr.rs, a removed device completes no work, even at sent zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Finished(u64);

fn completion(value: u64) -> Option<Finished> {
    (value != u64::MAX).then_some(Finished(value))
}

fn next_signal(sent: u64) -> Option<u64> {
    sent.checked_add(1).filter(|&n| n != u64::MAX)
}

fn retire_completed<T>(holds: &mut Vec<(u64, T)>, finished: Finished) {
    holds.retain(|(target, _)| *target > finished.0);
}

#[derive(Debug, PartialEq, Eq)]
enum ResizeError {
    Removed(usize),
    TimedOut([u64; 2]),
}

// Sample time before observing both owners so the boundary always gets a final poll.
fn preflight(
    sent: [u64; 2],
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut observe: impl FnMut() -> [u64; 2],
    mut sleep: impl FnMut(Duration),
) -> Result<[Finished; 2], ResizeError> {
    loop {
        let at = now();
        let values = observe();
        let done = [
            completion(values[0]).ok_or(ResizeError::Removed(0))?,
            completion(values[1]).ok_or(ResizeError::Removed(1))?,
        ];
        if done[0].0 >= sent[0] && done[1].0 >= sent[1] {
            return Ok(done);
        }
        if at >= deadline {
            return Err(ResizeError::TimedOut(values));
        }
        sleep((deadline - at).min(Duration::from_micros(200)));
    }
}

#[derive(Default)]
struct Cadence {
    arrival: Option<Instant>,
    interval: Option<Duration>,
    #[cfg_attr(not(test), allow(dead_code))]
    kept: Option<Instant>,
    paired: bool,
}

impl Cadence {
    fn arrive(&mut self, now: Instant, focused: bool) -> Option<Duration> {
        if !focused {
            *self = Self::default();
            return None;
        }
        let step = now.saturating_duration_since(self.arrival.replace(now)?);
        if step > Duration::from_millis(100) {
            *self = Self { arrival: Some(now), ..Self::default() };
            return None;
        }
        let sample = step.max(Duration::from_millis(4));
        self.interval = Some(self.interval.map_or(sample, |prev| (prev + sample) / 2));
        Some(step)
    }

    #[cfg(test)]
    fn permit(&self, now: Instant, caught_up: bool) -> bool {
        self.permit_n(now, caught_up, 2)
    }

    #[cfg(test)]
    fn permit_n(&self, now: Instant, caught_up: bool, slots: u32) -> bool {
        let Some(interval) = self.interval else { return false };
        if caught_up { return false; }
        let Some(kept) = self.kept else { return true };
        let elapsed = now.saturating_duration_since(kept);
        let slots = slots.max(2);
        let tolerance = interval / (slots * 2);
        // A real-only recovery breaks the pair. Its next arrival may be a
        // full interval later, so only enforce the lower bound in that case.
        elapsed >= tolerance && (!self.paired || elapsed <= interval - tolerance)
    }
}

#[derive(Clone, Copy, Debug)]
enum Show {
    NotSubmitted,
    Called {
        #[cfg_attr(not(test), allow(dead_code))]
        entered: Instant,
        #[allow(dead_code)]
        returned: Instant,
        #[cfg_attr(not(test), allow(dead_code))]
        hr: i32,
    },
}

impl Show {
    #[cfg(test)]
    fn due(self, interval: Duration) -> Option<Instant> {
        match self {
            Self::Called { entered, hr: 0, .. } => entered.checked_add(interval / 2),
            _ => None,
        }
    }

    /// Schedules the remaining pictures of a title frame (`Generated(1..each)`
    /// followed by `Kept`), spaced evenly at `interval / (each + 1)` from `entered`.
    #[cfg(test)]
    fn schedule(self, interval: Duration, each: u32) -> Option<Vec<(Shown, Instant)>> {
        let Self::Called { entered, hr: 0, .. } = self else {
            return None;
        };
        let slots = each.max(1) + 1;
        let sub = interval / slots;
        let mut plan = Vec::with_capacity(each as usize);
        for i in 1..each {
            plan.push((Shown::Generated(i as usize), entered.checked_add(sub * i)?));
        }
        plan.push((Shown::Kept, entered.checked_add(sub * each)?));
        Some(plan)
    }
}

fn focused_window(swap_chain: &IDXGISwapChain3) -> bool {
    // SAFETY: query the live chain and compare window handles without taking focus.
    unsafe {
        swap_chain.GetHwnd().ok().is_none_or(|hwnd| {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            fg.0.is_null() || fg == hwnd
        })
    }
}

/// Everything the presenting side has, under one lock: owned by the title's
/// present thread (never locked by `larp-frame-pacer` during gameplay!).
struct Presenting {
    owner: Generator,
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    /// Private async compute queue for FSR FG (`None` on DLSS or when `LARP_FSR_FG_ASYNC=0`).
    async_compute: Option<AsyncCompute>,
    pictures: Option<Arc<Pictures>>,
    /// 6-slot picture ring so async compute generation + queued paced frames
    /// never overwrite live textures even at 5x with 2-3 title frames in flight.
    pictures_ring: [Option<Arc<Pictures>>; 6],
    pictures_next: usize,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    warp_field: Option<crate::framewarp::field::Field>,
    field_refused: bool,
    stretched: Option<(ID3D12Resource, [u32; 2], i32)>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// Active multiplier slots (`each + 1`, 2 for 2x .. 5 for 5x).
    slots: u32,
    cadence: Cadence,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    failures: u32,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

impl Presenting {
    fn new(owner: Generator, host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        let async_compute = if owner == Generator::Fsr && fsr_async_compute_enabled() {
            AsyncCompute::new(host)
        } else {
            None
        };
        Some(Presenting {
            owner,
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            async_compute,
            pictures: None,
            pictures_ring: [None, None, None, None, None, None],
            pictures_next: 0,
            feature: None,
            refused: None,
            warp_field: None,
            field_refused: false,
            stretched: None,
            retiring: Vec::new(),
            slots: 2,
            cadence: Cadence::default(),
            earlier: None,
            anew: true,
            failures: 0,
        })
    }

    fn observe(&self) -> u64 {
        // SAFETY: a live fence belonging to this owner.
        unsafe { self.fence.GetCompletedValue() }
    }

    fn reap(&mut self) -> u64 {
        let value = self.observe();
        let Some(done) = completion(value) else {
            crate::host::fail(format_args!("{:?} reap: device removed, sent {}, observed {value}", self.owner, self.sent));
        };
        if self.owner == Generator::Dlss {
            crate::framewarp::finish_private(&self.fence, done.0);
        }
        retire_completed(&mut self.retiring, done);
        if let Some(ac) = self.async_compute.as_mut() {
            let _ = ac.reap();
        }
        done.0
    }

    fn all_done(&mut self) -> bool {
        let gfx_done = self.reap() >= self.sent;
        let compute_done = self.async_compute.as_mut().is_none_or(|ac| ac.reap() >= ac.sent);
        gfx_done && compute_done
    }

    fn release_images(&mut self) {
        self.pictures = None;
        self.pictures_ring = [None, None, None, None, None, None];
        self.warp_field = None;
        self.stretched = None;
    }

    fn resize_ready(&mut self, done: Finished) {
        retire_completed(&mut self.retiring, done);
        if let Some(ac) = self.async_compute.as_mut() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while ac.reap() < ac.sent && Instant::now() < deadline {
                std::thread::sleep(Duration::from_micros(200));
            }
            let _ = ac.reap();
        }
        self.reset_cadence();
        self.release_images();
        self.field_refused = false;
        self.feature = None;
        self.refused = None;
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        self.run_if(host, true, record, |_| true)
    }

    fn run_if(
        &mut self,
        host: &Host,
        paced: bool,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
        submit: impl FnOnce(&Cadence) -> bool,
    ) -> bool {
        let finished = self.reap();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished and `record` records into an open list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "frame generation: a list of ours did not record");
            return false;
        }
        // Recording the back-buffer copy may itself have missed the spacing window.
        if !submit(&self.cadence) {
            return false;
        }
        // The queue may have accepted the list before signaling failed.
        // Its resources cannot be reclaimed without a completion fence.
        let Some(next) = next_signal(self.sent) else {
            crate::host::fail(format_args!("{:?} signal exhausted at {}", self.owner, self.sent));
        };
        let res = if paced {
            host.run_own(&own.list, &self.fence, next)
        } else {
            host.run_own_unpaced(&own.list, &self.fence, next)
        };
        if let Err(error) = res {
            crate::host::fail(format_args!("frame generation: a submitted list could not be tracked ({error})"));
        }
        self.sent = next;
        own.sent = self.sent;
        true
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    fn cut(&mut self) {
        self.earlier = None;
        self.anew = true;
    }

    fn reset_cadence(&mut self) {
        self.cut();
        self.cadence = Cadence::default();
    }

    fn ring_cap(count: usize) -> usize {
        match count {
            0 => 2,
            1 => 3,
            2 => 5,
            _ => 6,
        }
    }

    /// Retires picture ring slots that no longer match `keep_count` or exceed
    /// the ring depth needed for that multiplier so switching `5x -> 2x` or
    /// `off` immediately reclaims unused 4K frame-gen textures once in-flight
    /// fences complete.
    fn prune_ring(&mut self, keep_count: usize) {
        let cap = Self::ring_cap(keep_count);
        for (idx, slot) in self.pictures_ring.iter_mut().enumerate() {
            let drop_it = slot.as_ref().is_some_and(|p| idx >= cap || p.generated.len() != keep_count);
            if drop_it
                && let Some(old) = slot.take()
            {
                self.retiring.push((self.sent, Box::new(old)));
            }
        }
    }

    /// Multi-buffered picture sets for a frame of this size and format, with
    /// `count` generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let cap = Self::ring_cap(count);
        self.prune_ring(count);
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        // Reuse an existing ring slot ONLY when it is completely idle (`Arc::strong_count == 1`)
        // so live GPU/pacer textures are never aliased or overwritten mid-flight.
        if let Some(slot) = self.pictures_ring[..cap].iter().position(|entry| {
            entry.as_ref().is_some_and(|p| {
                Arc::strong_count(p) == 1 && p.made_for == key && p.generated.len() == count && p.over_for == over_for
            })
        }) {
            if let Some(p) = self.pictures_ring[slot].as_ref() {
                let cloned = p.clone();
                if self.owner != Generator::Fsr {
                    self.pictures = Some(cloned.clone());
                }
                return Some(cloned);
            }
        }
        let slot = self.pictures_ring[..cap]
            .iter()
            .position(|entry| entry.as_ref().is_none_or(|p| Arc::strong_count(p) == 1))
            .unwrap_or_else(|| {
                let s = self.pictures_next % cap;
                self.pictures_next = self.pictures_next.wrapping_add(1);
                s
            });
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let rest_state = if self.owner == Generator::Fsr { FSR_PICTURE_REST } else { PICTURE_REST };
        let kept = texture(&desc, rest_state)?;
        let generated = (0..count).map(|_| texture(&desc, rest_state)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures_ring[slot].replace(made.clone()) {
            self.retire(Box::new(old));
        }
        if self.owner != Generator::Fsr {
            self.pictures = Some(made.clone());
        }
        Some(made)
    }
}

/// Makes FSR's context for `made`.
fn make_feature(made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let context = crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags);
    memory("right after the frame generation feature is made");
    let context = match context {
        Ok(context) => context,
        Err(why) => {
            tracing::error!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                "FSR frame generation: {why}; the title's frames are presented as they are"
            );
            return None;
        }
    };
    FEATURES.fetch_add(1, Relaxed);
    *held(&FSR_RUNS) = Some(context.provider.clone());
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        flags = format_args!("{:#x}", made.flags),
        version = %context.provider,
        card_memory_mb = context.memory / (1 << 20),
        "FSR frame generation: context made"
    );
    Some(Feature { context, made_for: made })
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

fn keep_inputs(boundary: bool, active: u32, shared: bool, requested: u32) -> bool {
    active != 0 || shared || (!boundary && requested != 0)
}

// A generator boundary invalidates unshared history even when another
// generator is requested. Idle cleanup must also respect a pending start.
fn invalidate_inputs(boundary: bool) {
    let mut pending = held(&PENDING);
    if keep_inputs(boundary, generated_each(), shared_inputs(), wanted().1) {
        return;
    }
    if !CAPTURE_DIRTY.swap(false, Acquire) && !boundary {
        return;
    }
    INPUT_EPOCH.fetch_add(1, Release);
    let old = std::mem::take(&mut *pending);
    PENDING_ANY.store(false, Relaxed);
    let submitted = held(&SUBMITTED).take();
    crate::framewarp::clear_view();
    TRIM.store(true, Release);
    drop(pending);
    drop((old, submitted));
}

fn trim_copies<T>(pool: &Mutex<Vec<Arc<T>>>, retry: &AtomicBool, idle: impl FnOnce() -> bool) {
    let mut pool = match pool.try_lock() {
        Ok(pool) => pool,
        Err(std::sync::TryLockError::WouldBlock) => return,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
    };
    if !idle() {
        return;
    }
    let detached: smallvec::SmallVec<[Arc<T>; COPY_SLOTS]> =
        pool.extract_if(.., |pair| Arc::strong_count(pair) == 1).collect();
    retry.store(!pool.is_empty(), Release);
    drop(pool);
    drop(detached);
}

fn clean_idle_inputs() {
    if generated_each() != 0 || shared_inputs() || wanted().1 != 0 {
        return;
    }
    if CAPTURE_DIRTY.load(Acquire) {
        invalidate_inputs(false);
    }
    if TRIM.load(Acquire) {
        let epoch = INPUT_EPOCH.load(Acquire);
        trim_copies(&COPIES, &TRIM, || {
            INPUT_EPOCH.load(Acquire) == epoch && !wants_inputs() && wanted().1 == 0
        });
    }
}

/// Releases stopped FSR state only after all submitted graphics & compute lists finish.
fn drop_finished(presenting: &mut Option<Presenting>) {
    if presenting.as_mut().is_some_and(Presenting::all_done) {
        *presenting = None;
    }
}

#[cfg(test)]
fn deliver_kept(paired: bool, mut show: impl FnMut() -> Show) -> Show {
    let first = show();
    if paired && matches!(first, Show::NotSubmitted) { show() } else { first }
}

fn start_worker(
    slot: &OnceLock<Result<(), String>>,
    spawn: impl FnOnce() -> Result<(), String>,
) -> Result<(), &str> {
    slot.get_or_init(spawn).as_ref().map(|_| ()).map_err(String::as_str)
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        // Show the last frame's own picture via the pacer thread before the caller presents this one.
        pacer_drain(DrainMode::KeepReal);
        // Drop cached idle picture-ring handles immediately (in-flight GPU refs stay
        // alive in `retiring` until their fences pass) so VRAM is reclaimed right away.
        if let Some(p) = presenting.as_mut() {
            p.release_images();
        }
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        invalidate_inputs(true);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            pacer_drain(DrainMode::KeepReal);
            p.prune_ring(wanted as usize);
            p.reset_cadence();
            p.failures = 0;
        }
        None => {
            let Some(made) = Presenting::new(Generator::Fsr, host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            static PACER: OnceLock<Result<(), String>> = OnceLock::new();
            if let Err(reason) = start_worker(&PACER, || {
                let host = crate::host::host().ok_or("no gameplay host")?;
                std::thread::Builder::new().name("larp-frame-pacer".into())
                    .spawn(move || pacer(host)).map(|_| ()).map_err(|e| e.to_string())
            }) {
                give_up(generator, format_args!("pacer startup failed: {reason}"));
                return 0;
            }
            *presenting = Some(made);
        }
    }
    invalidate_inputs(true);
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

fn selected((generator, count): (Generator, u32)) -> Option<Generator> {
    (count != 0).then_some(generator)
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    let arrival = Instant::now();
    crate::framewarp::finish_direct(host);
    *held(&SL_WARPED) = None;
    if crate::xefg::presents() {
        return false;
    }
    let target = wanted();
    let next = selected(target);
    // Resolve the old owner before starting another. Both inactive sides
    // keep draining even on the selected generator's zero-count route.
    if next != Some(Generator::Dlss) && running() == Some(Generator::Dlss) {
        streamline_off();
    }
    if next != Some(Generator::Fsr) {
        let mut fsr = held(&PRESENTING);
        if running() == Some(Generator::Fsr) {
            switch(&mut fsr, host, swap_chain, (window, format), (Generator::Fsr, 0));
        }
        drop_finished(&mut fsr);
    }
    if next != Some(Generator::Dlss)
        && let Some(side) = held(&SL_SIDE).as_mut()
        && (!side.retiring.is_empty() || side.pictures.is_some() || side.stretched.is_some() || side.warp_field.is_some())
        && side.reap() >= side.sent
    {
        side.release_images();
    }
    if next.is_none() {
        clean_idle_inputs();
        return false;
    }
    if target.0 == Generator::Dlss {
        return streamline_frame(host, swap_chain, shown, over, size, window, format, plain, target.1);
    }
    let mut presenting = held(&PRESENTING);
    tracing::trace!(?arrival, acquired = ?Instant::now(), "FSR title presenter lock");
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    if crate::framewarp::active() {
        // FSR FG takes no distortion field, and this path records no warp.
        crate::framewarp::note(crate::framewarp::WarpState::BlockedByFg);
    }
    let Some(p) = presenting.as_mut() else { return false };
    p.reap();
    if GAVE_UP[Generator::Fsr.index()].get().is_some() {
        pacer_drain(DrainMode::KeepReal);
        return false;
    }
    if p.swap_chain != *swap_chain {
        pacer_drain(DrainMode::KeepReal);
        p.swap_chain = swap_chain.clone();
        p.reset_cadence();
    }
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let step = p.cadence.arrive(arrival, focused_window(swap_chain));
    let inputs = take_submitted();
    p.slots = each + 1;
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        pacer_drain(DrainMode::KeepReal);
        p.cut();
        p.cadence.paired = false;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(step) = step else {
        tracing::trace!("FSR warm-up or discontinuity, presenting real frame");
        pacer_drain(DrainMode::KeepReal);
        p.cut();
        return false;
    };
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        picture,
        render: inputs.render,
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let Some(pictures) = p.pictures_for(size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.is_none();
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    if feature.is_none() {
        made = Some(make_feature(wanted).map(Arc::new));
        feature = made.clone().flatten();
    }
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    let Some(feature) = feature else {
        return aside(p, failed);
    };

    let swap_chain_raw = p.swap_chain.as_raw();
    let frame_ms = step.as_secs_f32() * 1000.0;
    let [right, up, forward, position] = view.axes();
    let frame = crate::fsrfg::Frame {
        swap_chain: swap_chain_raw,
        depth: &inputs.copies.depth,
        vectors: &inputs.copies.vectors,
        picture: &pictures.kept,
        outputs: &pictures.generated[..each as usize],
        size,
        format,
        render: inputs.render,
        jitter: inputs.jitter,
        vectors_scale: inputs.vectors_scale,
        planes: inputs.planes,
        fov: inputs.fov,
        frame_ms,
        reset,
        position,
        up,
        right,
        forward,
    };

    if !over.is_empty() {
        static HUDLESS_LOGGED: AtomicBool = AtomicBool::new(false);
        if !HUDLESS_LOGGED.swap(true, Relaxed) {
            tracing::info!(
                planes_over = over.len(),
                "FSR frame generation: interpolating HUD-less scene; title UI plane composited separately"
            );
        }
    }

    // Fast path (PengVIn AsyncFsr): copy `shown` + `over` on GRAPHICS (<0.1 ms),
    // immediately freeing GRAPHICS for GTA 6 Frame N+1, then run FSR 4 MLFI +
    // warped pass190 on our dedicated D3D12 COMPUTE queue in parallel!
    let mut failure: Option<String> = None;
    let gen_fence: Option<(ID3D12Fence, u64)> = if p.async_compute.is_some() {
        let copied = p.run_if(
            host,
            false,
            |list| {
                // SAFETY: open graphics list; FSR pictures rest in COMMON and return to COMMON.
                unsafe {
                    let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
                    for plane in over {
                        let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                        read.extend(there);
                        unread.extend(from);
                    }
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(&pictures.kept, FSR_PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(&pictures.kept, &shown.texture);
                    list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_COPY_DEST, FSR_PICTURE_REST)]);
                    for ((ours, _), plane) in pictures.over.iter().zip(over) {
                        list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                        list.CopyResource(ours, &plane.0.texture);
                        list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
                    }
                    crate::barriers::record_textures(list, &unread);
                }
            },
            |_| true,
        );
        p.retire(Box::new((pictures.clone(), inputs.copies.clone())));
        if shown.rest().is_some() {
            p.retire(Box::new(shown.texture.clone()));
        }
        if !copied {
            give_up(generator, format_args!("a list of ours did not run"));
            return aside(p, failed);
        }
        let scene_fence = p.sent;
        let gfx_fence = p.fence.clone();
        let ac_res = p.async_compute.as_mut().and_then(|ac| {
            let seq = ac.run_after(host, &gfx_fence, scene_fence, |list| {
                // SAFETY: open COMPUTE list; only COMMON/NON_PIXEL_SHADER_RESOURCE/UNORDERED_ACCESS used.
                unsafe {
                    let mut to_gen: Vec<_> = Vec::with_capacity(each as usize + 1);
                    to_gen.push(transition(&pictures.kept, FSR_PICTURE_REST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));
                    for g in &pictures.generated[..each as usize] {
                        to_gen.push(transition(g, FSR_PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
                    }
                    list.ResourceBarrier(&to_gen);
                    failure = feature.context.generate(list, &frame).err();
                    if failure.is_none() && each == 1 && !reset {
                        crate::fsrfg_edge_guard::record(
                            host,
                            list,
                            &pictures.generated[0],
                            &pictures.kept,
                            size,
                            format,
                            &inputs.copies.vectors,
                            &inputs.copies.depth,
                            &inputs.copies.made_for,
                            inputs.render,
                            inputs.vectors_size,
                            inputs.vectors_scale,
                            inputs.planes,
                            inputs.depth_inverted,
                        );
                    }
                    let mut to_rest: Vec<_> = Vec::with_capacity(each as usize + 1);
                    to_rest.push(transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, FSR_PICTURE_REST));
                    for g in &pictures.generated[..each as usize] {
                        to_rest.push(transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, FSR_PICTURE_REST));
                    }
                    list.ResourceBarrier(&to_rest);
                }
            })?;
            ac.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone())));
            Some((ac.fence.clone(), seq))
        });
        if ac_res.is_none() || failure.is_some() {
            tracing::warn!(
                reason = failure.as_deref().unwrap_or("compute queue submit failed"),
                "FSR frame generation: async compute queue fell back to synchronous graphics queue"
            );
            p.async_compute = None;
            None
        } else {
            ac_res
        }
    } else {
        // Synchronous fallback (`LARP_FSR_FG_ASYNC=0` or async compute unavailable).
        let ran = p.run(host, |list| {
            // SAFETY: open direct list; FSR pictures rest in COMMON and return to COMMON.
            unsafe {
                let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
                for plane in over {
                    let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                    read.extend(there);
                    unread.extend(from);
                }
                crate::barriers::record_textures(list, &read);
                list.ResourceBarrier(&[transition(&pictures.kept, FSR_PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(&pictures.kept, &shown.texture);
                for ((ours, _), plane) in pictures.over.iter().zip(over) {
                    list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(ours, &plane.0.texture);
                    list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
                }
                crate::barriers::record_textures(list, &unread);
                let mut to_gen: Vec<_> = Vec::with_capacity(each as usize + 1);
                to_gen.push(transition(&pictures.kept, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));
                for g in &pictures.generated[..each as usize] {
                    to_gen.push(transition(g, FSR_PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
                }
                list.ResourceBarrier(&to_gen);
                failure = feature.context.generate(list, &frame).err();
                if failure.is_none() && each == 1 && !reset {
                    crate::fsrfg_edge_guard::record(
                        host,
                        list,
                        &pictures.generated[0],
                        &pictures.kept,
                        size,
                        format,
                        &inputs.copies.vectors,
                        &inputs.copies.depth,
                        &inputs.copies.made_for,
                        inputs.render,
                        inputs.vectors_size,
                        inputs.vectors_scale,
                        inputs.planes,
                        inputs.depth_inverted,
                    );
                }
                let mut to_rest: Vec<_> = Vec::with_capacity(each as usize + 1);
                to_rest.push(transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, FSR_PICTURE_REST));
                for g in &pictures.generated[..each as usize] {
                    to_rest.push(transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, FSR_PICTURE_REST));
                }
                list.ResourceBarrier(&to_rest);
            }
        });
        p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone())));
        if shown.rest().is_some() {
            p.retire(Box::new(shown.texture.clone()));
        }
        if !ran {
            give_up(generator, format_args!("a list of ours did not run"));
            return aside(p, failed);
        }
        Some((p.fence.clone(), p.sent))
    };

    let Some(gen_fence) = gen_fence else {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        return aside(p, failed);
    };
    if let Some(why) = failure {
        failed.fetch_add(1, Relaxed);
        static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
        if !SAID[generator.index()].swap(true, Relaxed) {
            tracing::error!(
                "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                generator.name()
            );
        }
        p.failures += 1;
        if p.failures >= FAILURES_TO_GIVE_UP {
            give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
        }
        return aside(p, failed);
    }

    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    let sc = p.swap_chain.clone();
    let win = p.window;
    drop(presenting);
    pacer_enqueue(&sc, win, pictures, each, gen_fence, arrival);
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off); the camera of the last frame given to
/// DLSS-G; our lists (and the HUD-less picture) for the tags, which are not
/// shown by us and start no pacer.
static SL_EACH: AtomicU32 = AtomicU32::new(0);
static SL_EARLIER: Mutex<Option<View>> = Mutex::new(None);
static SL_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);

// The presentation thread keeps the last eight valid Streamline counts, one
// per byte. F10 can read a single snapshot without another SDK call or lock.
static SL_PRESENTS: AtomicU64 = AtomicU64::new(0);

// Streamline reports the preceding present. Clear the old history on a
// reset and discard the reset present itself when its count arrives.
fn continuous_interval(skip_previous: &AtomicBool, reset: bool) -> bool {
    !skip_previous.swap(reset, Relaxed) && !reset
}

fn recent_presents(previous: u64, continuous: bool, state: Option<(u32, u32, u32)>) -> u64 {
    match state {
        Some((0, n @ 1..=255, _)) if continuous => (previous << 8) | u64::from(n),
        _ => 0,
    }
}

/// Counts are generated frames. Streamline's observations include the real
/// frame too. None means the requested mode hasn't taken effect yet.
fn dlss_status(asked: u32, most: u32, recent: Option<u64>) -> String {
    let configured = asked.min(most) + 1;
    let mut said = match recent {
        None => "DLSS: taken at the title's next present.".to_owned(),
        Some(0) => format!("DLSS {configured}x configured, waiting for samples."),
        Some(history) => {
            let counts = history.to_ne_bytes();
            let samples = counts.iter().filter(|&&n| n != 0).count();
            let shown: u32 = counts.into_iter().map(u32::from).sum();
            let average = f64::from(shown) / samples as f64;
            format!("DLSS {configured}x configured, recent average {average:.1}x.")
        }
    };
    if asked > most {
        said.push_str(&format!(" {}x requested, cap {}x.", asked + 1, most + 1));
    }
    said
}

/// Streamline's frame generation off, its resources kept.
fn streamline_off() {
    crate::streamline::dlssg(false, 1);
    SL_PRESENTS.store(0, Relaxed);
    SL_EACH.store(0, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    invalidate_inputs(true);
    *held(&SL_EARLIER) = None;
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// The HUD-less picture for Streamline where the title's picture is
/// stretched to the window: a render target of the window's size and
/// format, in [`PICTURE_REST`] between uses, made again when either changes.
fn sl_stretched(side: &mut Presenting, window: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let made = &mut side.stretched;
    if let Some((t, w, f)) = made.as_ref()
        && *w == window
        && *f == format.0
    {
        return Some(t.clone());
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(window[0]),
        Height: window[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let t = texture(&desc, PICTURE_REST)?;
    // The one made before may still be read by lists in flight.
    if let Some((old, _, _)) = made.replace((t.clone(), window, format.0)) {
        side.retire(Box::new(old));
    }
    Some(t)
}

// A field describes this frame's warp only. An unsuccessful warp can still
// have recorded GPU work, but its output must never reach either picture.
fn use_warped_picture(path: Option<crate::framewarp::WarpPath>, warped: bool, recorded: bool) -> bool {
    use crate::framewarp::WarpPath;
    warped && match path {
        Some(WarpPath::FrameGeneration) => true,
        Some(WarpPath::RotationField) => recorded,
        _ => false,
    }
}

/// The title presents a frame with DLSS chosen, `count` frames to be
/// generated to each. Its camera and inputs are given to Streamline
/// for the present the caller then makes as it always does (false: the
/// caller presents), which Streamline turns into the generated frames and
/// this one, each shown at its time. A frame without inputs (a menu, the
/// loading screen, one read back at once) has DLSS-G off for its present.
#[allow(clippy::too_many_arguments)]
fn streamline_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    _over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    count: u32,
) -> bool {
    let _zone = larp_tracy::zone!("frame generation: Streamline's inputs");
    if running() != Some(Generator::Dlss) {
        invalidate_inputs(true);
    }
    debug_assert_ne!(count, 0);
    let changed = count != SL_EACH.load(Relaxed);
    if changed {
        SL_PRESENTS.store(0, Relaxed);
        SL_EACH.store(count, Relaxed);
        GENERATED_EACH.store(count, Relaxed);
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        tracing::info!(
            generated_each = count,
            "DLSS frame generation: on, {count} generated to each frame of the title ({}x); Streamline presents \
             and paces",
            count + 1
        );
    }
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = take_submitted();
    let frame = crate::reflex::presenting_frame();
    let mut earlier = held(&SL_EARLIER);
    let mut side = held(&SL_SIDE);
    if let Some(p) = side.as_mut() {
        p.reap();
    }
    static SL_WAS_ON: AtomicBool = AtomicBool::new(false);
    let off = |earlier: &mut Option<View>, counter: &AtomicU64, reason: &'static str| {
        counter.fetch_add(1, Relaxed);
        SL_PRESENTS.store(0, Relaxed);
        *earlier = None;
        if SL_WAS_ON.swap(false, Relaxed) {
            tracing::info!(reason, "DLSS frame generation: paused for frame");
        }
        crate::streamline::dlssg(false, count);
        false
    };
    if plain {
        return off(&mut earlier, &STEPPED_ASIDE, "plain");
    }
    let Some(inputs) = inputs else { return off(&mut earlier, &NO_INPUTS, "no_inputs") };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        return off(&mut earlier, &NO_CAMERA, "no_camera");
    };
    if frame == 0 {
        // No Reflex marker carries this present: its constants would
        // match none.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS frame generation: a present without a Reflex frame; such frames are not generated to (said once)");
        }
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "no_reflex");
    }
    // Track window focus so Alt-Tabbing never permanently exhausts SL_STUCK_TRIES
    // and regaining focus immediately re-arms Streamline DLSS-G.
    let focused = focused_window(swap_chain);
    static WAS_FOCUSED: AtomicBool = AtomicBool::new(true);
    let focus_regained = focused && !WAS_FOCUSED.swap(true, Relaxed);
    if !focused {
        WAS_FOCUSED.store(false, Relaxed);
    }
    if focus_regained {
        *earlier = None;
    }
    let [right, up, forward, position] = view.axes();
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    constants.view_to_clip = single(&view.to_clip);
    constants.clip_to_view = single(&view.from_clip);
    let reset = view.set_history(&mut constants, earlier.as_ref(), inputs.reset);
    constants.jitter = inputs.jitter;
    // Streamline wants the vectors normalised (a screen's width is 1): the
    // upscaler's scale (to pixels of the vectors' texture) over that size,
    // as Darner gives it.
    constants.mvec_scale = [
        scale(inputs.vectors_scale[0]) / inputs.vectors_size[0].max(1) as f32,
        scale(inputs.vectors_scale[1]) / inputs.vectors_size[1].max(1) as f32,
    ];
    constants.position = position;
    constants.up = up;
    constants.right = right;
    constants.forward = forward;
    constants.near = view.near;
    constants.far = view.far;
    constants.fov = view.fov;
    constants.aspect = view.aspect;
    constants.depth_inverted = u8::from(inputs.depth_inverted);
    constants.camera_motion_included = 1;
    constants.motion_vectors_3d = 0;
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);
    if !crate::streamline::set_constants(frame, &constants) {
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "set_constants");
    }
    if side.is_none() {
        *side = Presenting::new(Generator::Dlss, host, swap_chain, (window, format));
    }
    let Some(p) = side.as_mut() else { return off(&mut earlier, &FAILED[Generator::Dlss.index()], "presenting_new") };
    // The HUD-less colour, at the back buffer's size: the title's picture
    // before its interface planes and our panel go over it (a copy where it
    // has the window's size, drawn stretched where not). With it DLSS-G
    // leaves the interface and the panel out of what it moves.
    let hudless: Option<ID3D12Resource> = if size == window {
        p.pictures_for(size, format, 0, &[]).map(|pictures| pictures.kept.clone())
    } else {
        sl_stretched(p, window, format)
    };
    let stretch = size != window;
    let mut tagged = false;
    let mut warped_for_present: Option<ID3D12Resource> = None;
    let path = crate::framewarp::generation_path(p.field_refused);
    if crate::framewarp::active() {
        // Say why no warp is recorded under DLSS-G; a recorded one says its own.
        use crate::framewarp::{WarpState, note};
        if hudless.is_some() && stretch {
            note(WarpState::Stretched);
        } else if path.is_none() {
            note(if p.field_refused { WarpState::FieldRefused } else { WarpState::BlockedByFg });
        }
    }
    let mut work = crate::framewarp::WarpWork::default();
    let mut field = p.warp_field.take();
    let mut field_recorded = false;
    let mut field_failed = false;
    let ran = p.run(host, |list| {
        // SAFETY: an open list of ours; the title's picture read where its
        // layout holds a copy's read or bracketed to where one does; our
        // picture and input copies in their states of rest, left in them.
        unsafe {
            if let Some(kept) = &hudless {
                if stretch {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record(host, list, kept, window, format, &shown.texture, format, false);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                } else {
                    let target = path.and_then(|path| {
                        let fw_in = crate::framewarp::WarpFrameInputs {
                            depth: inputs.copies.depth.clone(),
                            depth_size: inputs.render,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                            view,
                            consumed: inputs.consumed,
                        };
                        crate::framewarp::record_warp(
                            host,
                            list,
                            shown,
                            window,
                            format,
                            &fw_in,
                            path,
                            &mut work,
                        )
                    });
                    // After the first warp explicitly write a zero field on
                    // still frames. Never recycle the preceding rotation.
                    if path == Some(crate::framewarp::WarpPath::RotationField) && (target.is_some() || field.is_some()) {
                        // Keep the old identity alive across replacement so its
                        // address cannot be recycled by the new allocation.
                        let old = field.as_ref().map(|f| f.texture.clone());
                        match crate::framewarp::field::Field::ensure(&mut field, &host.device, window) {
                            Ok(()) => {
                                crate::framewarp::tag_new(old.as_ref(), field.as_ref().map(|f| &f.texture), |texture| {
                                    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                                    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, texture);
                                });
                                drop(old);
                                field_recorded = field.as_ref().is_some_and(|f| {
                                    f.record(list, &view, &target.unwrap_or(view), constants.mvec_scale)
                                });
                                field_failed = !field_recorded;
                            }
                            Err(error) => {
                                tracing::warn!(%error, "frame warp: could not create the DLSS-G distortion field");
                                field_failed = true;
                            }
                        }
                    }
                    let fw_src = work.output.as_ref().filter(|_| use_warped_picture(path, target.is_some(), field_recorded));
                    let (read, unread) = if fw_src.is_none() {
                        crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE)
                    } else {
                        Default::default()
                    };
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, fw_src.unwrap_or(&shown.texture));
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                    if fw_src.is_some() {
                        warped_for_present = Some(kept.clone());
                    }
                }
            }
        }
        let extent = |w: u32, h: u32| crate::streamline::Extent { top: 0, left: 0, width: w, height: h };
        tagged = crate::streamline::tag(
            frame,
            list,
            crate::streamline::Tag {
                texture: &inputs.copies.depth,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.render[0], inputs.render[1]),
            },
            crate::streamline::Tag {
                texture: &inputs.copies.vectors,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.vectors_size[0], inputs.vectors_size[1]),
            },
            hudless.as_ref().map(|kept| crate::streamline::Tag {
                texture: kept,
                state: PICTURE_REST.0 as u32,
                extent: extent(window[0], window[1]),
            }),
            field.as_ref().filter(|_| field_recorded).map(|f| crate::streamline::Tag {
                texture: &f.texture,
                state: crate::framewarp::field::REST.0 as u32,
                extent: extent(f.size[0], f.size[1]),
            }),
        );
    });
    work.bind_private(&p.fence, p.sent, ran);
    let has_hudless = hudless.is_some();
    p.retire(Box::new((hudless, inputs.copies.clone())));
    // NR can release its output on the very next present. Its own fence
    // covers evaluation, while this list has a later, independent fence.
    if shown.rest().is_some() {
        p.retire(Box::new(shown.texture.clone()));
    }
    if work.output.is_some() || field_recorded {
        p.retire(Box::new((work, field.as_ref().filter(|_| field_recorded).cloned())));
    }
    if field_failed || (field_recorded && !tagged) {
        p.field_refused = true;
        crate::framewarp::note(crate::framewarp::WarpState::FieldRefused);
        tracing::warn!("frame warp: distortion field unavailable, leaving DLSS-G unwarped until resize");
    } else {
        p.warp_field = field;
    }
    if !ran || !tagged {
        *held(&SL_WARPED) = None;
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "tag_failed");
    }
    *held(&SL_WARPED) = warped_for_present;
    static REARM_GRACE: AtomicU32 = AtomicU32::new(0);
    const POST_REARM_GRACE: u32 = 5;
    static SKIP_PREVIOUS: AtomicBool = AtomicBool::new(false);
    let continuous = continuous_interval(&SKIP_PREVIOUS, reset);
    let rearm = |requested, grace| {
        SL_PRESENTS.store(0, Relaxed);
        SKIP_PREVIOUS.store(true, Relaxed);
        let result = crate::streamline::dlssg_rearm(requested);
        if let Some(actual) = result {
            SL_EACH.store(actual, Relaxed);
            GENERATED_EACH.store(actual, Relaxed);
        }
        // Only allow estimated presentations after a successful off call.
        REARM_GRACE.store(if result.is_some() { grace } else { 0 }, Relaxed);
        result
    };
    let active_count = if focus_regained {
        let Some(rearmed) = rearm(count, POST_REARM_GRACE) else {
            // Focus recovery already cleared the previous view and tried Off.
            // Do not send a second slDLSSGSetOptions on this frame (#227).
            FAILED[Generator::Dlss.index()].fetch_add(1, Relaxed);
            SL_WAS_ON.store(false, Relaxed);
            tracing::warn!(
                requested = count,
                "DLSS frame generation: window focus regained; re-arm failed, will retry on the next eligible present"
            );
            return false;
        };
        tracing::info!(
            generated_each = rearmed,
            "DLSS frame generation: window focus regained; DLSS-G re-enable scheduled"
        );
        rearmed
    } else {
        let Some(active) = crate::streamline::dlssg(true, count) else {
            return off(&mut earlier, &FAILED[Generator::Dlss.index()], "dlssg_on_failed");
        };
        active
    };
    SL_WAS_ON.store(true, Relaxed);
    if active_count != count {
        SL_EACH.store(active_count, Relaxed);
        GENERATED_EACH.store(active_count, Relaxed);
    }
    let continuous = continuous && focused && !changed && active_count == count;
    *earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(active_count), Relaxed);
    // How DLSS-G stands (as of the last present), each frame: a change of
    // status is said at once, the rest every ten seconds or so. As Darner
    // does: on, asked for 2 or more, yet showing one frame a present for
    // SL_STUCK_AFTER presents in a row, it is switched off (on again at the
    // next frame), at most SL_STUCK_TRIES times until it shows more again.
    let state = crate::streamline::dlssg_state();
    // This reading covers the preceding interval. Exclude transitions and
    // record it before F9 applies its post-rearm grace estimate.
    SL_PRESENTS.store(recent_presents(SL_PRESENTS.load(Relaxed), continuous, state), Relaxed);
    let (status, presented) = if let Some((status, presented, most)) = state {
        // The panel's shown rate (F9) counts only the frames Streamline actually
        // generated. Allow a brief post-rearm grace window (5 presents) so
        // Alt-Tab recovery does not flicker to 1x, but never fabricate generated
        // frames when DLSS-G has genuinely stopped (#157).
        let grace = REARM_GRACE.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1))).unwrap_or(0);
        let extra = if presented >= 2 {
            REARM_GRACE.store(0, Relaxed);
            presented - 1
        } else if status == 0 && focused && grace > 0 {
            active_count
        } else {
            0
        };
        crate::overlay::perf::presented_more(u64::from(extra));
        // What the menu offers and a count asked for is held to (monotonic: a
        // transient 1 on resume never downgrades an offered 4x).
        raise_most(&DLSS_MOST, most);
        static STATUS: AtomicU32 = AtomicU32::new(0);
        if STATUS.swap(status, Relaxed) != status {
            tracing::warn!(
                status = format_args!("{status:#x}"),
                "DLSS frame generation: DLSS-G status changed (0 fine; bits: 1 resolution too low, \
                 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 GetCurrentBackBufferIndex not called)"
            );
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = held(&LAST);
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
            *last = Some(Instant::now());
            tracing::info!(
                status = format_args!("{status:#x}"),
                presented_each = presented,
                most_generated = most,
                hudless = has_hudless,
                "DLSS frame generation: running"
            );
        }
        (status, presented)
    } else {
        // Issue #205: persistent slDLSSGGetState failures must still feed stuck-FG recovery
        // rather than silently bypassing it.
        (u32::MAX, 1)
    };
    static STUCK: AtomicU32 = AtomicU32::new(0);
    static TRIES: AtomicU32 = AtomicU32::new(0);
    static LAST_RETRY: Mutex<Option<Instant>> = Mutex::new(None);
    const SL_STUCK_AFTER: u32 = 90;
    const SL_STUCK_TRIES: u32 = 3;
    const SL_RETRY_COOLDOWN: Duration = Duration::from_secs(15);
    if focus_regained || presented >= 2 {
        STUCK.store(0, Relaxed);
        TRIES.store(0, Relaxed);
        *held(&LAST_RETRY) = None;
    } else if !focused {
        // While Alt-Tabbed / unfocused, DWM pauses DLSS-G frame pacing;
        // never burn retry attempts while unfocused.
        STUCK.store(0, Relaxed);
    } else if TRIES.load(Relaxed) < SL_STUCK_TRIES {
        let stuck = STUCK.fetch_add(1, Relaxed) + 1;
        if stuck >= SL_STUCK_AFTER {
            STUCK.store(0, Relaxed);
            let tries = TRIES.fetch_add(1, Relaxed) + 1;
            *held(&LAST_RETRY) = Some(Instant::now());
            // During stuck retries keep reporting only observed presentations.
            let outcome = if rearm(active_count, 0).is_some() {
                "DLSS-G re-enable scheduled"
            } else {
                "DLSS-G re-arm failed"
            };
            tracing::warn!(
                presents = SL_STUCK_AFTER,
                tries,
                state_ok = state.is_some(),
                status = format_args!("{status:#x}"),
                "DLSS frame generation: showed one frame per present; {outcome}"
            );
        }
    } else {
        // Issue #67 / #205: 30-fps pause/map screens or transient SDK errors can exhaust
        // SL_STUCK_TRIES while the window stays focused. After a cooldown, re-arm automatically
        // so gameplay recovers FG without needing an Alt-Tab cycle.
        let ready_to_rearm = held(&LAST_RETRY).is_some_and(|t| t.elapsed() >= SL_RETRY_COOLDOWN);
        if ready_to_rearm {
            STUCK.store(0, Relaxed);
            TRIES.store(0, Relaxed);
            *held(&LAST_RETRY) = Some(Instant::now());
            *earlier = None;
            match rearm(active_count, POST_REARM_GRACE) {
                Some(rearmed) => tracing::info!(
                    generated_each = rearmed,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown elapsed after stuck retries; DLSS-G re-enable scheduled"
                ),
                None => tracing::warn!(
                    requested = active_count,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown re-arm failed; Streamline unavailable or refused slDLSSGSetOptions"
                ),
            }
        }
    }
    false
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    // First drain and settle the dedicated FSR pacer thread + its presenter fence
    // so zero swapchain backbuffers remain referenced before ResizeBuffers.
    pacer_drain(DrainMode::DropAll);
    // Host presenter -> PRESENTING -> SL_SIDE. Neither
    // sent value may move until the two-owner transaction is committed.
    {
        let mut fsr = held(&PRESENTING);
        let mut dlss = held(&SL_SIDE);
        let owners = [fsr.as_ref(), dlss.as_ref()];
        let sent = owners.map(|p| p.map_or(0, |p| p.sent));
        let start = Instant::now();
        let deadline = start.checked_add(Duration::from_secs(2)).unwrap_or(start);
        let done = match preflight(sent, deadline, Instant::now,
            || owners.map(|p| p.map_or(0, Presenting::observe)), std::thread::sleep) {
            Ok(done) => done,
            Err(ResizeError::Removed(i)) => crate::host::fail(format_args!(
                "{} resize: device removed, sent {}, observed {}", ["FSR", "DLSS"][i], sent[i], u64::MAX)),
            Err(ResizeError::TimedOut(values)) => crate::host::fail(format_args!(
                "frame generation resize timed out after 2 s: FSR/DLSS sent {sent:?}, observed {values:?}")),
        };
        // The host settled its own copy lists before entering this hook.
        crate::framewarp::discard_timing();
        if let Some(p) = fsr.as_mut() { p.resize_ready(done[0]); }
        if let Some(p) = dlss.as_mut() { p.resize_ready(done[1]); }
    }
    *held(&SL_WARPED) = None;
    *held(&SL_EARLIER) = None;
    crate::framewarp::clear_field_refused();
    if crate::streamline::active() && SL_EACH.load(Relaxed) != 0 {
        crate::streamline::resizing();
        SL_PRESENTS.store(0, Relaxed);
    }
}

/// Dedicated lock-free FSR pacer thread (PengVIn 0.3.2 pacing law):
/// elevates to `THREAD_PRIORITY_HIGHEST`, waits on each batch's GPU generation
/// fence outside all locks, schedules `Generated(0..each)` + `Kept` with
/// continuous cross-batch `next_due`, monitor-refresh `min_gap`, and smooth
/// 7% catch-up, and presents via its private `PacerPresenter` with zero
/// contention against the title thread.
fn pacer(host: &'static Host) {
    crate::host::frame_thread();
    // SAFETY: elevate this dedicated pacing thread to match PengVIn's SCHED_FIFO.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let Some(mut presenter) = PacerPresenter::new(host) else {
        tracing::error!("FSR pacer: could not create presenter fence");
        return;
    };
    let Ok(raw_event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        tracing::error!("FSR pacer: could not create fence event");
        return;
    };
    let fence_event = Arc::new(FenceEvent(raw_event));
    {
        let mut q = held(&PACER_QUEUE);
        q.fence_event = Some(fence_event.clone());
    }
    PACER_RUNNING.store(true, Release);
    const SPIN_WAKE_MARGIN: Duration = Duration::from_micros(1800);
    const SPIN_HEADROOM: Duration = Duration::from_micros(1500);
    const STATS_EVERY: Duration = Duration::from_secs(5);

    struct PacerStats {
        since: Instant,
        last_present: Option<Instant>,
        presents: u64,
        generated: u64,
        ahead_count: u64,
        dropped_base: u64,
        gap_sum_ms: f64,
        gap_min_ms: f64,
        gap_max_ms: f64,
        gap_n: u64,
        call_sum_ms: f64,
        call_max_ms: f64,
        gpu_copy_sum_ms: f64,
        gpu_copy_max_ms: f64,
        gpu_copy_n: u64,
        prev_submit: Option<(u64, Instant)>,
    }

    let mut stats = PacerStats {
        since: Instant::now(),
        last_present: None,
        presents: 0,
        generated: 0,
        ahead_count: 0,
        dropped_base: DROPPED.load(Relaxed),
        gap_sum_ms: 0.0,
        gap_min_ms: f64::INFINITY,
        gap_max_ms: 0.0,
        gap_n: 0,
        call_sum_ms: 0.0,
        call_max_ms: 0.0,
        gpu_copy_sum_ms: 0.0,
        gpu_copy_max_ms: 0.0,
        gpu_copy_n: 0,
        prev_submit: None,
    };

    let mut state = held(&PACER_QUEUE);
    loop {
        if let Some(mode) = state.drain {
            let mut last_kept: Option<PacedFrame> = None;
            while let Some(item) = state.queue.pop_front() {
                if item.which == Shown::Kept {
                    last_kept = Some(item);
                } else {
                    DROPPED.fetch_add(1, Relaxed);
                }
            }
            if mode == DrainMode::DropAll {
                CANCELED.fetch_add(1, Relaxed);
                last_kept = None;
            }
            if let Some(kept) = last_kept {
                state.in_present = true;
                drop(state);
                if let Some((fence, val)) = &kept.ready {
                    // Wait briefly for copy/gen fence before showing Kept.
                    let done = unsafe { fence.GetCompletedValue() };
                    if done != u64::MAX && done < *val {
                        unsafe {
                            if fence.SetEventOnCompletion(*val, fence_event.0).is_ok() {
                                let _ = WaitForSingleObject(fence_event.0, 50);
                            }
                        }
                    }
                }
                LATE.fetch_add(1, Relaxed);
                let _ = presenter.show_from(host, &kept.swap_chain, kept.window, &kept.pictures, Shown::Kept);
                state = held(&PACER_QUEUE);
                state.in_present = false;
            }
            if mode == DrainMode::DropAll {
                drop(state);
                presenter.wait_idle();
                state = held(&PACER_QUEUE);
            }
            state.next_due = None;
            state.apart = None;
            state.late = Duration::ZERO;
            state.timing.suspend();
            state.drain = None;
            stats.last_present = None;
            stats.prev_submit = None;
            PACER_IDLE.notify_all();
            continue;
        }

        let Some(front) = state.queue.front().cloned() else {
            state = PACER_WAKE.wait(state).unwrap_or_else(|e| e.into_inner());
            continue;
        };

        if let Some((fence, val)) = front.ready {
            // SAFETY: live fence.
            let done = unsafe { fence.GetCompletedValue() };
            if done != u64::MAX && done < val {
                drop(state);
                // SAFETY: live fence and owned event handle; all locks released.
                unsafe {
                    if fence.SetEventOnCompletion(val, fence_event.0).is_ok() {
                        let _ = WaitForSingleObject(fence_event.0, 15);
                    }
                }
                state = held(&PACER_QUEUE);
            } else {
                state.schedule_ready(fence.as_raw() as usize, val, Instant::now());
            }
            continue;
        }

        let now = Instant::now();
        let ahead = state.queue.len() > state.shown.max(2) * 3;
        let due = if ahead {
            state.apart.unwrap_or(now)
        } else {
            state.next_due.map_or(front.due, |next| front.due.max(next))
        };
        if due > now {
            let rem = due - now;
            if rem > SPIN_WAKE_MARGIN {
                state = PACER_WAKE
                    .wait_timeout(state, rem - SPIN_HEADROOM)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            } else {
                drop(state);
                crate::frame_pacer::sleep_until_instant(due);
                state = held(&PACER_QUEUE);
            }
            continue;
        }

        let Some(p) = state.queue.pop_front() else {
            continue;
        };
        let queue_after_pop = state.queue.len();
        let sc_raw = p.swap_chain.as_raw() as usize;
        let min_gap = state.min_gap(sc_raw);
        state.unread = state.unread.wrapping_add(1);
        let probe_refresh = state.unread >= 256 || state.refresh.is_none_or(|(sc, _)| sc != sc_raw);
        if probe_refresh {
            state.unread = 0;
        }
        state.in_present = true;
        drop(state);

        let _zone = larp_tracy::zone!("frame generation: paced present");
        if let Some((prev_seq, prev_at)) = stats.prev_submit {
            let completed = presenter.observe();
            if completed != u64::MAX && completed < prev_seq {
                let wait_ms = prev_at.elapsed().as_secs_f64() * 1e3;
                stats.gpu_copy_sum_ms += wait_ms;
                stats.gpu_copy_max_ms = stats.gpu_copy_max_ms.max(wait_ms);
                stats.gpu_copy_n += 1;
            } else {
                stats.gpu_copy_n += 1;
            }
        }
        let start = Instant::now();
        let outcome = presenter.show_from(host, &p.swap_chain, p.window, &p.pictures, p.which);
        let call_ms = start.elapsed().as_secs_f64() * 1e3;
        stats.prev_submit = Some((presenter.sent, start));
        let refreshed = if probe_refresh { display_refresh_period(&p.swap_chain) } else { None };

        stats.presents += 1;
        if matches!(p.which, Shown::Generated(_)) {
            stats.generated += 1;
        }
        if ahead {
            stats.ahead_count += 1;
        }
        if let Some(prev) = stats.last_present.replace(start) {
            let gap_ms = start.saturating_duration_since(prev).as_secs_f64() * 1e3;
            stats.gap_sum_ms += gap_ms;
            stats.gap_min_ms = stats.gap_min_ms.min(gap_ms);
            stats.gap_max_ms = stats.gap_max_ms.max(gap_ms);
            stats.gap_n += 1;
        }
        stats.call_sum_ms += call_ms;
        stats.call_max_ms = stats.call_max_ms.max(call_ms);
        if start.saturating_duration_since(stats.since) >= STATS_EVERY && stats.presents > 0 {
            let dropped_now = DROPPED.load(Relaxed);
            let dropped_delta = dropped_now.saturating_sub(stats.dropped_base);
            let mean_gap = if stats.gap_n > 0 { stats.gap_sum_ms / stats.gap_n as f64 } else { 0.0 };
            let min_gap_obs = if stats.gap_n > 0 { stats.gap_min_ms } else { 0.0 };
            let mean_call = stats.call_sum_ms / stats.presents as f64;
            let late_copy_ms = if stats.gpu_copy_n > 0 { stats.gpu_copy_sum_ms / stats.gpu_copy_n as f64 } else { 0.0 };
            tracing::info!(
                dedicated_present_queue = host.dedicated_present_queue_active(),
                presents = stats.presents,
                generated = stats.generated,
                dropped = dropped_delta,
                ahead = stats.ahead_count,
                queue_len = queue_after_pop,
                gap_ms = format_args!("{mean_gap:.2} [{min_gap_obs:.2}, {:.2}]", stats.gap_max_ms),
                present_call_ms = format_args!("{mean_call:.2} (max {:.2})", stats.call_max_ms),
                prev_copy_still_busy_ms = format_args!("{late_copy_ms:.2} (max {:.2})", stats.gpu_copy_max_ms),
                last_hr = match outcome { Show::Called { hr, .. } => hr, Show::NotSubmitted => -1 },
                "FSR pacer: last 5 s of paced presents"
            );
            stats.since = start;
            stats.presents = 0;
            stats.generated = 0;
            stats.ahead_count = 0;
            stats.dropped_base = dropped_now;
            stats.gap_sum_ms = 0.0;
            stats.gap_min_ms = f64::INFINITY;
            stats.gap_max_ms = 0.0;
            stats.gap_n = 0;
            stats.call_sum_ms = 0.0;
            stats.call_max_ms = 0.0;
            stats.gpu_copy_sum_ms = 0.0;
            stats.gpu_copy_max_ms = 0.0;
            stats.gpu_copy_n = 0;
        }

        state = held(&PACER_QUEUE);
        state.in_present = false;
        if let Some(period) = refreshed {
            state.refresh = Some((sc_raw, period));
        }
        let apart = start + min_gap.min(p.step);
        state.apart = Some(apart);
        state.next_due = Some(if ahead {
            apart
        } else {
            state.late += apart.saturating_duration_since(due + p.step);
            (due + p.step).max(apart)
        });
        if state.drain.is_some() && state.queue.is_empty() {
            PACER_IDLE.notify_all();
        }
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// inactive owners remain visible until their outstanding work drains.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    // Telemetry observes only. Never poll fences or wait behind a presenter.
    let outstanding = |side: &Mutex<Option<Presenting>>| {
        side.try_lock().ok().map(|p| p.as_ref().map_or(0, |p| p.retiring.len()))
    };
    let fsr_holds = outstanding(&PRESENTING);
    let dlss_holds = outstanding(&SL_SIDE);
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0
        && fsr_holds == Some(0) && dlss_holds == Some(0)
        && [&ATTEMPTS, &CANCELED, &UNDELIVERED].iter().all(|n| n.load(Relaxed) == 0)
    {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(?fsr_holds, ?dlss_holds, attempts = take(&ATTEMPTS), successes = presented,
        generated_successes = take(&GENERATED_PRESENTED), statuses = take(&STATUS),
        errors = take(&ERRORS), resize_canceled = take(&CANCELED), undelivered = take(&UNDELIVERED),
        "FSR presentation outcomes");
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::{Arc, AtomicBool, COPY_SLOTS, CopySlot, continuous_interval, copy_slot, dlss_status, recent_presents};

    #[test]
    fn resize_requires_both_owners_before_any_commit() {
        use super::{Finished, ResizeError, preflight, retire_completed};
        use std::time::{Instant, Duration};
        let now = Instant::now();
        for (sent, seen, error) in [
            ([7, 7], [7, 6], ResizeError::TimedOut([7, 6])),
            ([7, 7], [6, 7], ResizeError::TimedOut([6, 7])),
            ([7, 7], [u64::MAX, 6], ResizeError::Removed(0)),
            ([7, 7], [7, u64::MAX], ResizeError::Removed(1)),
            ([0, 0], [u64::MAX, 0], ResizeError::Removed(0)),
            ([0, 7], [0, 6], ResizeError::TimedOut([0, 6])),
            ([7, 0], [6, 0], ResizeError::TimedOut([6, 0])),
        ] {
            let mut holds = vec![(7, Arc::new(7))];
            let weak = Arc::downgrade(&holds[0].1);
            let mut commit = |done: [Finished; 2]| retire_completed(&mut holds, done[0]);
            let first = preflight(sent, now, || now, || seen, |_| panic!()).map(&mut commit);
            assert_eq!(first, Err(error));
            assert!(weak.upgrade().is_some());
            preflight(sent, now, || now, || [7, 8], |_| panic!()).map(commit).unwrap();
            assert!(weak.upgrade().is_none());
        }
        for sent in [[0, 0], [0, 7], [7, 0], [7, 7]] {
            assert_eq!(preflight(sent, now, || now, || sent, |_| panic!()), Ok(sent.map(Finished)));
        }
        let t = std::cell::Cell::new(now);
        let deadline = now + Duration::from_micros(250);
        let mut sleeps = Vec::new();
        let done = preflight([7, 7], deadline, || t.get(),
            || [7, if t.get() == deadline { 7 } else { 6 }],
            |d| { sleeps.push(d.as_micros()); t.set(t.get() + d); });
        assert_eq!(sleeps, [200, 50]);
        assert_eq!(done, Ok([Finished(7); 2]));
    }

    #[test]
    fn stopped_lists_drain_once_before_nonblocking_pool_trim() {
        use super::{completion, next_signal, retire_completed, trim_copies, Relaxed};
        use std::sync::Mutex;
        let retry = AtomicBool::new(true);
        let pair = Arc::new(7);
        let pool = Mutex::new(vec![pair.clone()]);
        let mut retiring = vec![(7, pair.clone())];
        let weak = Arc::downgrade(&pair);
        for value in [6, 6, u64::MAX, 7, 7, 8] {
            if let Some(done) = completion(value) {
                retire_completed(&mut retiring, done);
                assert_eq!(done.0 >= 7, retiring.is_empty());
            } else {
                assert_eq!(retiring.len(), 1);
            }
            trim_copies(&pool, &retry, || true);
            assert!(retry.load(Relaxed));
        }
        drop(pair);
        let guard = pool.lock().unwrap();
        trim_copies(&pool, &retry, || panic!());
        assert!(retry.load(Relaxed));
        drop(guard);
        trim_copies(&pool, &retry, || false);
        assert!(weak.upgrade().is_some());
        trim_copies(&pool, &retry, || true);
        assert!(weak.upgrade().is_none());
        assert!(!retry.load(Relaxed));
        assert_eq!(next_signal(6), Some(7));
        assert_eq!(next_signal(u64::MAX - 1), None);
        assert_eq!(next_signal(u64::MAX), None);
    }

    #[test]
    fn transitions_and_shared_only_capture_preserve_live_readers() {
        use super::{Generator, keep_inputs, selected};
        for generator in Generator::BOTH {
            assert_eq!(selected((generator, 0)), None);
            assert_eq!(selected((generator, 1)), Some(generator));
            for requested in [0, 1] {
                assert!(keep_inputs(true, 0, true, requested));
                assert!(!keep_inputs(true, 0, false, requested));
                assert!(keep_inputs(false, 1, false, requested));
                assert_eq!(keep_inputs(false, 0, false, requested), requested > 0);
            }
        }
    }

    #[test]
    fn stale_success_or_miss_cannot_overwrite_a_new_pose() {
        use super::{AtomicU64, Publication, Release, current_inputs, publish_current};
        use std::sync::Mutex;
        let epoch = AtomicU64::new(7);
        let pending = Mutex::new((None, None));
        let pool = Mutex::new(Vec::<u8>::new());
        let publish = |captured, key, pose| publish_current(&pending, &epoch, captured, || true, |state| {
            if key != 0 { state.0 = pose; }
            state.1 = pose;
            pose.is_none()
        });
        assert_eq!(publish(7, 1, Some(1)), Publication::Accepted { cut: false });
        {
            let mut queue = pending.lock().unwrap();
            epoch.fetch_add(1, Release);
            *queue = (None, None);
        }
        assert_eq!(publish(8, 2, Some(2)), Publication::Accepted { cut: false });
        assert!(current_inputs(&pool, &epoch, 7).is_none());
        for (key, pose) in [(1, Some(1)), (1, None), (0, None)] {
            assert_eq!(publish(7, key, pose), Publication::Stale);
            assert_eq!(*pending.lock().unwrap(), (Some(2), Some(2)));
        }
        assert_eq!(publish(8, 0, None), Publication::Accepted { cut: true });
        assert_eq!(*pending.lock().unwrap(), (Some(2), None));
    }

    #[test]
    fn pacer_startup_is_cached_including_failure() {
        for result in [Ok(()), Err("no gameplay host"), Err("OS spawn error")] {
            let slot = std::sync::OnceLock::new();
            assert_eq!(super::start_worker(&slot, || result.map_err(str::to_owned)), result);
            assert_eq!(super::start_worker(&slot, || panic!()), result);
        }
    }

    #[test]
    fn pair_deadline_is_relative_to_actual_entry_even_when_present_blocks() {
        use super::{Cadence, Duration, Instant, Show};
        let us = Duration::from_micros;
        let t = Instant::now();
        for period in [33334, 25000, 16668] {
            for prep in [0, 6000, 9000] {
                let mut cadence = Cadence::default();
                assert_eq!(cadence.arrive(t, true), None);
                assert!(!cadence.permit(t, false));
                let entry = t + us(period + prep);
                assert_eq!(cadence.arrive(t + us(period), true), Some(us(period)));
                assert!(cadence.permit(entry, false));
                for block in [0, period / 2, period / 2 + 2000] {
                    let show = Show::Called { entered: entry, returned: entry + us(block), hr: 0 };
                    let due = show.due(us(period)).unwrap();
                    assert_eq!(due - entry, us(period / 2));
                    if period == 16668 && prep == 9000 { assert_eq!(due - (t + us(period)), us(17334)); }
                    assert_eq!(due.saturating_duration_since(entry + us(block)), us((period / 2).saturating_sub(block)));
                    cadence.kept = Some(due);
                    cadence.paired = true;
                    assert!(!cadence.permit(due, false));
                    assert!(!cadence.permit(due + us(period / 2), true));
                    assert!(cadence.permit(entry + us(period), false));
                    assert!(!cadence.permit(due + us(period), false));
                }
            }
        }
    }

    #[test]
    fn pause_focus_and_recovery_reseed_the_estimate() {
        use super::{Cadence, Duration, Instant};
        let mut c = Cadence::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(c.arrive(t, true), None);
        assert_eq!(c.arrive(t + ms(20), true), Some(ms(20)));
        assert_eq!(c.arrive(t + ms(50), true), Some(ms(30)));
        assert_eq!(c.interval, Some(ms(25)));
        assert_eq!(c.arrive(t + ms(151), true), None);
        assert_eq!(c.interval, None);
        assert_eq!(c.arrive(t + ms(152), true), Some(ms(1)));
        assert_eq!(c.interval, Some(ms(4)));
        assert_eq!(c.arrive(t + ms(153), false), None);
        assert_eq!(c.arrive(t + ms(200), true), None);
        assert_eq!(c.arrive(t + ms(216), true), Some(ms(16)));
        assert_eq!(c.interval, Some(ms(16)));
    }

    #[test]
    fn kept_retries_only_before_a_call_and_never_creates_a_failed_pair() {
        use super::{Duration, Instant, Show, deliver_kept};
        let t = Instant::now();
        for hr in [-1, 0, 1] {
            let mut calls = 0;
            let show = deliver_kept(true, || {
                calls += 1;
                Show::Called { entered: t, returned: t, hr }
            });
            assert_eq!(calls, 1);
            assert_eq!(show.due(Duration::from_millis(20)).is_some(), hr == 0);
        }
        for paired in [true, false] {
            let mut calls = 0;
            let show = deliver_kept(paired, || { calls += 1; Show::NotSubmitted });
            assert_eq!(calls, if paired { 2 } else { 1 });
            assert!(show.due(Duration::from_millis(20)).is_none());
        }
    }

    #[test]
    fn guide_copy_brackets_queue_specific_srvs_on_the_recording_list() {
        use crate::barriers::{ACCESS_SHADER_RESOURCE, holds, resolve_subresource_layout};
        let shape = [2, 2, 2];
        let entries = [([1, 0, 0, 0, 0, 0], 21), ([7, 0, 0, 0, 0, 0], 27)];
        let mut changes = Vec::new();
        super::guide_transitions(
            shape,
            |i| resolve_subresource_layout(shape, if i < 4 { 19 } else { 25 }, entries, i),
            |sub, layout| changes.push((sub[0], layout)),
        ).unwrap();
        assert_eq!(changes, [(1, 21), (7, 27)]);
        assert!(changes.iter().all(|&(_, layout)| holds(layout, ACCESS_SHADER_RESOURCE)));
    }

    #[test]
    fn frame_history_ignores_the_old_camera_on_reset_then_resumes_motion() {
        use super::View;
        let translation = |x| [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, 0.0, 0.0, 1.0]];
        let camera = |x: f64| View {
            to_world: translation(x),
            from_world: translation(-x),
            to_clip: translation(0.0),
            from_clip: translation(0.0),
            near: 0.1,
            far: 100.0,
            fov: 1.0,
            aspect: 1.0,
        };
        let mut constants = crate::streamline::Constants::default();
        let mut earlier = None;
        for (x, requested, expected_reset, motion) in [
            (2.0, false, true, 0.0),
            (5.0, false, false, 3.0),
            (90.0, true, true, 0.0),
            (91.0, false, false, 1.0),
        ] {
            let current = camera(x);
            assert_eq!(current.set_history(&mut constants, earlier.as_ref(), requested), expected_reset);
            assert_eq!(constants.reset, u8::from(expected_reset));
            assert_eq!(constants.clip_to_prev_clip, super::single(&translation(motion)));
            assert_eq!(constants.prev_clip_to_clip, super::single(&translation(-motion)));
            earlier = Some(current);
        }
    }

    #[test]
    fn nr_preserves_warp_only_inputs_and_explicit_misses() {
        for value in [Some(7), None] {
            let mut slot = Some(value);
            assert_eq!(super::read_nr(&mut slot, true, |i| Some(*i)), value);
            assert_eq!(slot, Some(value));
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), value);
            assert_eq!(slot, None);
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), None);
        }
    }

    #[test]
    fn distortion_field_and_warped_picture_are_paired() {
        use crate::framewarp::WarpPath::{FrameGeneration, RotationField};
        for recorded in [false, true] {
            assert!(!super::use_warped_picture(None, true, recorded));
            assert!(!super::use_warped_picture(Some(RotationField), false, recorded));
            assert!(!super::use_warped_picture(Some(FrameGeneration), false, recorded));
            assert!(super::use_warped_picture(Some(FrameGeneration), true, recorded));
            assert_eq!(super::use_warped_picture(Some(RotationField), true, recorded), recorded);
        }
    }

    #[test]
    fn dlss_support_status_fits_f10_and_preserves_other_failures() {
        // settings/menu.rs reserves one column at each edge of its 76-column panel.
        for code in [2, 3, 4, 6, 7, 42, i32::MIN, i32::MAX] {
            let why = format!("DLSS: {}", crate::streamline::support_error(code));
            let text = super::unavailable_status(&why);
            assert!(text.starts_with(&format!("DLSS error {code} - ")));
            assert!(text.chars().count() <= 74, "{text}");
            assert!(super::unavailable_status(&format!("{why}; FSR: missing")).ends_with("; FSR: missing."));
        }
        for why in ["FSR: missing", "DLSS: no camera", "DLSS: no camera; FSR: missing"] {
            assert_eq!(super::unavailable_status(why), format!("Not there: {why}."));
        }
    }

    #[test]
    fn abandoned_recording_cannot_clear_or_replay_inputs_after_pointer_reuse() {
        use super::{This, discard_pending, record_pending, submit_pending};
        let ids = [0u32; 2];
        let [a, b]: [This; 2] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        for stale in [None, Some("discarded")] {
            let mut pending = Vec::new();
            record_pending(&mut pending, a as usize, stale);
            record_pending(&mut pending, b as usize, Some("valid"));
            discard_pending(&mut pending, a as usize);
            let mut seen = Vec::new();
            submit_pending(&mut pending, &[b, a], |input| seen.push(input));
            assert_eq!(seen, [Some("valid")]);
        }
    }

    #[test]
    fn frame_history_recovers_after_a_missed_copy_with_one_reset() {
        use super::{This, carry_reset, discard_pending, record_pending, submit_pending};

        let ids = [0u32; 2];
        let [a, b]: [This; 2] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        // The bool represents the input's reset flag, without GPU resources.
        let mut pending = Vec::new();
        let record = |p: &mut Vec<(usize, Option<bool>)>, list: This, mut next: Option<bool>| {
            let key = list as usize;
            let prior = p.iter_mut().find(|(k, _)| *k == key).map(|(_, input)| input);
            carry_reset(prior, &mut next, |flag| flag);
            record_pending(p, key, next);
        };
        let present = |p: &mut Vec<(usize, Option<bool>)>, lists: &[This]| {
            let mut submitted: Option<Option<bool>> = None;
            for list in lists {
                submit_pending(p, std::slice::from_ref(list), |mut input| {
                    carry_reset(submitted.as_mut(), &mut input, |flag| flag);
                    submitted = Some(input);
                });
            }
            submitted.flatten()
        };
        for previous in [None, Some(true), Some(false)] {
            for same in [true, false] {
                record(&mut pending, a, previous);
                record(&mut pending, if same { a } else { b }, Some(false));
                assert_eq!(present(&mut pending, &[a, b]), Some(previous.unwrap_or(true)));
                record(&mut pending, b, Some(false));
                assert_eq!(present(&mut pending, &[b]), Some(false));
            }
        }
        record(&mut pending, a, None);
        discard_pending(&mut pending, a as usize);
        record(&mut pending, a, Some(false));
        assert_eq!(present(&mut pending, &[a]), Some(false));
        record(&mut pending, a, Some(true));
        record(&mut pending, b, None);
        assert_eq!(present(&mut pending, &[a, b]), None);
        let others = [0u32; COPY_SLOTS];
        record(&mut pending, a, None);
        for id in &others {
            record(&mut pending, std::ptr::from_ref(id).cast(), Some(false));
        }
        record(&mut pending, b, Some(false));
        assert_eq!(present(&mut pending, &[a, b]), Some(true));
        assert_eq!(pending.len(), COPY_SLOTS);
        record(&mut pending, a, None);
        record(&mut pending, b, Some(false));
        assert_eq!(present(&mut pending, &[b, a]), None);
    }

    #[test]
    fn missed_upscale_invalidates_only_the_matching_submission() {
        use super::{This, record_pending, submit_pending};

        // Only addresses are compared. No command list or GPU resources are needed.
        let ids = [0u32; 3];
        let [a, b, unrelated]: [This; 3] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        let mut pending = Vec::new();
        let mut submitted = Some("previous");
        record_pending(&mut pending, a as usize, Some("stale"));
        record_pending(&mut pending, b as usize, Some("other"));
        record_pending(&mut pending, a as usize, None);
        submit_pending(&mut pending, &[unrelated], |input| submitted = input);
        assert_eq!(submitted, Some("previous"));
        submit_pending(&mut pending, &[b], |input| submitted = input);
        assert_eq!(submitted, Some("other"));
        submit_pending(&mut pending, &[a], |input| submitted = input);
        assert_eq!(submitted, None);
        assert!(pending.is_empty());

        // A later success on the same list supersedes a miss. Submission order wins.
        record_pending(&mut pending, a as usize, None);
        record_pending(&mut pending, a as usize, Some("recovered"));
        record_pending(&mut pending, b as usize, None);
        let mut events = Vec::new();
        submit_pending(&mut pending, &[b, a, b], |input| events.push(input));
        assert_eq!(events, [None, Some("recovered")]);
        assert!(pending.is_empty());
    }

    #[test]
    fn dlss_status_separates_configured_and_reported_frames() {
        assert_eq!(dlss_status(3, 1, None), "DLSS: taken at the title's next present. 4x requested, cap 2x.");
        let mut seen = 0;
        assert!(dlss_status(1, 3, Some(seen)).contains("waiting for samples"));
        // A reported 1 stays 1 even during F9's five-present grace period.
        for _ in 0..5 {
            seen = recent_presents(seen, true, Some((0, 1, 1)));
        }
        assert_eq!(dlss_status(1, 3, Some(seen)), "DLSS 2x configured, recent average 1.0x.");
        assert_eq!(
            dlss_status(3, 1, Some(seen)),
            "DLSS 2x configured, recent average 1.0x. 4x requested, cap 2x."
        );
        for _ in 0..4 {
            seen = recent_presents(seen, true, Some((0, 2, 1)));
        }
        assert!(dlss_status(1, 3, Some(seen)).ends_with("1.5x."));
        for _ in 0..4 {
            seen = recent_presents(seen, true, Some((0, 2, 1)));
        }
        assert!(dlss_status(1, 3, Some(seen)).ends_with("2.0x."));
    }

    #[test]
    fn reset_present_is_discarded_when_its_count_arrives() {
        let skip = AtomicBool::new(false);
        let mut history = 0;
        for (reset, count, expected) in [(false, 3, 3), (true, 3, 0), (false, 1, 0), (false, 3, 3)] {
            history = recent_presents(history, continuous_interval(&skip, reset), Some((0, count, 3)));
            assert_eq!(history, expected);
        }
    }

    #[test]
    fn dlss_status_discards_stale_and_unavailable_counts() {
        let prior = recent_presents(0, true, Some((0, 4, 3)));
        assert!(dlss_status(3, 3, Some(prior)).ends_with("4.0x."));
        assert_eq!(recent_presents(prior, false, Some((0, 4, 3))), 0);
        for invalid in [None, Some((1, 2, 1)), Some((0, 0, 1)), Some((0, u32::MAX, 1))] {
            assert_eq!(recent_presents(prior, true, invalid), 0);
        }
    }

    #[test]
    fn input_copy_pool_uses_only_idle_slots() {
        let pool: Vec<_> = (0..COPY_SLOTS).map(Arc::new).collect();
        let mut in_flight = pool.clone();
        assert_eq!(copy_slot(&pool[..COPY_SLOTS - 1], |_| true), Some(CopySlot::New));
        assert_eq!(copy_slot(&pool, |_| true), None);

        let last = COPY_SLOTS - 1;
        in_flight.pop();
        assert_eq!(copy_slot(&pool, |&key| key == last), Some(CopySlot::Reuse(last)));
        assert_eq!(copy_slot(&pool, |&key| key == 0), Some(CopySlot::Replace(last)));
    }

    #[test]
    fn fsr_mfg_schedule_spaces_2x_3x_4x_and_5x_evenly() {
        use super::{Duration, Instant, Show, Shown, catch_up_spare, kept_frames, kept_slot};
        let t0 = Instant::now();
        let show = Show::Called { entered: t0, returned: t0, hr: 0 };
        let period = Duration::from_millis(30);
        // 2x (each = 1): Kept at +15ms
        let p2 = show.schedule(period, 1).unwrap();
        assert_eq!(p2, vec![(Shown::Kept, t0 + Duration::from_millis(15))]);
        // 3x (each = 2): Generated(1) at +10ms, Kept at +20ms
        let p3 = show.schedule(period, 2).unwrap();
        assert_eq!(
            p3,
            vec![
                (Shown::Generated(1), t0 + Duration::from_millis(10)),
                (Shown::Kept, t0 + Duration::from_millis(20)),
            ]
        );
        // 5x (each = 4): Generated(1..4) at +6, +12, +18ms, Kept at +24ms
        let p5 = show.schedule(period, 4).unwrap();
        assert_eq!(
            p5,
            vec![
                (Shown::Generated(1), t0 + Duration::from_millis(6)),
                (Shown::Generated(2), t0 + Duration::from_millis(12)),
                (Shown::Generated(3), t0 + Duration::from_millis(18)),
                (Shown::Kept, t0 + Duration::from_millis(24)),
            ]
        );
        // PengVIn kept_frames + kept_slot + 7% catch_up_spare on 35 FPS (28.57 ms) @ 160 Hz (6.25 ms + 0.3 ms)
        let interval = Duration::from_micros(28_570);
        let min_gap = Duration::from_micros(6_550);
        // 3x (3 frames): 3 * 6.55ms = 19.65ms < 35.12ms -> all 3 frames kept!
        let k3 = kept_frames(interval, min_gap, 3, Duration::ZERO);
        assert_eq!(k3.frames, 3);
        assert_eq!(kept_slot(0, 3, 3), 0);
        assert_eq!(kept_slot(2, 3, 3), 2);
        // 5x (5 frames): 5 * 6.55ms = 32.75ms < 35.12ms -> all 5 frames kept on 160Hz!
        let k5 = kept_frames(interval, min_gap, 5, Duration::ZERO);
        assert_eq!(k5.frames, 5);
        // Smooth catch-up spare is bounded by 7% of step and never violates min_gap.
        let spare = catch_up_spare(Duration::from_millis(10), min_gap);
        assert_eq!(spare, Duration::from_micros(700));
        // DLSS remains capped at 4x (3 generated) while FSR reaches 5x (4 generated).
        assert_eq!(super::most_for(super::Generator::Dlss, 4, 4), 3);
        assert_eq!(super::most_for(super::Generator::Fsr, 4, 0), 4);
    }
}
