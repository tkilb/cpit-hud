//! Generic closed-loop HUD numeric axis-hold controller.
//!
//! Pure, deterministic state machine implementing:
//! - Arming range gate (`[arm_min, arm_max]`)
//! - Proportional flare curve (`target_rate = clamp((target - value) * flare_gain, -max_neg_rate, max_pos_rate)`)
//! - Inner PI rate controller with conditional-integration anti-windup
//! - Direct HUD rate-of-change readout (`rate_region`) with filtered finite-difference fallback
//! - Asymmetric output authority clamps, single-frame jump guard, ceiling disarm, and consecutive bad-frame auto-disarm

use crate::config::AxisHoldConfig;

/// Outcome of a single controller tick.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum StepOutcome {
    /// Controller is active and commands this normalized axis offset (`-1.0..=1.0`) with deadman TTL.
    Command { offset: f32, ttl_ms: u32 },
    /// Single bad/glitch frame tolerated; hold off sending a reckless update (or hold last safe value).
    HoldLast,
    /// HUD became unreadable (`max_bad_frames`) with `rearm_on_occlusion: true`; caller MUST zero
    /// the axis and enter low-rate standby until `try_arm` succeeds again.
    Occluded,
    /// Safety condition triggered (or failed to arm); caller MUST zero the axis (`offset = 0.0, ttl_ms = 0`) and stop.
    Disarmed(&'static str),
}

/// Pure closed-loop numeric axis controller.
#[derive(Clone, Debug)]
pub struct AxisHoldController {
    cfg: AxisHoldConfig,
    active_target: f32,
    latched_target: Option<f32>,
    live_direct_rate: Option<f32>,
    rate_floor: Option<f32>,
    level_off_capture: bool,
    bypass_jump_guard: bool,
    armed: bool,
    last_value: Option<f32>,
    est_rate: f32,
    last_measured_rate: Option<f32>,
    est_accel: f32,
    integral: f32,
    bad_frames: u32,
}

impl AxisHoldController {
    pub fn new(cfg: AxisHoldConfig) -> Self {
        let active_target = cfg.target.unwrap_or(0.0);
        Self {
            cfg,
            active_target,
            latched_target: None,
            live_direct_rate: None,
            rate_floor: None,
            level_off_capture: false,
            bypass_jump_guard: false,
            armed: false,
            last_value: None,
            est_rate: 0.0,
            last_measured_rate: None,
            est_accel: 0.0,
            integral: 0.0,
            bad_frames: 0,
        }
    }

    #[cfg(test)]
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// Returns the currently active setpoint (fixed `target`, latched initial value, or `alt_target`).
    pub fn active_target(&self) -> f32 {
        self.active_target
    }

    /// Updates the live setpoint without disarming or resetting the trim integrator.
    pub fn set_target(&mut self, target: f32) {
        self.active_target = target;
    }

    /// Switches into direct rate-hold mode at `rate` without disarming or losing trim.
    ///
    /// When `rate > 0.0` (positive climb/increase) and the controller has a position `value_region`,
    /// latches the current measured value as a floor so maneuvers never dip below the starting value.
    /// Repeat calls with the same `rate` are idempotent and preserve the latched floor.
    pub fn set_direct_rate(&mut self, rate: f32) {
        if self.live_direct_rate == Some(rate) {
            return;
        }
        self.live_direct_rate = Some(rate);
        self.level_off_capture = false;
        if rate > 0.0 && !self.cfg.direct_rate {
            self.rate_floor = self.last_value;
        } else {
            self.rate_floor = None;
        }
    }

    /// Returns `true` when currently running in live direct rate-hold override mode.
    pub fn is_direct_rate(&self) -> bool {
        self.live_direct_rate.is_some()
    }

    /// Switches back to cascaded value-hold mode, latching the latest measured `value_region` reading.
    pub fn latch_current_value(&mut self) {
        self.live_direct_rate = None;
        self.rate_floor = None;
        self.level_off_capture = self.cfg.target.is_none() && !self.cfg.direct_rate;
        self.bypass_jump_guard = false;
        if let Some(v) = self.last_value {
            self.active_target = v;
            self.latched_target = Some(v);
        }
    }

    /// Switches to holding a fixed `target` on a different measurement source (e.g. secondary
    /// monitor region), clearing the jump-guard baseline and bypassing step-jump rejection
    /// (since terrain/clearance readouts can legitimately step across cliffs/structures).
    pub fn switch_source_target(&mut self, target: f32) {
        self.live_direct_rate = None;
        self.rate_floor = None;
        self.level_off_capture = false;
        self.bypass_jump_guard = true;
        self.active_target = target;
        self.latched_target = Some(target);
        self.last_value = None;
    }

    /// Switches back to primary-source latched value-hold after using a secondary source,
    /// clearing the jump-guard baseline and latching the next valid reading.
    pub fn switch_source_latch(&mut self) {
        self.live_direct_rate = None;
        self.rate_floor = None;
        self.level_off_capture = self.cfg.target.is_none() && !self.cfg.direct_rate;
        self.bypass_jump_guard = false;
        self.latched_target = None;
        self.last_value = None;
    }

    /// Clears only the jump-guard baseline (e.g. when returning from a secondary source to direct rate).
    pub fn clear_jump_baseline(&mut self) {
        self.bypass_jump_guard = false;
        self.last_value = None;
    }

    /// Attempts to arm using the initial HUD `value` reading.
    pub fn try_arm(&mut self, value: Option<f32>) -> Result<(), &'static str> {
        let Some(v) = value else {
            return Err("initial HUD value unreadable");
        };
        if !v.is_finite() || v < self.cfg.arm_min || v > self.cfg.arm_max {
            return Err("initial HUD value outside arm_min..=arm_max");
        }
        self.active_target = match self.cfg.target {
            Some(t) => t,
            None => *self.latched_target.get_or_insert(v),
        };
        // Never level-off-capture over an explicit secondary-source target (`switch_source_target`),
        // otherwise a cold-start single-press monitor hold would latch the current altitude instead.
        self.level_off_capture = self.cfg.target.is_none()
            && !self.cfg.direct_rate
            && self.live_direct_rate.is_none()
            && !self.bypass_jump_guard;
        self.armed = true;
        self.last_value = Some(v);
        if self.live_direct_rate.is_some_and(|r| r > 0.0) && !self.cfg.direct_rate {
            self.rate_floor = Some(v);
        }
        self.est_rate = 0.0;
        self.last_measured_rate = None;
        self.est_accel = 0.0;
        self.integral = 0.0;
        self.bad_frames = 0;
        Ok(())
    }

    /// Resets internal state and disarms the controller.
    pub fn disarm(&mut self) {
        self.armed = false;
        self.level_off_capture = false;
        self.bypass_jump_guard = false;
        self.last_value = None;
        self.est_rate = 0.0;
        self.last_measured_rate = None;
        self.est_accel = 0.0;
        self.integral = 0.0;
        self.bad_frames = 0;
    }

    /// Advances the controller by one control tick of duration `dt_s` seconds.
    ///
    /// - `value`: primary HUD numeric readout (e.g. integer altitude).
    /// - `direct_rate`: optional secondary HUD rate readout (e.g. 0.1 m/s VSI).
    pub fn step(&mut self, value: Option<f32>, direct_rate: Option<f32>, dt_s: f32) -> StepOutcome {
        if !self.armed {
            return StepOutcome::Disarmed("not armed");
        }
        let dt = dt_s.max(1e-3);

        // 1. Validate primary value & single-frame jump guard (bypassed on secondary monitor sources).
        let valid_value = value.filter(|v| {
            v.is_finite()
                && (self.bypass_jump_guard
                    || self
                        .last_value
                        .is_none_or(|prev| (*v - prev).abs() <= self.cfg.max_value_jump))
        });

        let Some(v) = valid_value else {
            self.bad_frames += 1;
            if self.bad_frames >= self.cfg.max_bad_frames {
                self.disarm();
                if self.cfg.rearm_on_occlusion {
                    return StepOutcome::Occluded;
                }
                return StepOutcome::Disarmed("too many consecutive unreadable/glitch HUD frames");
            }
            return StepOutcome::HoldLast;
        };

        // 2. Check optional upper safety ceiling.
        if let Some(ceiling) = self.cfg.disarm_above {
            if v > ceiling {
                self.disarm();
                return StepOutcome::Disarmed("value exceeded disarm_above ceiling");
            }
        }

        // 3. Determine measured rate: prefer direct HUD rate readout, fall back to filtered derivative.
        let prev = self.last_value.unwrap_or(v);
        let raw_deriv = (v - prev) / dt;
        self.est_rate = 0.35 * raw_deriv + 0.65 * self.est_rate;
        self.last_value = Some(v);
        self.bad_frames = 0;

        // If `switch_source_latch` cleared `latched_target`, latch this first reading now.
        if self.live_direct_rate.is_none()
            && self.cfg.target.is_none()
            && self.latched_target.is_none()
        {
            self.active_target = v;
            self.latched_target = Some(v);
        }

        let (measured_rate, rate_err) = if let Some(base_rate) = self.live_direct_rate {
            // Live direct rate-hold mode (e.g. from `mode_signals`): prefer `direct_rate` if available;
            // on a single missed rate frame, hold `last_measured_rate` before falling back to `est_rate`
            // so a 1-frame OCR glitch never causes a sudden thrust/pitch drop.
            let measured_rate = if self.cfg.direct_rate {
                v
            } else {
                direct_rate
                    .filter(|r| r.is_finite())
                    .or(self.last_measured_rate)
                    .unwrap_or(self.est_rate)
            };
            // Floor guard for positive rate modes: if a maneuver dips below the starting value,
            // boost the commanded climb rate (up to max_pos_rate) to recover immediately.
            let target_rate = if let Some(floor) = self.rate_floor {
                let deficit = (floor - v).max(0.0);
                (base_rate + deficit * self.cfg.flare_gain).min(self.cfg.max_pos_rate)
            } else {
                base_rate
            };
            (measured_rate, target_rate - measured_rate)
        } else if self.cfg.direct_rate {
            // Direct rate-hold mode: `value_region` already reports the controlled rate (e.g. VSI).
            (v, self.active_target - v)
        } else {
            let measured_rate = direct_rate
                .filter(|r| r.is_finite())
                .or(self.last_measured_rate)
                .unwrap_or(self.est_rate);

            // 4. Outer proportional flare curve: target_rate = clamp((target - v) * flare_gain, -max_neg, +max_pos).
            // When latching from an active climb (`measured_rate > 0.5`), level off at 0 m/s and
            // ride `active_target` up to the apex so we never plunge back down after leveling off.
            let target_rate = if self.level_off_capture {
                if measured_rate > 0.5 {
                    self.active_target = v;
                    self.latched_target = Some(v);
                    0.0
                } else {
                    self.level_off_capture = false;
                    let error = self.active_target - v;
                    (error * self.cfg.flare_gain)
                        .clamp(-self.cfg.max_neg_rate, self.cfg.max_pos_rate)
                }
            } else {
                let error = self.active_target - v;
                (error * self.cfg.flare_gain).clamp(-self.cfg.max_neg_rate, self.cfg.max_pos_rate)
            };

            (measured_rate, target_rate - measured_rate)
        };

        // Filtered derivative of measured rate (acceleration damping on measurement, no derivative kick).
        if let Some(prev_rate) = self.last_measured_rate {
            let raw_accel = (measured_rate - prev_rate) / dt;
            self.est_accel = 0.40 * raw_accel + 0.60 * self.est_accel;
        }
        self.last_measured_rate = Some(measured_rate);

        // 5. Inner PID rate controller with conditional-integration anti-windup.
        let p_term = self.cfg.kp * rate_err;
        let d_term = -self.cfg.kd * self.est_accel;
        let candidate_integral = self.integral + rate_err * dt;
        let unclamped = p_term + d_term + self.cfg.ki * candidate_integral;
        let clamped = unclamped.clamp(self.cfg.min_output, self.cfg.max_output);

        let pushing_into_saturation = (clamped >= self.cfg.max_output && rate_err > 0.0)
            || (clamped <= self.cfg.min_output && rate_err < 0.0);
        if !pushing_into_saturation {
            self.integral = candidate_integral;
        }

        let offset = if self.cfg.invert { -clamped } else { clamped };
        StepOutcome::Command {
            offset,
            ttl_ms: self.cfg.ttl_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::Region;

    fn sample_cfg() -> AxisHoldConfig {
        AxisHoldConfig {
            signal: Some("sea_skimmer".into()),
            mode_signals: std::collections::BTreeMap::new(),
            rate_steps: None,
            double_tap: None,
            monitor_signals: std::collections::BTreeMap::new(),
            axis: "joy_axis:ABS_Y".into(),
            invert: false,
            direct_rate: false,
            value_region: Region {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            },
            value_field: None,
            rate_region: Some(Region {
                x: 110,
                y: 0,
                w: 80,
                h: 30,
            }),
            rate_field: None,
            value_strip_prefix: 0,
            value_strip_suffix: 0,
            rate_strip_prefix: 0,
            rate_strip_suffix: 0,
            mask: None,
            glyphs_dir: PathBuf::from("templates/digits"),
            min_glyph_score: 0.5,
            target: Some(10.0),
            alt_target: None,
            alt_target_signal: None,
            disarm_signals: Vec::new(),
            arm_min: 2.0,
            arm_max: 100.0,
            disarm_above: Some(150.0),
            arm_axis_min: None,
            arm_axis_max: None,
            disarm_axis_delta: None,
            hold_below: None,
            flare_gain: 0.30,
            max_neg_rate: 12.0,
            max_pos_rate: 18.0,
            kp: 0.015,
            ki: 0.015,
            kd: 0.0,
            min_output: -0.15,
            max_output: 0.25,
            poll_hz: 20,
            ttl_ms: 250,
            max_value_jump: 25.0,
            max_bad_frames: 3,
            rearm_on_occlusion: false,
            failsafe_axis_value: None,
            search_y_margin: 0,
        }
    }

    #[test]
    fn arming_gate_enforces_range_and_readability() {
        let mut ctrl = AxisHoldController::new(sample_cfg());
        assert!(ctrl.try_arm(None).is_err());
        assert!(ctrl.try_arm(Some(101.0)).is_err());
        assert!(ctrl.try_arm(Some(1.0)).is_err());
        assert!(!ctrl.is_armed());

        assert!(ctrl.try_arm(Some(100.0)).is_ok());
        assert!(ctrl.is_armed());
    }

    #[test]
    fn simulated_sea_skimmer_descends_from_100m_and_holds_10m_without_water_impact() {
        let cfg = sample_cfg();
        let mut ctrl = AxisHoldController::new(cfg.clone());
        ctrl.try_arm(Some(100.0)).unwrap();

        // Simple vertical flight dynamics at ~180 m/s (~650 km/h):
        // pitch offset commands vertical acceleration toward a steady V/S (~80 m/s per unit stick),
        // with a small nose-heavy trim bias (-0.02) to verify the PI integrator auto-trims it out.
        let dt = 1.0 / (cfg.poll_hz as f32);
        let mut alt = 100.0f32;
        let mut vs = 0.0f32;
        let mut min_alt = alt;

        for _ in 0..400 {
            // Simulate quantized integer altimeter + 0.1 m/s VSI readout!
            let hud_alt = alt.round();
            let hud_vsi = (vs * 10.0).round() / 10.0;

            let StepOutcome::Command { offset, ttl_ms } =
                ctrl.step(Some(hud_alt), Some(hud_vsi), dt)
            else {
                panic!("expected active command during normal flight");
            };
            assert_eq!(ttl_ms, 250);
            assert!(
                (cfg.min_output..=cfg.max_output).contains(&offset),
                "offset {offset} exceeded clamps"
            );

            // First-order pitch-to-V/S plant with trim bias.
            let target_plant_vs = (offset - 0.02) * 120.0;
            vs += (target_plant_vs - vs) * (dt / 0.4);
            alt += vs * dt;
            min_alt = min_alt.min(alt);
        }

        // Must never dip dangerously close to the water and must settle cleanly near 10m!
        assert!(
            min_alt > 7.5,
            "overshot too close to water: min_alt={min_alt:.2}m"
        );
        assert!(
            (alt - 10.0).abs() < 0.75,
            "did not settle near 10m: final alt={alt:.2}m, vs={vs:.2}m/s"
        );
    }

    #[test]
    fn jump_guard_and_consecutive_bad_frames_trigger_safety_disarm() {
        let mut ctrl = AxisHoldController::new(sample_cfg());
        ctrl.try_arm(Some(30.0)).unwrap();

        // Frame 1: impossible jump (+50m in 50ms) -> HoldLast (bad_frames = 1).
        assert_eq!(
            ctrl.step(Some(80.0), Some(0.0), 0.05),
            StepOutcome::HoldLast
        );
        // Frame 2: unreadable HUD -> HoldLast (bad_frames = 2).
        assert_eq!(ctrl.step(None, None, 0.05), StepOutcome::HoldLast);
        // Frame 3: still unreadable -> Disarmed (bad_frames = 3 >= max_bad_frames).
        assert!(matches!(
            ctrl.step(None, None, 0.05),
            StepOutcome::Disarmed(_)
        ));
        assert!(!ctrl.is_armed());
    }

    #[test]
    fn ceiling_disarm_and_invert_flag_work() {
        let mut cfg = sample_cfg();
        cfg.invert = true;
        let mut ctrl = AxisHoldController::new(cfg);
        ctrl.try_arm(Some(50.0)).unwrap();

        // Above target (50m > 10m) wants negative rate -> negative unclamped output -> inverted to positive!
        let StepOutcome::Command { offset, .. } = ctrl.step(Some(50.0), Some(0.0), 0.05) else {
            panic!("expected command");
        };
        assert!(
            offset > 0.0,
            "expected inverted positive offset, got {offset}"
        );

        // Climb above disarm_above (150m) in gradual steps -> auto-disarms.
        let mut alt = 50.0;
        let mut disarmed = false;
        while alt <= 160.0 {
            alt += 20.0;
            if matches!(
                ctrl.step(Some(alt), Some(15.0), 0.05),
                StepOutcome::Disarmed(_)
            ) {
                disarmed = true;
                break;
            }
        }
        assert!(disarmed, "expected ceiling auto-disarm above 150m");
    }

    #[test]
    fn rearm_on_occlusion_pauses_cleanly_while_ceiling_still_hard_disarms() {
        let mut cfg = sample_cfg();
        cfg.rearm_on_occlusion = true;
        let mut ctrl = AxisHoldController::new(cfg);
        ctrl.try_arm(Some(30.0)).unwrap();

        assert_eq!(ctrl.step(None, None, 0.05), StepOutcome::HoldLast);
        assert_eq!(ctrl.step(None, None, 0.05), StepOutcome::HoldLast);
        assert_eq!(ctrl.step(None, None, 0.05), StepOutcome::Occluded);
        assert!(!ctrl.is_armed());

        // Re-arms cleanly once readable value returns in range.
        assert!(ctrl.try_arm(Some(20.0)).is_ok());
        assert!(ctrl.is_armed());

        // Ceiling breach still hard-disarms even with rearm_on_occlusion=true.
        let mut alt = 20.0;
        let mut hard_disarmed = false;
        while alt <= 160.0 {
            alt += 20.0;
            if matches!(
                ctrl.step(Some(alt), Some(15.0), 0.05),
                StepOutcome::Disarmed(_)
            ) {
                hard_disarmed = true;
                break;
            }
        }
        assert!(hard_disarmed, "expected ceiling hard-disarm");
    }

    #[test]
    fn live_set_target_switches_setpoint_without_disarming() {
        let mut ctrl = AxisHoldController::new(sample_cfg());
        ctrl.try_arm(Some(15.0)).unwrap();
        assert!(matches!(
            ctrl.step(Some(15.0), Some(0.0), 0.05),
            StepOutcome::Command { .. }
        ));
        ctrl.set_target(6.0);
        assert!(ctrl.is_armed());
        let StepOutcome::Command { offset, .. } = ctrl.step(Some(15.0), Some(0.0), 0.05) else {
            panic!("expected command after target switch");
        };
        assert!(
            offset < 0.0,
            "switching target to 6.0 from 15.0 should command descent"
        );
    }

    #[test]
    fn omitted_target_latches_initial_value_and_preserves_it_across_occlusion() {
        let mut cfg = sample_cfg();
        cfg.target = None;
        cfg.arm_max = 10_000.0;
        cfg.disarm_above = None;
        cfg.rearm_on_occlusion = true;
        let mut ctrl = AxisHoldController::new(cfg);

        ctrl.try_arm(Some(3500.0)).unwrap();
        assert!((ctrl.active_target() - 3500.0).abs() < 1e-4);

        // Occlude for max_bad_frames -> Occluded, then recover at 3520.0 -> still targets 3500.0!
        assert_eq!(ctrl.step(None, None, 0.05), StepOutcome::HoldLast);
        assert_eq!(ctrl.step(None, None, 0.05), StepOutcome::HoldLast);
        assert_eq!(ctrl.step(None, None, 0.05), StepOutcome::Occluded);
        ctrl.try_arm(Some(3520.0)).unwrap();
        assert!((ctrl.active_target() - 3500.0).abs() < 1e-4);
    }

    #[test]
    fn direct_rate_mode_holds_zero_and_tracks_live_rate_targets() {
        let mut cfg = sample_cfg();
        cfg.direct_rate = true;
        cfg.rate_region = None;
        cfg.target = Some(0.0);
        cfg.arm_min = -50.0;
        cfg.arm_max = 50.0;
        cfg.disarm_above = None;
        cfg.kp = 0.05;
        cfg.ki = 0.03;
        cfg.min_output = -0.60;
        cfg.max_output = 0.60;

        let mut ctrl = AxisHoldController::new(cfg);
        ctrl.try_arm(Some(-3.0)).unwrap();

        // Simple vertical velocity plant: dv/dt = 8.0 * throttle_offset - 0.5 * v.
        let mut vsi = -3.0_f32;
        let dt = 0.05_f32;
        for _ in 0..240 {
            let StepOutcome::Command { offset, .. } = ctrl.step(Some(vsi), None, dt) else {
                panic!("expected Command in direct_rate hover");
            };
            vsi += (8.0 * offset - 0.5 * vsi) * dt;
        }
        assert!(
            vsi.abs() < 0.15,
            "expected VSI to settle near 0.0 m/s, got {vsi:.2}"
        );

        // Switch live target to -2.0 m/s without disarming.
        ctrl.set_target(-2.0);
        for _ in 0..240 {
            let StepOutcome::Command { offset, .. } = ctrl.step(Some(vsi), None, dt) else {
                panic!("expected Command during -2.0 m/s descent");
            };
            vsi += (8.0 * offset - 0.5 * vsi) * dt;
        }
        assert!(
            (vsi - (-2.0)).abs() < 0.2,
            "expected VSI to settle near -2.0 m/s, got {vsi:.2}"
        );
    }

    #[test]
    fn hybrid_latch_and_direct_rate_switching_holds_latched_altitude() {
        let mut cfg = sample_cfg();
        cfg.target = None;
        cfg.arm_min = -5.0;
        cfg.arm_max = 10_000.0;
        cfg.disarm_above = None;
        cfg.flare_gain = 0.40;
        cfg.kp = 0.05;
        cfg.ki = 0.025;
        cfg.min_output = -0.60;
        cfg.max_output = 0.60;

        let mut ctrl = AxisHoldController::new(cfg);
        // Arm in latch mode at 100.0 m ASL -> latches 100.0 m.
        ctrl.try_arm(Some(100.0)).unwrap();
        assert!((ctrl.active_target() - 100.0).abs() < 1e-4);

        // If altitude dips to 98.0 m at 0 m/s VSI, controller commands positive climb throttle.
        let StepOutcome::Command { offset, .. } = ctrl.step(Some(98.0), Some(0.0), 0.05) else {
            panic!("expected climb command");
        };
        assert!(offset > 0.0, "dip below latched ASL should command climb");

        // Switch to direct -2.0 m/s descent -> commands negative throttle even while below 100 m.
        ctrl.set_direct_rate(-2.0);
        assert!(ctrl.is_direct_rate());
        let StepOutcome::Command { offset, .. } = ctrl.step(Some(95.0), Some(0.0), 0.05) else {
            panic!("expected descent command");
        };
        assert!(offset < 0.0, "direct -2.0 m/s should command descent");

        // Latch again at 95.0 m -> active target updates to 95.0 m!
        ctrl.latch_current_value();
        assert!(!ctrl.is_direct_rate());
        assert!((ctrl.active_target() - 95.0).abs() < 1e-4);

        // Switch to direct +2.0 m/s climb -> latches 95.0 m floor; dipping below 95.0 m boosts climb!
        ctrl.set_direct_rate(2.0);
        let StepOutcome::Command {
            offset: at_floor, ..
        } = ctrl.step(Some(95.0), Some(2.0), 0.05)
        else {
            panic!("expected command at floor");
        };
        let StepOutcome::Command {
            offset: below_floor,
            ..
        } = ctrl.step(Some(90.0), Some(2.0), 0.05)
        else {
            panic!("expected boosted command below floor");
        };
        assert!(
            below_floor > at_floor,
            "dipping below starting climb altitude should boost climb command ({below_floor} > {at_floor})"
        );
    }

    #[test]
    fn latch_during_climb_captures_apex_without_pulling_back_down() {
        let mut cfg = sample_cfg();
        cfg.target = None;
        cfg.arm_min = -5.0;
        cfg.arm_max = 10_000.0;
        cfg.disarm_above = None;

        let mut ctrl = AxisHoldController::new(cfg);
        // Engage hover while climbing at +8 m/s at 200m -> rides target up to apex (208m).
        ctrl.try_arm(Some(200.0)).unwrap();
        let _ = ctrl.step(Some(204.0), Some(6.0), 0.05);
        assert!((ctrl.active_target() - 204.0).abs() < 1e-4);
        let _ = ctrl.step(Some(208.0), Some(1.5), 0.05);
        assert!((ctrl.active_target() - 208.0).abs() < 1e-4);
        // Once VSI settles <= 0.5 m/s, freezes apex at 208m and does not drift upward further.
        let _ = ctrl.step(Some(208.0), Some(0.2), 0.05);
        let _ = ctrl.step(Some(212.0), Some(1.0), 0.05);
        assert!((ctrl.active_target() - 208.0).abs() < 1e-4);
    }

    #[test]
    fn cold_start_monitor_target_is_not_overwritten_by_level_off_capture() {
        let mut cfg = sample_cfg();
        cfg.target = None;
        cfg.arm_min = -5.0;
        cfg.arm_max = 10_000.0;
        cfg.disarm_above = None;

        let mut ctrl = AxisHoldController::new(cfg);
        // Single-press engage straight onto a secondary (radar-alt) source while climbing.
        ctrl.switch_source_target(40.0);
        ctrl.try_arm(Some(200.0)).unwrap();
        let _ = ctrl.step(Some(120.0), Some(6.0), 0.05);
        assert!((ctrl.active_target() - 40.0).abs() < 1e-4);
        let _ = ctrl.step(Some(125.0), Some(6.0), 0.05);
        assert!((ctrl.active_target() - 40.0).abs() < 1e-4);
    }
}
