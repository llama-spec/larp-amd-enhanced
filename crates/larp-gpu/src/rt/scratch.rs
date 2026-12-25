//! Per-thread scratch vector reuse for `rt::record_jobs` (`LARP_RT_RECORD_SCRATCH`,
//! on by default; `0` disables).
//!
//! Lifetimes: every vector is cleared (in reverse declaration order, matching local
//! drop order) before being returned to TLS so no `ID3D12Resource`, `Arc<Live>`,
//! or `Arc<Range>` lives past the call. The TLS slot is only borrowed during
//! `take()` and `give()`, so re-entrant calls on the same thread cleanly allocate
//! fresh lists without panicking.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::{InstanceTable, Range, SizeSlot};

/// Whether `LARP_RT_RECORD_SCRATCH` is enabled (on by default; `0`/`off`/`false`/`no` disables).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_RT_RECORD_SCRATCH")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// A build of `record_jobs` (description, job index, compacted size qword slot).
pub(super) type Desc = (D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, usize, Option<SizeSlot>);
/// Per-build scratch location, scratch byte size, and result byte size (`BuildBatch`).
pub(super) type BuildMem = (Result<u64, u64>, u64, u64);

/// `record_jobs`' reusable lists.
#[derive(Default)]
pub(super) struct Lists {
    pub(super) written: Vec<ID3D12Resource>,
    pub(super) tables: Vec<(usize, InstanceTable)>,
    pub(super) descs: Vec<Desc>,
    pub(super) build_resources: Vec<ID3D12Resource>,
    pub(super) build_memory: Vec<BuildMem>,
    pub(super) writes: Vec<(usize, Arc<Range>)>,
}

thread_local! {
    static KEPT: RefCell<Lists> = RefCell::new(Lists::default());
}

/// Takes this thread's cached lists from its last call (or fresh ones if off / re-entrant).
pub(super) fn take() -> Lists {
    if !on() {
        return Lists::default();
    }
    KEPT.try_with(|k| k.try_borrow_mut().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default())
        .unwrap_or_default()
}

impl Lists {
    /// Clears all lists in reverse declaration order so no GPU resources or `Arc`s
    /// outlive the call, then returns their heap allocations to TLS.
    #[inline(never)]
    pub(super) fn give(
        mut self,
        written: Vec<ID3D12Resource>,
        tables: Vec<(usize, InstanceTable)>,
        descs: Vec<Desc>,
        build_resources: Vec<ID3D12Resource>,
        build_memory: Vec<BuildMem>,
        writes: Vec<(usize, Arc<Range>)>,
    ) {
        self.written = written;
        self.tables = tables;
        self.descs = descs;
        self.build_resources = build_resources;
        self.build_memory = build_memory;
        self.writes = writes;
        self.writes.clear();
        self.build_memory.clear();
        self.build_resources.clear();
        self.descs.clear();
        self.tables.clear();
        self.written.clear();
        if on() {
            let _ = KEPT.try_with(|k| {
                if let Ok(mut g) = k.try_borrow_mut() {
                    *g = self;
                }
            });
        }
    }
}
