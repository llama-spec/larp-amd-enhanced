//! Title-frame GPU pacer on D3D12 implementing AMD Anti-Lag 2's control law
//! (`radv_anti_lag.c` + `vk_frame_pacer.c`), ported from PengVIn's
//! `crates/pengvin-vk/src/vk/frame_pacer.rs`.
//!
//! Why this matters on Windows with FSR / DLSS Frame Generation:
//! AMD's driver Anti-Lag 2 (`crate::antilag`) yields whenever Frame Generation
//! is running, because the driver's present-delimited pacer cannot handle
//! multiple generated presents per title frame. This module brackets graphics
//! queue submissions with D3D12 timestamp queries (`ID3D12QueryHeap` +
//! persistently mapped `READBACK` buffer), calibrates GPU timestamps against
//! `QueryPerformanceCounter` via `ID3D12CommandQueue::GetClockCalibration`, and
//! closes each frame strictly once per **title frame** (after composition and
//! FG dispatch) — keeping latency low and frame pacing smooth EVEN WITH FSR
//! 2x / 3x / 4x Frame Generation active!
//!
//! Modes (`F10` `frame_pacer` / `LARP_FRAME_PACER`):
//! - `Off` (0): Never runs (zero overhead).
//! - `Auto` (1, default): Automatically activates `GpuTimed` when the user has
//!   `AMD Anti-Lag 2` enabled AND Frame Generation is active (so Anti-Lag 2
//!   keeps working under FG instead of pausing).
//! - `GpuTimed` (2): Always paces title frames using the Anti-Lag 2 control law.
//! - `GpuWait` (3): Waits for the previous title frame's graphics fence before
//!   releasing the next game tick (lowest latency & rock-steady cadence).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use smallvec::SmallVec;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

const MAX_FRAMES: usize = 8;
const MAX_SUBMISSIONS: usize = 256;
const MAX_QUERIES: usize = MAX_SUBMISSIONS * 2;
const ONE_MS_NS: u64 = 1_000_000;
const MAX_FRAME_TIME_NS: u64 = 100_000_000; // 10 FPS clamp, matching Mesa vk_frame_pacer.c
const RECALIBRATE_INTERVAL_NS: u64 = 8_000_000_000;
const SPIN_MARGIN_NS: u64 = 1_500_000;

/// User-selected pacer policy (`F10` `frame_pacer` / `LARP_FRAME_PACER`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    #[default]
    Auto = 1,
    GpuTimed = 2,
    GpuWait = 3,
}

impl Mode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Off,
            2 => Self::GpuTimed,
            3 => Self::GpuWait,
            _ => Self::Auto,
        }
    }

    pub fn from_env(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "none" | "false" => Some(Self::Off),
            "1" | "auto" | "default" => Some(Self::Auto),
            "2" | "gpu_timed" | "gpu-timed" | "predict" | "anti_lag" | "antilag" => Some(Self::GpuTimed),
            "3" | "gpu_wait" | "gpu-wait" | "wait" | "sync" => Some(Self::GpuWait),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::GpuTimed => "gpu_timed",
            Self::GpuWait => "gpu_wait",
        }
    }
}

const STATE_OFF: u8 = 0;
const STATE_PREDICT: u8 = 1;
const STATE_WAIT: u8 = 2;

static CONFIGURED: AtomicU8 = AtomicU8::new(Mode::Auto as u8);
static ACTIVE: AtomicU8 = AtomicU8::new(STATE_OFF);
static GRAPHICS_QUEUE: AtomicUsize = AtomicUsize::new(0);
static PACED_FRAMES: AtomicU64 = AtomicU64::new(0);

static PACER: OnceLock<Option<GpuPacer>> = OnceLock::new();
static COMPLETION: OnceLock<Option<Completion>> = OnceLock::new();

pub fn set_mode(mode: Mode) {
    CONFIGURED.store(mode as u8, Ordering::Release);
    if mode == Mode::Off {
        disable();
    }
}

pub fn mode() -> Mode {
    Mode::from_u8(CONFIGURED.load(Ordering::Acquire))
}

#[inline]
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed) != STATE_OFF
}

pub fn active_mode_name() -> Option<&'static str> {
    match ACTIVE.load(Ordering::Acquire) {
        STATE_PREDICT => Some("GPU-Timed"),
        STATE_WAIT => Some("GPU Wait"),
        _ => None,
    }
}

pub fn paced_count() -> u64 {
    PACED_FRAMES.load(Ordering::Relaxed)
}

pub fn status_line() -> String {
    let m = mode();
    let count = paced_count();
    match active_mode_name() {
        Some(name) => format!("{name} pacer active ({count} title frames paced)."),
        None => match m {
            Mode::Off => "Off (stock frame timing).".to_owned(),
            Mode::Auto => "Auto (activates automatically when Anti-Lag 2 + Frame Gen run together).".to_owned(),
            Mode::GpuTimed => "GPU-Timed armed (waiting for first gameplay tick).".to_owned(),
            Mode::GpuWait => "GPU Wait armed (waiting for first gameplay tick).".to_owned(),
        },
    }
}

/// Whether our custom title-frame pacer should handle pacing on this tick
/// instead of AMD's driver Anti-Lag 2.
pub(crate) fn should_handle_tick(antilag_wanted: bool, fg_active: bool) -> Option<u8> {
    match mode() {
        Mode::Off => None,
        Mode::Auto => {
            let dedicated_pq = crate::host::host_if_initialized().is_some_and(|h| h.dedicated_present_queue_active());
            (antilag_wanted && (fg_active || dedicated_pq)).then_some(STATE_PREDICT)
        }
        Mode::GpuTimed => Some(STATE_PREDICT),
        Mode::GpuWait => Some(STATE_WAIT),
    }
}

/// Monotonic QPC clock in nanoseconds (matching `GetClockCalibration`'s CPU counter domain).
fn qpc_freq() -> u64 {
    static FREQ: OnceLock<u64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: Win32 QPC frequency query.
        unsafe { let _ = QueryPerformanceFrequency(&mut f); }
        (f.max(1)) as u64
    })
}

fn qpc_to_ns(ticks: u64) -> u64 {
    let freq = u128::from(qpc_freq());
    ((u128::from(ticks) * 1_000_000_000u128) / freq) as u64
}

pub(crate) fn monotonic_ns() -> u64 {
    let mut now = 0i64;
    // SAFETY: Win32 QPC read.
    unsafe { let _ = QueryPerformanceCounter(&mut now); }
    qpc_to_ns(now.max(0) as u64)
}

/// Precision sleep until `deadline_ns` (QPC monotonic ns): coarse OS sleep
/// until `SPIN_MARGIN_NS` before the deadline, then tight spin-loop tail.
pub(crate) fn sleep_until_ns(deadline_ns: u64) {
    let now = monotonic_ns();
    let rem = deadline_ns.saturating_sub(now);
    if rem == 0 {
        return;
    }
    if rem > SPIN_MARGIN_NS {
        let coarse = rem - SPIN_MARGIN_NS;
        std::thread::sleep(Duration::from_nanos(coarse));
    }
    while monotonic_ns() < deadline_ns {
        std::hint::spin_loop();
    }
}

/// Precision hybrid sleep until `deadline` (`Instant`), used by the FSR FG
/// present pacer to avoid Windows `Condvar::wait_timeout` / `sleep` jitter.
pub(crate) fn sleep_until_instant(deadline: Instant) {
    let now = Instant::now();
    let rem = deadline.saturating_duration_since(now);
    if rem.is_zero() {
        return;
    }
    let margin = Duration::from_nanos(SPIN_MARGIN_NS);
    if rem > margin {
        std::thread::sleep(rem - margin);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

/// Calibrated GPU-to-host clock mapping (25% EMA drift model from PengVIn / Mesa `vk_frame_pacer`).
#[derive(Clone, Copy, Debug)]
struct Calibration {
    base_device_ts: u64,
    base_host_ts: u64,
    timestamp_period_ns: f64,
}

impl Calibration {
    fn new(device_ts: u64, host_ts: u64, timestamp_period_ns: f64) -> Self {
        Self {
            base_device_ts: device_ts,
            base_host_ts: host_ts,
            timestamp_period_ns,
        }
    }

    fn predicted_ticks(&self, host_ns: u64) -> u64 {
        let elapsed = host_ns.saturating_sub(self.base_host_ts);
        let ticks = (elapsed as f64 / self.timestamp_period_ns).round() as u64;
        self.base_device_ts.wrapping_add(ticks)
    }

    fn update(&mut self, device_ts: u64, host_ts: u64) {
        let predicted = self.predicted_ticks(host_ts);
        let error = device_ts.wrapping_sub(predicted) as i64;
        self.base_host_ts = host_ts;
        self.base_device_ts = predicted.wrapping_add_signed(error / 4);
    }

    fn device_to_host_ns(&self, device_ts: u64) -> i64 {
        let delta_ticks = device_ts.wrapping_sub(self.base_device_ts) as i64;
        let delta_ns = (delta_ticks as f64 * self.timestamp_period_ns) as i128;
        (self.base_host_ts as i128).saturating_add(delta_ns) as i64
    }
}

/// Pure Anti-Lag 2 control law matching Mesa 26.3 `radv_anti_lag.c` & PengVIn `frame_pacer.rs`.
#[derive(Clone, Copy, Debug, Default)]
struct Controller {
    avg_frame_time: u64,
    deviation: u64,
    prev_input_begin: u64,
    queuing_delay: i64,
    recalibrate_when: u64,
}

impl Controller {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn on_frame(&mut self, frame_time: u64, min_delay: u64) {
        if frame_time > 0 {
            let expected_total = self.queuing_delay + self.avg_frame_time as i64;
            let current_total = min_delay as i64 + frame_time as i64;
            let deviation = (expected_total - current_total).unsigned_abs();
            let diff = deviation as i64 - self.deviation as i64;
            self.deviation = (self.deviation as i64 + diff / 8).max(0) as u64;
            self.avg_frame_time = (self.avg_frame_time + frame_time) / 2;
        }
        self.queuing_delay = -self.queuing_delay / 4 + (min_delay as i64) / 2;
    }

    fn wait_time(&self, interval_ns: u64) -> u64 {
        let slack = self.deviation.min(ONE_MS_NS) as i64;
        let delay = (self.avg_frame_time as i64 + self.queuing_delay - slack).max(0) as u64;
        delay.max(interval_ns)
    }

    fn next_deadline(&mut self, now: u64, interval_ns: u64) -> (u64, bool) {
        let delay = self.wait_time(interval_ns);
        let next_deadline = self.prev_input_begin.saturating_add(delay);
        let should_recalibrate = next_deadline > self.recalibrate_when;
        if should_recalibrate {
            self.recalibrate_when = next_deadline.saturating_add(RECALIBRATE_INTERVAL_NS);
        }
        self.prev_input_begin = now.max(next_deadline);
        (next_deadline, should_recalibrate)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameRecord {
    signal_value: u64,
    pairs: usize,
    incomplete: bool,
}

#[derive(Clone, Copy, Debug)]
struct QuerySlot {
    query_idx: u32,
    submit_ts: u64,
}

struct Completion {
    fence: ID3D12Fence,
    event: HANDLE,
    submitted: AtomicU64,
    released: AtomicU64,
}

// SAFETY: D3D12 fence and Win32 event handle are thread-safe.
unsafe impl Send for Completion {}
unsafe impl Sync for Completion {}

impl Drop for Completion {
    fn drop(&mut self) {
        if !self.event.is_invalid() {
            unsafe { let _ = CloseHandle(self.event); }
        }
    }
}

struct PacerState {
    enabled: bool,
    frames: VecDeque<FrameRecord>,
    active_frame: Option<FrameRecord>,
    queries: VecDeque<QuerySlot>,
    next_query: u32,
    fence_value: u64,
    calibration: Calibration,
}

struct GpuPacer {
    queue: ID3D12CommandQueue,
    _allocator: ID3D12CommandAllocator,
    _query_heap: ID3D12QueryHeap,
    _readback: ID3D12Resource,
    readback_ptr: *const u64,
    cmd_lists: Vec<ID3D12CommandList>,
    fence: ID3D12Fence,
    event: HANDLE,
    timestamp_period_ns: f64,
    state: Mutex<PacerState>,
    controller: Mutex<Controller>,
    stats: Mutex<TelemetryWindow>,
}

// SAFETY: D3D12 objects + read-only mapped readback pointer (only read after fence completion).
unsafe impl Send for GpuPacer {}
unsafe impl Sync for GpuPacer {}

impl Drop for GpuPacer {
    fn drop(&mut self) {
        if !self.event.is_invalid() {
            unsafe { let _ = CloseHandle(self.event); }
        }
    }
}

#[derive(Default)]
struct TelemetryWindow {
    started_ns: u64,
    inputs: u64,
    evaluated: u64,
    sleep_ns_sum: u64,
    max_queuing_ns: u64,
}

fn read_calibrated_pair(queue: &ID3D12CommandQueue) -> Option<(u64, u64)> {
    let mut gpu_ts = 0u64;
    let mut cpu_qpc = 0u64;
    // SAFETY: live direct command queue.
    unsafe { queue.GetClockCalibration(&mut gpu_ts, &mut cpu_qpc) }.ok()?;
    Some((gpu_ts, qpc_to_ns(cpu_qpc)))
}

fn wait_fence(fence: &ID3D12Fence, event: HANDLE, target: u64, timeout_ms: u32) -> Result<bool, ()> {
    // SAFETY: live D3D12 fence.
    let done = unsafe { fence.GetCompletedValue() };
    if done == u64::MAX {
        return Err(());
    }
    if done >= target {
        return Ok(true);
    }
    if timeout_ms == 0 {
        return Ok(false);
    }
    unsafe {
        if fence.SetEventOnCompletion(target, event).is_err() {
            return Err(());
        }
        let wait = WaitForSingleObject(event, timeout_ms);
        if wait.0 == 0 {
            Ok(true)
        } else {
            Ok(fence.GetCompletedValue() >= target)
        }
    }
}

impl GpuPacer {
    fn create() -> Option<Self> {
        let host = crate::host::host()?;
        let device = &host.device;
        let queue = host.graphics_queue().clone();
        let freq = host.graphics_timestamp_frequency()?;
        let timestamp_period_ns = 1_000_000_000.0 / (freq as f64);
        if !timestamp_period_ns.is_finite() || timestamp_period_ns <= 0.0 {
            return None;
        }
        let (dev_ts, host_ts) = read_calibrated_pair(&queue)?;
        let allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.ok()?;

        let qh_desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: MAX_QUERIES as u32,
            NodeMask: 0,
        };
        let mut query_heap: Option<ID3D12QueryHeap> = None;
        unsafe { device.CreateQueryHeap(&qh_desc, &mut query_heap) }.ok()?;
        let query_heap = query_heap?;

        let rb_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let rb_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (MAX_QUERIES * std::mem::size_of::<u64>()) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &rb_heap,
                D3D12_HEAP_FLAG_NONE,
                &rb_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )
        }
        .ok()?;
        let readback = readback?;
        let mut mapped = std::ptr::null_mut();
        unsafe { readback.Map(0, None, Some(&mut mapped)) }.ok()?;
        if mapped.is_null() {
            return None;
        }

        // Pre-record `MAX_QUERIES` tiny timestamp+resolve command lists once.
        let mut cmd_lists = Vec::with_capacity(MAX_QUERIES);
        for idx in 0..MAX_QUERIES {
            let list: ID3D12GraphicsCommandList = unsafe {
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            }
            .ok()?;
            unsafe {
                list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, idx as u32);
                list.ResolveQueryData(
                    &query_heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    idx as u32,
                    1,
                    &readback,
                    (idx * std::mem::size_of::<u64>()) as u64,
                );
                list.Close().ok()?;
            }
            cmd_lists.push(list.cast::<ID3D12CommandList>().ok()?);
        }

        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        let event = unsafe { CreateEventW(None, false, false, None) }.ok()?;
        GRAPHICS_QUEUE.store(queue.as_raw() as usize, Ordering::Release);

        Some(Self {
            queue,
            _allocator: allocator,
            _query_heap: query_heap,
            _readback: readback,
            readback_ptr: mapped.cast::<u64>(),
            cmd_lists,
            fence,
            event,
            timestamp_period_ns,
            state: Mutex::new(PacerState {
                enabled: false,
                frames: VecDeque::with_capacity(MAX_FRAMES),
                active_frame: None,
                queries: VecDeque::with_capacity(MAX_SUBMISSIONS),
                next_query: 0,
                fence_value: 0,
                calibration: Calibration::new(dev_ts, host_ts, timestamp_period_ns),
            }),
            controller: Mutex::new(Controller::default()),
            stats: Mutex::new(TelemetryWindow::default()),
        })
    }

    fn enable(&self) -> bool {
        let _ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.enabled {
            return true;
        }
        if !st.queries.is_empty() {
            if !matches!(wait_fence(&self.fence, self.event, st.fence_value, 0), Ok(true)) {
                return false;
            }
            st.queries.clear();
            st.next_query = 0;
        }
        let Some((dev_ts, host_ts)) = read_calibrated_pair(&self.queue) else {
            return false;
        };
        st.calibration = Calibration::new(dev_ts, host_ts, self.timestamp_period_ns);
        st.active_frame = Some(FrameRecord::default());
        st.enabled = true;
        ACTIVE.store(STATE_PREDICT, Ordering::Release);
        tracing::info!("GPU-Timed pacer: pacing title frames from calibrated D3D12 graphics timestamps");
        true
    }

    fn disable(&self) {
        let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
        self.stop(&mut ctrl);
    }

    fn stop(&self, ctrl: &mut Controller) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ACTIVE.store(STATE_OFF, Ordering::Release);
        st.enabled = false;
        st.active_frame = None;
        st.frames.clear();
        ctrl.reset();
        *self.stats.lock().unwrap_or_else(|e| e.into_inner()) = TelemetryWindow::default();
    }

    fn end_frame(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.enabled {
            return;
        }
        if let Some(finished) = st.active_frame.take()
            && finished.pairs > 0
        {
            st.frames.push_back(finished);
        }
        if st.frames.len() < MAX_FRAMES {
            st.active_frame = Some(FrameRecord::default());
        }
    }

    unsafe fn execute_batch(&self, queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
        if lists.is_empty() {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut frame) = st.active_frame else {
            drop(st);
            unsafe { queue.ExecuteCommandLists(lists) };
            return;
        };
        if frame.incomplete || frame.pairs + 1 > MAX_SUBMISSIONS / 2 || st.queries.len() + 1 > MAX_SUBMISSIONS {
            frame.incomplete = true;
            st.active_frame = Some(frame);
            drop(st);
            unsafe { queue.ExecuteCommandLists(lists) };
            return;
        }
        let query_idx = st.next_query;
        let signal_value = st.fence_value + 1;
        let mut wrapped: SmallVec<[Option<ID3D12CommandList>; 18]> = SmallVec::with_capacity(lists.len() + 2);
        wrapped.push(Some(self.cmd_lists[query_idx as usize].clone()));
        wrapped.extend(lists.iter().cloned());
        wrapped.push(Some(self.cmd_lists[(query_idx + 1) as usize].clone()));
        let submit_ts = monotonic_ns();
        unsafe { queue.ExecuteCommandLists(&wrapped) };
        let sig_ok = unsafe { queue.Signal(&self.fence, signal_value) }.is_ok();
        if sig_ok {
            st.queries.push_back(QuerySlot { query_idx, submit_ts });
            st.next_query = (query_idx + 2) % MAX_QUERIES as u32;
            st.fence_value = signal_value;
            frame.signal_value = signal_value;
            frame.pairs += 1;
            st.active_frame = Some(frame);
        }
    }

    fn evaluate(&self, ctrl: &mut Controller) -> bool {
        let mut first = true;
        loop {
            let (frame, timeout_ms, calibration, slots) = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.enabled {
                    return false;
                }
                let Some(&frame) = st.frames.front() else {
                    return true;
                };
                let timeout_ms = if first && st.frames.len() >= 2 { 100 } else { 0 };
                let slots: SmallVec<[QuerySlot; 32]> = st.queries.iter().take(frame.pairs).copied().collect();
                (frame, timeout_ms, st.calibration, slots)
            };
            match wait_fence(&self.fence, self.event, frame.signal_value, timeout_ms) {
                Ok(true) => (),
                Ok(false) => return timeout_ms == 0,
                Err(()) => return false,
            }
            first = false;
            let mut gpu_ts: SmallVec<[u64; 64]> = SmallVec::with_capacity(frame.pairs * 2);
            let valid = !frame.incomplete;
            if valid {
                for slot in &slots {
                    let q0 = slot.query_idx as usize;
                    let q1 = (q0 + 1) % MAX_QUERIES;
                    // SAFETY: fence `frame.signal_value` completed, so the GPU resolved both slots.
                    unsafe {
                        gpu_ts.push(*self.readback_ptr.add(q0));
                        gpu_ts.push(*self.readback_ptr.add(q1));
                    }
                }
            }
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.frames.pop_front();
                st.queries.drain(..frame.pairs);
            }
            if !valid {
                continue;
            }
            if let Some((duration, delay)) = compute_frame_metrics(&slots, &gpu_ts, &calibration) {
                ctrl.on_frame(duration, delay);
                let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
                stats.evaluated += 1;
                stats.max_queuing_ns = stats.max_queuing_ns.max(delay);
            }
        }
    }

    fn input_and_sleep(&self, interval_ns: u64) -> bool {
        let (next_deadline, snap) = {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            if !self.evaluate(&mut ctrl) {
                self.stop(&mut ctrl);
                return false;
            }
            let now = monotonic_ns();
            let (deadline, recal) = ctrl.next_deadline(now, interval_ns);
            if recal && let Some((dev_ts, host_ts)) = read_calibrated_pair(&self.queue) {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.calibration.update(dev_ts, host_ts);
            }
            (deadline, *ctrl)
        };
        let before = monotonic_ns();
        sleep_until_ns(next_deadline);
        let after = monotonic_ns();
        PACED_FRAMES.fetch_add(1, Ordering::Relaxed);

        let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        if stats.started_ns == 0 {
            stats.started_ns = after;
        }
        stats.inputs += 1;
        stats.sleep_ns_sum = stats.sleep_ns_sum.saturating_add(after.saturating_sub(before));
        if after.saturating_sub(stats.started_ns) >= 5_000_000_000 && stats.evaluated > 0 {
            tracing::debug!(
                evaluated = stats.evaluated,
                avg_gpu_ms = format!("{:.2}", snap.avg_frame_time as f64 / 1e6),
                queuing_delay_ms = format!("{:.2}", snap.queuing_delay as f64 / 1e6),
                max_min_delay_ms = format!("{:.2}", stats.max_queuing_ns as f64 / 1e6),
                deviation_ms = format!("{:.2}", snap.deviation as f64 / 1e6),
                avg_sleep_ms = format!("{:.2}", (stats.sleep_ns_sum as f64 / stats.inputs as f64) / 1e6),
                "GPU-Timed pacer: 5s summary"
            );
            stats.started_ns = after;
            stats.inputs = 0;
            stats.evaluated = 0;
            stats.sleep_ns_sum = 0;
            stats.max_queuing_ns = 0;
        }
        true
    }
}

fn pacer() -> Option<&'static GpuPacer> {
    PACER.get_or_init(GpuPacer::create).as_ref()
}

fn completion() -> Option<&'static Completion> {
    COMPLETION
        .get_or_init(|| {
            let host = crate::host::host()?;
            let fence: ID3D12Fence =
                unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
            let event = unsafe { CreateEventW(None, false, false, None) }.ok()?;
            GRAPHICS_QUEUE.store(host.graphics_queue().as_raw() as usize, Ordering::Release);
            Some(Completion {
                fence,
                event,
                submitted: AtomicU64::new(0),
                released: AtomicU64::new(0),
            })
        })
        .as_ref()
}

pub fn disable() {
    if is_active()
        && ACTIVE.swap(STATE_OFF, Ordering::AcqRel) == STATE_PREDICT
        && let Some(Some(p)) = PACER.get()
    {
        p.disable();
    }
}

/// Runs the selected custom title-frame pacer (`STATE_PREDICT` or `STATE_WAIT`)
/// at the start of a game tick. Returns `true` if handled.
pub(crate) fn tick_input(target_state: u8, interval_ns: u64) -> bool {
    match target_state {
        STATE_PREDICT => {
            if ACTIVE.load(Ordering::Acquire) == STATE_WAIT {
                disable();
            }
            let Some(p) = pacer() else { return false };
            if !p.enable() {
                return false;
            }
            p.input_and_sleep(interval_ns)
        }
        STATE_WAIT => {
            let first = ACTIVE.load(Ordering::Acquire) != STATE_WAIT;
            if first {
                disable();
            }
            let Some(c) = completion() else { return false };
            if first {
                ACTIVE.store(STATE_WAIT, Ordering::Release);
                tracing::info!("GPU Wait pacer: pacing title frames on graphics completion fence");
            } else {
                let submitted = c.submitted.load(Ordering::Acquire);
                if submitted != 0
                    && !matches!(wait_fence(&c.fence, c.event, submitted, 100), Ok(true))
                {
                    disable();
                    return false;
                }
                if interval_ns != 0 {
                    sleep_until_ns(c.released.load(Ordering::Relaxed).saturating_add(interval_ns));
                }
            }
            c.released.store(monotonic_ns(), Ordering::Relaxed);
            PACED_FRAMES.fetch_add(1, Ordering::Relaxed);
            true
        }
        _ => {
            disable();
            false
        }
    }
}

/// Called once per title frame after composition / FG dispatch completes.
pub(crate) fn end_frame() {
    if ACTIVE.load(Ordering::Relaxed) != STATE_PREDICT {
        return;
    }
    if let Some(Some(p)) = PACER.get() {
        p.end_frame();
    }
}

/// Funnel for `residency::execute`: instruments `GRAPHICS` queue submissions
/// when the custom pacer is active; single relaxed atomic check when off.
///
/// # Safety
/// Same requirements as `ID3D12CommandQueue::ExecuteCommandLists`.
pub(crate) unsafe fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    let active = ACTIVE.load(Ordering::Relaxed);
    if active != STATE_OFF && queue.as_raw() as usize == GRAPHICS_QUEUE.load(Ordering::Relaxed) {
        if active == STATE_PREDICT
            && let Some(Some(p)) = PACER.get()
        {
            unsafe { p.execute_batch(queue, lists) };
            return;
        }
        if active == STATE_WAIT
            && !lists.is_empty()
            && let Some(Some(c)) = COMPLETION.get()
        {
            unsafe { queue.ExecuteCommandLists(lists) };
            let next = c.submitted.load(Ordering::Relaxed) + 1;
            if unsafe { queue.Signal(&c.fence, next) }.is_ok() {
                c.submitted.store(next, Ordering::Release);
            }
            return;
        }
    }
    unsafe { queue.ExecuteCommandLists(lists) };
}

fn compute_frame_metrics(
    slots: &[QuerySlot],
    gpu_ts: &[u64],
    calibration: &Calibration,
) -> Option<(u64, u64)> {
    let mut intervals = SmallVec::<[(u64, u64); 32]>::with_capacity(slots.len());
    let mut min_delay = i64::MAX;

    for (slot, ts_pair) in slots.iter().zip(gpu_ts.chunks_exact(2)) {
        let begin_gpu = ts_pair[0];
        let end_gpu = ts_pair[1];
        if end_gpu > begin_gpu {
            intervals.push((begin_gpu, end_gpu));
        }
        let begin_host_ns = calibration.device_to_host_ns(begin_gpu);
        let submission_delay = begin_host_ns.saturating_sub(slot.submit_ts as i64);
        min_delay = min_delay.min(submission_delay);
    }

    if intervals.is_empty() {
        return None;
    }

    intervals.sort_unstable_by_key(|&(start, _)| start);
    let mut busy_ticks = 0u64;
    let (mut cur_start, mut cur_end) = intervals[0];
    for &(start, end) in &intervals[1..] {
        if start <= cur_end {
            cur_end = cur_end.max(end);
        } else {
            busy_ticks = busy_ticks.saturating_add(cur_end - cur_start);
            cur_start = start;
            cur_end = end;
        }
    }
    busy_ticks = busy_ticks.saturating_add(cur_end - cur_start);

    let frame_time = ((busy_ticks as f64) * calibration.timestamp_period_ns) as u64;
    Some((
        frame_time.min(MAX_FRAME_TIME_NS),
        (min_delay.max(0) as u64).min(MAX_FRAME_TIME_NS),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_ema_tracks_clock_and_converts_ns() {
        let mut cal = Calibration::new(1000, 1_000_000, 10.0); // 10 ns per tick (100 MHz)
        assert_eq!(cal.device_to_host_ns(1500), 1_005_000);
        // Predicted at +1ms = 1000 + 100_000 = 101_000; actual = 101_040 (+40 tick drift) -> +10 EMA step.
        cal.update(101_040, 2_000_000);
        assert_eq!(cal.base_device_ts, 101_010);
        assert_eq!(cal.base_host_ts, 2_000_000);
    }

    #[test]
    fn controller_converges_and_respects_interval_cap() {
        let mut ctrl = Controller::default();
        for _ in 0..16 {
            ctrl.on_frame(20_000_000, 2_000_000); // 20 ms GPU time, 2 ms queue delay
        }
        let w = ctrl.wait_time(0);
        assert!((19_500_000..=22_000_000).contains(&w), "unexpected wait_time {w}");
        assert_eq!(ctrl.wait_time(33_333_333), 33_333_333);
    }

    #[test]
    fn compute_frame_metrics_merges_overlapping_intervals() {
        let cal = Calibration::new(0, 0, 1000.0); // 1 us per tick
        let slots = [
            QuerySlot { query_idx: 0, submit_ts: 100_000 },
            QuerySlot { query_idx: 2, submit_ts: 200_000 },
            QuerySlot { query_idx: 4, submit_ts: 400_000 },
        ];
        // Intervals: [150..350] and [250..450] overlap -> [150..450] (300 us); [500..600] (100 us) -> 400 us total.
        let gpu_ts = [150, 350, 250, 450, 500, 600];
        let (dur, min_delay) = compute_frame_metrics(&slots, &gpu_ts, &cal).unwrap();
        assert_eq!(dur, 400_000);
        // Delays: 150us-100us=50us, 250us-200us=50us, 500us-400us=100us -> min = 50us.
        assert_eq!(min_delay, 50_000);
    }
}
