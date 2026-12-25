import { keybindGroups, settingsTabs } from '../../controls'
import type { Definition, SettingsTab } from '../../types'

export type Section = { id: SettingsTab; label: string; keys: string[] }

export const parents: Partial<Record<SettingsTab, SettingsTab>> = {
  keybinds: 'controls', experimental: 'advanced', version: 'launcher',
}

export type Group = [string, string[]]
export const groups: Partial<Record<SettingsTab, Group[]>> = {
  graphics: [
    ['Preset', ['preset', 'console', 'graphics_preset']],
    ['Image quality', ['upscaler', 'upscaler_mode', 'fsr4_model', 'texture_bias', 'upscaler_sharpener', 'upscaler_sharpening', 'ray_reconstruction', 'fsr_ray_regeneration']],
    ['Frame generation', ['frame_generation', 'frame_generator', 'frame_pacer', 'fsr_mfg_lean', 'fsr_mfg_decisive', 'useMfgUnlocker']],
    ['Input delay', ['reflex', 'antilag2', 'frame_warp']],
    ['Ray tracing & lighting', ['rt_ultra', 'beer_rr', 'radiance_cache', 'rt_shadow_accuracy', 'sun_shadow_fix']],
    ['Detail', ['texture_detail', 'draw_scale', 'crowd_density', 'traffic_density']],
    ['Effects', ['motion_blur', 'depth_of_field', 'vignette', 'aim_vignette', 'dark_edges', 'heat_haze']],
    ['ReShade & Color', ['reshade_master', 'reshade', 'color_filter', 'exposure', 'reshade_sharpen', 'reshade_black', 'reshade_contrast', 'reshade_vibrance', 'reshade_temp', 'reshade_gamma', 'reshade_bloom']],
    ['Experimental', ['neural_rendering', 'neural_rendering_scale']],
  ],
  display: [
    ['Screen', ['display_mode', 'resolution', 'ultrawide', 'vsync', 'frame_rate']],
    ['Brightness and HDR', ['gamma', 'hdr', 'hdr_peak_brightness', 'hdr_paper_white', 'hdr_black_level', 'hdr_brightness']],
    ['Overlays', ['perfOverlay', 'panel_scale', 'perf_alerts', 'stats_preset', 'stats_hardware', 'stats_fps', 'stats_graph', 'stats_load', 'stats_vram', 'stats_tech', 'hidePipelineBanner']],
  ],
  controls: [
    ['Mouse', ['nativeAim', 'aimSensitivity', 'sensitivity', 'invertY', 'menuMouse', 'wheelWeaponSwitch']],
    ['Keyboard', ['keybinds', 'prompts', 'nativeActions', 'autoPadLayout', 'keyboardDriving', 'vehicleAutoCenter', 'sprintMode']],
    ['Controller', ['dsInput', 'dsTriggers', 'dsTriggerStrength', 'dsHaptics', 'dsLightbar', 'left_stick_sensitivity', 'left_stick_curve', 'right_stick_sensitivity', 'right_stick_curve']],
  ],
  game: [
    ['General', ['gameLanguage', 'skipIntro']],
    ['Camera', ['first_person', 'first_person_fov']],
    ['Fixes', ['weatherFix', 'rainFix', 'rain_fix']],
    ['Owned content', ['ultimateEdition', 'viceCityPack']],
  ],
  launcher: [
    ['Appearance', ['language', 'uiScale', 'theme', 'palette']],
    ['Behavior', ['autoMinimize', 'autoRuntimes', 'rememberWindowState', 'desktopShortcut', 'version']],
    ['Folders', ['gameDir', 'larpExe', 'dataDir', 'cacheDir', 'bindings']],
  ],
  advanced: [
    ['Rendering', ['dlssPreset', 'dlssInt8', 'frame_warp_reach', 'scaling_mode', 'taa', 'motion_blur_scale', 'motion_blur_limit']],
    ['Performance', ['asyncCompute', 'subrenderWorkers', 'pipelineWorkers', 'inWorldPipelineWorkers', 'texeventThreads', 'prepareMode', 'lazyPipelines', 'gpuCrashDiagnostics']],
    ['Memory', ['cardBudget', 'streamBudget', 'keptMipsMb', 'mipBias', 'dstorageCacheGb']],
    ['Presentation', ['allowTearing', 'sync_interval']],
    ['Overrides', ['experimental', 'mfgUnlocker', 'shaderReplace', 'driverProfile']],
  ],
}

export function settingsSections(definitions: Iterable<Definition>, overrides: readonly string[] = []): Section[] {
  const sections = settingsTabs.map(tab => {
    const keys = groups[tab.id]!.flatMap(([, keys]) => keys)
    if (tab.id === 'launcher') keys.push(...overrides.map(id => 'runner-' + id))
    return { ...tab, keys }
  })
  return [...sections,
    { id: 'keybinds', label: 'Key bindings', keys: keybindGroups.flatMap(group => group.actions.map(action => action.key)) },
    { id: 'experimental', label: 'Engine overrides', keys: [...definitions].filter(def => def.advanced).map(def => def.key) },
    { id: 'version', label: 'Version', keys: [] },
  ]
}

// Only When::Start settings must wait for another launch. When::Reset
// settings can also take effect when the game recreates its renderer.
export const startOnly = new Set([
  'resolution', 'hdr', 'depth_of_field', 'vignette', 'aim_vignette', 'dark_edges',
  'heat_haze', 'reflection_quality', 'prompts', 'beer_rr', 'sun_shadow_fix',
])
