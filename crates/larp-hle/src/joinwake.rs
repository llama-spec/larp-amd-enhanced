//! `LARP_JOIN_WAKE=1|report|all|0` (default `1`): when the title's main
//! thread enters a task-graph join (`TaskGraph_WaitAndReset`, title+0x5098940)
//! with the graph not done, the job workers sleeping while work sits queued
//! in pools 0 and 1 are woken by the title's own wake loop
//! (`Job_PoolWakeWorkers`, title+0x4da4240), instead of waiting for whatever
//! next signals them.
//!
//! Why: the title's main thread spends a large part of each frame parked in
//! such joins. Its wake rule wakes `min(ceil(weight / 16), workers)` minus the
//! workers whose busy flag is set, and a flag is set at `SetEvent`, before
//! the worker's thread runs: a woken worker that has not run yet stands for
//! a queued job while others sleep, and nothing looks again while the main
//! thread waits.
//!
//! - `0` / `off`: disabled; nothing placed.
//! - `report`: nothing woken; a line every 5 s counts the joins, how many
//!   had queued work while a worker slept, and their lengths.
//! - `1` / `on` (default): at such a join, each of pools 0 and 1 asks the
//!   wake loop for `min(busy + queued, workers)` workers (it signals that
//!   minus the busy).
//! - `all`: every worker of pools 0 and 1 is asked for.
//!
//! No job runs that would not, no order changes: only when the same workers
//! wake. Every byte used is compared first, against the one known build;
//! anything else and nothing is placed.

use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize};
use std::time::{Duration, Instant};

use larp_loader::callhook::{self, Regs};

/// The one build whose bytes these are.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const WAIT_RESET: usize = 0x0509_8940;
const WAIT_RESET_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
/// The join's end, `mov dword [rcx+0x48], 0` (rcx = the graph), then `jmp`.
const WAIT_END: usize = 0x0509_8990;
const WAIT_END_BYTES: [u8; 7] = [0xc7, 0x41, 0x48, 0x00, 0x00, 0x00, 0x00];
const WAIT_END_AFTER: [u8; 2] = [0xeb, 0xb3];
/// `Job_PoolWakeWorkers` (rcx = pool, edx = workers asked for, busy ones
/// included), compared whole: it is called.
const WAKE_WORKERS: usize = 0x04da_4240;
const WAKE_BYTES: [u8; 150] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x71, 0x14, 0x48, 0x85, 0xf6, //
    0x74, 0x79, 0x48, 0x8b, 0x01, 0x39, 0xf2, 0x49, 0x89, 0xf0, 0x0f, 0x4d, 0xd6, 0x49, 0xc1, 0xe0, //
    0x06, 0x45, 0x31, 0xc9, 0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x46, 0x8b, 0x54, 0x08, 0x10, 0x49, 0x83, 0xc1, 0x40, 0x44, 0x29, 0xd2, 0x4d, 0x39, 0xc8, 0x75, //
    0xef, 0x85, 0xd2, 0x7e, 0x46, 0xbf, 0x01, 0x00, 0x00, 0x00, 0xbb, 0x10, 0x00, 0x00, 0x00, 0x48, //
    0x8b, 0x01, 0x44, 0x8b, 0x04, 0x18, 0x45, 0x85, 0xc0, 0x75, 0x20, 0xc7, 0x04, 0x18, 0x01, 0x00, //
    0x00, 0x00, 0xff, 0xca, 0x49, 0x89, 0xce, 0x48, 0x8b, 0x44, 0x18, 0x08, 0x89, 0xd5, 0x48, 0x89, //
    0xc1, 0xe8, 0x7a, 0x16, 0x26, 0xfb, 0x4c, 0x89, 0xf1, 0x89, 0xea, 0x48, 0x39, 0xf7, 0x73, 0x0b, //
    0x48, 0xff, 0xc7, 0x48, 0x83, 0xc3, 0x40, 0x85, 0xd2, 0x7f, 0xc4, 0x48, 0x83, 0xc4, 0x20, 0x5b, //
    0x5d, 0x5f, 0x5e, 0x41, 0x5e, 0xc3,
];
/// Evidence of the pool layout read below (`Job_CreatePoolN`: pool i at
/// title+0x71bfd00 + i * 0x40; the queue's push cursor +0, pop cursor +4).
const CREATE_POOL: usize = 0x0582_cab0;
const CREATE_POOL_BYTES: [u8; 21] = [
    0x89, 0xc8, 0x49, 0x89, 0xd0, 0x89, 0xca, 0x48, 0x8d, 0x0d, 0x42, 0x32, 0x99, 0x01, 0x48, 0xc1, 0xe0, 0x06,
    0x48, 0x01, 0xc1,
];
const QUEUE_EMPTY: usize = 0x04d9_da50;
const QUEUE_EMPTY_BYTES: [u8; 11] = [0x8b, 0x01, 0x8b, 0x49, 0x04, 0x39, 0xc8, 0x0f, 0x94, 0xc0, 0xc3];
const POOLS: usize = 0x071b_fd00;
const POOL_STRIDE: usize = 0x40;
/// The world join's return address (its call at title+0x67b774): the
/// thread that makes it is the main thread.
const MAIN_JOIN_RET: u64 = 0x0067_b779;
/// Joins longer than this are counted apart.
const MARK: Duration = Duration::from_millis(12);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off = 0,
    Report = 1,
    Queued = 2,
    All = 3,
}

static MODE: AtomicU32 = AtomicU32::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);

/// Joins, with queued work while a worker slept, wake calls, workers
/// asked to wake, joins ended, of them over [`MARK`], microseconds in all.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

thread_local! {
    /// The join this thread is in: graph, microseconds since [`STARTED`].
    static OPEN: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

fn parse_mode(raw: Option<&str>) -> Result<Mode, String> {
    let Some(raw) = raw else {
        return Ok(Mode::Queued);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "1"
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("true")
    {
        Ok(Mode::Queued)
    } else if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("false")
    {
        Ok(Mode::Off)
    } else if trimmed.eq_ignore_ascii_case("report") {
        Ok(Mode::Report)
    } else if trimmed.eq_ignore_ascii_case("all") {
        Ok(Mode::All)
    } else {
        Err(trimmed.to_owned())
    }
}

fn mode() -> Mode {
    match MODE.load(Relaxed) {
        1 => Mode::Report,
        2 => Mode::Queued,
        3 => Mode::All,
        _ => Mode::Off,
    }
}

fn now_us() -> u64 {
    STARTED.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// Pool `i`: workers, busy flags set, jobs queued; `None` where it is not
/// made or does not look as the title makes it.
fn pool(i: usize) -> Option<(u32, u32, u32)> {
    let p = BASE.load(Relaxed) + POOLS + i * POOL_STRIDE;
    // SAFETY: the pool objects are in the image's data (layout checked at
    // install); the arrays they point to are made once at start and kept.
    unsafe {
        let workers = (p as *const usize).read_volatile();
        let queues = ((p + 8) as *const usize).read_volatile();
        let index = ((p + 0x10) as *const u32).read_volatile();
        let n = ((p + 0x14) as *const u32).read_volatile();
        let levels = ((p + 0x18) as *const i32).read_volatile();
        if workers == 0
            || queues == 0
            || index as usize != i
            || !(1..=64).contains(&n)
            || !(0..16).contains(&levels)
        {
            return None;
        }
        let busy = (0..n as usize)
            .map(|k| ((workers + k * 0x40 + 0x10) as *const u32).read_volatile().min(1))
            .sum();
        let queued = (0..=levels as usize)
            .map(|l| {
                let q = queues + l * 0x6008;
                let (push, pop) = ((q as *const u32).read_volatile(), ((q + 4) as *const u32).read_volatile());
                push.wrapping_sub(pop)
            })
            .filter(|&d| d <= 2048)
            .sum();
        Some((n, busy, queued))
    }
}

unsafe extern "C" fn entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let (graph, ret) = unsafe { ((*regs).rcx, (*regs).ret) };
    if graph == 0 {
        return;
    }
    // SAFETY: a plain query.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let main = MAIN_TID.load(Relaxed);
    if main == 0 {
        if ret.wrapping_sub(BASE.load(Relaxed) as u64) != MAIN_JOIN_RET {
            return;
        }
        MAIN_TID.store(tid, Relaxed);
    } else if main != tid {
        return;
    }
    // SAFETY: the graph the title is about to read +0x48 of; +0xb0 is in the
    // same object.
    let (count, nodes) = unsafe {
        (
            ((graph + 0x48) as *const u32).read_volatile(),
            ((graph + 0xb0) as *const u32).read_volatile(),
        )
    };
    if count == 0 || nodes == 0 {
        return;
    }
    COUNTS[0].fetch_add(1, Relaxed);
    let m = mode();
    let mut helped = false;
    for i in 0..2 {
        let Some((n, busy, queued)) = pool(i) else { continue };
        if queued > 0 && busy < n {
            helped = true;
        }
        let ask = if m == Mode::All { n } else { (busy + queued).min(n) };
        if matches!(m, Mode::Queued | Mode::All) && ask > busy {
            COUNTS[2].fetch_add(1, Relaxed);
            COUNTS[3].fetch_add(u64::from(ask - busy), Relaxed);
            type Wake = unsafe extern "C" fn(u64, u32);
            // SAFETY: the wake loop compared whole at install; the pool was
            // just read as made.
            unsafe {
                let wake: Wake = std::mem::transmute::<usize, Wake>(BASE.load(Relaxed) + WAKE_WORKERS);
                wake((BASE.load(Relaxed) + POOLS + i * POOL_STRIDE) as u64, ask);
            }
        }
    }
    if helped {
        COUNTS[1].fetch_add(1, Relaxed);
    }
    let _ = OPEN.try_with(|o| o.set((graph, now_us())));
}

unsafe extern "C" fn ended(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let graph = unsafe { (*regs).rcx };
    let Ok((open, at)) = OPEN.try_with(Cell::get) else { return };
    if open == 0 || open != graph {
        return;
    }
    let _ = OPEN.try_with(|o| o.set((0, 0)));
    let us = now_us().saturating_sub(at);
    COUNTS[4].fetch_add(1, Relaxed);
    COUNTS[6].fetch_add(us, Relaxed);
    if us >= MARK.as_micros() as u64 {
        COUNTS[5].fetch_add(1, Relaxed);
    }
}

/// Places the join's hooks for `LARP_JOIN_WAKE`, if enabled and the bytes are
/// the known build's.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let raw = std::env::var("LARP_JOIN_WAKE").ok();
    let m = match parse_mode(raw.as_deref()) {
        Ok(Mode::Off) => {
            tracing::info!("join wake (LARP_JOIN_WAKE=0): disabled");
            return;
        }
        Ok(m) => m,
        Err(other) => {
            tracing::warn!("join wake (LARP_JOIN_WAKE={other}): not 0, report, 1 or all; nothing placed");
            return;
        }
    };
    let refused = |why: String| tracing::warn!("join wake (LARP_JOIN_WAKE): refused: {why}; nothing placed");
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        return refused(format!("the image {blake3_hex} is not the known build"));
    }
    let checks: [(&str, usize, &[u8]); 5] = [
        ("the pool maker", CREATE_POOL, &CREATE_POOL_BYTES),
        ("the queue-empty test", QUEUE_EMPTY, &QUEUE_EMPTY_BYTES),
        ("the wake loop", WAKE_WORKERS, &WAKE_BYTES),
        ("the join's end", WAIT_END, &WAIT_END_BYTES),
        ("after the join's end", WAIT_END + WAIT_END_BYTES.len(), &WAIT_END_AFTER),
    ];
    for (what, off, want) in checks {
        // SAFETY: inside the mapped image (the caller's promise).
        let found = unsafe { std::slice::from_raw_parts((base + off) as *const u8, want.len()) };
        if found != want {
            return refused(format!("{what} at title+{off:#x} is not the known bytes"));
        }
    }
    BASE.store(base, Relaxed);
    let _ = STARTED.get_or_init(Instant::now);
    // SAFETY: the caller's promise; hook_entry compares the bytes again.
    if let Err(e) = unsafe { callhook::hook_entry(base + WAIT_RESET, &WAIT_RESET_PROLOGUE, entered) } {
        return refused(format!("the join's entry not hooked ({e})"));
    }
    // SAFETY: as above. Without the end only the lengths are missing.
    if let Err(e) = unsafe { callhook::hook_entry(base + WAIT_END, &WAIT_END_BYTES, ended) } {
        tracing::warn!("join wake: the join's end not hooked ({e}); join lengths not counted");
    }
    MODE.store(m as u32, Relaxed);
    let log_info = m == Mode::Report
        || std::env::var("LARP_SUBMIT_PROFILE")
            .ok()
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true"));
    tracing::info!(
        mode = match m {
            Mode::Report => "report",
            Mode::Queued => "1",
            _ => "all",
        },
        "join wake (LARP_JOIN_WAKE): placed at the title's task-graph join"
    );
    let _ = std::thread::Builder::new().name("larp-join-wake".into()).spawn(move || {
        let mut before = [0u64; 7];
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let now: [u64; 7] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
            let d: [u64; 7] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
            before = now;
            let mean_ms = if d[4] > 0 { d[6] as f64 / d[4] as f64 / 1000.0 } else { 0.0 };
            if log_info {
                tracing::info!(
                    "join wake: main-thread joins with the graph not done {} (work queued while a worker slept in {}); \
                     wake calls {}, workers asked {}; joins ended {}, over 12 ms {}, mean {:.2} ms",
                    d[0],
                    d[1],
                    d[2],
                    d[3],
                    d[4],
                    d[5],
                    mean_ms
                );
            } else {
                tracing::debug!(
                    "join wake: main-thread joins with the graph not done {} (work queued while a worker slept in {}); \
                     wake calls {}, workers asked {}; joins ended {}, over 12 ms {}, mean {:.2} ms",
                    d[0],
                    d[1],
                    d[2],
                    d[3],
                    d[4],
                    d[5],
                    mean_ms
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mode_defaults_to_queued_and_supports_all_modes() {
        assert_eq!(parse_mode(None), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some("")), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some("1")), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some("on")), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some("0")), Ok(Mode::Off));
        assert_eq!(parse_mode(Some("off")), Ok(Mode::Off));
        assert_eq!(parse_mode(Some("report")), Ok(Mode::Report));
        assert_eq!(parse_mode(Some("all")), Ok(Mode::All));
        assert_eq!(parse_mode(Some("bogus")), Err("bogus".to_owned()));
    }
}
