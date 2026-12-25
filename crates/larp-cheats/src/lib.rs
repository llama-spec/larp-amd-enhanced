//! Built-in SEH-guarded GTA VI cheat engine for LARP's F10 overlay.
//!
//! Call [`install`] once after `larp_loader::load` and before title threads start.
//! Set `LARP_CHEATS=0` to disable hooking completely.

pub mod cheats;
pub mod hook;
pub mod native;

pub use cheats::{
    Action, Selector, Toggle, cash_available, handler_count, ready, selector_get, selector_labels, selector_set,
    status, toggle_get, toggle_set, trigger,
};

/// Scans the mapped title image for RAGE 9 script natives and installs the `PLAYER_PED_ID`
/// script-thread tick detour. Safe no-op if `LARP_CHEATS=0` or the image is unrecognized.
pub fn install(image_base: usize) -> Result<usize, String> {
    if matches!(
        std::env::var("LARP_CHEATS").ok().as_deref().map(str::trim),
        Some("0" | "off" | "false" | "no")
    ) {
        tracing::info!("cheats: disabled by LARP_CHEATS");
        return Ok(0);
    }
    let Some(img) = native::Image::at(image_base) else {
        return Err("could not parse PE headers of mapped title image".into());
    };
    let natives = native::Natives::from_image(&img);
    let count = natives.count();
    let Some(ped_id_handler) = natives.handler(native::id::PLAYER_PED_ID) else {
        return Err(format!("PLAYER_PED_ID handler not found ({count} natives scanned)"));
    };
    let cash_ok = natives.cash_verified;
    let weapon_ok = natives.weapon_verified;
    cheats::set_natives(natives);
    hook::install(ped_id_handler)?;
    cheats::mark_hook_active();
    tracing::info!(
        natives = count,
        build = img.build,
        cash_verified = cash_ok,
        weapon_verified = weapon_ok,
        "cheats: script-thread engine installed (open F10 -> Cheats)"
    );
    Ok(count)
}
