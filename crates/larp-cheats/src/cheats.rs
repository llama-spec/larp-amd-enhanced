//! Complete cheat state machine and RAGE 9 script-thread execution engine.
//!
//! UI threads mutate atomic toggle/selector targets and enqueue one-shot [`Action`]s into a
//! bounded mutex queue. All native invocations run exclusively on the game's own script thread
//! inside [`tick`], gated against loading screens / faded screens and wrapped in SEH.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::invoke;
use crate::native::{AMMO_TYPES, Natives, ScrGuid, Vec3, id, joaat};

/// All continuous boolean cheats.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    GodMode = 0,
    InfiniteStamina,
    InfiniteVitals,
    InfiniteBreath,
    NeverWanted,
    PoliceIgnore,
    EveryoneIgnore,
    NoRagdoll,
    Invisible,
    PlayerNoGravity,
    InfiniteAmmo,
    OneShotKill,
    ExplosiveAmmo,
    TeleportGun,
    KeepWeapons,
    VehicleGodMode,
    VehicleAutoRepair,
    InfiniteFuel,
    Seatbelt,
    VehicleAutoUpright,
    VehicleNoGravity,
    FreezeClock,
    PedsFlee,
    NoTraffic,
    NoPeds,
}

pub const TOGGLE_COUNT: usize = 25;

/// Multi-choice cheat selectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selector {
    FastRun,
    VehiclePower,
    GameSpeed,
    WorldGravity,
    Weather,
    WantedLevel,
}

/// Instant one-shot cheat actions triggered with Enter in the F10 menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    HealMaxArmour,
    GiveAllWeapons,
    RefillAllAmmo,
    AddCash100k,
    AddCash1M,
    TeleportWaypoint,
    UndoTeleport,
    NudgeForward,
    SuperLaunchUp,
    RepairAndCleanVehicle,
    BoostVehicle,
    FlipVehicle,
    ToggleVehicleDoors,
    ExplodeVehicle,
    SetTimeDawn,
    SetTimeNoon,
    SetTimeSunset,
    SetTimeMidnight,
    RandomWeather,
    ClearArea,
    CleanAndUnstuck,
    DisableAllCheats,
}

pub const FAST_RUN_LABELS: &[&str] = &["off (1.0x)", "1.25x", "1.5x", "2.0x", "2.5x", "3.0x"];
const FAST_RUN_VALUES: &[f32] = &[1.0, 1.25, 1.5, 2.0, 2.5, 3.0];

pub const VEHICLE_POWER_LABELS: &[&str] = &["default (1x)", "2x", "4x", "8x", "10x"];
const VEHICLE_POWER_VALUES: &[f32] = &[1.0, 2.0, 4.0, 8.0, 10.0];

pub const GAME_SPEED_LABELS: &[&str] = &["normal (1.0x)", "0.75x", "0.5x (slow-mo)", "0.25x", "0.1x"];
const GAME_SPEED_VALUES: &[f32] = &[1.0, 0.75, 0.5, 0.25, 0.1];

pub const GRAVITY_LABELS: &[&str] = &["normal", "low", "moon", "zero"];

pub const WEATHER_LABELS: &[&str] = &[
    "game default",
    "clear",
    "sunny",
    "clouds",
    "overcast",
    "fog",
    "rain",
    "thunder",
    "hurricane",
];
const WEATHER_NAMES: &[&str] = &[
    "",
    "am_clear",
    "am_sunny",
    "am_clouds",
    "am_overcast",
    "am_fog",
    "am_rain",
    "am_thunder",
    "am_hurricane",
];

pub const WANTED_LABELS: &[&str] = &["clear (0)", "1 star", "2 stars", "3 stars", "4 stars", "5 stars"];

pub fn selector_labels(sel: Selector) -> &'static [&'static str] {
    match sel {
        Selector::FastRun => FAST_RUN_LABELS,
        Selector::VehiclePower => VEHICLE_POWER_LABELS,
        Selector::GameSpeed => GAME_SPEED_LABELS,
        Selector::WorldGravity => GRAVITY_LABELS,
        Selector::Weather => WEATHER_LABELS,
        Selector::WantedLevel => WANTED_LABELS,
    }
}

/// Desired cheat state written by UI thread, read by script thread.
struct Desired {
    toggles: [AtomicBool; TOGGLE_COUNT],
    fast_run: AtomicUsize,
    vehicle_power: AtomicUsize,
    game_speed: AtomicUsize,
    gravity: AtomicUsize,
    weather: AtomicUsize,
    wanted: AtomicUsize,
    wanted_dirty: AtomicBool,
    gravity_dirty: AtomicBool,
    weather_dirty: AtomicBool,
    actions: Mutex<VecDeque<Action>>,
    status: Mutex<String>,
}

impl Desired {
    fn new() -> Self {
        Self {
            toggles: std::array::from_fn(|_| AtomicBool::new(false)),
            fast_run: AtomicUsize::new(0),
            vehicle_power: AtomicUsize::new(0),
            game_speed: AtomicUsize::new(0),
            gravity: AtomicUsize::new(0),
            weather: AtomicUsize::new(0),
            wanted: AtomicUsize::new(0),
            wanted_dirty: AtomicBool::new(false),
            gravity_dirty: AtomicBool::new(false),
            weather_dirty: AtomicBool::new(false),
            actions: Mutex::new(VecDeque::new()),
            status: Mutex::new("Ready (waiting for world)".to_owned()),
        }
    }
}

static DESIRED: OnceLock<Desired> = OnceLock::new();
static NATIVES: OnceLock<Natives> = OnceLock::new();
static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();
static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);

fn desired() -> &'static Desired {
    DESIRED.get_or_init(Desired::new)
}

fn set_status(msg: impl Into<String>) {
    if let Ok(mut s) = desired().status.lock() {
        *s = msg.into();
    }
}

pub fn set_natives(natives: Natives) {
    let _ = NATIVES.set(natives);
}

pub fn mark_hook_active() {
    HOOK_ACTIVE.store(true, Ordering::Release);
    set_status("Active (script thread hooked)");
}

pub fn ready() -> bool {
    HOOK_ACTIVE.load(Ordering::Acquire) && NATIVES.get().is_some() && !crate::hook::is_stopped()
}

pub fn handler_count() -> usize {
    NATIVES.get().map_or(0, Natives::count)
}

pub fn cash_available() -> bool {
    NATIVES.get().is_some_and(|n| n.cash_verified)
}

pub fn status() -> String {
    if !HOOK_ACTIVE.load(Ordering::Acquire) {
        return "Inactive (title not hooked yet)".to_owned();
    }
    if crate::hook::is_stopped() {
        return "Halted (fault guard triggered)".to_owned();
    }
    desired()
        .status
        .lock()
        .map(|s| s.clone())
        .unwrap_or_else(|_| "Active".to_owned())
}

pub fn toggle_get(t: Toggle) -> bool {
    desired().toggles[t as usize].load(Ordering::Acquire)
}

pub fn toggle_set(t: Toggle, on: bool) {
    desired().toggles[t as usize].store(on, Ordering::Release);
    set_status(format!("{t:?}: {}", if on { "ON" } else { "OFF" }));
}

pub fn selector_get(s: Selector) -> usize {
    let d = desired();
    match s {
        Selector::FastRun => d.fast_run.load(Ordering::Acquire),
        Selector::VehiclePower => d.vehicle_power.load(Ordering::Acquire),
        Selector::GameSpeed => d.game_speed.load(Ordering::Acquire),
        Selector::WorldGravity => d.gravity.load(Ordering::Acquire),
        Selector::Weather => d.weather.load(Ordering::Acquire),
        Selector::WantedLevel => d.wanted.load(Ordering::Acquire),
    }
}

pub fn selector_set(s: Selector, idx: usize) {
    let labels = selector_labels(s);
    let idx = idx.min(labels.len().saturating_sub(1));
    let d = desired();
    match s {
        Selector::FastRun => d.fast_run.store(idx, Ordering::Release),
        Selector::VehiclePower => d.vehicle_power.store(idx, Ordering::Release),
        Selector::GameSpeed => d.game_speed.store(idx, Ordering::Release),
        Selector::WorldGravity => {
            d.gravity.store(idx, Ordering::Release);
            d.gravity_dirty.store(true, Ordering::Release);
        }
        Selector::Weather => {
            d.weather.store(idx, Ordering::Release);
            d.weather_dirty.store(true, Ordering::Release);
        }
        Selector::WantedLevel => {
            d.wanted.store(idx, Ordering::Release);
            d.wanted_dirty.store(true, Ordering::Release);
        }
    }
    set_status(format!("{s:?} -> {}", labels[idx]));
}

pub fn trigger(action: Action) {
    if action == Action::DisableAllCheats {
        let d = desired();
        for t in &d.toggles {
            t.store(false, Ordering::Release);
        }
        d.fast_run.store(0, Ordering::Release);
        d.vehicle_power.store(0, Ordering::Release);
        d.game_speed.store(0, Ordering::Release);
        d.gravity.store(0, Ordering::Release);
        d.gravity_dirty.store(true, Ordering::Release);
        d.weather.store(0, Ordering::Release);
        d.weather_dirty.store(true, Ordering::Release);
        d.wanted.store(0, Ordering::Release);
        set_status("All cheats reset to off");
    }
    if let Ok(mut q) = desired().actions.lock() {
        if q.len() < 32 {
            q.push_back(action);
        }
    }
}

/// Script-thread-only tracking state for clean restoration & multi-frame operations.
#[derive(Default)]
struct Runtime {
    tick_count: u64,
    // God mode baseline
    god_ped: ScrGuid,
    god_proofs: u32,
    god_can_damage: bool,
    god_active: bool,
    god_last_ms: u64,

    // Periodic timers
    stamina_last_ms: u64,
    vitals_last_ms: u64,
    wanted_last_ms: u64,
    ammo_last_refill_ms: u64,
    ammo_last_reserve_ms: u64,
    auto_repair_last_ms: u64,
    clock_hold_last_ms: u64,
    weather_hold_last_ms: u64,

    // Tracked entities for clean restoration when toggled off
    breath_ped: ScrGuid,
    police_ignore_ped: ScrGuid,
    everyone_ignore_ped: ScrGuid,
    never_wanted_active: bool,
    no_ragdoll_ped: ScrGuid,
    invisible_ped: ScrGuid,
    no_grav_ped: ScrGuid,
    inf_ammo_ped: ScrGuid,
    keep_weapons_ped: ScrGuid,
    fast_run_ped: ScrGuid,
    veh_god: ScrGuid,
    veh_god_last_ms: u64,
    veh_power_target: ScrGuid,
    veh_power_last_ms: u64,
    seatbelt_ped: ScrGuid,
    veh_no_grav: ScrGuid,
    time_scale_active: bool,
    clock_hold: Option<(i32, i32)>,
    doors_opened: bool,

    // Shooting raycast probe
    shot_probe_handle: i32,
    shot_probe_frames: u32,
    shot_probe_ped: ScrGuid,
    last_shot_tick: u64,

    // Batched cash grant ($1M = 10 x $100k spaced by 600ms)
    cash_remaining: i64,
    cash_next_ms: u64,

    // Batched player weapon-item grant via verified 0x14192DA80 + 0x14192D2A0 -> 0x142EE4C60
    weapon_queue: VecDeque<crate::native::WeaponItemEntry>,
    weapon_next_ms: u64,
    weapon_equipped_wheel: u32,
    weapon_added_inv: u32,
    weapon_rejected: u32,
    weapon_warned: bool,

    // Safe waypoint teleport state machine
    tp: Option<TeleportJob>,
    tp_undo: Option<(Vec3, f32)>,
}

struct TeleportJob {
    ped: ScrGuid,
    entity: ScrGuid,
    target: Vec3,
    heading: f32,
    origin: Vec3,
    origin_heading: f32,
    need_ground: bool,
    started_ms: u64,
    focused_ms: u64,
    ready_samples: u32,
    moved: bool,
    placed_ms: u64,
    is_undo: bool,
}

fn entity_exists(n: &Natives, e: ScrGuid) -> bool {
    e.is_valid() && invoke!(n, id::DOES_ENTITY_EXIST, e).is_some_and(|r| r.as_bool())
}

fn current_ped(n: &Natives) -> Option<ScrGuid> {
    let ped = invoke!(n, id::GET_PLAYER_PED, 0i32)?.as_guid();
    entity_exists(n, ped).then_some(ped)
}

fn current_vehicle(n: &Natives, ped: ScrGuid) -> Option<ScrGuid> {
    let v = invoke!(n, id::GET_VEHICLE_PED_IS_IN, ped, false)?.as_guid();
    entity_exists(n, v).then_some(v)
}

fn is_world_blocked(n: &Natives) -> bool {
    if invoke!(n, id::GET_IS_LOADING_SCREEN_ACTIVE).is_some_and(|r| r.as_bool()) {
        return true;
    }
    if invoke!(n, id::IS_SCREEN_FADED_OUT).is_some_and(|r| r.as_bool()) {
        return true;
    }
    if invoke!(n, id::IS_PLAYER_SWITCH_IN_PROGRESS).is_some_and(|r| r.as_bool()) {
        return true;
    }
    false
}

/// Runs on the game's own script thread at ~33 Hz from `hook::detour`.
pub fn tick(now: u64) {
    let Some(n) = NATIVES.get() else { return };
    if n.faults.spent() {
        crate::hook::stop("reached MAX_FAULTS SEH threshold");
        return;
    }
    let rt_lock = RUNTIME.get_or_init(|| Mutex::new(Runtime::default()));
    let Ok(mut rt) = rt_lock.try_lock() else { return };
    rt.tick_count = rt.tick_count.wrapping_add(1);

    if is_world_blocked(n) {
        return;
    }
    let Some(ped) = current_ped(n) else {
        return;
    };
    let veh = current_vehicle(n, ped);

    // 1. Drain queued one-shot actions (max 2 per tick to keep frame times flat).
    for _ in 0..2 {
        let next = desired().actions.lock().ok().and_then(|mut q| q.pop_front());
        let Some(action) = next else { break };
        run_action(n, &mut rt, ped, veh, now, action);
    }

    // 2. Multi-frame async jobs (safe teleport + batched cash + batched weapons).
    tick_teleport(n, &mut rt, ped, veh, now);
    tick_cash(n, &mut rt, now);
    tick_weapons(n, &mut rt, ped, now);

    // 3. Continuous player, combat, vehicle, and world cheats.
    tick_player_cheats(n, &mut rt, ped, now);
    tick_weapon_cheats(n, &mut rt, ped, now);
    tick_vehicle_cheats(n, &mut rt, ped, veh, now);
    tick_world_cheats(n, &mut rt, ped, now);
}

fn run_action(n: &Natives, rt: &mut Runtime, ped: ScrGuid, veh: Option<ScrGuid>, now: u64, action: Action) {
    match action {
        Action::HealMaxArmour => {
            if let Some(max_hp) = invoke!(n, id::GET_ENTITY_MAX_HEALTH, ped, false).map(|r| r.as_i32())
                && max_hp > 0
            {
                let _ = invoke!(n, id::SET_ENTITY_HEALTH, ped, max_hp, ScrGuid::ZERO, false, 0i32);
            }
            for idx in 0..6i32 {
                if let Some(max_v) = invoke!(n, id::GET_PED_VITAL_MAX, ped, idx).map(|r| r.as_f32())
                    && max_v.is_finite()
                    && max_v > 0.0
                {
                    let _ = invoke!(n, id::SET_PED_VITAL, ped, max_v, idx);
                }
            }
            if let Some(max_st) = invoke!(n, id::GET_MAX_STAMINA, ped).map(|r| r.as_f32())
                && max_st.is_finite()
                && max_st > 0.0
            {
                let _ = invoke!(n, id::RESTORE_PED_STAMINA, ped, max_st);
            }
            let _ = invoke!(n, id::CLEAR_PED_BLOOD_DAMAGE, ped);
            let _ = invoke!(n, id::CLEAR_PED_WETNESS, ped);
            let _ = invoke!(n, id::STOP_ENTITY_FIRE, ped, false, true);
            set_status("Healed + Max Armour & Vitals");
        }
        Action::GiveAllWeapons => {
            let discovered = n.discover_weapon_items();
            if discovered.is_empty() {
                tracing::warn!(
                    weapon_verified = n.weapon_verified,
                    "cheats: no live weapon items found in CWeaponItemInfo/CWeaponInfo catalog"
                );
                for &ammo in AMMO_TYPES {
                    let _ = invoke!(n, id::SET_PED_AMMO_BY_TYPE, ped, ammo, 9999i32, 0u32);
                }
                let _ = invoke!(n, id::REFILL_AMMO_IN_CURRENT_PED_WEAPON, ped);
                set_status("Weapon catalog unavailable; refilled 9999 ammo");
            } else {
                let mut counts = [0u32; 5];
                for item in &discovered {
                    let b = match item.slot_class {
                        1 => 0,
                        2 => 1,
                        3 => 2,
                        0 => 3,
                        _ => 4,
                    };
                    counts[b] += 1;
                }
                let preview: Vec<String> = discovered
                    .iter()
                    .take(10)
                    .map(|e| format!("{:#010x}/{:#010x}(s{})", e.item_hash, e.weapon_hash, e.slot_class))
                    .collect();
                tracing::info!(
                    total = discovered.len(),
                    sidearms = counts[0],
                    longarms = counts[1],
                    heavy = counts[2],
                    melee = counts[3],
                    other = counts[4],
                    top = %preview.join(", "),
                    "cheats: discovered live player weapon catalog items"
                );
                rt.weapon_queue.clear();
                rt.weapon_equipped_wheel = 0;
                rt.weapon_added_inv = 0;
                rt.weapon_rejected = 0;
                rt.weapon_warned = false;
                rt.weapon_next_ms = 0;
                for &entry in discovered.iter().take(64) {
                    rt.weapon_queue.push_back(entry);
                }
                set_status(format!(
                    "Granting {} weapons ({} in catalog)...",
                    rt.weapon_queue.len(),
                    discovered.len()
                ));
            }
        }
        Action::RefillAllAmmo => {
            for &ammo in AMMO_TYPES {
                let _ = invoke!(n, id::SET_PED_AMMO_BY_TYPE, ped, ammo, 9999i32, 0u32);
            }
            let _ = invoke!(n, id::REFILL_AMMO_IN_CURRENT_PED_WEAPON, ped);
            set_status("All ammo refilled to 9999");
        }
        Action::AddCash100k => {
            rt.cash_remaining = rt.cash_remaining.saturating_add(100_000);
            rt.cash_next_ms = 0;
            set_status("Queued +$100,000 cash grant");
        }
        Action::AddCash1M => {
            rt.cash_remaining = rt.cash_remaining.saturating_add(1_000_000);
            rt.cash_next_ms = 0;
            set_status("Queued +$1,000,000 cash (10 safe batches)");
        }
        Action::TeleportWaypoint => {
            if !invoke!(n, id::IS_WAYPOINT_ACTIVE).is_some_and(|r| r.as_bool()) {
                set_status("No map waypoint set");
                return;
            }
            let Some(wp) = invoke!(n, id::GET_WAYPOINT_COORDS).map(|r| r.as_vec3()) else {
                set_status("Could not read waypoint coords");
                return;
            };
            if !wp.is_finite() || (wp.x == 0.0 && wp.y == 0.0) {
                set_status("Waypoint coordinates invalid");
                return;
            }
            let target_ent = veh.unwrap_or(ped);
            let origin = invoke!(n, id::GET_ENTITY_COORDS, target_ent, true)
                .map(|r| r.as_vec3())
                .unwrap_or(Vec3::ZERO);
            let heading = invoke!(n, id::GET_ENTITY_HEADING, target_ent)
                .map(|r| r.as_f32())
                .unwrap_or(0.0);
            let target = Vec3::new(wp.x, wp.y, if wp.z.abs() > 0.1 { wp.z } else { 150.0 });
            let _ = invoke!(n, id::SET_FOCUS_POS_AND_VEL, target, Vec3::ZERO);
            let _ = invoke!(n, id::COLLISION_REQUEST, target);
            rt.tp = Some(TeleportJob {
                ped,
                entity: target_ent,
                target,
                heading,
                origin,
                origin_heading: heading,
                need_ground: true,
                started_ms: now,
                focused_ms: now,
                ready_samples: 0,
                moved: false,
                placed_ms: 0,
                is_undo: false,
            });
            set_status(format!("Streaming waypoint ({:.0}, {:.0})...", wp.x, wp.y));
        }
        Action::UndoTeleport => {
            let Some((orig, orig_h)) = rt.tp_undo else {
                set_status("No previous teleport to undo");
                return;
            };
            let target_ent = veh.unwrap_or(ped);
            let _ = invoke!(n, id::SET_FOCUS_POS_AND_VEL, orig, Vec3::ZERO);
            let _ = invoke!(n, id::COLLISION_REQUEST, orig);
            rt.tp = Some(TeleportJob {
                ped,
                entity: target_ent,
                target: orig,
                heading: orig_h,
                origin: orig,
                origin_heading: orig_h,
                need_ground: false,
                started_ms: now,
                focused_ms: now,
                ready_samples: 0,
                moved: false,
                placed_ms: 0,
                is_undo: true,
            });
            set_status("Returning to pre-teleport spot...");
        }
        Action::NudgeForward => {
            let target_ent = veh.unwrap_or(ped);
            if let (Some(pos), Some(fwd)) = (
                invoke!(n, id::GET_ENTITY_COORDS, target_ent, true).map(|r| r.as_vec3()),
                invoke!(n, id::GET_ENTITY_FORWARD_VECTOR, target_ent).map(|r| r.as_vec3()),
            ) && pos.is_finite()
                && fwd.is_finite()
            {
                let dest = Vec3::new(pos.x + fwd.x * 20.0, pos.y + fwd.y * 20.0, pos.z + 1.0);
                let _ = invoke!(n, id::SET_ENTITY_COORDS, target_ent, dest, false, false, false, false, -1.0f32);
                set_status("Nudged +20m forward");
            }
        }
        Action::SuperLaunchUp => {
            let target_ent = veh.unwrap_or(ped);
            let vel = if veh.is_some() { Vec3::new(0.0, 0.0, 25.0) } else { Vec3::new(0.0, 0.0, 18.0) };
            let _ = invoke!(n, id::SET_ENTITY_VELOCITY, target_ent, vel);
            set_status("Launched upward");
        }
        Action::RepairAndCleanVehicle => {
            let Some(v) = veh else {
                set_status("Enter a vehicle first");
                return;
            };
            let _ = invoke!(n, id::SET_VEHICLE_FIXED, v);
            let _ = invoke!(n, id::SET_VEHICLE_ENGINE_HEALTH, v, 1.0f32);
            let _ = invoke!(n, id::SET_VEHICLE_BODY_HEALTH, v, 1.0f32);
            let _ = invoke!(n, id::SET_VEHICLE_PETROL_TANK_HEALTH, v, 1.0f32);
            let _ = invoke!(n, id::SET_VEHICLE_UNDRIVEABLE, v, false);
            for tyre in 0..8i32 {
                if invoke!(n, id::IS_VEHICLE_TYRE_BURST, v, tyre, false).is_some_and(|r| r.as_bool()) {
                    let _ = invoke!(n, id::SET_VEHICLE_TYRE_FIXED, v, tyre);
                }
            }
            let _ = invoke!(n, id::SET_VEHICLE_DIRT_LEVEL, v, 0.0f32);
            let _ = invoke!(n, id::STOP_ENTITY_FIRE, v, false, true);
            set_status("Vehicle repaired & cleaned");
        }
        Action::BoostVehicle => {
            let Some(v) = veh else {
                set_status("Enter a vehicle first");
                return;
            };
            let _ = invoke!(n, id::SET_VEHICLE_FORWARD_SPEED, v, 55.0f32, false);
            set_status("Vehicle boosted forward (55 m/s)");
        }
        Action::FlipVehicle => {
            let Some(v) = veh else {
                set_status("Enter a vehicle first");
                return;
            };
            let _ = invoke!(n, id::SET_VEHICLE_ON_GROUND_PROPERLY, v, true, 0i32, false);
            set_status("Vehicle flipped upright");
        }
        Action::ToggleVehicleDoors => {
            let Some(v) = veh else {
                set_status("Enter a vehicle first");
                return;
            };
            let _ = invoke!(n, id::SET_VEHICLE_DOORS_LOCKED, v, 1i32);
            rt.doors_opened = !rt.doors_opened;
            if rt.doors_opened {
                for door in 0..6i32 {
                    let _ = invoke!(n, id::SET_VEHICLE_DOOR_OPEN, v, door, false, true);
                }
                set_status("Vehicle unlocked & doors opened");
            } else {
                let _ = invoke!(n, id::SET_VEHICLE_DOORS_SHUT, v, true);
                set_status("Vehicle doors shut");
            }
        }
        Action::ExplodeVehicle => {
            let Some(v) = veh else {
                set_status("Enter a vehicle first");
                return;
            };
            let _ = invoke!(n, id::EXPLODE_VEHICLE, v, true, false, ScrGuid::ZERO);
            set_status("Vehicle detonated");
        }
        Action::SetTimeDawn => apply_clock(n, rt, 6, 0),
        Action::SetTimeNoon => apply_clock(n, rt, 12, 0),
        Action::SetTimeSunset => apply_clock(n, rt, 19, 0),
        Action::SetTimeMidnight => apply_clock(n, rt, 0, 0),
        Action::RandomWeather => {
            desired().weather.store(0, Ordering::Release);
            let _ = invoke!(n, id::SET_RANDOM_WEATHER_TYPE, false, false);
            set_status("Random weather applied");
        }
        Action::ClearArea => {
            if let Some(pos) = invoke!(n, id::GET_ENTITY_COORDS, ped, true).map(|r| r.as_vec3())
                && pos.is_finite()
            {
                let _ = invoke!(n, id::CLEAR_AREA, pos, 100.0f32, 0x0B5C_0583i32);
                let _ = invoke!(n, id::STOP_FIRE_IN_RANGE, pos, 100.0f32);
                set_status("Cleared entities & fires (100m)");
            }
        }
        Action::CleanAndUnstuck => {
            let _ = invoke!(n, id::CLEAR_PED_TASKS_IMMEDIATELY, ped);
            let _ = invoke!(n, id::CLEAR_PED_BLOOD_DAMAGE, ped);
            let _ = invoke!(n, id::CLEAR_PED_WETNESS, ped);
            let _ = invoke!(n, id::STOP_ENTITY_FIRE, ped, false, true);
            let _ = invoke!(n, id::STOP_GAMEPLAY_CAM_SHAKING, true);
            let _ = invoke!(n, id::ANIMPOSTFX_STOP_ALL);
            let _ = invoke!(n, id::CLEAR_TIMECYCLE_MODIFIER);
            set_status("Tasks, blood, fire & FX cleared");
        }
        Action::DisableAllCheats => {
            rt.cash_remaining = 0;
            if rt.tp.is_some() {
                let _ = invoke!(n, id::CLEAR_FOCUS);
                rt.tp = None;
            }
        }
    }
}

fn apply_clock(n: &Natives, rt: &mut Runtime, hour: i32, minute: i32) {
    let _ = invoke!(n, id::SET_CLOCK, hour, minute, 0i32, false);
    if toggle_get(Toggle::FreezeClock) {
        rt.clock_hold = Some((hour, minute));
    }
    set_status(format!("Time set to {:02}:{:02}", hour, minute));
}

fn tick_cash(n: &Natives, rt: &mut Runtime, now: u64) {
    if rt.cash_remaining <= 0 || now < rt.cash_next_ms {
        return;
    }
    let batch = rt.cash_remaining.min(100_000);
    match n.grant_cash_batch(batch) {
        Ok(expected) => {
            rt.cash_remaining -= batch;
            rt.cash_next_ms = now + 600;
            if rt.cash_remaining > 0 {
                set_status(format!("Cash +${batch} sent (${} left)", rt.cash_remaining));
            } else {
                set_status(format!("Cash granted (balance ~${expected})"));
            }
        }
        Err(why) => {
            rt.cash_remaining = 0;
            set_status(format!("Cash grant stopped: {why}"));
        }
    }
}

fn probe_ground_z(n: &Natives, x: f32, y: f32) -> Option<f32> {
    let mut z: f32 = 0.0;
    let mut normal = Vec3::ZERO;
    let probe = Vec3::new(x, y, 1000.0);
    let ok = invoke!(n, id::GROUND_QUERY, probe, &raw mut z, &raw mut normal)?.as_bool();
    (ok && z.is_finite()).then_some(z)
}

fn tick_teleport(n: &Natives, rt: &mut Runtime, ped: ScrGuid, veh: Option<ScrGuid>, now: u64) {
    let Some(job) = rt.tp.as_mut() else { return };
    let target_ent = veh.unwrap_or(ped);
    if ped != job.ped || target_ent != job.entity || !entity_exists(n, target_ent) {
        let _ = invoke!(n, id::CLEAR_FOCUS);
        rt.tp = None;
        set_status("Teleport cancelled (entity changed)");
        return;
    }
    if now.saturating_sub(job.started_ms) > 10_000 {
        let _ = invoke!(n, id::CLEAR_FOCUS);
        rt.tp = None;
        set_status("Teleport timed out waiting for ground");
        return;
    }
    if job.moved {
        if now.saturating_sub(job.placed_ms) < 120 {
            return;
        }
        if !job.is_undo && job.origin.is_finite() {
            rt.tp_undo = Some((job.origin, job.origin_heading));
        } else if job.is_undo {
            rt.tp_undo = None;
        }
        let _ = invoke!(n, id::CLEAR_FOCUS);
        let dest = job.target;
        rt.tp = None;
        set_status(format!("Teleported to ({:.0}, {:.0}, {:.0})", dest.x, dest.y, dest.z));
        return;
    }

    if now.saturating_sub(job.focused_ms) >= 1000 {
        let _ = invoke!(n, id::SET_FOCUS_POS_AND_VEL, job.target, Vec3::ZERO);
        job.focused_ms = now;
    }
    let _ = invoke!(n, id::COLLISION_REQUEST, job.target);
    let clearance = if veh.is_some() { 1.0 } else { 0.5 };
    if job.need_ground {
        let Some(gz) = probe_ground_z(n, job.target.x, job.target.y) else {
            return;
        };
        job.target.z = gz + clearance;
    }
    if !invoke!(n, id::COLLISION_READY, job.target).is_some_and(|r| r.as_bool()) {
        job.ready_samples = 0;
        return;
    }
    job.ready_samples += 1;
    if job.ready_samples < 3 || now.saturating_sub(job.started_ms) < 200 {
        return;
    }
    let _ = invoke!(n, id::SET_COORDS_AND_HEADING, target_ent, job.target, job.heading, false, 0i32, 0.0f32);
    job.moved = true;
    job.placed_ms = now;
}

fn tick_weapons(n: &Natives, rt: &mut Runtime, ped: ScrGuid, now: u64) {
    if rt.weapon_queue.is_empty() || now < rt.weapon_next_ms {
        return;
    }
    let Some(item) = rt.weapon_queue.pop_front() else {
        return;
    };
    match n.grant_weapon_item(ped, item) {
        Ok((tx, mode)) => {
            if mode == 0 {
                rt.weapon_equipped_wheel += 1;
            } else {
                rt.weapon_added_inv += 1;
            }
            if rt.weapon_equipped_wheel + rt.weapon_added_inv <= 8 {
                tracing::info!(
                    item = format_args!("{:#010x}", item.item_hash),
                    weapon = format_args!("{:#010x}", item.weapon_hash),
                    slot = item.slot_class,
                    mode,
                    tx = format_args!("{tx:#010x}"),
                    "cheats: granted player weapon item"
                );
            }
        }
        Err(err) => {
            rt.weapon_rejected += 1;
            if !rt.weapon_warned {
                rt.weapon_warned = true;
                tracing::warn!(
                    item = format_args!("{:#010x}", item.item_hash),
                    weapon = format_args!("{:#010x}", item.weapon_hash),
                    slot = item.slot_class,
                    err,
                    "cheats: weapon item grant rejected"
                );
            } else {
                tracing::debug!(
                    item = format_args!("{:#010x}", item.item_hash),
                    weapon = format_args!("{:#010x}", item.weapon_hash),
                    err,
                    "cheats: weapon item skipped"
                );
            }
        }
    }
    rt.weapon_next_ms = now.saturating_add(40);
    if rt.weapon_queue.is_empty() {
        for &ammo in AMMO_TYPES {
            let _ = invoke!(n, id::SET_PED_AMMO_BY_TYPE, ped, ammo, 9999i32, 0u32);
        }
        let _ = invoke!(n, id::REFILL_AMMO_IN_CURRENT_PED_WEAPON, ped);
        let total_ok = rt.weapon_equipped_wheel + rt.weapon_added_inv;
        tracing::info!(
            equipped_wheel = rt.weapon_equipped_wheel,
            added_inventory = rt.weapon_added_inv,
            rejected = rt.weapon_rejected,
            "cheats: weapon grant batch finished + 9999 ammo"
        );
        if total_ok > 0 {
            set_status(format!(
                "Granted {total_ok} weapons ({} wheel, {} inv) + 9999 ammo",
                rt.weapon_equipped_wheel, rt.weapon_added_inv
            ));
        } else {
            set_status("Weapons rejected by inventory; refilled 9999 ammo");
        }
    }
}

fn tick_player_cheats(n: &Natives, rt: &mut Runtime, ped: ScrGuid, now: u64) {
    // God Mode (Invincible + Proofs + No Damage + Auto-Heal)
    let god = toggle_get(Toggle::GodMode);
    if god {
        if !rt.god_active || rt.god_ped != ped {
            if rt.god_active && entity_exists(n, rt.god_ped) {
                let _ = invoke!(n, id::SET_ENTITY_PROOFS, rt.god_ped, rt.god_proofs as i32, false);
                let _ = invoke!(n, id::SET_ENTITY_CAN_BE_DAMAGED, rt.god_ped, rt.god_can_damage);
                let _ = invoke!(n, id::SET_ENTITY_INVINCIBLE, rt.god_ped, false);
            }
            rt.god_proofs = invoke!(n, id::GET_ENTITY_PROOFS, ped).map_or(0, |r| r.as_u32());
            rt.god_can_damage = invoke!(n, id::GET_ENTITY_CAN_BE_DAMAGED, ped).map_or(true, |r| r.as_bool());
            rt.god_ped = ped;
            rt.god_active = true;
            let _ = invoke!(n, id::SET_ENTITY_PROOFS, ped, 0xFFi32, false);
            let _ = invoke!(n, id::SET_ENTITY_CAN_BE_DAMAGED, ped, false);
            let _ = invoke!(n, id::SET_ENTITY_INVINCIBLE, ped, true);
            rt.god_last_ms = now;
        } else if now.saturating_sub(rt.god_last_ms) >= 750 {
            let _ = invoke!(n, id::SET_ENTITY_INVINCIBLE, ped, true);
            rt.god_last_ms = now;
        }
        if let (Some(max_hp), Some(cur_hp)) = (
            invoke!(n, id::GET_ENTITY_MAX_HEALTH, ped, false).map(|r| r.as_i32()),
            invoke!(n, id::GET_ENTITY_HEALTH, ped).map(|r| r.as_i32()),
        ) && max_hp > 0
            && cur_hp < max_hp
        {
            let _ = invoke!(n, id::SET_ENTITY_HEALTH, ped, max_hp, ScrGuid::ZERO, false, 0i32);
        }
    } else if rt.god_active {
        if entity_exists(n, rt.god_ped) {
            let _ = invoke!(n, id::SET_ENTITY_PROOFS, rt.god_ped, rt.god_proofs as i32, false);
            let _ = invoke!(n, id::SET_ENTITY_CAN_BE_DAMAGED, rt.god_ped, rt.god_can_damage);
            let _ = invoke!(n, id::SET_ENTITY_INVINCIBLE, rt.god_ped, false);
        }
        rt.god_active = false;
        rt.god_ped = ScrGuid::ZERO;
    }

    // Infinite Stamina
    if toggle_get(Toggle::InfiniteStamina) && now.saturating_sub(rt.stamina_last_ms) >= 500 {
        if let Some(max_st) = invoke!(n, id::GET_MAX_STAMINA, ped).map(|r| r.as_f32())
            && max_st.is_finite()
            && max_st > 0.0
        {
            let _ = invoke!(n, id::RESTORE_PED_STAMINA, ped, max_st);
        }
        rt.stamina_last_ms = now;
    }

    // Infinite Vitals (Armour / Cores 0..6)
    if toggle_get(Toggle::InfiniteVitals) && now.saturating_sub(rt.vitals_last_ms) >= 750 {
        for idx in 0..6i32 {
            if let (Some(max_v), Some(cur_v)) = (
                invoke!(n, id::GET_PED_VITAL_MAX, ped, idx).map(|r| r.as_f32()),
                invoke!(n, id::GET_PED_VITAL, ped, idx).map(|r| r.as_f32()),
            ) && max_v.is_finite()
                && max_v > 0.0
                && cur_v.is_finite()
                && cur_v < max_v
            {
                let _ = invoke!(n, id::SET_PED_VITAL, ped, max_v, idx);
            }
        }
        rt.vitals_last_ms = now;
    }

    // Infinite Breath
    if toggle_get(Toggle::InfiniteBreath) {
        if rt.breath_ped != ped || rt.tick_count % 25 == 0 {
            let _ = invoke!(n, id::SET_PED_MAX_TIME_UNDERWATER, ped, 100_000.0f32);
            rt.breath_ped = ped;
        }
    } else if rt.breath_ped.is_valid() {
        if entity_exists(n, rt.breath_ped) {
            let _ = invoke!(n, id::SET_PED_MAX_TIME_UNDERWATER, rt.breath_ped, -1.0f32);
        }
        rt.breath_ped = ScrGuid::ZERO;
    }

    // Never Wanted & Manual Wanted Level
    if toggle_get(Toggle::NeverWanted) {
        if !rt.never_wanted_active || now.saturating_sub(rt.wanted_last_ms) >= 600 {
            let _ = invoke!(n, id::SET_MAX_WANTED_LEVEL, 0i32);
            let _ = invoke!(n, id::DISABLE_PLAYER_WANTED_LEVEL, ped, true);
            if invoke!(n, id::GET_PLAYER_WANTED_LEVEL, ped).is_some_and(|r| r.as_i32() > 0) {
                let _ = invoke!(n, id::SET_PLAYER_WANTED_LEVEL, ped, 0i32);
            }
            rt.never_wanted_active = true;
            rt.wanted_last_ms = now;
        }
    } else {
        if rt.never_wanted_active {
            let _ = invoke!(n, id::DISABLE_PLAYER_WANTED_LEVEL, ped, false);
            let _ = invoke!(n, id::SET_MAX_WANTED_LEVEL, 5i32);
            rt.never_wanted_active = false;
        }
        if desired().wanted_dirty.swap(false, Ordering::AcqRel) {
            let stars = selector_get(Selector::WantedLevel) as i32;
            let _ = invoke!(n, id::SET_MAX_WANTED_LEVEL, 5i32);
            let _ = invoke!(n, id::SET_PLAYER_WANTED_LEVEL, ped, stars);
        }
    }

    // Police Ignore & Everyone Ignore
    sync_ped_flag(n, ped, toggle_get(Toggle::PoliceIgnore), &mut rt.police_ignore_ped, id::SET_POLICE_IGNORE_PLAYER, true, false, rt.tick_count);
    sync_ped_flag(n, ped, toggle_get(Toggle::EveryoneIgnore), &mut rt.everyone_ignore_ped, id::SET_EVERYONE_IGNORE_PLAYER, true, false, rt.tick_count);

    // No Ragdoll / Invisible / No Gravity
    sync_ped_flag(n, ped, toggle_get(Toggle::NoRagdoll), &mut rt.no_ragdoll_ped, id::SET_PED_CAN_RAGDOLL, false, true, rt.tick_count);
    sync_ped_flag(n, ped, toggle_get(Toggle::Invisible), &mut rt.invisible_ped, id::SET_ENTITY_VISIBLE, false, true, rt.tick_count);
    sync_ped_flag(n, ped, toggle_get(Toggle::PlayerNoGravity), &mut rt.no_grav_ped, id::SET_PED_GRAVITY, false, true, rt.tick_count);

    // Fast Run (Move Rate Override)
    let run_idx = selector_get(Selector::FastRun);
    if run_idx > 0 {
        let rate = FAST_RUN_VALUES[run_idx.min(FAST_RUN_VALUES.len() - 1)];
        if rt.fast_run_ped.is_valid() && rt.fast_run_ped != ped && entity_exists(n, rt.fast_run_ped) {
            let _ = invoke!(n, id::SET_PED_MOVE_RATE_OVERRIDE, rt.fast_run_ped, 1.0f32);
        }
        let _ = invoke!(n, id::SET_PED_MOVE_RATE_OVERRIDE, ped, rate);
        rt.fast_run_ped = ped;
    } else if rt.fast_run_ped.is_valid() {
        if entity_exists(n, rt.fast_run_ped) {
            let _ = invoke!(n, id::SET_PED_MOVE_RATE_OVERRIDE, rt.fast_run_ped, 1.0f32);
        }
        rt.fast_run_ped = ScrGuid::ZERO;
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_ped_flag(
    n: &Natives,
    ped: ScrGuid,
    enabled: bool,
    tracked: &mut ScrGuid,
    native_id: u64,
    active_val: bool,
    restore_val: bool,
    tick_count: u64,
) {
    if enabled {
        if tracked.is_valid() && *tracked != ped && entity_exists(n, *tracked) {
            let _ = invoke!(n, native_id, *tracked, restore_val);
        }
        if *tracked != ped || tick_count % 25 == 0 {
            let _ = invoke!(n, native_id, ped, active_val);
            *tracked = ped;
        }
    } else if tracked.is_valid() {
        if entity_exists(n, *tracked) {
            let _ = invoke!(n, native_id, *tracked, restore_val);
        }
        *tracked = ScrGuid::ZERO;
    }
}

fn tick_weapon_cheats(n: &Natives, rt: &mut Runtime, ped: ScrGuid, now: u64) {
    // Infinite Ammo & Clip + Safe Reserve Refill
    if toggle_get(Toggle::InfiniteAmmo) {
        if rt.inf_ammo_ped != ped || now.saturating_sub(rt.ammo_last_refill_ms) >= 750 {
            if rt.inf_ammo_ped.is_valid() && rt.inf_ammo_ped != ped && entity_exists(n, rt.inf_ammo_ped) {
                let _ = invoke!(n, id::SET_INFINITE_AMMO, rt.inf_ammo_ped, false);
                let _ = invoke!(n, id::REFERENCE_INFINITE_AMMO, rt.inf_ammo_ped, false);
            }
            let _ = invoke!(n, id::SET_INFINITE_AMMO, ped, true);
            let _ = invoke!(n, id::REFERENCE_INFINITE_AMMO, ped, true);
            rt.inf_ammo_ped = ped;
            rt.ammo_last_refill_ms = now;
        }
        if now.saturating_sub(rt.ammo_last_reserve_ms) >= 2000 {
            let busy = invoke!(n, id::IS_PED_RELOADING, ped).is_some_and(|r| r.as_bool())
                || invoke!(n, id::IS_PED_SHOOTING, ped).is_some_and(|r| r.as_bool());
            if !busy {
                for &ammo in AMMO_TYPES {
                    let _ = invoke!(n, id::SET_PED_AMMO_BY_TYPE, ped, ammo, 9999i32, 0u32);
                }
            }
            rt.ammo_last_reserve_ms = now;
        }
    } else if rt.inf_ammo_ped.is_valid() {
        if entity_exists(n, rt.inf_ammo_ped) {
            let _ = invoke!(n, id::SET_INFINITE_AMMO, rt.inf_ammo_ped, false);
            let _ = invoke!(n, id::REFERENCE_INFINITE_AMMO, rt.inf_ammo_ped, false);
        }
        rt.inf_ammo_ped = ScrGuid::ZERO;
    }

    // Keep Weapons on Death
    if toggle_get(Toggle::KeepWeapons) {
        if rt.keep_weapons_ped != ped || rt.tick_count % 30 == 0 {
            let _ = invoke!(n, id::SET_PED_DROPS_WEAPONS_WHEN_DEAD, ped, 0i32, false);
            rt.keep_weapons_ped = ped;
        }
    } else if rt.keep_weapons_ped.is_valid() {
        if entity_exists(n, rt.keep_weapons_ped) {
            let _ = invoke!(n, id::SET_PED_DROPS_WEAPONS_WHEN_DEAD, rt.keep_weapons_ped, 0i32, true);
        }
        rt.keep_weapons_ped = ScrGuid::ZERO;
    }

    // Shooting modifiers: One-Shot Kill, Explosive Ammo, Teleport Gun
    let one_shot = toggle_get(Toggle::OneShotKill);
    let explosive = toggle_get(Toggle::ExplosiveAmmo);
    let tp_gun = toggle_get(Toggle::TeleportGun);
    if !one_shot && !explosive && !tp_gun {
        rt.shot_probe_handle = 0;
        return;
    }
    if rt.shot_probe_handle != 0 && rt.shot_probe_ped != ped {
        rt.shot_probe_handle = 0;
    }
    if rt.shot_probe_handle != 0 {
        let mut hit: i32 = 0;
        let mut end_pos = Vec3::ZERO;
        let mut normal = Vec3::ZERO;
        let mut hit_ent = ScrGuid::ZERO;
        let state = invoke!(
            n,
            id::GET_SHAPE_TEST_RESULT,
            rt.shot_probe_handle,
            &raw mut hit,
            &raw mut end_pos,
            &raw mut normal,
            &raw mut hit_ent,
            false
        )
        .map_or(0, |r| r.as_i32());
        if state != 2 && rt.shot_probe_frames < 8 {
            rt.shot_probe_frames += 1;
            return;
        }
        rt.shot_probe_handle = 0;
        if state != 2 || hit == 0 || !end_pos.is_finite() {
            return;
        }
        if one_shot && hit_ent != ped && entity_exists(n, hit_ent) {
            let _ = invoke!(n, id::SET_ENTITY_HEALTH, hit_ent, 0i32, ped, false, 0i32);
        }
        if explosive {
            if let Some(ppos) = invoke!(n, id::GET_ENTITY_COORDS, ped, true).map(|r| r.as_vec3())
                && ppos.is_finite()
            {
                let dx = end_pos.x - ppos.x;
                let dy = end_pos.y - ppos.y;
                let dz = end_pos.z - ppos.z;
                if dx * dx + dy * dy + dz * dz >= 9.0 {
                    let _ = invoke!(n, id::ADD_EXPLOSION, end_pos, 0i32, 1.5f32, true, false, 1.0f32);
                }
            }
        }
        if tp_gun {
            let dest = Vec3::new(end_pos.x, end_pos.y, end_pos.z + 1.0);
            let _ = invoke!(n, id::SET_ENTITY_COORDS, ped, dest, false, false, false, false, -1.0f32);
        }
        return;
    }

    if !invoke!(n, id::IS_PED_SHOOTING, ped).is_some_and(|r| r.as_bool()) {
        return;
    }
    if rt.tick_count.saturating_sub(rt.last_shot_tick) < 4 {
        return;
    }
    let Some(pos) = invoke!(n, id::GET_ENTITY_COORDS, ped, true).map(|r| r.as_vec3()) else { return };
    let Some(cam) = invoke!(n, id::GET_FINAL_RENDERED_CAM_COORD).map(|r| r.as_vec3()) else { return };
    if !pos.is_finite() || !cam.is_finite() {
        return;
    }
    let from = Vec3::new(pos.x, pos.y, pos.z + 0.6);
    let cam_len = (cam.x * cam.x + cam.y * cam.y + cam.z * cam.z).sqrt();
    let dir = if cam_len > 0.5 && cam_len < 1.5 {
        Vec3::new(cam.x / cam_len, cam.y / cam_len, cam.z / cam_len)
    } else {
        let dx = from.x - cam.x;
        let dy = from.y - cam.y;
        let dz = from.z - cam.z;
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        if !len.is_finite() || len < 0.01 {
            return;
        }
        Vec3::new(dx / len, dy / len, dz / len)
    };
    let start = Vec3::new(from.x + dir.x, from.y + dir.y, from.z + dir.z);
    let end = Vec3::new(from.x + dir.x * 150.0, from.y + dir.y * 150.0, from.z + dir.z * 150.0);
    rt.last_shot_tick = rt.tick_count;
    if let Some(handle) = invoke!(n, id::START_EXPENSIVE_SHAPE_TEST, start, end, 31i32, ped, 0i32).map(|r| r.as_i32())
        && handle != 0
    {
        rt.shot_probe_handle = handle;
        rt.shot_probe_frames = 0;
        rt.shot_probe_ped = ped;
    }
}

fn tick_vehicle_cheats(n: &Natives, rt: &mut Runtime, ped: ScrGuid, veh: Option<ScrGuid>, now: u64) {
    // Vehicle God Mode
    if toggle_get(Toggle::VehicleGodMode) {
        if let Some(v) = veh {
            if rt.veh_god != v || now.saturating_sub(rt.veh_god_last_ms) >= 750 {
                if rt.veh_god.is_valid() && rt.veh_god != v && entity_exists(n, rt.veh_god) {
                    restore_vehicle_god(n, rt.veh_god);
                }
                let _ = invoke!(n, id::SET_ENTITY_INVINCIBLE, v, true);
                let _ = invoke!(n, id::SET_VEHICLE_STRONG, v, true);
                let _ = invoke!(n, id::SET_VEHICLE_TYRES_CAN_BURST, v, false);
                let _ = invoke!(n, id::SET_VEHICLE_CAN_BE_VISIBLY_DAMAGED, v, false);
                rt.veh_god = v;
                rt.veh_god_last_ms = now;
            }
        }
    } else if rt.veh_god.is_valid() {
        if entity_exists(n, rt.veh_god) {
            restore_vehicle_god(n, rt.veh_god);
        }
        rt.veh_god = ScrGuid::ZERO;
    }

    // Vehicle Auto-Repair
    if toggle_get(Toggle::VehicleAutoRepair)
        && let Some(v) = veh
        && now.saturating_sub(rt.auto_repair_last_ms) >= 2000
    {
        rt.auto_repair_last_ms = now;
        let mut damaged = false;
        for tyre in 0..6i32 {
            if invoke!(n, id::IS_VEHICLE_TYRE_BURST, v, tyre, false).is_some_and(|r| r.as_bool()) {
                damaged = true;
                break;
            }
        }
        if !damaged {
            if let Some(body) = invoke!(n, id::GET_VEHICLE_BODY_HEALTH, v).map(|r| r.as_f32())
                && body.is_finite()
                && (0.0..0.995).contains(&body)
            {
                damaged = true;
            }
        }
        if damaged {
            let _ = invoke!(n, id::SET_VEHICLE_FIXED, v);
            for tyre in 0..6i32 {
                let _ = invoke!(n, id::SET_VEHICLE_TYRE_FIXED, v, tyre);
            }
        }
    }

    // Infinite Fuel
    if toggle_get(Toggle::InfiniteFuel) && rt.tick_count % 25 == 0 && let Some(v) = veh {
        let _ = invoke!(n, id::REFERENCE_VEHICLE_FUEL_VALUE, v, 1.0f32);
    }

    // Auto-Upright
    if toggle_get(Toggle::VehicleAutoUpright) && rt.tick_count % 20 == 0 && let Some(v) = veh {
        if invoke!(n, id::IS_ENTITY_UPSIDE_DOWN, v).is_some_and(|r| r.as_bool()) {
            let _ = invoke!(n, id::SET_VEHICLE_ON_GROUND_PROPERLY, v, true, 0i32, false);
        }
    }

    // Seatbelt (Cannot be knocked off / ejected)
    if toggle_get(Toggle::Seatbelt) {
        if rt.seatbelt_ped != ped || rt.tick_count % 30 == 0 {
            let _ = invoke!(n, id::SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE, ped, 1i32);
            rt.seatbelt_ped = ped;
        }
    } else if rt.seatbelt_ped.is_valid() {
        if entity_exists(n, rt.seatbelt_ped) {
            let _ = invoke!(n, id::SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE, rt.seatbelt_ped, 0i32);
        }
        rt.seatbelt_ped = ScrGuid::ZERO;
    }

    // Vehicle No Gravity
    if toggle_get(Toggle::VehicleNoGravity) {
        if let Some(v) = veh {
            if rt.veh_no_grav.is_valid() && rt.veh_no_grav != v && entity_exists(n, rt.veh_no_grav) {
                let _ = invoke!(n, id::SET_VEHICLE_GRAVITY, rt.veh_no_grav, true);
            }
            let _ = invoke!(n, id::SET_VEHICLE_GRAVITY, v, false);
            rt.veh_no_grav = v;
        }
    } else if rt.veh_no_grav.is_valid() {
        if entity_exists(n, rt.veh_no_grav) {
            let _ = invoke!(n, id::SET_VEHICLE_GRAVITY, rt.veh_no_grav, true);
        }
        rt.veh_no_grav = ScrGuid::ZERO;
    }

    // Vehicle Power Multiplier
    let power_idx = selector_get(Selector::VehiclePower);
    if power_idx > 0 {
        if let Some(v) = veh
            && (rt.veh_power_target != v || now.saturating_sub(rt.veh_power_last_ms) >= 1000)
        {
            if rt.veh_power_target.is_valid() && rt.veh_power_target != v && entity_exists(n, rt.veh_power_target) {
                let _ = invoke!(n, id::SET_VEHICLE_POWER_INCREASE, rt.veh_power_target, 1.0f32);
            }
            let mult = VEHICLE_POWER_VALUES[power_idx.min(VEHICLE_POWER_VALUES.len() - 1)];
            let _ = invoke!(n, id::SET_VEHICLE_POWER_INCREASE, v, mult);
            rt.veh_power_target = v;
            rt.veh_power_last_ms = now;
        }
    } else if rt.veh_power_target.is_valid() {
        if entity_exists(n, rt.veh_power_target) {
            let _ = invoke!(n, id::SET_VEHICLE_POWER_INCREASE, rt.veh_power_target, 1.0f32);
        }
        rt.veh_power_target = ScrGuid::ZERO;
    }
}

fn restore_vehicle_god(n: &Natives, v: ScrGuid) {
    let _ = invoke!(n, id::SET_ENTITY_INVINCIBLE, v, false);
    let _ = invoke!(n, id::SET_VEHICLE_STRONG, v, false);
    let _ = invoke!(n, id::SET_VEHICLE_TYRES_CAN_BURST, v, true);
    let _ = invoke!(n, id::SET_VEHICLE_CAN_BE_VISIBLY_DAMAGED, v, true);
}

fn tick_world_cheats(n: &Natives, rt: &mut Runtime, ped: ScrGuid, now: u64) {
    // Freeze Clock (via safe SET_CLOCK hold — avoids PAUSE_CLOCK TLS lock faults)
    if toggle_get(Toggle::FreezeClock) {
        if rt.clock_hold.is_none() {
            if let (Some(h), Some(m)) = (
                invoke!(n, id::GET_CLOCK_HOURS).map(|r| r.as_i32()),
                invoke!(n, id::GET_CLOCK_MINUTES).map(|r| r.as_i32()),
            ) && (0..=23).contains(&h)
                && (0..=59).contains(&m)
            {
                rt.clock_hold = Some((h, m));
            }
        }
        if let Some((h, m)) = rt.clock_hold && now.saturating_sub(rt.clock_hold_last_ms) >= 750 {
            let _ = invoke!(n, id::SET_CLOCK, h, m, 0i32, false);
            rt.clock_hold_last_ms = now;
        }
    } else {
        rt.clock_hold = None;
    }

    // Weather selector
    let w_idx = selector_get(Selector::Weather);
    let w_dirty = desired().weather_dirty.swap(false, Ordering::AcqRel);
    if w_idx == 0 {
        if w_dirty {
            let _ = invoke!(n, id::CLEAR_OVERRIDE_WEATHER);
            let _ = invoke!(n, id::CLEAR_WEATHER_TYPE_PERSIST);
        }
    } else if w_dirty || now.saturating_sub(rt.weather_hold_last_ms) >= 1500 {
        let name = WEATHER_NAMES[w_idx.min(WEATHER_NAMES.len() - 1)];
        let hash = joaat(name);
        if w_dirty {
            let _ = invoke!(n, id::SET_CURR_WEATHER_STATE, hash, hash, 0.0f32, true);
        }
        let _ = invoke!(n, id::SET_WEATHER_TYPE, hash, true, true, false, 0.0f32, false, true);
        rt.weather_hold_last_ms = now;
    }

    // Game Speed (Slow-Mo)
    let spd_idx = selector_get(Selector::GameSpeed);
    if spd_idx > 0 {
        if !rt.time_scale_active || rt.tick_count % 15 == 0 {
            let scale = GAME_SPEED_VALUES[spd_idx.min(GAME_SPEED_VALUES.len() - 1)];
            let _ = invoke!(n, id::SET_TIME_SCALE, scale);
            rt.time_scale_active = true;
        }
    } else if rt.time_scale_active {
        let _ = invoke!(n, id::SET_TIME_SCALE, 1.0f32);
        rt.time_scale_active = false;
    }

    // World Gravity Level (0..=3)
    if desired().gravity_dirty.swap(false, Ordering::AcqRel) {
        let lvl = (selector_get(Selector::WorldGravity) as i32).clamp(0, 3);
        let _ = invoke!(n, id::SET_GRAVITY_LEVEL, lvl);
    }

    // Chaos: Random Peds Flee
    if toggle_get(Toggle::PedsFlee) {
        let _ = invoke!(n, id::SET_ALL_RANDOM_PEDS_FLEE_THIS_FRAME, ped);
    }

    // No Traffic / No Pedestrians
    if toggle_get(Toggle::NoTraffic) {
        let _ = invoke!(n, id::SET_VEHICLE_DENSITY, 0.0f32);
        let _ = invoke!(n, id::SET_RANDOM_VEHICLE_DENSITY, 0.0f32);
        let _ = invoke!(n, id::SET_PARKED_VEHICLE_DENSITY, 0.0f32);
    }
    if toggle_get(Toggle::NoPeds) {
        let _ = invoke!(n, id::SET_PED_DENSITY, 0.0f32);
        let _ = invoke!(n, id::SET_SCENARIO_PED_DENSITY, 0.0f32);
        let _ = invoke!(n, id::SET_AMBIENT_PED_DENSITY, 0.0f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_selector_and_disable_all_round_trip() {
        toggle_set(Toggle::GodMode, true);
        toggle_set(Toggle::InfiniteAmmo, true);
        selector_set(Selector::FastRun, 3);
        selector_set(Selector::Weather, 6);
        assert!(toggle_get(Toggle::GodMode));
        assert!(toggle_get(Toggle::InfiniteAmmo));
        assert_eq!(selector_get(Selector::FastRun), 3);
        assert_eq!(selector_get(Selector::Weather), 6);

        trigger(Action::DisableAllCheats);
        assert!(!toggle_get(Toggle::GodMode));
        assert!(!toggle_get(Toggle::InfiniteAmmo));
        assert_eq!(selector_get(Selector::FastRun), 0);
        assert_eq!(selector_get(Selector::Weather), 0);
    }
}
