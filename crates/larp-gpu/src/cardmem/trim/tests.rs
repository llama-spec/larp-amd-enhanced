use std::ffi::OsStr;

use super::rules::{
    self, Candidate, EASE_S, GAP, KEPT_FLOOR_MS, Kind, Load, OVER_KEPT_FLOOR_MS,
    OVER_PROTECT_FRAMES, OVER_PROTECT_MS, PROTECT_FRAMES, PROTECT_MS, STRETCH_MOST, TICK_MS, Tier,
    WINDOW_S,
};
use super::{Gone, Sources, State, made_again_at, parse_trim_enabled, step};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

fn moment(frames: u64, tenths: u64) -> u64 {
    (frames << 32) | (tenths & 0xffff_ffff)
}

#[derive(Default)]
struct FakeSources {
    now: u64,
    offer_calls: u64,
    release_heap_calls: u64,
    last_release_tier: Option<Tier>,
    candidates: Vec<Candidate>,
    /// Optional keys whose `used` timestamp mutates between `offer` and `let_go` (TOCTOU).
    touch_before_let_go: Vec<[u64; 2]>,
    evicted: Vec<Candidate>,
    /// Simulated live table of `(key -> current_used)` for TOCTOU verification.
    live_used: std::collections::HashMap<[u64; 2], u64>,
}

impl FakeSources {
    fn with_candidates(now: u64, candidates: Vec<Candidate>) -> Self {
        let mut live_used = std::collections::HashMap::new();
        for c in &candidates {
            live_used.insert(c.key, c.used);
        }
        Self {
            now,
            candidates,
            live_used,
            ..Self::default()
        }
    }
}

impl Sources for FakeSources {
    fn now(&self) -> u64 {
        self.now
    }

    fn offer(&mut self, ms: u64, frames: u64, out: &mut Vec<Candidate>) {
        self.offer_calls += 1;
        for c in &self.candidates {
            let cur_used = self.live_used.get(&c.key).copied().unwrap_or(c.used);
            if rules::idle(self.now, cur_used, ms, frames) {
                out.push(Candidate { used: cur_used, ..*c });
            }
        }
        // Simulate a concurrent touch happening right between `offer()` and `let_go()`.
        for key in &self.touch_before_let_go {
            self.live_used.insert(*key, self.now);
        }
    }

    fn let_go(&mut self, kind: Kind, chosen: &[Candidate]) -> Gone {
        let mut gone = Gone::none();
        for c in chosen {
            assert_eq!(c.kind, kind);
            // Re-verify TOCTOU `used == c.used` and `!c.held` as real sources do.
            if c.held {
                continue;
            }
            if self.live_used.get(&c.key).copied() != Some(c.used) {
                continue;
            }
            self.live_used.remove(&c.key);
            self.candidates.retain(|x| x.key != c.key);
            self.evicted.push(*c);
            gone.push(c.bytes, c.key);
        }
        gone
    }

    fn release_empty_heaps(&mut self, tier: Tier, _freed_bytes: u64) -> u64 {
        self.release_heap_calls += 1;
        self.last_release_tier = Some(tier);
        0
    }
}

// =========================================================================
// Tier A.1: 5-tier pressure curve, hysteresis, Calm zero-work, byte goal
// =========================================================================

#[test]
fn calm_below_target_has_zero_goal_and_zero_eviction_work() {
    // RTX 5090 steady-state: 10 GiB used of 29 GiB OS budget (~34%), plus 16 GB card at 60%.
    for (budget, used) in [
        (29 * GIB, 10 * GIB),
        (29 * GIB, 11 * GIB),
        (16 * GIB, 9 * GIB),
        (10 * GIB, 6 * GIB),
    ] {
        let load = Load { used, kept: 512 * MIB, budget };
        assert_eq!(rules::tier(&load, Tier::Calm), Tier::Calm);
        assert_eq!(rules::goal(&load, Tier::Calm), 0, "Calm below target must have goal == 0");

        let mut state = State::new();
        let now = moment(50_000, 100_000);
        let cold = Candidate {
            kind: Kind::Texture,
            key: [1, 0],
            used: moment(1, 1),
            bytes: 64 * MIB,
            held: false,
            back: false,
        };
        let mut sources = FakeSources::with_candidates(now, vec![cold]);
        for _ in 0..16 {
            let tick = step(&mut state, Some(load), &mut sources, true, 0);
            assert_eq!(state.tier(), Tier::Calm);
            assert_eq!(tick.tier, Some(Tier::Calm));
            assert!(!tick.passed, "Calm below target must never execute an eviction pass");
            assert_eq!(tick.goal, 0);
            assert_eq!(tick.total_objects(), 0);
        }
        assert_eq!(sources.offer_calls, 0, "Calm below target must incur zero candidate scans");
        assert_eq!(sources.release_heap_calls, 0);
    }
}

#[test]
fn five_tier_age_curve_and_downward_hysteresis() {
    assert_eq!(Tier::Calm.pass().idle_ms, 300_000);
    assert_eq!(Tier::Steady.pass().idle_ms, 60_000);
    assert_eq!(Tier::Warm.pass().idle_ms, 20_000);
    assert_eq!(Tier::Critical.pass().idle_ms, 5_000);
    assert_eq!(Tier::Over.pass().idle_ms, 2_000);

    let budget = 10 * GIB;
    let load_pct = |pct: u64| Load {
        used: ((u128::from(budget) * u128::from(pct)).div_ceil(100)) as u64,
        kept: 0,
        budget,
    };

    // Upward transitions at exact thresholds 70 / 80 / 88 / 100%.
    assert_eq!(rules::tier(&load_pct(69), Tier::Calm), Tier::Calm);
    assert_eq!(rules::tier(&load_pct(70), Tier::Calm), Tier::Steady);
    assert_eq!(rules::tier(&load_pct(79), Tier::Steady), Tier::Steady);
    assert_eq!(rules::tier(&load_pct(80), Tier::Steady), Tier::Warm);
    assert_eq!(rules::tier(&load_pct(87), Tier::Warm), Tier::Warm);
    assert_eq!(rules::tier(&load_pct(88), Tier::Warm), Tier::Critical);
    assert_eq!(rules::tier(&load_pct(99), Tier::Critical), Tier::Critical);
    assert_eq!(rules::tier(&load_pct(100), Tier::Critical), Tier::Over);
    // Sudden upward jump from Calm straight to Critical / Over.
    assert_eq!(rules::tier(&load_pct(90), Tier::Calm), Tier::Critical);
    assert_eq!(rules::tier(&load_pct(102), Tier::Calm), Tier::Over);

    // Downward hysteresis (GAP = 4%): Over stays Over while used > target (93.75% for 10 GiB).
    let target = load_pct(100).target();
    assert_eq!(rules::tier(&Load { used: target + 1, kept: 0, budget }, Tier::Over), Tier::Over);
    assert_eq!(rules::tier(&Load { used: target, kept: 0, budget }, Tier::Over), Tier::Critical);

    // Critical (88%) holds down through 88 - GAP = 84%, drops at 83%.
    assert_eq!(rules::tier(&load_pct(88 - GAP), Tier::Critical), Tier::Critical);
    assert_eq!(rules::tier(&load_pct(88 - GAP - 1), Tier::Critical), Tier::Warm);

    // Warm (80%) holds down through 76%, drops at 75%.
    assert_eq!(rules::tier(&load_pct(80 - GAP), Tier::Warm), Tier::Warm);
    assert_eq!(rules::tier(&load_pct(80 - GAP - 1), Tier::Warm), Tier::Steady);

    // Steady (70%) holds down through 66%, drops at 65%.
    assert_eq!(rules::tier(&load_pct(70 - GAP), Tier::Steady), Tier::Steady);
    assert_eq!(rules::tier(&load_pct(70 - GAP - 1), Tier::Steady), Tier::Calm);
}

#[test]
fn byte_goal_stops_eviction_without_dumping_working_set() {
    // 10 GiB budget at 85.25% while held in Critical (target line = 84%): goal ~= 128 MiB.
    let budget = 10 * GIB;
    let target_84 = (u128::from(budget) * 84 / 100) as u64;
    let load = Load { used: target_84 + 128 * MIB, kept: 0, budget };
    let g = rules::goal(&load, Tier::Critical);
    assert_eq!(g, 128 * MIB);

    // Offer 2 GiB (32 x 64 MiB) of cold candidates, oldest first.
    let now = moment(10_000, 10_000);
    let offered: Vec<Candidate> = (0..32u64)
        .map(|i| Candidate {
            kind: Kind::Texture,
            key: [i + 1, 0],
            used: moment(100 + i, 100 + i),
            bytes: 64 * MIB,
            held: false,
            back: false,
        })
        .collect();
    let chosen = rules::choose(&offered, now, Tier::Critical, 1, g);
    let total: u64 = chosen.iter().map(|c| c.bytes).sum();
    assert_eq!(chosen.len(), 2, "must stop right at 128 MiB goal instead of dumping 2 GiB");
    assert_eq!(total, 128 * MIB);
    assert_eq!(chosen[0].key[0], 1, "oldest candidate first");
    assert_eq!(chosen[1].key[0], 2, "second oldest candidate second");
}

// =========================================================================
// Tier A.2: Thrash-backoff `stretch` & `Tier::Over` bypass
// =========================================================================

#[test]
fn made_again_soon_doubles_stretch_and_quiet_seconds_decay_to_1x() {
    let mut state = State::new();
    let ticks_per_sec = 1000 / TICK_MS;
    let budget = 10 * GIB;
    let warm = Load { used: 82 * budget / 100, kept: 0, budget };
    let now = moment(20_000, 20_000);
    let mut sources = FakeSources::with_candidates(now, Vec::new());

    assert_eq!(state.stretch(), 1);
    // Feed 4 back_soon events in 1 second -> stretch doubles 1x -> 2x.
    for t in 0..ticks_per_sec {
        step(&mut state, Some(warm), &mut sources, false, if t == 0 { 4 } else { 0 });
    }
    assert_eq!(state.stretch(), 2);

    // Feed another burst -> doubles 2x -> 4x (STRETCH_MOST cap).
    for t in 0..ticks_per_sec {
        step(&mut state, Some(warm), &mut sources, false, if t == 0 { 4 } else { 0 });
    }
    assert_eq!(state.stretch(), STRETCH_MOST);

    // Further bursts stay clamped at STRETCH_MOST.
    for t in 0..ticks_per_sec {
        step(&mut state, Some(warm), &mut sources, false, if t == 0 { 8 } else { 0 });
    }
    assert_eq!(state.stretch(), STRETCH_MOST);

    // Verify `choose` multiplies Warm idle age (20s / 600f) by stretch (4x = 80s / 2400f).
    let cand_50s = Candidate {
        kind: Kind::Texture,
        key: [99, 0],
        used: moment(20_000 - 1_500, 20_000 - 500), // 50s, 1500f old
        bytes: 32 * MIB,
        held: false,
        back: false,
    };
    assert!(
        rules::choose(&[cand_50s], now, Tier::Warm, state.stretch(), 64 * MIB).is_empty(),
        "50s candidate must be spared when Warm 20s is stretched 4x to 80s"
    );
    // Independently verify BOTH time-stretch (ms * stretch) and frame-stretch (frames * stretch).
    let cand_ms_bound = Candidate {
        used: moment(20_000 - 3_000, 20_000 - 500), // 3000f >= 2400f, but 50s < 80s
        ..cand_50s
    };
    assert!(
        rules::choose(&[cand_ms_bound], now, Tier::Warm, state.stretch(), 64 * MIB).is_empty(),
        "ms-bound candidate must be spared by idle_ms * stretch even when frame age passes"
    );
    let cand_frames_bound = Candidate {
        used: moment(20_000 - 1_500, 20_000 - 900), // 90s >= 80s, but 1500f < 2400f
        ..cand_50s
    };
    assert!(
        rules::choose(&[cand_frames_bound], now, Tier::Warm, state.stretch(), 64 * MIB).is_empty(),
        "frame-bound candidate must be spared by idle_frames * stretch even when ms age passes"
    );
    let cand_90s = Candidate {
        used: moment(20_000 - 2_700, 20_000 - 900), // 90s, 2700f old
        ..cand_50s
    };
    assert_eq!(
        rules::choose(&[cand_90s], now, Tier::Warm, state.stretch(), 64 * MIB).len(),
        1,
        "90s candidate exceeds stretched 80s age and is evicted"
    );

    // Let window drain + EASE_S quiet seconds -> decays 4x -> 2x.
    for _ in 0..((WINDOW_S as u64 + EASE_S) * ticks_per_sec) {
        step(&mut state, Some(warm), &mut sources, false, 0);
    }
    assert_eq!(state.stretch(), 2, "quiet period decays 4x -> 2x");

    // Another EASE_S quiet seconds -> decays 2x -> 1x.
    for _ in 0..(EASE_S * ticks_per_sec) {
        step(&mut state, Some(warm), &mut sources, false, 0);
    }
    assert_eq!(state.stretch(), 1, "second quiet period decays 2x -> 1x");
}

#[test]
fn tier_over_bypasses_stretch_and_back_protection() {
    let now = moment(5_000, 5_000);
    // 3 s / 90 frames old, previously remade (`back = true`), kept mip (`Kind::Mips` < 10s floor).
    let recent_back_tex = Candidate {
        kind: Kind::Texture,
        key: [1, 0],
        used: moment(5_000 - 90, 5_000 - 30),
        bytes: 32 * MIB,
        held: false,
        back: true,
    };
    let recent_mip = Candidate {
        kind: Kind::Mips,
        key: [2, 0],
        used: moment(5_000 - 90, 5_000 - 30),
        bytes: 16 * MIB,
        held: false,
        back: false,
    };

    // At Critical (5s) with stretch 4x: neither is eligible (and back/KEPT_FLOOR also protect).
    assert!(rules::choose(&[recent_back_tex, recent_mip], now, Tier::Critical, STRETCH_MOST, 128 * MIB).is_empty());

    // Even a 30s-old `back = true` texture is protected below Over (`PROTECT_MS = 60s`).
    let back_30s = Candidate {
        used: moment(5_000 - 900, 5_000 - 300),
        ..recent_back_tex
    };
    assert!(PROTECT_MS == 60_000 && PROTECT_FRAMES == 1_800 && KEPT_FLOOR_MS == 10_000);
    assert!(rules::choose(&[back_30s], now, Tier::Critical, 1, 128 * MIB).is_empty());

    // At Tier::Over: recently thrashing (`back = true`, 3 s) and fresh kept mip (3 s) stay protected
    // (15 s / 450 f and 5 s floors) and respect stretch backoff, preventing 2 s grainy-road thrash loops.
    assert!(
        rules::choose(&[recent_back_tex, recent_mip], now, Tier::Over, STRETCH_MOST, 128 * MIB).is_empty(),
        "Tier::Over must not re-evict freshly thrashed textures or <5 s kept mips every 2 s"
    );
    assert!(
        rules::choose(&[recent_back_tex, recent_mip], now, Tier::Over, 1, 128 * MIB).is_empty(),
        "Tier::Over must still honor OVER_PROTECT_MS and OVER_KEPT_FLOOR_MS floors"
    );

    // Genuinely idle objects ARE still reclaimed at Tier::Over:
    // - non-thrashing 3 s texture at stretch=1
    // - kept mip past OVER_KEPT_FLOOR_MS (6 s) at stretch=1
    // - previously-evicted texture past OVER_PROTECT_MS / OVER_PROTECT_FRAMES (20 s / 600 f) at stretch=1
    let idle_tex_3s = Candidate { back: false, ..recent_back_tex };
    let stale_mip_6s = Candidate {
        used: moment(5_000 - 180, 5_000 - 60),
        ..recent_mip
    };
    let stale_back_20s = Candidate {
        used: moment(5_000 - 600, 5_000 - 200),
        ..recent_back_tex
    };
    assert_eq!(OVER_PROTECT_MS, 15_000);
    assert_eq!(OVER_PROTECT_FRAMES, 450);
    assert_eq!(OVER_KEPT_FLOOR_MS, 5_000);
    let over_chosen = rules::choose(
        &[idle_tex_3s, stale_mip_6s, stale_back_20s],
        now,
        Tier::Over,
        1,
        128 * MIB,
    );
    assert_eq!(over_chosen.len(), 3, "Tier::Over must still reclaim genuinely idle over-budget memory");
    // Under max thrash backoff (stretch=4x -> 8 s / 240 f), 3 s / 6 s items wait while 20 s item still yields.
    let backed_off = rules::choose(
        &[idle_tex_3s, stale_mip_6s, stale_back_20s],
        now,
        Tier::Over,
        STRETCH_MOST,
        128 * MIB,
    );
    assert_eq!(backed_off.len(), 1);
    assert_eq!(backed_off[0].key, stale_back_20s.key);
}

#[test]
fn noop_empty_heap_sweep_backs_off_exponentially_and_resets_on_progress() {
    let mut state = State::new();
    let budget = 10 * GIB;
    let over = Load { used: budget + 64 * MIB, kept: 0, budget };
    let now = moment(10_000, 10_000);
    let mut sources = FakeSources::with_candidates(now, Vec::new());

    // First escalation tick into Over runs release_empty_heaps once (no-op -> cooldown 8 ticks).
    let _ = step(&mut state, Some(over), &mut sources, false, 0);
    assert_eq!(sources.release_heap_calls, 1);

    // Next 7 ticks (1.75 s) at Over with freed_bytes == 0 must NOT hammer release_empty_heaps.
    for _ in 0..7 {
        let _ = step(&mut state, Some(over), &mut sources, false, 0);
    }
    assert_eq!(sources.release_heap_calls, 1, "no-op empty-heap sweeps must back off instead of firing every 250 ms");

    // Tick 9 (after 8-tick backoff) retries once -> still no-op -> backs off to 16 ticks.
    let _ = step(&mut state, Some(over), &mut sources, false, 0);
    assert_eq!(sources.release_heap_calls, 2);
    for _ in 0..15 {
        let _ = step(&mut state, Some(over), &mut sources, false, 0);
    }
    assert_eq!(sources.release_heap_calls, 2, "second no-op must double cooldown to 16 ticks");

    // Actually evicting an object (freed_bytes > 0) resets cooldown and runs release_empty_heaps immediately.
    let evictable = Candidate {
        kind: Kind::Texture,
        key: [99, 0],
        used: moment(1_000, 1_000),
        bytes: 32 * MIB,
        held: false,
        back: false,
    };
    sources.candidates.push(evictable);
    sources.live_used.insert(evictable.key, evictable.used);
    let tick = step(&mut state, Some(over), &mut sources, false, 0);
    assert_eq!(tick.total_bytes(), 32 * MIB);
    assert_eq!(sources.release_heap_calls, 3, "real eviction must trigger empty-heap release immediately");
}

// =========================================================================
// Tier A.3: TOCTOU & held protection
// =========================================================================

#[test]
fn toctou_touch_between_offer_and_let_go_aborts_eviction_and_held_is_spared() {
    let now = moment(10_000, 10_000);
    let old = moment(1_000, 1_000);
    let touched = Candidate {
        kind: Kind::Texture,
        key: [10, 0],
        used: old,
        bytes: 32 * MIB,
        held: false,
        back: false,
    };
    let held = Candidate {
        kind: Kind::Shadow,
        key: [20, 0],
        used: old,
        bytes: 32 * MIB,
        held: true,
        back: false,
    };
    let cold_ok = Candidate {
        kind: Kind::Texture,
        key: [30, 0],
        used: old,
        bytes: 32 * MIB,
        held: false,
        back: false,
    };

    let mut sources = FakeSources::with_candidates(now, vec![touched, held, cold_ok]);
    sources.touch_before_let_go.push(touched.key);

    let mut state = State::new();
    let budget = 8 * GIB;
    let load = Load { used: 90 * budget / 100, kept: 0, budget };
    let tick = step(&mut state, Some(load), &mut sources, true, 0);
    assert!(tick.passed);
    assert_eq!(tick.total_objects(), 1, "only untouched unheld candidate should be evicted");
    assert_eq!(sources.evicted.len(), 1);
    assert_eq!(sources.evicted[0].key, cold_ok.key);
    assert!(sources.live_used.contains_key(&touched.key), "TOCTOU-touched object must remain live");
    assert!(sources.live_used.contains_key(&held.key), "held object must remain live");
    assert!(sources.release_heap_calls >= 1);
    assert_eq!(sources.last_release_tier, Some(Tier::Critical));
}

#[test]
fn made_again_and_env_switch_work() {
    assert!(parse_trim_enabled(None));
    assert!(parse_trim_enabled(Some(OsStr::new("1"))));
    assert!(parse_trim_enabled(Some(OsStr::new("on"))));
    assert!(!parse_trim_enabled(Some(OsStr::new("0"))));
    assert!(!parse_trim_enabled(Some(OsStr::new("off"))));

    let before = super::stats();
    let t_trim = moment(500, 1_000);
    made_again_at(Kind::Texture, t_trim, moment(510, 1_050)); // 5s later -> soon!
    made_again_at(Kind::Texture, t_trim, moment(2_000, 1_500)); // 50s later -> not soon
    let after = super::stats();
    assert_eq!(after.made_again[Kind::Texture as usize], before.made_again[Kind::Texture as usize] + 2);
    assert_eq!(after.back_soon[Kind::Texture as usize], before.back_soon[Kind::Texture as usize] + 1);
}

#[test]
fn large_budget_cards_stay_calm_below_82_percent_and_trim_above() {
    let budget = 14 * GIB;
    let load_78 = Load { used: 78 * budget / 100, kept: 512 * MIB, budget };
    let tier = rules::tier(&load_78, Tier::Calm);
    assert_eq!(tier, Tier::Calm, "14 GiB budget at 78% must stay Calm");
    assert_eq!(rules::goal(&load_78, tier), 0, "Calm below target must have zero goal");

    let load_85 = Load { used: 85 * budget / 100, kept: 512 * MIB, budget };
    assert_eq!(rules::tier(&load_85, Tier::Calm), Tier::Steady);
    let load_90 = Load { used: 90 * budget / 100, kept: 512 * MIB, budget };
    assert_eq!(rules::tier(&load_90, Tier::Calm), Tier::Warm);
}

