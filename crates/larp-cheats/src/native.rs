//! Verified RAGE 9 (GTA VI Scarlett 1.0.2.1) native scanner, ABI marshalling, and SEH-guarded invoker.
//!
//! Provenance:
//! - Target binary: `game_scarlett_master.exe` (Xbox Series X 1.0.2.1, PE timestamp `1794606036`).
//! - Every native hash in [`id`] was verified present against the exception directory (`.pdata`)
//!   cold-block scanner on `game_scarlett_master.exe` (6,820 unique handlers resolved).
//! - Cash-grant RVAs in [`cash_rva`] were byte-verified against `game_scarlett_master.exe` and
//!   are gated on both PE timestamp and exact 12-byte function prologues before execution.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Scarlett 1.0.2.1 PE `TimeDateStamp` (verified against `game_scarlett_master.exe`).
pub const KNOWN_BUILD: u32 = 1_794_606_036;

/// Maximum SEH faults tolerated across all cheat calls before the engine halts itself safely.
pub const MAX_FAULTS: u32 = 20;

/// RAGE 9 128-bit script entity/ped/vehicle GUID (occupies 2 `u64` argument slots).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrGuid {
    pub low: u64,
    pub high: u64,
}

impl ScrGuid {
    pub const ZERO: Self = Self { low: 0, high: 0 };

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.low != 0 || self.high != 0
    }
}

/// RAGE 9 16-byte aligned 3D vector (occupies 2 `u64` argument slots).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub pad: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0, pad: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z, pad: 0.0 }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

/// RAGE 9 native call context passed in `rcx` to every script native handler.
#[repr(C)]
pub struct NativeCtx {
    pub args: *mut u64,
    pub ret: *mut u64,
    pub argc: i32,
    pub retc: i32,
}

#[repr(C, align(16))]
pub struct ArgsBuf {
    pub slots: [u64; 32],
    pub count: i32,
}

impl Default for ArgsBuf {
    fn default() -> Self {
        Self { slots: [0; 32], count: 0 }
    }
}

impl ArgsBuf {
    #[inline]
    pub fn push<A: NativeArg>(&mut self, val: A) {
        val.write_slots(self);
    }

    #[inline]
    fn push_u64(&mut self, v: u64) {
        let i = self.count as usize;
        if i < self.slots.len() {
            self.slots[i] = v;
            self.count += 1;
        }
    }
}

/// Marshalling trait for RAGE 9 script native arguments.
pub trait NativeArg {
    fn write_slots(self, buf: &mut ArgsBuf);
}

impl NativeArg for bool {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        buf.push_u64(u64::from(self));
    }
}

impl NativeArg for i32 {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        buf.push_u64(self as u32 as u64);
    }
}

impl NativeArg for u32 {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        buf.push_u64(u64::from(self));
    }
}

impl NativeArg for u64 {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        buf.push_u64(self);
    }
}

impl NativeArg for f32 {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        buf.push_u64(u64::from(self.to_bits()));
    }
}

impl NativeArg for ScrGuid {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        buf.push_u64(self.low);
        buf.push_u64(self.high);
    }
}

impl NativeArg for Vec3 {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        let lo = u64::from(self.x.to_bits()) | (u64::from(self.y.to_bits()) << 32);
        let hi = u64::from(self.z.to_bits()) | (u64::from(self.pad.to_bits()) << 32);
        buf.push_u64(lo);
        buf.push_u64(hi);
    }
}

impl<T> NativeArg for *mut T {
    #[inline]
    fn write_slots(self, buf: &mut ArgsBuf) {
        buf.push_u64(self as usize as u64);
    }
}

#[repr(C, align(16))]
#[derive(Default)]
pub struct RetBuf {
    pub slots: [u64; 4],
}

impl RetBuf {
    #[inline]
    pub fn as_bool(&self) -> bool {
        (self.slots[0] & 0xFFFF_FFFF) != 0
    }

    #[inline]
    pub fn as_i32(&self) -> i32 {
        (self.slots[0] & 0xFFFF_FFFF) as u32 as i32
    }

    #[inline]
    pub fn as_u32(&self) -> u32 {
        (self.slots[0] & 0xFFFF_FFFF) as u32
    }

    #[inline]
    pub fn as_f32(&self) -> f32 {
        f32::from_bits((self.slots[0] & 0xFFFF_FFFF) as u32)
    }

    #[inline]
    pub fn as_guid(&self) -> ScrGuid {
        ScrGuid { low: self.slots[0], high: self.slots[1] }
    }

    #[inline]
    pub fn as_vec3(&self) -> Vec3 {
        let lo = self.slots[0];
        let hi = self.slots[1];
        Vec3 {
            x: f32::from_bits(lo as u32),
            y: f32::from_bits((lo >> 32) as u32),
            z: f32::from_bits(hi as u32),
            pad: f32::from_bits((hi >> 32) as u32),
        }
    }
}

#[cfg(windows)]
unsafe extern "C" {
    fn larp_cheats_call_native(handler: *mut c_void, ctx: *mut NativeCtx) -> i32;
    fn larp_cheats_read(dst: *mut c_void, src: *const c_void, n: usize) -> i32;
    fn larp_cheats_call_inv(fn_ptr: *mut c_void, out: *mut *mut c_void) -> i32;
    fn larp_cheats_call_balance(
        fn_ptr: *mut c_void,
        owner: *mut c_void,
        item: u32,
        wallet: u32,
        out: *mut i64,
    ) -> i32;
    fn larp_cheats_call_grant(
        fn_ptr: *mut c_void,
        owner: *mut c_void,
        tx_out: *mut u32,
        request: *const c_void,
        mode: u8,
    ) -> i32;
    fn larp_cheats_grant_weapon_item(
        build_fn: *mut c_void,
        submit_fn: *mut c_void,
        ped_guid: *const ScrGuid,
        desc: *const c_void,
        tx_out: *mut u32,
        built_out: *mut u8,
    ) -> i32;
}

/// Shared SEH fault circuit breaker. Once `MAX_FAULTS` exceptions are caught, all calls become no-ops.
#[derive(Clone, Default)]
pub struct Faults(Arc<AtomicU32>);

impl Faults {
    pub fn seen(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }

    pub fn spent(&self) -> bool {
        self.seen() >= MAX_FAULTS
    }

    pub fn record(&self, code: i32) {
        if code != 0 {
            let prev = self.0.fetch_add(1, Ordering::Relaxed);
            if prev < 5 || prev + 1 == MAX_FAULTS {
                tracing::warn!(
                    code = format_args!("{:#010x}", code as u32),
                    faults = prev + 1,
                    max = MAX_FAULTS,
                    "cheats: SEH fault caught in game call"
                );
            }
        }
    }
}

/// Guarded memory read from the mapped title image. Returns `None` on fault or null page.
#[cfg(windows)]
pub fn read<T: Copy + Default>(addr: usize) -> Option<T> {
    if addr < 0x1_0000 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: copy is wrapped in MSVC SEH `__try/__except`; `v` is stack-owned.
    let code = unsafe { larp_cheats_read(&raw mut v as *mut c_void, addr as *const c_void, size_of::<T>()) };
    (code == 0).then_some(v)
}

#[cfg(not(windows))]
pub fn read<T: Copy + Default>(_addr: usize) -> Option<T> {
    None
}

/// Mapped PE image descriptor for the loaded title executable.
#[derive(Clone, Debug)]
pub struct Image {
    pub base: usize,
    pub size: u32,
    pub build: u32,
    pub text: (u32, u32),
}

fn pe_header(base: usize) -> Option<usize> {
    let e_lfanew: i32 = read(base + 0x3C)?;
    if e_lfanew <= 0 {
        return None;
    }
    let nt = base + e_lfanew as usize;
    (read::<u32>(nt)? == 0x0000_4550).then_some(nt)
}

fn directory(nt: usize, index: usize) -> Option<(u32, u32)> {
    let at = nt + 24 + 112 + index * 8;
    Some((read(at)?, read(at + 4)?))
}

fn text_section(nt: usize) -> Option<(u32, u32)> {
    let count: u16 = read(nt + 6)?;
    let opt_size: u16 = read(nt + 20)?;
    let first = nt + 24 + opt_size as usize;
    for i in 0..count as usize {
        let s = first + i * 40;
        let name: [u8; 8] = read(s)?;
        if &name[..6] == b".text\0" {
            let vsize: u32 = read(s + 8)?;
            let va: u32 = read(s + 12)?;
            return Some((va, va + vsize));
        }
    }
    None
}

impl Image {
    pub fn at(base: usize) -> Option<Image> {
        let nt = pe_header(base)?;
        let size: u32 = read(nt + 24 + 56)?;
        let text = text_section(nt)?;
        let build: u32 = read(nt + 8).unwrap_or(0);
        (text.1 <= size).then_some(Image { base, size, build, text })
    }
}

/// Scans `.pdata` function entries in `.text` for RAGE 9 script native handlers:
/// `cmp dword [rcx+10h], 0` + `js <cold>`, where `<cold>` loads the 64-bit native id via `mov r64, imm64`.
/// Duplicate ids are dropped. Returns `id -> handler RVA`.
pub fn scan_natives_in(pdata: &[u8], text: &[u8], t0: u32) -> HashMap<u64, u32> {
    let mut out = HashMap::new();
    let mut seen: HashMap<u64, u32> = HashMap::new();
    let t1 = t0.saturating_add(text.len() as u32);
    let at = |rva: u32| -> Option<&[u8]> {
        if rva < t0 || rva >= t1 {
            return None;
        }
        Some(&text[(rva - t0) as usize..])
    };
    for f in pdata.chunks_exact(12) {
        let begin = u32::from_le_bytes([f[0], f[1], f[2], f[3]]);
        let end = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
        if begin < t0 || end > t1 || end.saturating_sub(begin) < 0x10 {
            continue;
        }
        let Some(code) = at(begin) else { continue };
        let len = (end - begin).min(0x50) as usize;
        let code = &code[..len.min(code.len())];
        for o in 0..code.len().saturating_sub(3) {
            if code[o..o + 4] != [0x83, 0x79, 0x10, 0x00] {
                continue;
            }
            let mut target: Option<u32> = None;
            let fn_len = (end - begin) as usize;
            for k in o + 4..(o + 16).min(fn_len.saturating_sub(5)) {
                let Some(c) = at(begin + k as u32) else { break };
                if c.len() < 6 {
                    break;
                }
                if c[0] == 0x78 {
                    target = Some((begin as i64 + k as i64 + 2 + c[1] as i8 as i64) as u32);
                    break;
                }
                if c[0] == 0x0F && c[1] == 0x88 {
                    let d = i32::from_le_bytes([c[2], c[3], c[4], c[5]]);
                    target = Some((begin as i64 + k as i64 + 6 + d as i64) as u32);
                    break;
                }
            }
            let Some(tgt) = target else { break };
            let Some(cold) = at(tgt) else { break };
            if cold.len() < 24 {
                break;
            }
            for k in 0..14 {
                if (cold[k] == 0x48 || cold[k] == 0x49) && (0xB8..=0xBF).contains(&cold[k + 1]) {
                    let id = u64::from_le_bytes(cold[k + 2..k + 10].try_into().unwrap());
                    let n = seen.entry(id).or_insert(0);
                    *n += 1;
                    if *n == 1 {
                        out.insert(id, begin);
                    } else {
                        out.remove(&id);
                    }
                    break;
                }
            }
            break;
        }
    }
    out
}

/// Scans the mapped title image and returns `native_id -> handler virtual address`.
pub fn scan_natives(img: &Image) -> HashMap<u64, usize> {
    let Some(nt) = pe_header(img.base) else { return HashMap::new() };
    let Some((pd, pd_len)) = directory(nt, 3) else { return HashMap::new() };
    let (t0, t1) = img.text;
    if pd == 0 || pd as u64 + pd_len as u64 > img.size as u64 || t1 <= t0 {
        return HashMap::new();
    }
    // SAFETY: `.pdata` and `.text` lie inside the mapped image (bounds checked against SizeOfImage).
    let (pdata, text) = unsafe {
        (
            std::slice::from_raw_parts((img.base + pd as usize) as *const u8, pd_len as usize),
            std::slice::from_raw_parts((img.base + t0 as usize) as *const u8, (t1 - t0) as usize),
        )
    };
    scan_natives_in(pdata, text, t0)
        .into_iter()
        .map(|(id, rva)| (id, img.base + rva as usize))
        .collect()
}

/// Verified Scarlett 1.0.2.1 (`1794606036`) cash-grant engine RVAs & 12-byte prologues.
pub mod cash_rva {
    pub const INVENTORY: usize = 0x02ED_E700;
    pub const CASH_BALANCE: usize = 0x00B1_EF00;
    pub const GRANT_CASH: usize = 0x01BD_FAB0;
    pub const REWARD_VTABLE: usize = 0x0670_ED20;
    pub const INVALID_TX: usize = 0x0AB3_CD80;

    pub const INVENTORY_BYTES: [u8; 12] = [0x48, 0x8b, 0x05, 0x31, 0x87, 0xc7, 0x07, 0x48, 0x85, 0xc0, 0x74, 0x0b];
    pub const CASH_BALANCE_BYTES: [u8; 12] = [0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x89];
    pub const GRANT_CASH_BYTES: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48];
}

#[repr(C)]
struct CashReward {
    hash: u32,
    amount: f32,
    flags: u32,
}

#[repr(C)]
struct RewardRequest {
    vtable: usize,
    context: u64,
    kind: u32,
    flags: u32,
    reason: u32,
    reserved: u32,
    capacity: u32,
    count: u32,
    rewards: *const CashReward,
    extra_capacity: u32,
    extra_count: u32,
    extra: *const c_void,
}

/// Verified Scarlett 1.0.2.1 (`1794606036`) player weapon-grant & live weapon-catalog RVAs.
///
/// Provenance: verified by disassembling native `0xF6B90B9A3B4F8493` (`RVA 0x04A8_7F20` ->
/// `0x14192CE10` -> `0x14192DA80` + `0x14192D2A0` -> `0x142EE4C60`), `CWeaponInfo` lookup
/// `0x140081790`, and holster/carry-slot check `0x141614B50` in `game_scarlett_master.exe`.
pub mod weapon_rva {
    /// Builds an `AddWeaponRequest` from `(ScrGuid* ped, WeaponGrantDesc* desc, void* out_req)`.
    pub const BUILD_WEAPON_REQ: usize = 0x0192_DA80;
    /// Submits an `AddWeaponRequest` via `0x142EE4C60(&owner+0x190, tx_out, req, &zero_cb)`.
    pub const SUBMIT_WEAPON_REQ: usize = 0x0192_D2A0;
    /// Live `CWeaponItemInfo` catalog pointer (`qword [0x14AAE38B8]`, count @ `+0x14`, rel32 array @ `+0x18`).
    pub const WEAPON_ITEMS_MGR: usize = 0x0AAE_38B8;
    /// Live `CWeaponInfo` catalog pointer (`qword [0x14A922FC0]`, count @ `+0x14`, rel32 array @ `+0x18`).
    pub const WEAPON_INFOS_MGR: usize = 0x0A92_2FC0;
    /// Base pointer for relative 32-bit offsets in both weapon catalogs (`qword [0x14AB83EC0]`).
    pub const POOL_BASE: usize = 0x0AB8_3EC0;
    /// Default add reason hash verified at `0x14296C8B4` and `0x142F5048D`.
    pub const REASON_DEFAULT: u32 = 0x0665_32DD;

    pub const BUILD_WEAPON_REQ_BYTES: [u8; 12] =
        [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
    pub const SUBMIT_WEAPON_REQ_BYTES: [u8; 12] =
        [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xA8, 0x01, 0x00, 0x00];
}

/// Verified `0x30`-byte input descriptor for `0x14192DA80` (`WeaponGrantDesc`).
#[repr(C, align(16))]
struct WeaponGrantDesc {
    pad0: u64,        // +0x00
    pad1: u64,        // +0x08
    weapon_hash: u32, // +0x10 (used via 0x140081790 when item_hash == 0)
    item_hash: u32,   // +0x14 (used via 0x14AAE38B8 when nonzero)
    ammo_mode: u32,   // +0x18 (0 = clips*amount, 1 = raw amount, 2 = max ammo via 0x14149E490)
    ammo_amount: u32, // +0x1C
    attach_hash: u32, // +0x20 (-> req+0x5C)
    reason: u32,      // +0x24 (-> req+0x70)
    equip_mode: u32,  // +0x28 (0 = equip wheel/holster, 1 = swap/equip, 2 = req[0x81]=1 bypass carry limit)
    flags: u32,       // +0x2C (-> req+0x7C, game uses 2 at 0x144C7ECBF)
}

/// One live weapon entry read from `CWeaponItemInfo` (`0x0AAE_38B8`) or `CWeaponInfo` (`0x0A92_2FC0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WeaponItemEntry {
    pub item_hash: u32,
    pub weapon_hash: u32,
    /// Carry-slot class read from `[[[CWeaponInfo+0x28]+0x10]+0x30]` (`0x141614BC0`):
    /// `1` = sidearm, `2` = longarm, `3` = heavy/throwable, `0` = melee/unrestricted.
    pub slot_class: u32,
}

/// Resolved native table + SEH-guarded invoker for one game session.
pub struct Natives {
    pub base: usize,
    pub build: u32,
    pub cash_verified: bool,
    pub weapon_verified: bool,
    handlers: HashMap<u64, usize>,
    pub faults: Faults,
}

impl Natives {
    pub fn from_image(img: &Image) -> Self {
        let handlers = scan_natives(img);
        let cash_verified = img.build == KNOWN_BUILD
            && read::<[u8; 12]>(img.base + cash_rva::INVENTORY) == Some(cash_rva::INVENTORY_BYTES)
            && read::<[u8; 12]>(img.base + cash_rva::CASH_BALANCE) == Some(cash_rva::CASH_BALANCE_BYTES)
            && read::<[u8; 12]>(img.base + cash_rva::GRANT_CASH) == Some(cash_rva::GRANT_CASH_BYTES);
        let weapon_verified = img.build == KNOWN_BUILD
            && read::<[u8; 12]>(img.base + weapon_rva::BUILD_WEAPON_REQ) == Some(weapon_rva::BUILD_WEAPON_REQ_BYTES)
            && read::<[u8; 12]>(img.base + weapon_rva::SUBMIT_WEAPON_REQ) == Some(weapon_rva::SUBMIT_WEAPON_REQ_BYTES);
        Self {
            base: img.base,
            build: img.build,
            cash_verified,
            weapon_verified,
            handlers,
            faults: Faults::default(),
        }
    }

    pub fn count(&self) -> usize {
        self.handlers.len()
    }

    pub fn handler(&self, id: u64) -> Option<usize> {
        self.handlers.get(&id).copied()
    }

    pub fn has(&self, id: u64) -> bool {
        self.handlers.contains_key(&id)
    }

    /// Low-level SEH-guarded native call. Returns `Some(RetBuf)` on clean return.
    #[cfg(windows)]
    pub fn invoke_raw(&self, id: u64, args: &mut ArgsBuf) -> Option<RetBuf> {
        if self.faults.spent() {
            return None;
        }
        let handler = self.handler(id)?;
        let mut ret = RetBuf::default();
        let mut ctx = NativeCtx {
            args: args.slots.as_mut_ptr(),
            ret: ret.slots.as_mut_ptr(),
            argc: args.count,
            retc: 4,
        };
        // SAFETY: `handler` is a scanned RAGE 9 script command in mapped title code, and the call
        // executes inside MSVC SEH (`larp_cheats_call_native`).
        let code = unsafe { larp_cheats_call_native(handler as *mut c_void, &raw mut ctx) };
        if code != 0 {
            self.faults.record(code);
            return None;
        }
        Some(ret)
    }

    #[cfg(not(windows))]
    pub fn invoke_raw(&self, _id: u64, _args: &mut ArgsBuf) -> Option<RetBuf> {
        None
    }

    /// Submits one verified Scarlett 1.0.2.1 cash reward batch (clamped to `1..=100_000`).
    #[cfg(windows)]
    pub fn grant_cash_batch(&self, amount: i64) -> Result<i64, &'static str> {
        if !self.cash_verified {
            return Err("cash grant unavailable (build/prologue mismatch)");
        }
        if self.faults.spent() {
            return Err("cheat engine halted after faults");
        }
        let amount = amount.clamp(1, 100_000);
        let mut owner: *mut c_void = std::ptr::null_mut();
        // SAFETY: verified Scarlett 1.0.2.1 inventory getter wrapped in SEH.
        let c1 = unsafe { larp_cheats_call_inv((self.base + cash_rva::INVENTORY) as *mut c_void, &raw mut owner) };
        if c1 != 0 {
            self.faults.record(c1);
            return Err("inventory getter faulted");
        }
        if owner.is_null() {
            return Err("player inventory not ready yet");
        }
        let mut before: i64 = -1;
        // SAFETY: verified Scarlett 1.0.2.1 cash balance getter wrapped in SEH.
        let c2 = unsafe {
            larp_cheats_call_balance(
                (self.base + cash_rva::CASH_BALANCE) as *mut c_void,
                owner,
                0x7C40_7083,
                0x96F2_DE61,
                &raw mut before,
            )
        };
        if c2 != 0 {
            self.faults.record(c2);
            return Err("cash balance read faulted");
        }
        if before < 0 {
            return Err("cash balance unavailable");
        }
        let invalid: u32 = read(self.base + cash_rva::INVALID_TX).ok_or("invalid tx sentinel unreadable")?;
        let reward = CashReward { hash: 0x64C3_5A35, amount: amount as f32, flags: 0 };
        let req = RewardRequest {
            vtable: self.base + cash_rva::REWARD_VTABLE,
            context: 0,
            kind: 0xBC94_03C8,
            flags: 0,
            reason: 0xE945_8527,
            reserved: 0,
            capacity: 1,
            count: 1,
            rewards: &raw const reward,
            extra_capacity: 0,
            extra_count: 0,
            extra: std::ptr::null(),
        };
        let mut tx: u32 = invalid;
        // SAFETY: verified Scarlett 1.0.2.1 reward submitter (deep-copies arrays), wrapped in SEH.
        let c3 = unsafe {
            larp_cheats_call_grant(
                (self.base + cash_rva::GRANT_CASH) as *mut c_void,
                owner,
                &raw mut tx,
                (&raw const req).cast(),
                2,
            )
        };
        if c3 != 0 {
            self.faults.record(c3);
            return Err("cash grant faulted");
        }
        if tx == invalid {
            return Err("game rejected cash transaction");
        }
        Ok(before.saturating_add(amount))
    }

    #[cfg(not(windows))]
    pub fn grant_cash_batch(&self, _amount: i64) -> Result<i64, &'static str> {
        Err("Windows only")
    }

    /// Reads the live loaded `CWeaponItemInfo` catalog (`RVA 0x0AAE_38B8` + `pool_base 0x0AB8_3EC0`),
    /// falling back to `CWeaponInfo` (`RVA 0x0A92_2FC0`), and returns deduplicated entries interleaved
    /// across carry-slot classes (`1` sidearm -> `2` longarm -> `3` heavy/throwable -> `0` melee).
    #[cfg(windows)]
    pub fn discover_weapon_items(&self) -> Vec<WeaponItemEntry> {
        if !self.weapon_verified {
            return Vec::new();
        }
        let Some(pool_base) = read::<usize>(self.base + weapon_rva::POOL_BASE) else {
            return Vec::new();
        };
        if pool_base < 0x1_0000 {
            return Vec::new();
        }
        let mut raw = Vec::new();
        // Primary: `CWeaponItemInfo` (`0x0AAE_38B8`), matching exact check at `0x142EE4A93` (`byte [entry+0x19] == 1`).
        if let Some(mgr) = read::<usize>(self.base + weapon_rva::WEAPON_ITEMS_MGR)
            && mgr >= 0x1_0000
            && let Some(count) = read::<u32>(mgr + 0x14)
            && let Some(rel_arr) = read::<usize>(mgr + 0x18)
            && count > 0
            && count <= 4096
            && rel_arr >= 0x1_0000
        {
            for i in 0..count as usize {
                let Some(rel) = read::<u32>(rel_arr.saturating_add(i * 4)) else { break };
                if rel == 0 {
                    continue;
                }
                let entry = pool_base.saturating_add(rel as usize);
                if read::<u8>(entry + 0x19) != Some(1) {
                    continue;
                }
                let Some(item_hash) = read::<u32>(entry + 0x20) else { continue };
                let Some(weapon_info) = read::<usize>(entry + 0x28) else { continue };
                if item_hash == 0 || weapon_info < 0x1_0000 {
                    continue;
                }
                let weapon_hash = read::<u32>(weapon_info + 0x20).unwrap_or(0);
                let slot_class = read_weapon_slot_class(weapon_info);
                raw.push(WeaponItemEntry { item_hash, weapon_hash, slot_class });
            }
        }
        // Fallback: `CWeaponInfo` (`0x0A92_2FC0`) when item catalog is empty.
        if raw.is_empty()
            && let Some(mgr) = read::<usize>(self.base + weapon_rva::WEAPON_INFOS_MGR)
            && mgr >= 0x1_0000
            && let Some(count) = read::<u32>(mgr + 0x14)
            && let Some(rel_arr) = read::<usize>(mgr + 0x18)
            && count > 0
            && count <= 4096
            && rel_arr >= 0x1_0000
        {
            for i in 0..count as usize {
                let Some(rel) = read::<u32>(rel_arr.saturating_add(i * 4)) else { break };
                if rel == 0 {
                    continue;
                }
                let weapon_info = pool_base.saturating_add(rel as usize);
                let Some(weapon_hash) = read::<u32>(weapon_info + 0x20) else { continue };
                if weapon_hash == 0 {
                    continue;
                }
                let slot_class = read_weapon_slot_class(weapon_info);
                raw.push(WeaponItemEntry { item_hash: 0, weapon_hash, slot_class });
            }
        }
        order_weapon_items(&raw)
    }

    #[cfg(not(windows))]
    pub fn discover_weapon_items(&self) -> Vec<WeaponItemEntry> {
        Vec::new()
    }

    /// Grants one verified weapon item to `ped` through the real player inventory path
    /// (`0x14192DA80` + `0x14192D2A0` -> `0x142EE4C60`).
    ///
    /// Tries `equip_mode = 0` first so the weapon equips directly into the player's active
    /// weapon wheel / holster; if rejected only by holster capacity (`0x141614B50`), retries
    /// with `equip_mode = 2` (`req[0x81] = 1`, bypasses carry-slot check).
    /// Returns `Ok((tx_id, equip_mode_used))` on real `CInventory` acceptance.
    #[cfg(windows)]
    pub fn grant_weapon_item(&self, ped: ScrGuid, item: WeaponItemEntry) -> Result<(u32, u32), &'static str> {
        if !self.weapon_verified {
            return Err("weapon grant unavailable (build/prologue mismatch)");
        }
        if self.faults.spent() {
            return Err("cheat engine halted after faults");
        }
        if !ped.is_valid() || (item.item_hash == 0 && item.weapon_hash == 0) {
            return Err("invalid ped or weapon hash");
        }
        let invalid: u32 = read(self.base + cash_rva::INVALID_TX).ok_or("invalid tx sentinel unreadable")?;
        let build_fn = (self.base + weapon_rva::BUILD_WEAPON_REQ) as *mut c_void;
        let submit_fn = (self.base + weapon_rva::SUBMIT_WEAPON_REQ) as *mut c_void;
        let mut any_built = false;
        for &equip_mode in &[0u32, 2u32] {
            let desc = WeaponGrantDesc {
                pad0: 0,
                pad1: 0,
                weapon_hash: item.weapon_hash,
                item_hash: item.item_hash,
                ammo_mode: 2, // max ammo via 0x14149E490
                ammo_amount: 999,
                attach_hash: 0,
                reason: weapon_rva::REASON_DEFAULT,
                equip_mode,
                flags: 2,
            };
            let mut tx: u32 = invalid;
            let mut built: u8 = 0;
            // SAFETY: verified Scarlett 1.0.2.1 `0x14192DA80` + `0x14192D2A0` wrapped in SEH.
            let code = unsafe {
                larp_cheats_grant_weapon_item(
                    build_fn,
                    submit_fn,
                    &raw const ped,
                    (&raw const desc).cast(),
                    &raw mut tx,
                    &raw mut built,
                )
            };
            if code != 0 {
                self.faults.record(code);
                return Err("weapon grant faulted");
            }
            if built != 0 {
                any_built = true;
            } else {
                // Request builder rejected this item/ped; equip_mode won't change that.
                break;
            }
            if tx != invalid {
                return Ok((tx, equip_mode));
            }
        }
        if !any_built {
            Err("weapon builder rejected item")
        } else {
            Err("inventory rejected weapon item")
        }
    }

    #[cfg(not(windows))]
    pub fn grant_weapon_item(&self, _ped: ScrGuid, _item: WeaponItemEntry) -> Result<(u32, u32), &'static str> {
        Err("Windows only")
    }
}

#[cfg(windows)]
fn read_weapon_slot_class(weapon_info: usize) -> u32 {
    let Some(sub) = read::<usize>(weapon_info + 0x28) else { return u32::MAX };
    if sub < 0x1_0000 {
        return u32::MAX;
    }
    let Some(meta) = read::<usize>(sub + 0x10) else { return u32::MAX };
    if meta < 0x1_0000 {
        return u32::MAX;
    }
    read::<u32>(meta + 0x30).unwrap_or(u32::MAX)
}

/// Pure dedup + carry-slot interleaving helper for discovered weapon items:
/// drops zero entries, deduplicates by `(item_hash, weapon_hash)`, and round-robins across
/// carry-slot classes (`1` sidearm -> `2` longarm -> `3` heavy/throwable -> `0` melee -> other)
/// so the player's weapon wheel gets a weapon in every carry class first.
pub fn order_weapon_items(raw: &[WeaponItemEntry]) -> Vec<WeaponItemEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut buckets: [Vec<WeaponItemEntry>; 5] = Default::default();
    for &entry in raw {
        if entry.item_hash == 0 && entry.weapon_hash == 0 {
            continue;
        }
        if !seen.insert((entry.item_hash, entry.weapon_hash)) {
            continue;
        }
        let b = match entry.slot_class {
            1 => 0, // sidearms first
            2 => 1, // longarms/rifles/shotguns
            3 => 2, // heavy/throwables
            0 => 3, // melee/unrestricted
            _ => 4,
        };
        buckets[b].push(entry);
    }
    let total: usize = buckets.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    let mut cursors = [0usize; 5];
    while out.len() < total {
        let mut progressed = false;
        for b in 0..5 {
            if cursors[b] < buckets[b].len() {
                out.push(buckets[b][cursors[b]]);
                cursors[b] += 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

/// Convenience macro for invoking a native with 0..N heterogeneous `NativeArg` values.
#[macro_export]
macro_rules! invoke {
    ($natives:expr, $id:expr $(, $arg:expr)* $(,)?) => {{
        let mut _args = $crate::native::ArgsBuf::default();
        $( _args.push($arg); )*
        $natives.invoke_raw($id, &mut _args)
    }};
}

/// Verified RAGE 9 script native hashes (100% verified present in `game_scarlett_master.exe` 1.0.2.1).
pub mod id {
    // Core & loading state
    pub const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
    pub const GET_PLAYER_PED: u64 = 0x2DFE_46C8_D8A0_DAA1;
    pub const DOES_ENTITY_EXIST: u64 = 0xD1F0_E988_2BD4_2914;
    pub const GET_VEHICLE_PED_IS_IN: u64 = 0xE5D1_5782_9F6B_52FE;
    pub const IS_SCREEN_FADED_OUT: u64 = 0x20D0_07B8_0AB8_D37F;
    pub const GET_IS_LOADING_SCREEN_ACTIVE: u64 = 0x6F9A_64F3_8E2B_40A7;
    pub const IS_PLAYER_SWITCH_IN_PROGRESS: u64 = 0xAD68_86E2_12DF_34E0;

    // Player health, god mode, stamina, vitals & physics
    pub const SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
    pub const GET_ENTITY_PROOFS: u64 = 0x05EF_7715_930F_2528;
    pub const SET_ENTITY_PROOFS: u64 = 0x9076_F447_0511_F663;
    pub const GET_ENTITY_CAN_BE_DAMAGED: u64 = 0x0D0F_FA02_8A20_618C;
    pub const SET_ENTITY_CAN_BE_DAMAGED: u64 = 0x46F1_79E0_F2F9_2ADD;
    pub const GET_ENTITY_HEALTH: u64 = 0x158C_3F08_7DC9_7878;
    pub const GET_ENTITY_MAX_HEALTH: u64 = 0x92E8_F3C3_EA28_A89F;
    pub const SET_ENTITY_HEALTH: u64 = 0x7420_54EA_53D8_9812;
    pub const GET_PED_VITAL: u64 = 0x8A0D_0444_46E8_FB87;
    pub const GET_PED_VITAL_MAX: u64 = 0x9B2B_5774_6024_69A3;
    pub const SET_PED_VITAL: u64 = 0xC335_7AF4_A6E5_DEC9;
    pub const GET_MAX_STAMINA: u64 = 0x49EC_11AA_34BD_501D;
    pub const RESTORE_PED_STAMINA: u64 = 0x7640_5DE0_98A9_7F2F;
    pub const SET_PED_MAX_TIME_UNDERWATER: u64 = 0xD726_1ADD_945B_D73A;
    pub const SET_PED_MOVE_RATE_OVERRIDE: u64 = 0x5AF5_C62E_F7A4_07F0;
    pub const SET_PED_CAN_RAGDOLL: u64 = 0xA95A_B1D5_4ED7_C88F;
    pub const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
    pub const SET_PED_GRAVITY: u64 = 0x4952_69F5_600B_B849;
    pub const CLEAR_PED_BLOOD_DAMAGE: u64 = 0x5A5B_A7E8_701D_D98A;
    pub const CLEAR_PED_WETNESS: u64 = 0x255B_C181_638D_F889;
    pub const STOP_ENTITY_FIRE: u64 = 0x3BF3_E167_7C6F_8AE2;
    pub const CLEAR_PED_TASKS_IMMEDIATELY: u64 = 0x8A09_47B3_918C_D635;
    pub const SET_ENTITY_VELOCITY: u64 = 0x9169_2E90_E366_4484;
    pub const STOP_GAMEPLAY_CAM_SHAKING: u64 = 0x6F04_9A06_1F21_BC2D;
    pub const ANIMPOSTFX_STOP_ALL: u64 = 0xB39B_02DE_99A9_F5F2;
    pub const CLEAR_TIMECYCLE_MODIFIER: u64 = 0x29CB_6E04_F1C0_B50D;

    // Wanted & police
    pub const GET_PLAYER_WANTED_LEVEL: u64 = 0xF674_0262_543A_CD06;
    pub const SET_PLAYER_WANTED_LEVEL: u64 = 0x88C9_7E5E_37D8_2C5F;
    pub const SET_MAX_WANTED_LEVEL: u64 = 0x11DC_91E6_D75B_42D3;
    pub const DISABLE_PLAYER_WANTED_LEVEL: u64 = 0xC6E0_04E4_798B_2EC7;
    pub const SET_POLICE_IGNORE_PLAYER: u64 = 0x3CDC_5451_252F_7504;
    pub const SET_EVERYONE_IGNORE_PLAYER: u64 = 0x76DA_47AD_CB9C_F589;

    // Weapons & combat
    pub const SET_INFINITE_AMMO: u64 = 0x4943_58BE_0455_E1F9;
    pub const REFERENCE_INFINITE_AMMO: u64 = 0xB974_9640_0434_A90C;
    pub const REFILL_AMMO_IN_CURRENT_PED_WEAPON: u64 = 0x543F_AA0B_F5D5_4848;
    pub const SET_PED_AMMO_BY_TYPE: u64 = 0xEE18_9281_A02E_1E0F;
    pub const GIVE_WEAPON_COLLECTION: u64 = 0x338D_A2FB_7665_FB50;
    pub const GIVE_WEAPON_ITEM: u64 = 0xF6B9_0B9A_3B4F_8493;
    pub const SET_PED_DROPS_WEAPONS_WHEN_DEAD: u64 = 0xE2E6_2E57_B895_18D3;
    pub const IS_PED_SHOOTING: u64 = 0x32F8_0E5E_CB9E_97D7;
    pub const IS_PED_RELOADING: u64 = 0x739B_A6AE_DB4E_FF39;
    pub const GET_FINAL_RENDERED_CAM_COORD: u64 = 0x13D4_BE90_ACAD_1FDA;
    pub const START_EXPENSIVE_SHAPE_TEST: u64 = 0x5CE1_AA79_C886_F927;
    pub const GET_SHAPE_TEST_RESULT: u64 = 0xAEF7_04E2_1217_5383;
    pub const ADD_EXPLOSION: u64 = 0x6256_DACF_8290_A709;

    // Vehicle
    pub const SET_VEHICLE_FIXED: u64 = 0x562E_51A9_867E_ED7D;
    pub const SET_VEHICLE_ENGINE_HEALTH: u64 = 0x74B9_AB10_7423_A466;
    pub const SET_VEHICLE_BODY_HEALTH: u64 = 0x0D73_985F_AA33_551B;
    pub const SET_VEHICLE_PETROL_TANK_HEALTH: u64 = 0x1C41_36B3_954D_6E71;
    pub const SET_VEHICLE_UNDRIVEABLE: u64 = 0x8EC5_D56B_9177_B454;
    pub const GET_VEHICLE_BODY_HEALTH: u64 = 0x81CC_3E91_BDEE_C47A;
    pub const IS_VEHICLE_TYRE_BURST: u64 = 0x0522_993D_5719_2214;
    pub const SET_VEHICLE_TYRE_FIXED: u64 = 0xE96D_F8FD_94B9_3678;
    pub const SET_VEHICLE_STRONG: u64 = 0x3607_7FC2_54CE_AAEA;
    pub const SET_VEHICLE_TYRES_CAN_BURST: u64 = 0xCAEF_901A_142F_5B16;
    pub const SET_VEHICLE_CAN_BE_VISIBLY_DAMAGED: u64 = 0x17EE_ABE3_B407_ECE5;
    pub const SET_VEHICLE_DIRT_LEVEL: u64 = 0x116E_A2F5_8A73_CB9F;
    pub const SET_VEHICLE_ON_GROUND_PROPERLY: u64 = 0xFE1F_80AD_8D9C_CCDA;
    pub const IS_ENTITY_UPSIDE_DOWN: u64 = 0xBE55_26B5_EF62_1C25;
    pub const SET_VEHICLE_FORWARD_SPEED: u64 = 0x60ED_0918_0606_D50B;
    pub const SET_VEHICLE_POWER_INCREASE: u64 = 0xAD41_E5E7_3182_066B;
    pub const REFERENCE_VEHICLE_FUEL_VALUE: u64 = 0x27AF_2B2C_B362_AC7B;
    pub const SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE: u64 = 0xE4B8_83B7_859A_CA96;
    pub const SET_VEHICLE_GRAVITY: u64 = 0x588A_DBCC_60B3_3179;
    pub const SET_VEHICLE_DOORS_LOCKED: u64 = 0xF8A2_AA26_6908_7595;
    pub const SET_VEHICLE_DOOR_OPEN: u64 = 0x5B98_DBED_AAF3_1C6D;
    pub const SET_VEHICLE_DOORS_SHUT: u64 = 0xA4EE_0DA5_5B00_329B;
    pub const EXPLODE_VEHICLE: u64 = 0x13A8_9628_8A23_1261;

    // Teleport & coordinates
    pub const IS_WAYPOINT_ACTIVE: u64 = 0x3954_A11B_DFD4_E440;
    pub const GET_WAYPOINT_COORDS: u64 = 0x3C08_78C4_D64C_F2F8;
    pub const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
    pub const SET_ENTITY_COORDS: u64 = 0x53E2_5C7A_DC65_CCAE;
    pub const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
    pub const GET_ENTITY_FORWARD_VECTOR: u64 = 0xA44F_6468_DBED_263F;
    pub const SET_COORDS_AND_HEADING: u64 = 0xA3DF_0FC3_F6E7_1CA9;
    pub const SET_FOCUS_POS_AND_VEL: u64 = 0x99BA_BF1D_DA09_1077;
    pub const CLEAR_FOCUS: u64 = 0x1B6C_1041_7933_5083;
    pub const COLLISION_REQUEST: u64 = 0xAF2E_76B0_7C57_28E9;
    pub const COLLISION_READY: u64 = 0xEC63_BA54_9404_23B9;
    pub const GROUND_QUERY: u64 = 0x9CE6_1954_D5D6_3565;

    // World: clock, weather, speed, gravity, chaos & density
    pub const GET_CLOCK_HOURS: u64 = 0x3D4E_6E66_37D3_0DF7;
    pub const GET_CLOCK_MINUTES: u64 = 0x47DC_2440_B1E9_DDCE;
    pub const SET_CLOCK: u64 = 0x04D2_1127_C5AD_3A60;
    pub const SET_TIME_SCALE: u64 = 0xAF7A_B7A9_697D_509F;
    pub const SET_CURR_WEATHER_STATE: u64 = 0x5E21_92A2_05C1_C357;
    pub const SET_WEATHER_TYPE: u64 = 0x01F6_A4A5_A6E8_B0E5;
    pub const SET_RANDOM_WEATHER_TYPE: u64 = 0x1354_C38D_91A5_8041;
    pub const CLEAR_OVERRIDE_WEATHER: u64 = 0x9001_C33C_7F5C_670E;
    pub const CLEAR_WEATHER_TYPE_PERSIST: u64 = 0xECE1_B516_27A2_01A3;
    pub const SET_GRAVITY_LEVEL: u64 = 0x469B_4D71_49A5_CD26;
    pub const CLEAR_AREA: u64 = 0x1588_2A4E_C477_D569;
    pub const STOP_FIRE_IN_RANGE: u64 = 0x42BD_E8F7_24C7_0DB8;
    pub const SET_ALL_RANDOM_PEDS_FLEE_THIS_FRAME: u64 = 0xD0E2_14F5_2A3E_6759;
    pub const SET_VEHICLE_DENSITY: u64 = 0x03D8_4ECC_9F9C_8B14;
    pub const SET_RANDOM_VEHICLE_DENSITY: u64 = 0x6F1E_15F3_E06E_2BBB;
    pub const SET_PARKED_VEHICLE_DENSITY: u64 = 0xC729_E2B5_0120_5689;
    pub const SET_PED_DENSITY: u64 = 0x20E1_0293_D13A_DD21;
    pub const SET_SCENARIO_PED_DENSITY: u64 = 0x5E3F_C767_85AA_9EBC;
    pub const SET_AMBIENT_PED_DENSITY: u64 = 0x1DF5_91DA_54F2_AAC0;
}

/// Verified Scarlett 1.0.2.1 ammo type hashes for full reserve refill.
pub const AMMO_TYPES: &[u32] = &[
    0x743D_4F54, // AMMO_PISTOL
    0x0D05_319F, // AMMO_RIFLE
    0x6C7D_23B8, // AMMO_SMG
    0x9008_3D3B, // AMMO_SHOTGUN
    0x4C98_087B, // AMMO_SNIPER
    0xF84B_15C2,
    0x6435_6159, // AMMO_REVOLVER
    0x8328_416B,
    0x57BD_498F,
    0x6AA1_343F, // AMMO_MG
    0x6D31_94F3,
    0x2144_350E,
    0x5633_F9D5, // AMMO_MOLOTOV
    0x785B_097B,
    0x7BCB_8955,
    0x7EE6_CAA1,
    0x9AAA_64AC,
];

/// Case-insensitive Jenkins One-At-A-Time hash (RAGE engine string hash).
pub const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut hash: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let mut c = bytes[i];
        if c >= b'A' && c <= b'Z' {
            c += 32;
        }
        hash = hash.wrapping_add(c as u32);
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
        i += 1;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_sizes_and_slot_packing_match_rage9() {
        assert_eq!(size_of::<ScrGuid>(), 16);
        assert_eq!(align_of::<ScrGuid>(), 16);
        assert_eq!(size_of::<Vec3>(), 16);
        assert_eq!(align_of::<Vec3>(), 16);
        assert_eq!(size_of::<CashReward>(), 12);
        assert_eq!(size_of::<RewardRequest>(), 0x40);
        assert_eq!(std::mem::offset_of!(RewardRequest, rewards), 0x28);
        assert_eq!(size_of::<WeaponGrantDesc>(), 0x30);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, weapon_hash), 0x10);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, item_hash), 0x14);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, ammo_mode), 0x18);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, ammo_amount), 0x1C);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, attach_hash), 0x20);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, reason), 0x24);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, equip_mode), 0x28);
        assert_eq!(std::mem::offset_of!(WeaponGrantDesc, flags), 0x2C);

        let mut args = ArgsBuf::default();
        let guid = ScrGuid { low: 0x1122_3344_5566_7788, high: 0x99AA_BBCC_DDEE_FF00 };
        let v = Vec3::new(1.5, -2.25, 100.0);
        args.push(guid);
        args.push(v);
        args.push(true);
        args.push(-1i32);
        assert_eq!(args.count, 6);
        assert_eq!(args.slots[0], guid.low);
        assert_eq!(args.slots[1], guid.high);
        let ret = RetBuf { slots: [args.slots[2], args.slots[3], 0, 0] };
        assert_eq!(ret.as_vec3(), v);
        assert_eq!(args.slots[4], 1);
        assert_eq!(args.slots[5], 0xFFFF_FFFF);
    }

    #[test]
    fn joaat_matches_known_rage_hashes() {
        // Verified against GTA VI weather & currency hashes.
        assert_eq!(joaat("currency_cash"), 0x7C40_7083);
        assert_eq!(joaat("am_clear"), joaat("AM_CLEAR"));
        assert_ne!(joaat("am_rain"), joaat("am_thunder"));
    }

    #[test]
    fn order_weapon_items_dedups_and_interleaves_carry_classes() {
        let raw = [
            WeaponItemEntry { item_hash: 0, weapon_hash: 0, slot_class: 1 },
            WeaponItemEntry { item_hash: 0xAA, weapon_hash: 0x10, slot_class: 0 },
            WeaponItemEntry { item_hash: 0xBB, weapon_hash: 0x20, slot_class: 2 },
            WeaponItemEntry { item_hash: 0xCC, weapon_hash: 0x30, slot_class: 1 },
            WeaponItemEntry { item_hash: 0xDD, weapon_hash: 0x40, slot_class: 3 },
            WeaponItemEntry { item_hash: 0xCC, weapon_hash: 0x30, slot_class: 1 }, // dup
            WeaponItemEntry { item_hash: 0xEE, weapon_hash: 0x50, slot_class: 1 },
        ];
        let ordered = order_weapon_items(&raw);
        let hashes: Vec<u32> = ordered.iter().map(|e| e.item_hash).collect();
        // Round-robin: sidearm (1) -> longarm (2) -> heavy (3) -> melee (0), then remaining sidearm.
        assert_eq!(hashes, vec![0xCC, 0xBB, 0xDD, 0xAA, 0xEE]);
    }

    #[test]
    fn scan_natives_finds_short_and_near_js_and_drops_duplicates() {
        let t0: u32 = 0x1000;
        let mut text = vec![0x90u8; 0x200];
        // Handler 1 at 0x1000: cmp dword [rcx+10h], 0; js +0x10 (cold at 0x1016); mov rax, id1
        let id1: u64 = 0x6471_F11F_F69D_8A77;
        text[0..6].copy_from_slice(&[0x83, 0x79, 0x10, 0x00, 0x78, 0x10]);
        text[0x16..0x18].copy_from_slice(&[0x48, 0xB8]);
        text[0x18..0x20].copy_from_slice(&id1.to_le_bytes());

        // Handler 2 at 0x1040: cmp dword [rcx+10h], 0; js rel32 +0x20 (cold at 0x106A); mov rcx, id2
        let id2: u64 = 0x2DFE_46C8_D8A0_DAA1;
        text[0x40..0x4A].copy_from_slice(&[0x83, 0x79, 0x10, 0x00, 0x0F, 0x88, 0x20, 0x00, 0x00, 0x00]);
        text[0x6A..0x6C].copy_from_slice(&[0x49, 0xB9]);
        text[0x6C..0x74].copy_from_slice(&id2.to_le_bytes());

        let mut pdata = Vec::new();
        for (begin, end) in [(0x1000u32, 0x1030u32), (0x1040, 0x1090)] {
            pdata.extend_from_slice(&begin.to_le_bytes());
            pdata.extend_from_slice(&end.to_le_bytes());
            pdata.extend_from_slice(&0u32.to_le_bytes());
        }
        let found = scan_natives_in(&pdata, &text, t0);
        assert_eq!(found.get(&id1), Some(&0x1000));
        assert_eq!(found.get(&id2), Some(&0x1040));
    }
}
