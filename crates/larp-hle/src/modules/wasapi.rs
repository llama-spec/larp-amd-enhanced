//! Shared-mode WASAPI bridge for `ISpatialAudioClient` (`LARP_AUDIO_WASAPI=1`,
//! default ON; set `LARP_AUDIO_WASAPI=0` to pass `ISpatialAudioClient` straight
//! through to Windows Spatial Audio).
//!
//! Why: the title outputs all mixed audio through Windows `ISpatialAudioClient`
//! using static bed channels (`MinDynamicObjectCount = 0`,
//! `MaxDynamicObjectCount = 0`). On Windows 10/11, `ISpatialAudioClient`
//! bypasses legacy LFX/GFX Audio Processing Objects (such as Dolby Digital Plus
//! DS1 / `DDPO64A.dll`, Equalizer APO, and vendor speaker DSPs). Intercepting
//! `CoCreateInstance(CLSID_MMDeviceEnumerator)` and bridging
//! `IMMDevice::Activate(IID_ISpatialAudioClient)` onto a standard event-driven
//! shared-mode `IAudioClient` routes the exact same PCM stream through the
//! Windows Audio Engine and all active APO effects.

#![allow(non_snake_case, clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows_sys::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_POINTER, HANDLE, S_OK};
use windows_sys::Win32::System::Com::CoTaskMemFree;

use crate::{HleModule, hle_export};

type HRESULT = i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { data1: d1, data2: d2, data3: d3, data4: d4 }
}

const IID_IUNKNOWN: GUID = guid(0x0000_0000, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
const CLSID_MM_DEVICE_ENUMERATOR: GUID =
    guid(0xBCDE_0395, 0xE52F, 0x467C, [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E]);
const IID_IMM_DEVICE_ENUMERATOR: GUID =
    guid(0xA956_64D2, 0x9614, 0x4F35, [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6]);
const IID_IMM_DEVICE: GUID =
    guid(0xD666_063F, 0x1587, 0x4E43, [0x81, 0xF1, 0xB9, 0x48, 0xE8, 0x07, 0x36, 0x3F]);
const IID_IAUDIO_CLIENT: GUID =
    guid(0x1CB9_AD4C, 0xDBFA, 0x4C32, [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2]);
const IID_IAUDIO_RENDER_CLIENT: GUID =
    guid(0xF294_ACFC, 0x3146, 0x4483, [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2]);
const IID_ISPATIAL_AUDIO_CLIENT: GUID =
    guid(0xBBF8_E066, 0xAAAA, 0x49BE, [0x9A, 0x4D, 0xFD, 0x2A, 0x85, 0x8E, 0xA2, 0x7F]);
const IID_IAUDIO_FORMAT_ENUMERATOR: GUID =
    guid(0xDCDA_A858, 0x895A, 0x4A22, [0xA5, 0xEB, 0x67, 0xBD, 0xA5, 0x06, 0x09, 0x6D]);
const IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM_BASE: GUID =
    guid(0xFEAA_F403, 0xC1D8, 0x450D, [0xAA, 0x05, 0xE0, 0xCC, 0xEE, 0x75, 0x02, 0xA8]);
const IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM: GUID =
    guid(0xBAB5_F473, 0xB423, 0x477B, [0x85, 0xF5, 0xB5, 0xA3, 0x32, 0xA0, 0x41, 0x53]);
const IID_ISPATIAL_AUDIO_OBJECT_BASE: GUID =
    guid(0xCCE0_B8F2, 0x8D4D, 0x4EFB, [0xA8, 0xCF, 0x3D, 0x6E, 0xCF, 0x1C, 0x30, 0xE0]);
const IID_ISPATIAL_AUDIO_OBJECT: GUID =
    guid(0xDDE2_8967, 0x521B, 0x46E5, [0x8F, 0x00, 0xBD, 0x6F, 0x2B, 0xC8, 0xAB, 0x1D]);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    guid(0x0000_0003, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71]);

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const VT_BLOB: u16 = 0x0041;
const CLSCTX_ALL: u32 = 0x17;
const AUDCLNT_SHAREMODE_SHARED: u32 = 0;
const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;

const AUDIO_OBJ_FRONT_LEFT: u32 = 1 << 1;
const AUDIO_OBJ_FRONT_RIGHT: u32 = 1 << 2;
const AUDIO_OBJ_FRONT_CENTER: u32 = 1 << 3;
const AUDIO_OBJ_LOW_FREQUENCY: u32 = 1 << 4;
const AUDIO_OBJ_SIDE_LEFT: u32 = 1 << 5;
const AUDIO_OBJ_SIDE_RIGHT: u32 = 1 << 6;
const AUDIO_OBJ_BACK_LEFT: u32 = 1 << 7;
const AUDIO_OBJ_BACK_RIGHT: u32 = 1 << 8;
const AUDIO_OBJ_TOP_FRONT_LEFT: u32 = 1 << 9;
const AUDIO_OBJ_TOP_FRONT_RIGHT: u32 = 1 << 10;
const AUDIO_OBJ_TOP_BACK_LEFT: u32 = 1 << 11;
const AUDIO_OBJ_TOP_BACK_RIGHT: u32 = 1 << 12;
const AUDIO_OBJ_BOTTOM_FRONT_LEFT: u32 = 1 << 13;
const AUDIO_OBJ_BOTTOM_FRONT_RIGHT: u32 = 1 << 14;
const AUDIO_OBJ_BOTTOM_BACK_LEFT: u32 = 1 << 15;
const AUDIO_OBJ_BOTTOM_BACK_RIGHT: u32 = 1 << 16;
const AUDIO_OBJ_BACK_CENTER: u32 = 1 << 17;
const AUDIO_OBJ_STEREO_LEFT: u32 = 1 << 18;
const AUDIO_OBJ_STEREO_RIGHT: u32 = 1 << 19;

const SPEAKER_FRONT_LEFT: u32 = 0x1;
const SPEAKER_FRONT_RIGHT: u32 = 0x2;
const SPEAKER_FRONT_CENTER: u32 = 0x4;
const SPEAKER_LOW_FREQUENCY: u32 = 0x8;
const SPEAKER_BACK_LEFT: u32 = 0x10;
const SPEAKER_BACK_RIGHT: u32 = 0x20;
const SPEAKER_BACK_CENTER: u32 = 0x100;
const SPEAKER_SIDE_LEFT: u32 = 0x200;
const SPEAKER_SIDE_RIGHT: u32 = 0x400;
const SPEAKER_TOP_FRONT_LEFT: u32 = 0x1000;
const SPEAKER_TOP_FRONT_RIGHT: u32 = 0x4000;
const SPEAKER_TOP_BACK_LEFT: u32 = 0x8000;
const SPEAKER_TOP_BACK_RIGHT: u32 = 0x2_0000;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct WaveFormatEx {
    wFormatTag: u16,
    nChannels: u16,
    nSamplesPerSec: u32,
    nAvgBytesPerSec: u32,
    nBlockAlign: u16,
    wBitsPerSample: u16,
    cbSize: u16,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct WaveFormatExtensible {
    format: WaveFormatEx,
    wValidBitsPerSample: u16,
    dwChannelMask: u32,
    subFormat: GUID,
}

#[repr(C)]
struct PropVariantBlob {
    vt: u16,
    reserved: [u16; 3],
    cb_size: u32,
    _pad: u32,
    p_blob_data: *const u8,
}

#[repr(C)]
struct SpatialActivationParams {
    object_format: *const WaveFormatEx,
    static_object_type_mask: u32,
    min_dynamic_object_count: u32,
    max_dynamic_object_count: u32,
    category: u32,
    event_handle: HANDLE,
    notify_object: *mut c_void,
}

const _: () = assert!(std::mem::size_of::<SpatialActivationParams>() == 0x28);

/// Parses `LARP_AUDIO_WASAPI`. Default ON (`true`); set `0`/`off`/`false` to
/// disable the WASAPI bridge and use native `ISpatialAudioClient`.
fn parse_wasapi_bridge(raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        return true;
    };
    let trimmed = raw.trim();
    !(trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no"))
}

fn wasapi_bridge_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_AUDIO_WASAPI").ok();
        let on = parse_wasapi_bridge(raw.as_deref());
        tracing::info!(
            on,
            "audio: shared-mode WASAPI bridge for ISpatialAudioClient (LARP_AUDIO_WASAPI=0 uses raw spatial audio)"
        );
        on
    })
}

/// Pure helper: maps Windows `dwChannelMask` speaker bits to `AudioObjectType`
/// static bed channel bits.
fn speaker_mask_to_spatial_mask(channel_mask: u32, channels: u16) -> u32 {
    let mut out = 0u32;
    let map = [
        (SPEAKER_FRONT_LEFT, AUDIO_OBJ_FRONT_LEFT),
        (SPEAKER_FRONT_RIGHT, AUDIO_OBJ_FRONT_RIGHT),
        (SPEAKER_FRONT_CENTER, AUDIO_OBJ_FRONT_CENTER),
        (SPEAKER_LOW_FREQUENCY, AUDIO_OBJ_LOW_FREQUENCY),
        (SPEAKER_BACK_LEFT, AUDIO_OBJ_BACK_LEFT),
        (SPEAKER_BACK_RIGHT, AUDIO_OBJ_BACK_RIGHT),
        (SPEAKER_BACK_CENTER, AUDIO_OBJ_BACK_CENTER),
        (SPEAKER_SIDE_LEFT, AUDIO_OBJ_SIDE_LEFT),
        (SPEAKER_SIDE_RIGHT, AUDIO_OBJ_SIDE_RIGHT),
        (SPEAKER_TOP_FRONT_LEFT, AUDIO_OBJ_TOP_FRONT_LEFT),
        (SPEAKER_TOP_FRONT_RIGHT, AUDIO_OBJ_TOP_FRONT_RIGHT),
        (SPEAKER_TOP_BACK_LEFT, AUDIO_OBJ_TOP_BACK_LEFT),
        (SPEAKER_TOP_BACK_RIGHT, AUDIO_OBJ_TOP_BACK_RIGHT),
    ];
    for (spk, obj) in map {
        if channel_mask & spk != 0 {
            out |= obj;
        }
    }
    if out != 0 {
        return out;
    }
    match channels {
        0..=2 => AUDIO_OBJ_FRONT_LEFT | AUDIO_OBJ_FRONT_RIGHT,
        3..=6 => {
            AUDIO_OBJ_FRONT_LEFT
                | AUDIO_OBJ_FRONT_RIGHT
                | AUDIO_OBJ_FRONT_CENTER
                | AUDIO_OBJ_LOW_FREQUENCY
                | AUDIO_OBJ_BACK_LEFT
                | AUDIO_OBJ_BACK_RIGHT
        }
        _ => {
            AUDIO_OBJ_FRONT_LEFT
                | AUDIO_OBJ_FRONT_RIGHT
                | AUDIO_OBJ_FRONT_CENTER
                | AUDIO_OBJ_LOW_FREQUENCY
                | AUDIO_OBJ_BACK_LEFT
                | AUDIO_OBJ_BACK_RIGHT
                | AUDIO_OBJ_SIDE_LEFT
                | AUDIO_OBJ_SIDE_RIGHT
        }
    }
}

/// Pure helper: standard unit speaker coordinates for static `AudioObjectType`
/// channels (matching Windows Spatial Audio conventions: +X right, +Y up, -Z front).
fn static_object_position(obj_type: u32) -> (f32, f32, f32) {
    const SQRT_HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    const INV_SQRT3: f32 = 0.577_350_26;
    match obj_type {
        AUDIO_OBJ_FRONT_LEFT | AUDIO_OBJ_STEREO_LEFT => (-SQRT_HALF, 0.0, -SQRT_HALF),
        AUDIO_OBJ_FRONT_RIGHT | AUDIO_OBJ_STEREO_RIGHT => (SQRT_HALF, 0.0, -SQRT_HALF),
        AUDIO_OBJ_FRONT_CENTER => (0.0, 0.0, -1.0),
        AUDIO_OBJ_LOW_FREQUENCY => (0.0, 0.0, 0.0),
        AUDIO_OBJ_SIDE_LEFT => (-1.0, 0.0, 0.0),
        AUDIO_OBJ_SIDE_RIGHT => (1.0, 0.0, 0.0),
        AUDIO_OBJ_BACK_LEFT => (-SQRT_HALF, 0.0, SQRT_HALF),
        AUDIO_OBJ_BACK_RIGHT => (SQRT_HALF, 0.0, SQRT_HALF),
        AUDIO_OBJ_BACK_CENTER => (0.0, 0.0, 1.0),
        AUDIO_OBJ_TOP_FRONT_LEFT => (-INV_SQRT3, INV_SQRT3, -INV_SQRT3),
        AUDIO_OBJ_TOP_FRONT_RIGHT => (INV_SQRT3, INV_SQRT3, -INV_SQRT3),
        AUDIO_OBJ_TOP_BACK_LEFT => (-INV_SQRT3, INV_SQRT3, INV_SQRT3),
        AUDIO_OBJ_TOP_BACK_RIGHT => (INV_SQRT3, INV_SQRT3, INV_SQRT3),
        AUDIO_OBJ_BOTTOM_FRONT_LEFT => (-INV_SQRT3, -INV_SQRT3, -INV_SQRT3),
        AUDIO_OBJ_BOTTOM_FRONT_RIGHT => (INV_SQRT3, -INV_SQRT3, -INV_SQRT3),
        AUDIO_OBJ_BOTTOM_BACK_LEFT => (-INV_SQRT3, -INV_SQRT3, INV_SQRT3),
        AUDIO_OBJ_BOTTOM_BACK_RIGHT => (INV_SQRT3, -INV_SQRT3, INV_SQRT3),
        _ => (0.0, 0.0, -1.0),
    }
}

/// Pure helper: resolves which output channel indices (and weights) a static
/// `AudioObjectType` contributes to for a given endpoint channel count & mask.
fn channel_contributions(obj_type: u32, out_channels: usize, out_mask: u32) -> [(usize, f32); 2] {
    if out_channels == 0 {
        return [(0, 0.0), (0, 0.0)];
    }
    if out_channels == 1 {
        return [(0, 1.0), (0, 0.0)];
    }
    let speaker_bit = match obj_type {
        AUDIO_OBJ_FRONT_LEFT | AUDIO_OBJ_STEREO_LEFT => SPEAKER_FRONT_LEFT,
        AUDIO_OBJ_FRONT_RIGHT | AUDIO_OBJ_STEREO_RIGHT => SPEAKER_FRONT_RIGHT,
        AUDIO_OBJ_FRONT_CENTER => SPEAKER_FRONT_CENTER,
        AUDIO_OBJ_LOW_FREQUENCY => SPEAKER_LOW_FREQUENCY,
        AUDIO_OBJ_BACK_LEFT => SPEAKER_BACK_LEFT,
        AUDIO_OBJ_BACK_RIGHT => SPEAKER_BACK_RIGHT,
        AUDIO_OBJ_BACK_CENTER => SPEAKER_BACK_CENTER,
        AUDIO_OBJ_SIDE_LEFT => SPEAKER_SIDE_LEFT,
        AUDIO_OBJ_SIDE_RIGHT => SPEAKER_SIDE_RIGHT,
        AUDIO_OBJ_TOP_FRONT_LEFT => SPEAKER_TOP_FRONT_LEFT,
        AUDIO_OBJ_TOP_FRONT_RIGHT => SPEAKER_TOP_FRONT_RIGHT,
        AUDIO_OBJ_TOP_BACK_LEFT => SPEAKER_TOP_BACK_LEFT,
        AUDIO_OBJ_TOP_BACK_RIGHT => SPEAKER_TOP_BACK_RIGHT,
        _ => 0,
    };
    if speaker_bit != 0 && (out_mask & speaker_bit) != 0 {
        // Channel index in WAVEFORMATEXTENSIBLE is popcount of lower set mask bits.
        let lower = out_mask & (speaker_bit - 1);
        let idx = lower.count_ones() as usize;
        if idx < out_channels {
            return [(idx, 1.0), (0, 0.0)];
        }
    }
    // Fold unmapped surround/height/center channels into FL (0) and FR (1).
    const SQRT_HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match obj_type {
        AUDIO_OBJ_FRONT_LEFT | AUDIO_OBJ_STEREO_LEFT => [(0, 1.0), (0, 0.0)],
        AUDIO_OBJ_FRONT_RIGHT | AUDIO_OBJ_STEREO_RIGHT => [(1, 1.0), (0, 0.0)],
        AUDIO_OBJ_FRONT_CENTER => [(0, SQRT_HALF), (1, SQRT_HALF)],
        AUDIO_OBJ_LOW_FREQUENCY | AUDIO_OBJ_BACK_CENTER => [(0, 0.5), (1, 0.5)],
        AUDIO_OBJ_SIDE_LEFT
        | AUDIO_OBJ_BACK_LEFT
        | AUDIO_OBJ_TOP_FRONT_LEFT
        | AUDIO_OBJ_TOP_BACK_LEFT
        | AUDIO_OBJ_BOTTOM_FRONT_LEFT
        | AUDIO_OBJ_BOTTOM_BACK_LEFT => [(0, SQRT_HALF), (0, 0.0)],
        AUDIO_OBJ_SIDE_RIGHT
        | AUDIO_OBJ_BACK_RIGHT
        | AUDIO_OBJ_TOP_FRONT_RIGHT
        | AUDIO_OBJ_TOP_BACK_RIGHT
        | AUDIO_OBJ_BOTTOM_FRONT_RIGHT
        | AUDIO_OBJ_BOTTOM_BACK_RIGHT => [(1, SQRT_HALF), (0, 0.0)],
        _ => [(0, 0.5), (1, 0.5)],
    }
}

/// Pure helper: mixes active planar `f32` channel buffers into an interleaved
/// `f32` WASAPI render buffer.
fn mix_planar_to_interleaved(
    channels: &[(u32, f32, &[f32])],
    frames: usize,
    out_channels: usize,
    out_mask: u32,
    dst: &mut [f32],
) {
    let total = frames.saturating_mul(out_channels).min(dst.len());
    dst[..total].fill(0.0);
    if out_channels == 0 || frames == 0 {
        return;
    }
    for &(obj_type, volume, src) in channels {
        if volume == 0.0 || src.len() < frames {
            continue;
        }
        let contribs = channel_contributions(obj_type, out_channels, out_mask);
        for &(ch_idx, w) in &contribs {
            let gain = w * volume;
            if gain == 0.0 || ch_idx >= out_channels {
                continue;
            }
            for f in 0..frames {
                let sample = src[f];
                if sample.is_finite() {
                    dst[f * out_channels + ch_idx] += sample * gain;
                }
            }
        }
    }
}

// --- Raw COM vtable call helpers for host WASAPI interfaces ---

#[inline]
unsafe fn com_add_ref(obj: *mut c_void) -> u32 {
    let vtbl = unsafe { *(obj as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { std::mem::transmute(*vtbl.add(1)) };
    unsafe { f(obj) }
}

#[inline]
unsafe fn com_release(obj: *mut c_void) -> u32 {
    if obj.is_null() {
        return 0;
    }
    let vtbl = unsafe { *(obj as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> u32 = unsafe { std::mem::transmute(*vtbl.add(2)) };
    unsafe { f(obj) }
}

#[inline]
unsafe fn com_query_interface(obj: *mut c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let vtbl = unsafe { *(obj as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(0)) };
    unsafe { f(obj, riid, ppv) }
}

#[inline]
unsafe fn mmdevice_activate(
    dev: *mut c_void,
    iid: *const GUID,
    cls_ctx: u32,
    params: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    let vtbl = unsafe { *(dev as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *const GUID, u32, *mut c_void, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(3)) };
    unsafe { f(dev, iid, cls_ctx, params, out) }
}

#[inline]
unsafe fn audio_client_initialize(
    ac: *mut c_void,
    share_mode: u32,
    stream_flags: u32,
    buf_duration: i64,
    periodicity: i64,
    format: *const WaveFormatEx,
    session_guid: *const GUID,
) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(
        *mut c_void,
        u32,
        u32,
        i64,
        i64,
        *const WaveFormatEx,
        *const GUID,
    ) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(3)) };
    unsafe { f(ac, share_mode, stream_flags, buf_duration, periodicity, format, session_guid) }
}

#[inline]
unsafe fn audio_client_get_buffer_size(ac: *mut c_void, out: *mut u32) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(4)) };
    unsafe { f(ac, out) }
}

#[inline]
unsafe fn audio_client_get_current_padding(ac: *mut c_void, out: *mut u32) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(6)) };
    unsafe { f(ac, out) }
}

#[inline]
unsafe fn audio_client_get_mix_format(ac: *mut c_void, out: *mut *mut WaveFormatEx) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut *mut WaveFormatEx) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(8)) };
    unsafe { f(ac, out) }
}

#[inline]
unsafe fn audio_client_get_device_period(ac: *mut c_void, default_p: *mut i64, min_p: *mut i64) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut i64, *mut i64) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(9)) };
    unsafe { f(ac, default_p, min_p) }
}

#[inline]
unsafe fn audio_client_start(ac: *mut c_void) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(10)) };
    unsafe { f(ac) }
}

#[inline]
unsafe fn audio_client_stop(ac: *mut c_void) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(11)) };
    unsafe { f(ac) }
}

#[inline]
unsafe fn audio_client_reset(ac: *mut c_void) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(12)) };
    unsafe { f(ac) }
}

#[inline]
unsafe fn audio_client_set_event_handle(ac: *mut c_void, event: HANDLE) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, HANDLE) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(13)) };
    unsafe { f(ac, event) }
}

#[inline]
unsafe fn audio_client_get_service(ac: *mut c_void, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let vtbl = unsafe { *(ac as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(14)) };
    unsafe { f(ac, riid, out) }
}

#[inline]
unsafe fn render_client_get_buffer(rc: *mut c_void, frames: u32, out: *mut *mut u8) -> HRESULT {
    let vtbl = unsafe { *(rc as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(3)) };
    unsafe { f(rc, frames, out) }
}

#[inline]
unsafe fn render_client_release_buffer(rc: *mut c_void, frames: u32, flags: u32) -> HRESULT {
    let vtbl = unsafe { *(rc as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(4)) };
    unsafe { f(rc, frames, flags) }
}

// --- 1. IAudioFormatEnumerator wrapper (48 kHz mono 32-bit IEEE float) ---

#[repr(C)]
struct FormatEnumVtbl {
    query_interface: unsafe extern "system" fn(*mut FormatEnumObj, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut FormatEnumObj) -> u32,
    release: unsafe extern "system" fn(*mut FormatEnumObj) -> u32,
    get_count: unsafe extern "system" fn(*mut FormatEnumObj, *mut u32) -> HRESULT,
    get_format: unsafe extern "system" fn(*mut FormatEnumObj, u32, *mut *mut WaveFormatEx) -> HRESULT,
}

#[repr(C)]
struct FormatEnumObj {
    vtbl: &'static FormatEnumVtbl,
    refs: AtomicU32,
    format: WaveFormatEx,
}

static FORMAT_ENUM_VTBL: FormatEnumVtbl = FormatEnumVtbl {
    query_interface: format_enum_qi,
    add_ref: format_enum_add_ref,
    release: format_enum_release,
    get_count: format_enum_get_count,
    get_format: format_enum_get_format,
};

unsafe extern "system" fn format_enum_qi(
    this: *mut FormatEnumObj,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    if !riid.is_null() && matches!(unsafe { *riid }, IID_IUNKNOWN | IID_IAUDIO_FORMAT_ENUMERATOR) {
        unsafe {
            format_enum_add_ref(this);
            *ppv = this.cast();
        }
        S_OK
    } else {
        unsafe { *ppv = ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn format_enum_add_ref(this: *mut FormatEnumObj) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn format_enum_release(this: *mut FormatEnumObj) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn format_enum_get_count(_this: *mut FormatEnumObj, count: *mut u32) -> HRESULT {
    if count.is_null() {
        return E_POINTER;
    }
    unsafe { *count = 1 };
    S_OK
}

unsafe extern "system" fn format_enum_get_format(
    this: *mut FormatEnumObj,
    index: u32,
    format: *mut *mut WaveFormatEx,
) -> HRESULT {
    if format.is_null() {
        return E_POINTER;
    }
    if index != 0 {
        unsafe { *format = ptr::null_mut() };
        return E_INVALIDARG;
    }
    unsafe { *format = &raw mut (*this).format };
    S_OK
}

// --- 2. ISpatialAudioObject + ISpatialAudioObjectRenderStream backed by IAudioClient ---

struct ChannelBuf {
    obj_type: u32,
    volume: f32,
    /// Fixed-length planar buffer allocated once to `period_frames` so raw
    /// pointers returned by `GetBuffer` remain stable across `ActivateSpatialAudioObject`.
    samples: Box<[f32]>,
}

struct StreamState {
    audio_client: *mut c_void,
    render_client: *mut c_void,
    out_channels: usize,
    out_mask: u32,
    buffer_frames: u32,
    period_frames: u32,
    current_frames: u32,
    channels: Vec<ChannelBuf>,
}

// SAFETY: StreamState COM pointers are only touched under `StreamShared::inner` mutex.
unsafe impl Send for StreamState {}

impl Drop for StreamState {
    fn drop(&mut self) {
        unsafe {
            if !self.audio_client.is_null() {
                let _ = audio_client_stop(self.audio_client);
            }
            com_release(self.render_client);
            com_release(self.audio_client);
        }
    }
}

struct StreamShared {
    inner: Mutex<StreamState>,
}

#[repr(C)]
struct SpatialObjVtbl {
    query_interface: unsafe extern "system" fn(*mut SpatialObj, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut SpatialObj) -> u32,
    release: unsafe extern "system" fn(*mut SpatialObj) -> u32,
    get_buffer: unsafe extern "system" fn(*mut SpatialObj, *mut *mut u8, *mut u32) -> HRESULT,
    set_end_of_stream: unsafe extern "system" fn(*mut SpatialObj, u32) -> HRESULT,
    is_active: unsafe extern "system" fn(*mut SpatialObj, *mut i32) -> HRESULT,
    get_audio_object_type: unsafe extern "system" fn(*mut SpatialObj, *mut u32) -> HRESULT,
    set_position: unsafe extern "system" fn(*mut SpatialObj, f32, f32, f32) -> HRESULT,
    set_volume: unsafe extern "system" fn(*mut SpatialObj, f32) -> HRESULT,
}

#[repr(C)]
struct SpatialObj {
    vtbl: &'static SpatialObjVtbl,
    refs: AtomicU32,
    shared: Arc<StreamShared>,
    slot: usize,
    obj_type: u32,
}

static SPATIAL_OBJ_VTBL: SpatialObjVtbl = SpatialObjVtbl {
    query_interface: spatial_obj_qi,
    add_ref: spatial_obj_add_ref,
    release: spatial_obj_release,
    get_buffer: spatial_obj_get_buffer,
    set_end_of_stream: spatial_obj_set_eos,
    is_active: spatial_obj_is_active,
    get_audio_object_type: spatial_obj_get_type,
    set_position: spatial_obj_set_position,
    set_volume: spatial_obj_set_volume,
};

unsafe extern "system" fn spatial_obj_qi(
    this: *mut SpatialObj,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    if !riid.is_null()
        && matches!(
            unsafe { *riid },
            IID_IUNKNOWN | IID_ISPATIAL_AUDIO_OBJECT_BASE | IID_ISPATIAL_AUDIO_OBJECT
        )
    {
        unsafe {
            spatial_obj_add_ref(this);
            *ppv = this.cast();
        }
        S_OK
    } else {
        unsafe { *ppv = ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn spatial_obj_add_ref(this: *mut SpatialObj) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn spatial_obj_release(this: *mut SpatialObj) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn spatial_obj_get_buffer(
    this: *mut SpatialObj,
    buffer: *mut *mut u8,
    buffer_length: *mut u32,
) -> HRESULT {
    if buffer.is_null() || buffer_length.is_null() {
        return E_POINTER;
    }
    let obj = unsafe { &*this };
    let mut st = obj.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    let frames = st.current_frames as usize;
    let Some(ch) = st.channels.get_mut(obj.slot) else {
        unsafe {
            *buffer = ptr::null_mut();
            *buffer_length = 0;
        }
        return E_INVALIDARG;
    };
    let n = frames.min(ch.samples.len());
    unsafe {
        *buffer = ch.samples.as_mut_ptr().cast::<u8>();
        *buffer_length = (n * std::mem::size_of::<f32>()) as u32;
    }
    S_OK
}

unsafe extern "system" fn spatial_obj_set_eos(_this: *mut SpatialObj, _frames: u32) -> HRESULT {
    S_OK
}

unsafe extern "system" fn spatial_obj_is_active(_this: *mut SpatialObj, active: *mut i32) -> HRESULT {
    if active.is_null() {
        return E_POINTER;
    }
    unsafe { *active = 1 };
    S_OK
}

unsafe extern "system" fn spatial_obj_get_type(this: *mut SpatialObj, out_type: *mut u32) -> HRESULT {
    if out_type.is_null() {
        return E_POINTER;
    }
    unsafe { *out_type = (*this).obj_type };
    S_OK
}

unsafe extern "system" fn spatial_obj_set_position(_this: *mut SpatialObj, _x: f32, _y: f32, _z: f32) -> HRESULT {
    S_OK
}

unsafe extern "system" fn spatial_obj_set_volume(this: *mut SpatialObj, volume: f32) -> HRESULT {
    let obj = unsafe { &*this };
    let mut st = obj.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ch) = st.channels.get_mut(obj.slot) {
        ch.volume = if volume.is_finite() { volume.clamp(0.0, 4.0) } else { 1.0 };
    }
    S_OK
}

#[repr(C)]
struct SpatialStreamVtbl {
    query_interface: unsafe extern "system" fn(*mut SpatialStreamObj, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut SpatialStreamObj) -> u32,
    release: unsafe extern "system" fn(*mut SpatialStreamObj) -> u32,
    get_available_dynamic: unsafe extern "system" fn(*mut SpatialStreamObj, *mut u32) -> HRESULT,
    get_service: unsafe extern "system" fn(*mut SpatialStreamObj, *const GUID, *mut *mut c_void) -> HRESULT,
    start: unsafe extern "system" fn(*mut SpatialStreamObj) -> HRESULT,
    stop: unsafe extern "system" fn(*mut SpatialStreamObj) -> HRESULT,
    reset: unsafe extern "system" fn(*mut SpatialStreamObj) -> HRESULT,
    begin_updating: unsafe extern "system" fn(*mut SpatialStreamObj, *mut u32, *mut u32) -> HRESULT,
    end_updating: unsafe extern "system" fn(*mut SpatialStreamObj) -> HRESULT,
    activate_object: unsafe extern "system" fn(*mut SpatialStreamObj, u32, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct SpatialStreamObj {
    vtbl: &'static SpatialStreamVtbl,
    refs: AtomicU32,
    shared: Arc<StreamShared>,
}

static SPATIAL_STREAM_VTBL: SpatialStreamVtbl = SpatialStreamVtbl {
    query_interface: stream_qi,
    add_ref: stream_add_ref,
    release: stream_release,
    get_available_dynamic: stream_get_available_dynamic,
    get_service: stream_get_service,
    start: stream_start,
    stop: stream_stop,
    reset: stream_reset,
    begin_updating: stream_begin_updating,
    end_updating: stream_end_updating,
    activate_object: stream_activate_object,
};

unsafe extern "system" fn stream_qi(
    this: *mut SpatialStreamObj,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    if !riid.is_null()
        && matches!(
            unsafe { *riid },
            IID_IUNKNOWN
                | IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM_BASE
                | IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM
        )
    {
        unsafe {
            stream_add_ref(this);
            *ppv = this.cast();
        }
        S_OK
    } else {
        unsafe { *ppv = ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn stream_add_ref(this: *mut SpatialStreamObj) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn stream_release(this: *mut SpatialStreamObj) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this) });
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn stream_get_available_dynamic(_this: *mut SpatialStreamObj, value: *mut u32) -> HRESULT {
    if value.is_null() {
        return E_POINTER;
    }
    unsafe { *value = 0 };
    S_OK
}

unsafe extern "system" fn stream_get_service(
    this: *mut SpatialStreamObj,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let st = unsafe { &*this }.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { audio_client_get_service(st.audio_client, riid, out) }
}

unsafe extern "system" fn stream_start(this: *mut SpatialStreamObj) -> HRESULT {
    let st = unsafe { &*this }.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { audio_client_start(st.audio_client) }
}

unsafe extern "system" fn stream_stop(this: *mut SpatialStreamObj) -> HRESULT {
    let st = unsafe { &*this }.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { audio_client_stop(st.audio_client) }
}

unsafe extern "system" fn stream_reset(this: *mut SpatialStreamObj) -> HRESULT {
    let st = unsafe { &*this }.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { audio_client_reset(st.audio_client) }
}

unsafe extern "system" fn stream_begin_updating(
    this: *mut SpatialStreamObj,
    avail_dynamic: *mut u32,
    frame_count: *mut u32,
) -> HRESULT {
    if avail_dynamic.is_null() || frame_count.is_null() {
        return E_POINTER;
    }
    let mut st = unsafe { &*this }.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    let mut padding = 0u32;
    let hr = unsafe { audio_client_get_current_padding(st.audio_client, &mut padding) };
    if hr < 0 {
        st.current_frames = 0;
        unsafe {
            *avail_dynamic = 0;
            *frame_count = 0;
        }
        return hr;
    }
    let avail = st.buffer_frames.saturating_sub(padding);
    let frames = avail.min(st.period_frames);
    st.current_frames = frames;
    let n = frames as usize;
    for ch in &mut st.channels {
        let len = n.min(ch.samples.len());
        ch.samples[..len].fill(0.0);
    }
    unsafe {
        *avail_dynamic = 0;
        *frame_count = frames;
    }
    S_OK
}

unsafe extern "system" fn stream_end_updating(this: *mut SpatialStreamObj) -> HRESULT {
    let mut st = unsafe { &*this }.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
    let frames = st.current_frames;
    st.current_frames = 0;
    if frames == 0 {
        return S_OK;
    }
    let mut raw_dst: *mut u8 = ptr::null_mut();
    let hr = unsafe { render_client_get_buffer(st.render_client, frames, &mut raw_dst) };
    if hr < 0 {
        return hr;
    }
    if !raw_dst.is_null() {
        let total = frames as usize * st.out_channels;
        // SAFETY: WASAPI shared-mode float buffer holds `frames * out_channels` f32 samples.
        let dst = unsafe { std::slice::from_raw_parts_mut(raw_dst.cast::<f32>(), total) };
        let views: Vec<(u32, f32, &[f32])> = st
            .channels
            .iter()
            .map(|c| (c.obj_type, c.volume, &c.samples[..]))
            .collect();
        mix_planar_to_interleaved(&views, frames as usize, st.out_channels, st.out_mask, dst);
    }
    unsafe { render_client_release_buffer(st.render_client, frames, 0) }
}

unsafe extern "system" fn stream_activate_object(
    this: *mut SpatialStreamObj,
    obj_type: u32,
    out_obj: *mut *mut c_void,
) -> HRESULT {
    if out_obj.is_null() {
        return E_POINTER;
    }
    let shared = unsafe { &*this }.shared.clone();
    let slot = {
        let mut st = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = st.channels.iter().position(|c| c.obj_type == obj_type) {
            pos
        } else {
            let len = st.period_frames as usize;
            let pos = st.channels.len();
            st.channels.push(ChannelBuf {
                obj_type,
                volume: 1.0,
                samples: vec![0.0f32; len].into_boxed_slice(),
            });
            pos
        }
    };
    let obj = Box::new(SpatialObj {
        vtbl: &SPATIAL_OBJ_VTBL,
        refs: AtomicU32::new(1),
        shared,
        slot,
        obj_type,
    });
    unsafe { *out_obj = Box::into_raw(obj).cast() };
    S_OK
}

// --- 3. ISpatialAudioClient wrapper ---

#[repr(C)]
struct SpatialClientVtbl {
    query_interface: unsafe extern "system" fn(*mut SpatialClientObj, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut SpatialClientObj) -> u32,
    release: unsafe extern "system" fn(*mut SpatialClientObj) -> u32,
    get_static_object_position:
        unsafe extern "system" fn(*mut SpatialClientObj, u32, *mut f32, *mut f32, *mut f32) -> HRESULT,
    get_native_static_mask: unsafe extern "system" fn(*mut SpatialClientObj, *mut u32) -> HRESULT,
    get_max_dynamic_count: unsafe extern "system" fn(*mut SpatialClientObj, *mut u32) -> HRESULT,
    get_supported_formats: unsafe extern "system" fn(*mut SpatialClientObj, *mut *mut c_void) -> HRESULT,
    get_max_frame_count: unsafe extern "system" fn(*mut SpatialClientObj, *const WaveFormatEx, *mut u32) -> HRESULT,
    is_format_supported: unsafe extern "system" fn(*mut SpatialClientObj, *const WaveFormatEx) -> HRESULT,
    is_stream_available: unsafe extern "system" fn(*mut SpatialClientObj, *const GUID, *const c_void) -> HRESULT,
    activate_stream:
        unsafe extern "system" fn(*mut SpatialClientObj, *const PropVariantBlob, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct SpatialClientObj {
    vtbl: &'static SpatialClientVtbl,
    refs: AtomicU32,
    real_device: *mut c_void,
    mix_rate: u32,
    mix_channels: u16,
    mix_mask: u32,
    default_period_hns: i64,
}

static SPATIAL_CLIENT_VTBL: SpatialClientVtbl = SpatialClientVtbl {
    query_interface: spatial_client_qi,
    add_ref: spatial_client_add_ref,
    release: spatial_client_release,
    get_static_object_position: spatial_client_get_static_pos,
    get_native_static_mask: spatial_client_get_native_mask,
    get_max_dynamic_count: spatial_client_get_max_dynamic,
    get_supported_formats: spatial_client_get_formats,
    get_max_frame_count: spatial_client_get_max_frame_count,
    is_format_supported: spatial_client_is_format_supported,
    is_stream_available: spatial_client_is_stream_available,
    activate_stream: spatial_client_activate_stream,
};

unsafe extern "system" fn spatial_client_qi(
    this: *mut SpatialClientObj,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    if !riid.is_null() && matches!(unsafe { *riid }, IID_IUNKNOWN | IID_ISPATIAL_AUDIO_CLIENT) {
        unsafe {
            spatial_client_add_ref(this);
            *ppv = this.cast();
        }
        S_OK
    } else {
        unsafe { *ppv = ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn spatial_client_add_ref(this: *mut SpatialClientObj) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn spatial_client_release(this: *mut SpatialClientObj) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let obj = unsafe { Box::from_raw(this) };
        unsafe { com_release(obj.real_device) };
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn spatial_client_get_static_pos(
    _this: *mut SpatialClientObj,
    obj_type: u32,
    x: *mut f32,
    y: *mut f32,
    z: *mut f32,
) -> HRESULT {
    let (px, py, pz) = static_object_position(obj_type);
    unsafe {
        if !x.is_null() {
            *x = px;
        }
        if !y.is_null() {
            *y = py;
        }
        if !z.is_null() {
            *z = pz;
        }
    }
    S_OK
}

unsafe extern "system" fn spatial_client_get_native_mask(this: *mut SpatialClientObj, mask: *mut u32) -> HRESULT {
    if mask.is_null() {
        return E_POINTER;
    }
    let sc = unsafe { &*this };
    unsafe { *mask = speaker_mask_to_spatial_mask(sc.mix_mask, sc.mix_channels) };
    S_OK
}

unsafe extern "system" fn spatial_client_get_max_dynamic(_this: *mut SpatialClientObj, count: *mut u32) -> HRESULT {
    if count.is_null() {
        return E_POINTER;
    }
    unsafe { *count = 0 };
    S_OK
}

unsafe extern "system" fn spatial_client_get_formats(
    _this: *mut SpatialClientObj,
    enumerator: *mut *mut c_void,
) -> HRESULT {
    if enumerator.is_null() {
        return E_POINTER;
    }
    let sample_rate = 48_000u32;
    let obj = Box::new(FormatEnumObj {
        vtbl: &FORMAT_ENUM_VTBL,
        refs: AtomicU32::new(1),
        format: WaveFormatEx {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: 1,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * 4,
            nBlockAlign: 4,
            wBitsPerSample: 32,
            cbSize: 0,
        },
    });
    unsafe { *enumerator = Box::into_raw(obj).cast() };
    S_OK
}

unsafe extern "system" fn spatial_client_get_max_frame_count(
    this: *mut SpatialClientObj,
    object_format: *const WaveFormatEx,
    frame_count: *mut u32,
) -> HRESULT {
    if frame_count.is_null() {
        return E_POINTER;
    }
    let sc = unsafe { &*this };
    let rate = if !object_format.is_null() {
        let f = unsafe { object_format.read_unaligned() };
        f.nSamplesPerSec.max(8_000)
    } else {
        48_000
    };
    let period_hns = sc.default_period_hns.max(100_000) as u64;
    let frames = ((u64::from(rate) * period_hns) / 10_000_000).clamp(256, 1024) as u32;
    unsafe { *frame_count = frames };
    S_OK
}

unsafe extern "system" fn spatial_client_is_format_supported(
    _this: *mut SpatialClientObj,
    object_format: *const WaveFormatEx,
) -> HRESULT {
    if object_format.is_null() {
        return E_POINTER;
    }
    let f = unsafe { object_format.read_unaligned() };
    if f.wFormatTag == WAVE_FORMAT_IEEE_FLOAT && f.nChannels == 1 && f.wBitsPerSample == 32 && f.nSamplesPerSec == 48_000
    {
        S_OK
    } else {
        E_INVALIDARG
    }
}

unsafe extern "system" fn spatial_client_is_stream_available(
    _this: *mut SpatialClientObj,
    stream_uuid: *const GUID,
    _aux: *const c_void,
) -> HRESULT {
    if !stream_uuid.is_null() && unsafe { *stream_uuid } == IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM {
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn spatial_client_activate_stream(
    this: *mut SpatialClientObj,
    activation_params: *const PropVariantBlob,
    riid: *const GUID,
    stream_out: *mut *mut c_void,
) -> HRESULT {
    if activation_params.is_null() || riid.is_null() || stream_out.is_null() {
        return E_POINTER;
    }
    unsafe { *stream_out = ptr::null_mut() };
    if unsafe { *riid } != IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM {
        return E_NOINTERFACE;
    }
    let pv = unsafe { &*activation_params };
    if pv.vt != VT_BLOB
        || (pv.cb_size as usize) < std::mem::size_of::<SpatialActivationParams>()
        || pv.p_blob_data.is_null()
    {
        return E_INVALIDARG;
    }
    let params = unsafe { pv.p_blob_data.cast::<SpatialActivationParams>().read_unaligned() };
    let sc = unsafe { &*this };

    let mut ac: *mut c_void = ptr::null_mut();
    let hr = unsafe { mmdevice_activate(sc.real_device, &IID_IAUDIO_CLIENT, CLSCTX_ALL, ptr::null_mut(), &mut ac) };
    if hr < 0 || ac.is_null() {
        tracing::warn!(hr = format_args!("{hr:#x}"), "audio: WASAPI bridge failed to activate IAudioClient");
        return hr;
    }

    let mut mix_ptr: *mut WaveFormatEx = ptr::null_mut();
    let hr = unsafe { audio_client_get_mix_format(ac, &mut mix_ptr) };
    if hr < 0 || mix_ptr.is_null() {
        unsafe { com_release(ac) };
        return hr;
    }
    let mix = unsafe { mix_ptr.read_unaligned() };
    let mix_channels = mix.nChannels.max(1);
    let mix_rate = mix.nSamplesPerSec.max(8_000);
    let (mix_mask, mix_sub_float) = if mix.wFormatTag == WAVE_FORMAT_EXTENSIBLE && mix.cbSize >= 22 {
        let ext = unsafe { mix_ptr.cast::<WaveFormatExtensible>().read_unaligned() };
        let mask = ext.dwChannelMask;
        let sub = ext.subFormat;
        (mask, sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT)
    } else if mix_channels == 2 {
        (SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT, false)
    } else {
        (0, false)
    };
    let mix_is_float48 = mix_rate == 48_000
        && mix.wBitsPerSample == 32
        && (mix.wFormatTag == WAVE_FORMAT_IEEE_FLOAT || mix_sub_float);

    let mut default_period = 100_000i64;
    let mut min_period = 0i64;
    let _ = unsafe { audio_client_get_device_period(ac, &mut default_period, &mut min_period) };
    let default_period = default_period.max(100_000);

    let want_rate = if !params.object_format.is_null() {
        let f = unsafe { params.object_format.read_unaligned() };
        f.nSamplesPerSec.max(8_000)
    } else {
        48_000
    };

    let custom_fmt = WaveFormatExtensible {
        format: WaveFormatEx {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: mix_channels,
            nSamplesPerSec: want_rate,
            nAvgBytesPerSec: want_rate * u32::from(mix_channels) * 4,
            nBlockAlign: mix_channels * 4,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        wValidBitsPerSample: 32,
        dwChannelMask: mix_mask,
        subFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    };

    let (init_fmt, flags): (*const WaveFormatEx, u32) = if mix_is_float48 && want_rate == 48_000 {
        (mix_ptr.cast_const(), AUDCLNT_STREAMFLAGS_EVENTCALLBACK)
    } else {
        (
            (&raw const custom_fmt).cast::<WaveFormatEx>(),
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        )
    };

    let hr = unsafe {
        audio_client_initialize(ac, AUDCLNT_SHAREMODE_SHARED, flags, default_period, 0, init_fmt, ptr::null())
    };
    unsafe { CoTaskMemFree(mix_ptr.cast()) };
    if hr < 0 {
        tracing::warn!(
            hr = format_args!("{hr:#x}"),
            mix_rate,
            mix_channels,
            want_rate,
            "audio: WASAPI shared-mode Initialize failed"
        );
        unsafe { com_release(ac) };
        return hr;
    }

    if !params.event_handle.is_null() {
        let hr = unsafe { audio_client_set_event_handle(ac, params.event_handle) };
        if hr < 0 {
            unsafe { com_release(ac) };
            return hr;
        }
    }

    let mut buffer_frames = 0u32;
    let hr = unsafe { audio_client_get_buffer_size(ac, &mut buffer_frames) };
    if hr < 0 || buffer_frames == 0 {
        unsafe { com_release(ac) };
        return if hr < 0 { hr } else { E_INVALIDARG };
    }

    let mut rc: *mut c_void = ptr::null_mut();
    let hr = unsafe { audio_client_get_service(ac, &IID_IAUDIO_RENDER_CLIENT, &mut rc) };
    if hr < 0 || rc.is_null() {
        unsafe { com_release(ac) };
        return hr;
    }

    // Match the 10 ms spatial-audio quantum (~480 frames at 48 kHz), bounded by
    // the device buffer and the title's 1024-frame ring quantum.
    let period_frames = (((u64::from(want_rate) * default_period as u64) / 10_000_000).clamp(256, 1024) as u32)
        .min(buffer_frames);

    let mut channels = Vec::new();
    for bit in 1..20u32 {
        let obj_bit = 1u32 << bit;
        if params.static_object_type_mask & obj_bit != 0 {
            channels.push(ChannelBuf {
                obj_type: obj_bit,
                volume: 1.0,
                samples: vec![0.0f32; period_frames as usize].into_boxed_slice(),
            });
        }
    }

    tracing::info!(
        sample_rate = want_rate,
        mix_rate,
        channels = mix_channels,
        channel_mask = format_args!("{mix_mask:#x}"),
        static_mask = format_args!("{:#x}", params.static_object_type_mask),
        buffer_frames,
        period_frames,
        "audio: WASAPI shared-mode stream opened (routing through Windows Audio Engine & active APOs)"
    );

    let shared = Arc::new(StreamShared {
        inner: Mutex::new(StreamState {
            audio_client: ac,
            render_client: rc,
            out_channels: usize::from(mix_channels),
            out_mask: mix_mask,
            buffer_frames,
            period_frames,
            current_frames: 0,
            channels,
        }),
    });

    let stream = Box::new(SpatialStreamObj {
        vtbl: &SPATIAL_STREAM_VTBL,
        refs: AtomicU32::new(1),
        shared,
    });
    unsafe { *stream_out = Box::into_raw(stream).cast() };
    S_OK
}

unsafe fn query_device_mix_info(real_device: *mut c_void) -> Option<(u32, u16, u32, i64)> {
    let mut ac: *mut c_void = ptr::null_mut();
    let hr = unsafe { mmdevice_activate(real_device, &IID_IAUDIO_CLIENT, CLSCTX_ALL, ptr::null_mut(), &mut ac) };
    if hr < 0 || ac.is_null() {
        return None;
    }
    let mut mix_ptr: *mut WaveFormatEx = ptr::null_mut();
    let hr = unsafe { audio_client_get_mix_format(ac, &mut mix_ptr) };
    let mut default_period = 100_000i64;
    let mut min_period = 0i64;
    let _ = unsafe { audio_client_get_device_period(ac, &mut default_period, &mut min_period) };
    let result = if hr >= 0 && !mix_ptr.is_null() {
        let mix = unsafe { mix_ptr.read_unaligned() };
        let ch = mix.nChannels.max(1);
        let rate = mix.nSamplesPerSec.max(8_000);
        let mask = if mix.wFormatTag == WAVE_FORMAT_EXTENSIBLE && mix.cbSize >= 22 {
            unsafe { mix_ptr.cast::<WaveFormatExtensible>().read_unaligned() }.dwChannelMask
        } else if ch == 2 {
            SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT
        } else {
            0
        };
        unsafe { CoTaskMemFree(mix_ptr.cast()) };
        Some((rate, ch, mask, default_period.max(100_000)))
    } else {
        None
    };
    unsafe { com_release(ac) };
    result
}

// --- 4. IMMDevice wrapper (intercepts Activate(IID_ISpatialAudioClient)) ---

#[repr(C)]
struct DeviceVtbl {
    query_interface: unsafe extern "system" fn(*mut DeviceObj, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut DeviceObj) -> u32,
    release: unsafe extern "system" fn(*mut DeviceObj) -> u32,
    activate: unsafe extern "system" fn(*mut DeviceObj, *const GUID, u32, *mut c_void, *mut *mut c_void) -> HRESULT,
    open_property_store: unsafe extern "system" fn(*mut DeviceObj, u32, *mut *mut c_void) -> HRESULT,
    get_id: unsafe extern "system" fn(*mut DeviceObj, *mut *mut u16) -> HRESULT,
    get_state: unsafe extern "system" fn(*mut DeviceObj, *mut u32) -> HRESULT,
}

#[repr(C)]
struct DeviceObj {
    vtbl: &'static DeviceVtbl,
    refs: AtomicU32,
    real: *mut c_void,
}

static DEVICE_VTBL: DeviceVtbl = DeviceVtbl {
    query_interface: dev_qi,
    add_ref: dev_add_ref,
    release: dev_release,
    activate: dev_activate,
    open_property_store: dev_open_property_store,
    get_id: dev_get_id,
    get_state: dev_get_state,
};

unsafe extern "system" fn dev_qi(this: *mut DeviceObj, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    if !riid.is_null() && matches!(unsafe { *riid }, IID_IUNKNOWN | IID_IMM_DEVICE) {
        unsafe {
            dev_add_ref(this);
            *ppv = this.cast();
        }
        S_OK
    } else {
        unsafe { com_query_interface((*this).real, riid, ppv) }
    }
}

unsafe extern "system" fn dev_add_ref(this: *mut DeviceObj) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn dev_release(this: *mut DeviceObj) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let obj = unsafe { Box::from_raw(this) };
        unsafe { com_release(obj.real) };
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn dev_activate(
    this: *mut DeviceObj,
    iid: *const GUID,
    cls_ctx: u32,
    params: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    if !iid.is_null() && !out.is_null() && unsafe { *iid } == IID_ISPATIAL_AUDIO_CLIENT {
        let real = unsafe { (*this).real };
        if let Some((mix_rate, mix_channels, mix_mask, default_period_hns)) = unsafe { query_device_mix_info(real) } {
            unsafe { com_add_ref(real) };
            let client = Box::new(SpatialClientObj {
                vtbl: &SPATIAL_CLIENT_VTBL,
                refs: AtomicU32::new(1),
                real_device: real,
                mix_rate,
                mix_channels,
                mix_mask,
                default_period_hns,
            });
            unsafe { *out = Box::into_raw(client).cast() };
            return S_OK;
        }
    }
    unsafe { mmdevice_activate((*this).real, iid, cls_ctx, params, out) }
}

unsafe extern "system" fn dev_open_property_store(
    this: *mut DeviceObj,
    stgm_access: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(4)) };
    unsafe { f(real, stgm_access, out) }
}

unsafe extern "system" fn dev_get_id(this: *mut DeviceObj, out: *mut *mut u16) -> HRESULT {
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(5)) };
    unsafe { f(real, out) }
}

unsafe extern "system" fn dev_get_state(this: *mut DeviceObj, out: *mut u32) -> HRESULT {
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT = unsafe { std::mem::transmute(*vtbl.add(6)) };
    unsafe { f(real, out) }
}

fn wrap_device(real: *mut c_void) -> *mut c_void {
    let dev = Box::new(DeviceObj {
        vtbl: &DEVICE_VTBL,
        refs: AtomicU32::new(1),
        real,
    });
    Box::into_raw(dev).cast()
}

// --- 5. IMMDeviceEnumerator wrapper ---

#[repr(C)]
struct EnumeratorVtbl {
    query_interface: unsafe extern "system" fn(*mut EnumeratorObj, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut EnumeratorObj) -> u32,
    release: unsafe extern "system" fn(*mut EnumeratorObj) -> u32,
    enum_audio_endpoints: unsafe extern "system" fn(*mut EnumeratorObj, u32, u32, *mut *mut c_void) -> HRESULT,
    get_default_audio_endpoint: unsafe extern "system" fn(*mut EnumeratorObj, u32, u32, *mut *mut c_void) -> HRESULT,
    get_device: unsafe extern "system" fn(*mut EnumeratorObj, *const u16, *mut *mut c_void) -> HRESULT,
    register_callback: unsafe extern "system" fn(*mut EnumeratorObj, *mut c_void) -> HRESULT,
    unregister_callback: unsafe extern "system" fn(*mut EnumeratorObj, *mut c_void) -> HRESULT,
}

#[repr(C)]
struct EnumeratorObj {
    vtbl: &'static EnumeratorVtbl,
    refs: AtomicU32,
    real: *mut c_void,
}

static ENUMERATOR_VTBL: EnumeratorVtbl = EnumeratorVtbl {
    query_interface: enum_qi,
    add_ref: enum_add_ref,
    release: enum_release,
    enum_audio_endpoints: enum_audio_endpoints,
    get_default_audio_endpoint: enum_get_default_endpoint,
    get_device: enum_get_device,
    register_callback: enum_register_cb,
    unregister_callback: enum_unregister_cb,
};

unsafe extern "system" fn enum_qi(this: *mut EnumeratorObj, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    if !riid.is_null() && matches!(unsafe { *riid }, IID_IUNKNOWN | IID_IMM_DEVICE_ENUMERATOR) {
        unsafe {
            enum_add_ref(this);
            *ppv = this.cast();
        }
        S_OK
    } else {
        unsafe { com_query_interface((*this).real, riid, ppv) }
    }
}

unsafe extern "system" fn enum_add_ref(this: *mut EnumeratorObj) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn enum_release(this: *mut EnumeratorObj) -> u32 {
    let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        let obj = unsafe { Box::from_raw(this) };
        unsafe { com_release(obj.real) };
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn enum_audio_endpoints(
    this: *mut EnumeratorObj,
    data_flow: u32,
    state_mask: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(3)) };
    unsafe { f(real, data_flow, state_mask, out) }
}

unsafe extern "system" fn enum_get_default_endpoint(
    this: *mut EnumeratorObj,
    data_flow: u32,
    role: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(4)) };
    let mut raw_dev: *mut c_void = ptr::null_mut();
    let hr = unsafe { f(real, data_flow, role, &mut raw_dev) };
    if hr >= 0 && !raw_dev.is_null() {
        // Wrap render endpoints (eRender = 0) so `Activate(IID_ISpatialAudioClient)`
        // routes through shared-mode WASAPI.
        unsafe { *out = if data_flow == 0 { wrap_device(raw_dev) } else { raw_dev } };
    } else {
        unsafe { *out = raw_dev };
    }
    hr
}

unsafe extern "system" fn enum_get_device(
    this: *mut EnumeratorObj,
    id: *const u16,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(5)) };
    let mut raw_dev: *mut c_void = ptr::null_mut();
    let hr = unsafe { f(real, id, &mut raw_dev) };
    if hr >= 0 && !raw_dev.is_null() {
        unsafe { *out = wrap_device(raw_dev) };
    } else {
        unsafe { *out = raw_dev };
    }
    hr
}

unsafe extern "system" fn enum_register_cb(this: *mut EnumeratorObj, client: *mut c_void) -> HRESULT {
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(6)) };
    unsafe { f(real, client) }
}

unsafe extern "system" fn enum_unregister_cb(this: *mut EnumeratorObj, client: *mut c_void) -> HRESULT {
    let real = unsafe { (*this).real };
    let vtbl = unsafe { *(real as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(*vtbl.add(7)) };
    unsafe { f(real, client) }
}

// --- 6. Exported CoCreateInstance intercept ---

type CoCreateInstanceFn =
    unsafe extern "system" fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT;

fn host_co_create_instance() -> Option<CoCreateInstanceFn> {
    static REAL: OnceLock<Option<CoCreateInstanceFn>> = OnceLock::new();
    *REAL.get_or_init(|| {
        crate::host::function("ole32.dll", "CoCreateInstance")
            .or_else(|| crate::host::function("combase.dll", "CoCreateInstance"))
            // SAFETY: System32 CoCreateInstance has this exact signature.
            .map(|addr| unsafe { std::mem::transmute::<usize, CoCreateInstanceFn>(addr) })
    })
}

pub extern "system" fn CoCreateInstance(
    rclsid: *const GUID,
    punk_outer: *mut c_void,
    cls_ctx: u32,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let Some(real) = host_co_create_instance() else {
        return E_NOINTERFACE;
    };
    let hr = unsafe { real(rclsid, punk_outer, cls_ctx, riid, ppv) };
    if hr >= 0
        && !rclsid.is_null()
        && !riid.is_null()
        && !ppv.is_null()
        && unsafe { *rclsid } == CLSID_MM_DEVICE_ENUMERATOR
        && unsafe { *riid } == IID_IMM_DEVICE_ENUMERATOR
        && !unsafe { *ppv }.is_null()
        && wasapi_bridge_enabled()
    {
        let real_enum = unsafe { *ppv };
        let wrapper = Box::new(EnumeratorObj {
            vtbl: &ENUMERATOR_VTBL,
            refs: AtomicU32::new(1),
            real: real_enum,
        });
        unsafe { *ppv = Box::into_raw(wrapper).cast() };
    }
    hr
}

pub fn module() -> HleModule {
    let exports = if wasapi_bridge_enabled() {
        vec![hle_export!(CoCreateInstance)]
    } else {
        Vec::new()
    };
    HleModule {
        name: "wasapi",
        dlls: &["api-ms-win-core-com-*", "ole32.dll", "combase.dll"],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows_sys::Win32::System::Threading::CreateEventW;

    #[test]
    fn wasapi_bridge_defaults_on_and_honors_disable() {
        assert!(parse_wasapi_bridge(None));
        assert!(parse_wasapi_bridge(Some("1")));
        assert!(parse_wasapi_bridge(Some("on")));
        assert!(!parse_wasapi_bridge(Some("0")));
        assert!(!parse_wasapi_bridge(Some("off")));
        assert!(!parse_wasapi_bridge(Some("false")));
    }

    #[test]
    fn speaker_mask_maps_stereo_51_and_71() {
        assert_eq!(
            speaker_mask_to_spatial_mask(SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT, 2),
            AUDIO_OBJ_FRONT_LEFT | AUDIO_OBJ_FRONT_RIGHT
        );
        let mask_51 = SPEAKER_FRONT_LEFT
            | SPEAKER_FRONT_RIGHT
            | SPEAKER_FRONT_CENTER
            | SPEAKER_LOW_FREQUENCY
            | SPEAKER_BACK_LEFT
            | SPEAKER_BACK_RIGHT;
        let sp_51 = speaker_mask_to_spatial_mask(mask_51, 6);
        assert_eq!(sp_51.count_ones(), 6);
        assert_ne!(sp_51 & AUDIO_OBJ_FRONT_CENTER, 0);
        assert_ne!(sp_51 & AUDIO_OBJ_LOW_FREQUENCY, 0);
    }

    #[test]
    fn downmix_51_planar_into_stereo_interleaved() {
        let fl = [1.0f32, 0.0];
        let fr = [0.0f32, 1.0];
        let fc = [1.0f32, 1.0];
        let lfe = [0.5f32, 0.0];
        let src: [(u32, f32, &[f32]); 4] = [
            (AUDIO_OBJ_FRONT_LEFT, 1.0, &fl),
            (AUDIO_OBJ_FRONT_RIGHT, 1.0, &fr),
            (AUDIO_OBJ_FRONT_CENTER, 1.0, &fc),
            (AUDIO_OBJ_LOW_FREQUENCY, 1.0, &lfe),
        ];
        let mut dst = [0.0f32; 4];
        mix_planar_to_interleaved(&src, 2, 2, SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT, &mut dst);
        let c = std::f32::consts::FRAC_1_SQRT_2;
        assert!((dst[0] - (1.0 + c + 0.25)).abs() < 1e-5);
        assert!((dst[1] - (0.0 + c + 0.25)).abs() < 1e-5);
        assert!((dst[2] - (0.0 + c)).abs() < 1e-5);
        assert!((dst[3] - (1.0 + c)).abs() < 1e-5);
    }

    #[test]
    fn live_wasapi_spatial_bridge_opens_and_pumps_default_endpoint() {
        // SAFETY: exercises the full COM wrapper chain against the host's live
        // default playback endpoint (e.g. Realtek + Dolby DS1 APO) and releases cleanly.
        unsafe {
            let _ = CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32);
            let mut enumerator: *mut c_void = ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enumerator,
            );
            assert!(hr >= 0 && !enumerator.is_null(), "CoCreateInstance failed: {hr:#x}");

            // IMMDeviceEnumerator::GetDefaultAudioEndpoint(eRender=0, eConsole=0)
            let vtbl = *(enumerator as *const *const usize);
            let get_def: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(*vtbl.add(4));
            let mut dev: *mut c_void = ptr::null_mut();
            let hr = get_def(enumerator, 0, 0, &mut dev);
            if hr < 0 || dev.is_null() {
                // Headless CI machine without an audio device.
                com_release(enumerator);
                return;
            }

            // IMMDevice::Activate(IID_ISpatialAudioClient) -> our WASAPI bridge
            let mut spatial: *mut c_void = ptr::null_mut();
            let hr = mmdevice_activate(dev, &IID_ISPATIAL_AUDIO_CLIENT, CLSCTX_ALL, ptr::null_mut(), &mut spatial);
            assert!(hr >= 0 && !spatial.is_null(), "Activate(ISpatialAudioClient) failed: {hr:#x}");

            // GetSupportedAudioObjectFormatEnumerator -> format 0
            let sc_vtbl = *(spatial as *const *const usize);
            let get_fmts: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(*sc_vtbl.add(6));
            let mut fmt_enum: *mut c_void = ptr::null_mut();
            assert_eq!(get_fmts(spatial, &mut fmt_enum), S_OK);
            let fe_vtbl = *(fmt_enum as *const *const usize);
            let get_fmt: unsafe extern "system" fn(*mut c_void, u32, *mut *mut WaveFormatEx) -> HRESULT =
                std::mem::transmute(*fe_vtbl.add(4));
            let mut fmt: *mut WaveFormatEx = ptr::null_mut();
            assert_eq!(get_fmt(fmt_enum, 0, &mut fmt), S_OK);
            assert!(!fmt.is_null());

            // ActivateSpatialAudioStream with stereo static bed & auto-reset event
            let event = CreateEventW(ptr::null(), 0, 0, ptr::null());
            assert!(!event.is_null());
            let act_params = SpatialActivationParams {
                object_format: fmt,
                static_object_type_mask: AUDIO_OBJ_FRONT_LEFT | AUDIO_OBJ_FRONT_RIGHT,
                min_dynamic_object_count: 0,
                max_dynamic_object_count: 0,
                category: 6,
                event_handle: event,
                notify_object: ptr::null_mut(),
            };
            let pv = PropVariantBlob {
                vt: VT_BLOB,
                reserved: [0; 3],
                cb_size: std::mem::size_of::<SpatialActivationParams>() as u32,
                _pad: 0,
                p_blob_data: (&raw const act_params).cast(),
            };
            let act_stream: unsafe extern "system" fn(
                *mut c_void,
                *const PropVariantBlob,
                *const GUID,
                *mut *mut c_void,
            ) -> HRESULT = std::mem::transmute(*sc_vtbl.add(10));
            let mut stream: *mut c_void = ptr::null_mut();
            let hr = act_stream(spatial, &pv, &IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM, &mut stream);
            assert!(hr >= 0 && !stream.is_null(), "ActivateSpatialAudioStream failed: {hr:#x}");

            // BeginUpdating -> ActivateSpatialAudioObject(FL/FR) -> GetBuffer -> EndUpdating
            let st_vtbl = *(stream as *const *const usize);
            let begin: unsafe extern "system" fn(*mut c_void, *mut u32, *mut u32) -> HRESULT =
                std::mem::transmute(*st_vtbl.add(8));
            let end: unsafe extern "system" fn(*mut c_void) -> HRESULT = std::mem::transmute(*st_vtbl.add(9));
            let act_obj: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(*st_vtbl.add(10));

            let mut dyn_cnt = 99u32;
            let mut frames = 0u32;
            assert_eq!(begin(stream, &mut dyn_cnt, &mut frames), S_OK);
            assert_eq!(dyn_cnt, 0);
            assert!(frames > 0 && frames <= 1024, "unexpected frames: {frames}");

            let mut obj_l: *mut c_void = ptr::null_mut();
            assert_eq!(act_obj(stream, AUDIO_OBJ_FRONT_LEFT, &mut obj_l), S_OK);
            let ob_vtbl = *(obj_l as *const *const usize);
            let get_buf: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32) -> HRESULT =
                std::mem::transmute(*ob_vtbl.add(3));
            let mut ptr_l: *mut u8 = ptr::null_mut();
            let mut bytes_l = 0u32;
            assert_eq!(get_buf(obj_l, &mut ptr_l, &mut bytes_l), S_OK);
            assert!(!ptr_l.is_null());
            assert_eq!(bytes_l, frames * 4);
            assert_eq!(end(stream), S_OK);

            com_release(obj_l);
            com_release(stream);
            CloseHandle(event);
            com_release(fmt_enum);
            com_release(spatial);
            com_release(dev);
            com_release(enumerator);
        }
    }
}
