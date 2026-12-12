//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding.

use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = std::env::var_os(var)
            .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"));
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_FAST_HEAP_TABLES", "fast heap table cache")
}

/// Deduplicate and coalesce redundant `D3D12_GLOBAL_BARRIER` entries within a
/// single title `Barrier()` call (`LARP_BARRIER_DEDUP=0` turns it off).
#[inline]
pub(crate) fn barrier_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_BARRIER_DEDUP", "global barrier deduplication")
}

/// Recording and submission hot-path fast paths: cached `list7` calls without
/// per-draw COM `QueryInterface`, paired PSO+root keeps under one lock, and
/// reused thread-local `sent_objects` set (`LARP_DRAW_FAST=0` turns it off).
#[inline]
pub(crate) fn draw_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_DRAW_FAST",
        "cached list7 calls, paired keeps, and reused submit set",
    )
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}

#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

#[inline]
pub(crate) fn opt_copy_on_graphics() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_COPY_ON_GRAPHICS")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"));
        tracing::info!(
            on,
            "perf: inline buffer uploads on graphics queue (LARP_COPY_ON_GRAPHICS)"
        );
        on
    })
}

/// Batch pre-submit `pieces`, `bufobj`, and `heapfeed` `CopyBufferRegion`
/// uploads directly onto the submission's `pre_lists` graphics command list
/// with resource-scoped `D3D12_BUFFER_BARRIER`s. Default OFF (opt-in `=1`):
/// on RX 9070 XT the `SYNC_ALL` buffer barriers on `fed_buffer` across 12+
/// submissions/frame regressed GPU frame time by ~3 ms vs async `copy_queue`.
#[inline]
pub(crate) fn opt_inline_pre_copies() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_INLINE_PRE_COPIES")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"));
        tracing::info!(
            on,
            "perf: batched pre-submit inline buffer copies on graphics queue (LARP_INLINE_PRE_COPIES)"
        );
        on
    })
}

/// Offload `copy_send_refs` (`copy_trim` + `copy_rec` + `copy_exec`) onto a
/// dedicated `larp-copy` background thread at the start of `Host::submit()`,
/// overlapping `copy_queue` work with `steps`, `preludes`, and `texture_send`
/// while firing SDMA uploads 2-3 ms earlier. Default ON; disable with
/// `LARP_ASYNC_COPY_SEND=0`.
#[inline]
pub(crate) fn opt_async_copy_send() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_ASYNC_COPY_SEND",
        "async larp-copy worker overlapping copy_queue recording with submit",
    )
}

/// Parallelize unmade-texture creation inside `Host::texture_send()` across
/// a persistent worker pool (does not parallelize lock-bound `tex_mirrors`
/// or `mips_remake`). Default ON; disable with `LARP_PARALLEL_SUBMIT=0`.
/// Run `Host::texture_send` on the `larp-texsend` thread while the
/// submitting thread does the small sends, tile mappings and card checks,
/// joined before the lists are sent. Default ON; `LARP_PAR_TEXTURE_SEND=0`
/// keeps it on the submitting thread.
#[inline]
pub(crate) fn opt_par_texture_send() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_PAR_TEXTURE_SEND", "texture sends on their own thread")
}

#[inline]
pub(crate) fn opt_parallel_submit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LARP_PARALLEL_SUBMIT",
        "parallel submit workers for unmade texture creation",
    )
}

#[inline]
pub(crate) fn opt_skip_empty_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_SKIP_EMPTY_LISTS")
            .or_else(|| std::env::var_os("LARP_OPT_SKIP_UNTOUCHED_LISTS"))
            .is_none_or(|v| {
                let s = v.to_string_lossy();
                !matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
            });
        tracing::info!(
            on,
            "perf: skip submitting untouched empty command lists (LARP_SKIP_EMPTY_LISTS)"
        );
        on
    })
}
