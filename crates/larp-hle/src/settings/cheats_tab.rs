//! The F10 overlay's `Cheats` tab, backed by [`larp_cheats`].

use larp_cheats::{Action, Selector, Toggle};
use larp_gpu::overlay::rich::{ApplyKind, RichMenu, RichRow};
use larp_gpu::overlay;

use super::{BACK, CHEATS_PAGE, CONFIRM, DOWN, LEFT, NEXT_PAGE, PAGE_COUNT, PREV_PAGE, RIGHT, UP, VISIBLE, close, rich_categories, rich_header_telemetry};
use crate::settings::State;

#[derive(Clone, Copy)]
pub(super) enum CheatKind {
    Toggle(Toggle),
    Selector(Selector),
    Action(Action),
}

#[derive(Clone, Copy)]
pub(super) struct CheatEntry {
    pub label: &'static str,
    pub kind: CheatKind,
    pub about: &'static str,
}

const fn tog(label: &'static str, t: Toggle, about: &'static str) -> CheatEntry {
    CheatEntry { label, kind: CheatKind::Toggle(t), about }
}

const fn sel(label: &'static str, s: Selector, about: &'static str) -> CheatEntry {
    CheatEntry { label, kind: CheatKind::Selector(s), about }
}

const fn act(label: &'static str, a: Action, about: &'static str) -> CheatEntry {
    CheatEntry { label, kind: CheatKind::Action(a), about }
}

pub(super) const CHEAT_ROWS: &[CheatEntry] = &[
    // --- Player ---
    tog("Player: God Mode", Toggle::GodMode, "Invincible, full entity proofs, cannot be damaged, and continuous auto-heal. Restores cleanly when turned off."),
    act("Player: Heal + Max Armour", Action::HealMaxArmour, "Instantly restores full health, all 6 vitals (including armour), full stamina, and clears blood/fire."),
    tog("Player: Infinite Stamina", Toggle::InfiniteStamina, "Continuously refills sprint and swim stamina to maximum."),
    tog("Player: Infinite Armour & Vitals", Toggle::InfiniteVitals, "Continuously keeps all 6 player vitals and armour topped up."),
    tog("Player: Infinite Breath", Toggle::InfiniteBreath, "Lets you stay underwater indefinitely without drowning."),
    tog("Player: Never Wanted", Toggle::NeverWanted, "Locks max wanted level to 0 and immediately clears any police stars."),
    sel("Player: Wanted Level", Selector::WantedLevel, "Set your current police wanted level from 0 to 5 stars (ignored while Never Wanted is on)."),
    tog("Player: Police Ignore", Toggle::PoliceIgnore, "Law enforcement ignores crimes you commit while enabled."),
    tog("Player: Everyone Ignore", Toggle::EveryoneIgnore, "NPCs and enemies ignore you while enabled."),
    sel("Player: Fast Run", Selector::FastRun, "Multiplies on-foot movement and sprint animation speed up to 3.0x."),
    tog("Player: No Ragdoll", Toggle::NoRagdoll, "Prevents falling over or ragdolling from impacts and explosions."),
    tog("Player: Invisible", Toggle::Invisible, "Makes your character invisible on screen (restores automatically when off)."),
    tog("Player: No Gravity", Toggle::PlayerNoGravity, "Disables gravity on your character."),
    act("Player: Super Launch Up", Action::SuperLaunchUp, "Launches your character (or current vehicle) straight upward into the air."),
    act("Player: Clean & Unstuck", Action::CleanAndUnstuck, "Cancels stuck tasks, washes off blood/wetness, puts out fires, and clears camera/screen FX."),
    // --- Combat & Weapons ---
    act("Combat: Give All Weapons", Action::GiveAllWeapons, "Applies full weapon loadout collections and fills every ammo type to 9999."),
    act("Combat: Refill All Ammo", Action::RefillAllAmmo, "Refills the current weapon magazine and sets all 17 ammo reserves to 9999."),
    tog("Combat: Infinite Ammo & Clip", Toggle::InfiniteAmmo, "No reload needed plus periodic 9999 reserve refill (never interrupts shotgun reload)."),
    tog("Combat: One-Shot Kill", Toggle::OneShotKill, "Any ped or target struck by your weapon shots is eliminated in one hit."),
    tog("Combat: Explosive Ammo", Toggle::ExplosiveAmmo, "Detonates an explosion where your bullets impact (safe 3m self-protection margin)."),
    tog("Combat: Teleport Gun", Toggle::TeleportGun, "Teleports you directly to the point where your shot lands."),
    tog("Combat: Keep Weapons on Death", Toggle::KeepWeapons, "Prevents dropping or losing weapons if your character dies."),
    // --- Money ---
    act("Money: Add Cash +$100,000", Action::AddCash100k, "Grants $100,000 through the verified Scarlett 1.0.2.1 reward transaction system."),
    act("Money: Add Cash +$1,000,000", Action::AddCash1M, "Grants $1,000,000 in 10 safe $100,000 game transactions spaced 0.6s apart."),
    // --- Vehicle ---
    tog("Vehicle: God Mode", Toggle::VehicleGodMode, "Makes your current vehicle invincible, strong, visually undamaged, with bulletproof tyres."),
    tog("Vehicle: Auto-Repair", Toggle::VehicleAutoRepair, "Checks vehicle body and tyres every 2 seconds and automatically repairs damage."),
    act("Vehicle: Repair & Clean Now", Action::RepairAndCleanVehicle, "Instantly fixes body, engine, fuel tank, all 8 tyres, extinguishes fire, and washes off dirt."),
    act("Vehicle: Speed Boost (55 m/s)", Action::BoostVehicle, "Instantly launches your current vehicle forward at ~200 km/h (55 m/s)."),
    sel("Vehicle: Engine Power", Selector::VehiclePower, "Multiplies engine torque and acceleration up to 10x."),
    tog("Vehicle: Infinite Fuel", Toggle::InfiniteFuel, "Keeps your current vehicle's fuel tank full."),
    tog("Vehicle: Seatbelt (No Eject)", Toggle::Seatbelt, "Prevents being thrown through the windshield or knocked off bikes."),
    tog("Vehicle: Auto-Upright", Toggle::VehicleAutoUpright, "Automatically flips your vehicle back onto its wheels if it rolls upside down."),
    act("Vehicle: Flip Upright Now", Action::FlipVehicle, "Sets your current vehicle upright on the ground."),
    act("Vehicle: Unlock & Toggle Doors", Action::ToggleVehicleDoors, "Unlocks doors and alternates opening all 6 doors or shutting them."),
    tog("Vehicle: No Gravity", Toggle::VehicleNoGravity, "Disables gravity on your current vehicle."),
    act("Vehicle: Explode Current", Action::ExplodeVehicle, "Detonates the vehicle you are currently inside."),
    // --- Teleport ---
    act("Teleport: To Waypoint", Action::TeleportWaypoint, "Streams ground collision at your map waypoint and teleports you (or your vehicle) safely there."),
    act("Teleport: Undo Last Teleport", Action::UndoTeleport, "Returns you back to the exact coordinates saved before your last waypoint teleport."),
    act("Teleport: Nudge +20m Forward", Action::NudgeForward, "Moves you (or your vehicle) 20 metres forward along your facing direction."),
    // --- World ---
    act("World: Time -> Dawn (06:00)", Action::SetTimeDawn, "Sets the in-game clock to 06:00 sunrise."),
    act("World: Time -> Noon (12:00)", Action::SetTimeNoon, "Sets the in-game clock to 12:00 midday."),
    act("World: Time -> Sunset (19:00)", Action::SetTimeSunset, "Sets the in-game clock to 19:00 golden hour."),
    act("World: Time -> Midnight (00:00)", Action::SetTimeMidnight, "Sets the in-game clock to 00:00 night."),
    tog("World: Freeze Clock", Toggle::FreezeClock, "Locks the in-game clock at the current hour and minute (safe clock hold, no lock faults)."),
    sel("World: Weather", Selector::Weather, "Forces a GTA VI Leonida weather state (or restores dynamic game weather)."),
    act("World: Random Weather", Action::RandomWeather, "Triggers a random game weather transition immediately."),
    sel("World: Game Speed / Slow-Mo", Selector::GameSpeed, "Slows down world time scale down to 0.1x for bullet-time action."),
    sel("World: Gravity Level", Selector::WorldGravity, "Switches global physics gravity between Normal, Low, Moon, and Zero."),
    act("World: Clear Area & Fires", Action::ClearArea, "Clears nearby debris, vehicles, hostile peds, and extinguishes fires within 100m."),
    tog("World: Chaos (Peds Flee)", Toggle::PedsFlee, "Causes all nearby pedestrians to panic and flee every frame."),
    tog("World: No Traffic", Toggle::NoTraffic, "Sets ambient and parked vehicle density to zero."),
    tog("World: No Pedestrians", Toggle::NoPeds, "Sets ambient and scenario pedestrian density to zero."),
    // --- Reset ---
    act("Cheats: Disable All Cheats", Action::DisableAllCheats, "Turns off every active toggle, resets multipliers, and restores game defaults."),
];

pub(super) fn act_on_cheats(s: &mut State, act_bits: u32) {
    let len = CHEAT_ROWS.len();
    let at = s.menu.cursor[CHEATS_PAGE].min(len.saturating_sub(1));
    let entry = CHEAT_ROWS[at];
    s.menu.note = None;

    if let Some(e) = s.menu.edit {
        if let CheatKind::Selector(sel) = entry.kind {
            let n = larp_cheats::selector_labels(sel).len().max(1);
            if act_bits & (UP | LEFT) != 0 {
                s.menu.edit = Some((e + n - 1) % n);
            } else if act_bits & (DOWN | RIGHT) != 0 {
                s.menu.edit = Some((e + 1) % n);
            } else if act_bits & CONFIRM != 0 {
                s.menu.edit = None;
                larp_cheats::selector_set(sel, e);
                s.menu.note = Some(larp_cheats::status());
            } else if act_bits & BACK != 0 {
                s.menu.edit = None;
            }
            return;
        }
        s.menu.edit = None;
    }

    if act_bits & UP != 0 {
        s.menu.cursor[CHEATS_PAGE] = (at + len - 1) % len;
    } else if act_bits & DOWN != 0 {
        s.menu.cursor[CHEATS_PAGE] = (at + 1) % len;
    } else if act_bits & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act_bits & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
    } else if act_bits & CONFIRM != 0 {
        match entry.kind {
            CheatKind::Toggle(t) => {
                let next = !larp_cheats::toggle_get(t);
                larp_cheats::toggle_set(t, next);
                s.menu.note = Some(format!(
                    "{}: {}",
                    entry.label,
                    if next { "ON" } else { "OFF" }
                ));
            }
            CheatKind::Selector(sel) => {
                s.menu.edit = Some(larp_cheats::selector_get(sel));
                return;
            }
            CheatKind::Action(a) => {
                larp_cheats::trigger(a);
                s.menu.note = Some(larp_cheats::status());
            }
        }
    } else if act_bits & BACK != 0 {
        close(s);
        return;
    }

    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

pub(super) fn show_cheats(s: &State) {
    let len = CHEAT_ROWS.len();
    let at = s.menu.cursor[CHEATS_PAGE].min(len.saturating_sub(1));
    let top = s.menu.top[CHEATS_PAGE];
    let (fps, ms, vram, pl, pm, pr) = rich_header_telemetry();

    let mut rich_rows = Vec::with_capacity(VISIBLE);
    for slot in 0..VISIBLE {
        let Some(entry) = CHEAT_ROWS.get(top + slot) else { break };
        let selected = top + slot == at;
        let (value, pending, toggle, modified) = match entry.kind {
            CheatKind::Toggle(t) => {
                let on = larp_cheats::toggle_get(t);
                (if on { "on" } else { "off" }.to_owned(), false, Some(on), on)
            }
            CheatKind::Selector(sel) => {
                let labels = larp_cheats::selector_labels(sel);
                let cur = larp_cheats::selector_get(sel);
                if let Some(e) = s.menu.edit.filter(|_| selected) {
                    (labels[e.min(labels.len() - 1)].to_owned(), true, None, e != 0)
                } else {
                    (labels[cur.min(labels.len() - 1)].to_owned(), false, None, cur != 0)
                }
            }
            CheatKind::Action(_) => ("press Enter".to_owned(), false, None, false),
        };
        rich_rows.push(RichRow {
            label: entry.label.to_owned(),
            value,
            selected,
            locked: false,
            modified,
            pending,
            toggle,
        });
    }

    let sel_entry = CHEAT_ROWS[at];
    let detail_in_use = match sel_entry.kind {
        CheatKind::Toggle(t) => if larp_cheats::toggle_get(t) { "on" } else { "off" }.to_owned(),
        CheatKind::Selector(sel) => {
            let labels = larp_cheats::selector_labels(sel);
            labels[larp_cheats::selector_get(sel).min(labels.len() - 1)].to_owned()
        }
        CheatKind::Action(_) => "instant action".to_owned(),
    };
    let detail_status = s.menu.note.clone().unwrap_or_else(|| {
        let st = larp_cheats::status();
        let n = larp_cheats::handler_count();
        if n > 0 { format!("{st} ({n} natives)") } else { st }
    });
    let (detail_apply, detail_apply_kind) = if larp_cheats::ready() {
        (
            "Runs live on the game script thread (SEH guarded). Press Enter to toggle or trigger.".to_owned(),
            ApplyKind::Live,
        )
    } else {
        (
            "Waiting for title script hook (or disabled via LARP_CHEATS=0).".to_owned(),
            ApplyKind::Locked,
        )
    };

    overlay::show_rich(RichMenu {
        fps,
        ms,
        vram,
        pipeline_left: pl,
        pipeline_mid: pm,
        pipeline_right: pr,
        categories: rich_categories(CHEATS_PAGE),
        section_title: "Cheats".to_owned(),
        section_subtitle: "Player, combat, money, vehicle, teleport & world".to_owned(),
        counter: format!("{}/{}", at + 1, len),
        rows: rich_rows,
        detail_title: sel_entry.label.to_owned(),
        detail_about: sel_entry.about.to_owned(),
        detail_in_use,
        detail_default: "off".to_owned(),
        detail_status,
        detail_apply,
        detail_apply_kind,
    });
}
