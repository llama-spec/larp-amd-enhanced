//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use larp_tracy::Zone;

const PLACE_COUNT: usize = 26;
static PLACE_US: [AtomicU64; PLACE_COUNT] = [const { AtomicU64::new(0) }; PLACE_COUNT];
static PLACE_CALLS: [AtomicU64; PLACE_COUNT] = [const { AtomicU64::new(0) }; PLACE_COUNT];

const SUB_COUNT: usize = 24;
static SUB_US: [AtomicU64; SUB_COUNT] = [const { AtomicU64::new(0) }; SUB_COUNT];
static SUB_CALLS: [AtomicU64; SUB_COUNT] = [const { AtomicU64::new(0) }; SUB_COUNT];
const SUB_NAMES: [&str; SUB_COUNT] = [
    "mips_take", "tex_rec", "tex_mirror", "copy_send", "sparse_send", "readback_up",
    "copy_trim", "copy_open", "copy_rec", "copy_exec",
    "mips_rec", "mips_remake", "tex_take", "tex_prep", "tex_mirrors", "tex_linger",
    "open_uses", "tex_join", "tex_work",
    "tex_make", "tex_gwait", "tex_list", "tex_close", "tex_after",
];

pub(crate) const SUB_MIPS_TAKE: usize = 0;
pub(crate) const SUB_TEX_REC: usize = 1;
pub(crate) const SUB_TEX_MIRROR: usize = 2;
pub(crate) const SUB_COPY_SEND: usize = 3;
pub(crate) const SUB_SPARSE_SEND: usize = 4;
pub(crate) const SUB_READBACK_UP: usize = 5;
pub(crate) const SUB_COPY_TRIM: usize = 6;
pub(crate) const SUB_COPY_OPEN: usize = 7;
pub(crate) const SUB_COPY_REC: usize = 8;
pub(crate) const SUB_COPY_EXEC: usize = 9;
pub(crate) const SUB_MIPS_REC: usize = 10;
pub(crate) const SUB_MIPS_REMAKE: usize = 11;
pub(crate) const SUB_TEX_TAKE: usize = 12;
pub(crate) const SUB_TEX_PREP: usize = 13;
pub(crate) const SUB_TEX_MIRRORS: usize = 14;
pub(crate) const SUB_TEX_LINGER: usize = 15;
/// The submitting thread drains its lists' open uses (`Host::drain_open_uses`).
pub(crate) const SUB_OPEN_USES: usize = 16;
/// The submitting thread waits for the `larp-texsend` thread.
pub(crate) const SUB_TEX_JOIN: usize = 17;
/// The `larp-texsend` thread's whole `texture_send`.
pub(crate) const SUB_TEX_WORK: usize = 18;
/// `Host::texture_send`: host textures made for the drain.
pub(crate) const SUB_TEX_MAKE: usize = 19;
/// `Host::texture_send`: the graphics queue put behind compute flights.
pub(crate) const SUB_TEX_GWAIT: usize = 20;
/// `Host::texture_send`: a small list taken.
pub(crate) const SUB_TEX_LIST: usize = 21;
/// `Host::texture_send`: the list closed.
pub(crate) const SUB_TEX_CLOSE: usize = 22;
/// `Host::texture_send`: what follows the list (sent marks, keeping, retiring).
pub(crate) const SUB_TEX_AFTER: usize = 23;

pub(crate) struct SubGuard(Option<(usize, Instant)>);

#[inline]
pub(crate) fn sub(idx: usize) -> SubGuard {
    SubGuard(profile_on().then(|| (idx, Instant::now())))
}

impl Drop for SubGuard {
    #[inline]
    fn drop(&mut self) {
        if let Some((idx, started)) = self.0.take() {
            SUB_US[idx].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            SUB_CALLS[idx].fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[inline]
pub(crate) fn profile_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LARP_SUBMIT_PROFILE")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"))
    })
}

const PLACE_NAMES: [&str; PLACE_COUNT] = [
    "lock", "plan", "blocked", "sweep", "begin", "ask_once", "steps", "preludes",
    "flush", "snapshots", "pieces_send", "texture_send", "small_send", "card_before",
    "execute", "after", "sync", "queue", "join", "most", "land", "release",
    "present", "signal", "wait", "frame_wait",
];

thread_local! {
    static PROF_STAGE: RefCell<Option<(usize, Instant)>> = const { RefCell::new(None) };
}

#[inline]
fn prof_end() {
    if let Some((idx, started)) = PROF_STAGE.with(|s| s.take()) {
        PLACE_US[idx].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        PLACE_CALLS[idx].fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn report(frames: f64) {
    if !profile_on() || frames <= 0.0 {
        return;
    }
    let mut parts: Vec<(f64, String)> = Vec::new();
    for i in 0..PLACE_COUNT {
        let us = PLACE_US[i].swap(0, Ordering::Relaxed);
        let calls = PLACE_CALLS[i].swap(0, Ordering::Relaxed);
        if us > 0 {
            let ms = us as f64 / 1000.0 / frames;
            if ms >= 0.01 {
                parts.push((ms, format!("{} {:.2}ms ({:.1})", PLACE_NAMES[i], ms, calls as f64 / frames)));
            }
        }
    }
    parts.sort_by(|a, b| b.0.total_cmp(&a.0));
    let summary: Vec<String> = parts.into_iter().map(|(_, s)| s).collect();
    let mut sub_parts: Vec<(f64, String)> = Vec::new();
    for i in 0..SUB_COUNT {
        let us = SUB_US[i].swap(0, Ordering::Relaxed);
        let calls = SUB_CALLS[i].swap(0, Ordering::Relaxed);
        if us > 0 {
            let ms = us as f64 / 1000.0 / frames;
            if ms >= 0.01 {
                sub_parts.push((ms, format!("{} {:.2}ms ({:.1})", SUB_NAMES[i], ms, calls as f64 / frames)));
            }
        }
    }
    sub_parts.sort_by(|a, b| b.0.total_cmp(&a.0));
    let sub_summary: Vec<String> = sub_parts.into_iter().map(|(_, s)| s).collect();
    if sub_summary.is_empty() {
        tracing::info!("submit profile (LARP_SUBMIT_PROFILE): {}", summary.join("; "));
    } else {
        tracing::info!("submit profile (LARP_SUBMIT_PROFILE): {} || sub: {}", summary.join("; "), sub_summary.join("; "));
    }
}

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    prof_outer: Option<(usize, Instant)>,
    prof_active: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let prof_active = profile_on();
    let prof_outer = if prof_active {
        let prev = PROF_STAGE.with(|s| s.replace(Some((place as usize, Instant::now()))));
        prev
    } else {
        None
    };
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, prof_outer, prof_active };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, prof_outer, prof_active }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let prof_active = profile_on();
    let prof_outer = if prof_active {
        PROF_STAGE.with(|s| s.replace(Some((Place::Lock as usize, Instant::now()))))
    } else {
        None
    };
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, prof_outer, prof_active };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, prof_outer, prof_active }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.prof_active {
            prof_end();
            if let Some((idx, _)) = self.prof_outer.take() {
                PROF_STAGE.with(|s| *s.borrow_mut() = Some((idx, Instant::now())));
            }
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if profile_on() {
        prof_end();
        PROF_STAGE.with(|s| *s.borrow_mut() = Some((place as usize, Instant::now())));
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}
