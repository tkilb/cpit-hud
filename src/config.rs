//! YAML configuration for `cpit-hud` HUD regions, templates, and signal rules.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Screen capture rectangle in compositor logical pixels (`grim -g "x,y wxh"`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Region {
    /// Formats as a `grim` geometry string (`"<x>,<y> <w>x<h>"`).
    pub fn grim_geometry(&self) -> String {
        format!("{},{} {}x{}", self.x, self.y, self.w, self.h)
    }

    /// Returns a copy of this region shifted by `(dx, dy)`.
    pub fn offset(&self, dx: i32, dy: i32) -> Region {
        Region {
            x: self.x + dx,
            y: self.y + dy,
            w: self.w,
            h: self.h,
        }
    }

    /// Returns the smallest bounding rectangle containing both `self` and `other`.
    pub fn union(&self, other: Region) -> Region {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.w as i32).max(other.x + other.w as i32);
        let y1 = (self.y + self.h as i32).max(other.y + other.h as i32);
        Region {
            x: x0,
            y: y0,
            w: (x1 - x0).max(1) as u32,
            h: (y1 - y0).max(1) as u32,
        }
    }

    /// Parses `"x,y,w,h"` or `"x,y wxh"` geometry strings from CLI flags.
    pub fn parse(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        let parts: Vec<&str> = if trimmed.contains(' ') {
            let (pos, size) = trimmed
                .split_once(' ')
                .ok_or_else(|| format!("invalid region '{s}'"))?;
            let (x, y) = pos
                .split_once(',')
                .ok_or_else(|| format!("invalid region position '{pos}'"))?;
            let (w, h) = size
                .split_once('x')
                .ok_or_else(|| format!("invalid region size '{size}'"))?;
            vec![x.trim(), y.trim(), w.trim(), h.trim()]
        } else {
            trimmed.split(',').map(str::trim).collect()
        };

        if parts.len() != 4 {
            return Err(format!(
                "invalid region '{s}': expected 'x,y,w,h' or 'x,y wxh'"
            ));
        }
        let x: i32 = parts[0]
            .parse()
            .map_err(|_| format!("invalid x '{}'", parts[0]))?;
        let y: i32 = parts[1]
            .parse()
            .map_err(|_| format!("invalid y '{}'", parts[1]))?;
        let w: u32 = parts[2]
            .parse()
            .map_err(|_| format!("invalid w '{}'", parts[2]))?;
        let h: u32 = parts[3]
            .parse()
            .map_err(|_| format!("invalid h '{}'", parts[3]))?;
        if w == 0 || h == 0 {
            return Err("region width and height must be > 0".into());
        }
        Ok(Self { x, y, w, h })
    }
}

/// Color thresholding parameters for extracting HUD icons/labels into a binary mask.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorMaskConfig {
    /// Minimum green channel intensity (`0..=255`).
    #[serde(default = "default_min_green")]
    pub min_green: u8,
    /// Required green dominance over red and blue (`g >= r + d && g >= b + d`).
    #[serde(default = "default_green_dominance")]
    pub green_dominance: u8,
}

impl Default for ColorMaskConfig {
    fn default() -> Self {
        Self {
            min_green: default_min_green(),
            green_dominance: default_green_dominance(),
        }
    }
}

const fn default_min_green() -> u8 {
    120
}

const fn default_green_dominance() -> u8 {
    35
}

const fn default_min_score() -> f32 {
    0.45
}

const fn default_tap_ms() -> u32 {
    40
}

const fn default_switch_wait_ms() -> u64 {
    120
}

const fn default_max_cycles() -> u32 {
    2
}

const fn default_true() -> bool {
    true
}

const fn default_min_glyph_score() -> f32 {
    0.50
}

const fn default_flare_gain() -> f32 {
    0.30
}

const fn default_max_neg_rate() -> f32 {
    12.0
}

const fn default_max_pos_rate() -> f32 {
    18.0
}

const fn default_kp() -> f32 {
    0.012
}

const fn default_ki() -> f32 {
    0.012
}

const fn default_min_output() -> f32 {
    -0.15
}

const fn default_max_output() -> f32 {
    0.25
}

const fn default_poll_hz() -> u32 {
    20
}

const fn default_axis_ttl_ms() -> u32 {
    250
}

const fn default_max_value_jump() -> f32 {
    25.0
}

const fn default_max_bad_frames() -> u32 {
    3
}

/// Generic closed-loop HUD numeric controller driving an additive CPit virtual axis offset.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AxisHoldConfig {
    /// CPit `signal:<name>` that arms/runs this controller while active and disarms on off.
    pub signal: String,
    /// CPit virtual axis target (e.g. `joy_axis:ABS_Y`).
    pub axis: String,
    /// Invert output sign if positive axis values reduce the measured HUD value.
    #[serde(default)]
    pub invert: bool,
    /// Primary HUD numeric region (e.g. integer altimeter).
    pub value_region: Region,
    /// Optional number of leading non-numeric spans to strip from `value_region` (e.g. `2` for `R[15m]`).
    #[serde(default)]
    pub value_strip_prefix: usize,
    /// Optional number of trailing non-numeric spans to strip from `value_region` (e.g. `1` for `17m`).
    #[serde(default)]
    pub value_strip_suffix: usize,
    /// Optional secondary HUD numeric region for direct rate-of-change readout (e.g. VSI in 0.1 m/s).
    #[serde(default)]
    pub rate_region: Option<Region>,
    /// Optional number of leading non-numeric spans to strip from `rate_region`.
    #[serde(default)]
    pub rate_strip_prefix: usize,
    /// Optional number of trailing non-numeric spans to strip from `rate_region` (e.g. `3` for `+1.0m/s`).
    #[serde(default)]
    pub rate_strip_suffix: usize,
    /// Optional color mask override (defaults to top-level `mask`).
    #[serde(default)]
    pub mask: Option<ColorMaskConfig>,
    /// Directory containing glyph `.ppm` templates (`0.ppm`..`9.ppm`, optional `minus.ppm`, `plus.ppm`, `dot.ppm`).
    pub glyphs_dir: PathBuf,
    /// Minimum per-glyph IoU score (`0.0..=1.0`).
    #[serde(default = "default_min_glyph_score")]
    pub min_glyph_score: f32,
    /// Desired target value (e.g. `10.0`). Omit (`None`) to latch the initial HUD value on arm ("cruise hold").
    #[serde(default)]
    pub target: Option<f32>,
    /// Optional alternate target value toggled on the fly via `alt_target_signal` while active.
    #[serde(default)]
    pub alt_target: Option<f32>,
    /// Optional CPit `signal:<name>` whose rising edge toggles between `target` and `alt_target` while active.
    #[serde(default)]
    pub alt_target_signal: Option<String>,
    /// Optional list of CPit `signal:<name>` names whose rising edge immediately hard-disarms
    /// and zeroes this controller (e.g. stick breakout override).
    #[serde(default)]
    pub disarm_signals: Vec<String>,
    /// Minimum value allowed to arm when signal turns on.
    pub arm_min: f32,
    /// Maximum value allowed to arm when signal turns on.
    pub arm_max: f32,
    /// Optional upper safety ceiling: auto-disarms if exceeded while active.
    #[serde(default)]
    pub disarm_above: Option<f32>,
    /// Proportional flare gain (`target_rate = clamp((target - value) * flare_gain, -max_neg_rate, max_pos_rate)`).
    #[serde(default = "default_flare_gain")]
    pub flare_gain: f32,
    /// Maximum negative rate magnitude (e.g. max descent speed in m/s, positive number).
    #[serde(default = "default_max_neg_rate")]
    pub max_neg_rate: f32,
    /// Maximum positive rate magnitude (e.g. max climb recovery speed in m/s, positive number).
    #[serde(default = "default_max_pos_rate")]
    pub max_pos_rate: f32,
    /// Inner rate-loop proportional gain (`output_units / rate_unit`).
    #[serde(default = "default_kp")]
    pub kp: f32,
    /// Inner rate-loop integral gain (`output_units / (rate_unit * s)`).
    #[serde(default = "default_ki")]
    pub ki: f32,
    /// Lower normalized axis output clamp (in `-1.0..=1.0`, before `invert`).
    #[serde(default = "default_min_output")]
    pub min_output: f32,
    /// Upper normalized axis output clamp (in `-1.0..=1.0`, before `invert`).
    #[serde(default = "default_max_output")]
    pub max_output: f32,
    /// Control loop poll frequency in Hz (`1..=60`).
    #[serde(default = "default_poll_hz")]
    pub poll_hz: u32,
    /// Deadman TTL sent to CPit with every `axis_offset` update (ms, `50..=5000`).
    #[serde(default = "default_axis_ttl_ms")]
    pub ttl_ms: u32,
    /// Single-frame value delta above which a reading is rejected as a HUD glitch/misread.
    #[serde(default = "default_max_value_jump")]
    pub max_value_jump: f32,
    /// Consecutive unreadable/glitch frames before safety auto-disarm.
    #[serde(default = "default_max_bad_frames")]
    pub max_bad_frames: u32,
    /// When `true`, losing HUD readability (`max_bad_frames`) zeroes the axis and enters
    /// low-rate standby, automatically re-arming once the HUD returns within `arm_min..=arm_max`
    /// while the signal remains active. Ceiling disarms (`disarm_above`) still hard-disarm.
    #[serde(default)]
    pub rearm_on_occlusion: bool,
}

/// Action to run when a named CPit `signal:<name>` transitions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalRule {
    /// Target HUD state name (must exist in `states`).
    pub want_state: String,
    /// When `true` (default), holds `deploy_key` while the signal is active and releases it on signal off.
    #[serde(default = "default_true")]
    pub deploy_on_hold: bool,
}

/// Top-level `cpit-hud` YAML configuration.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HudConfig {
    /// Optional CPit profile filter (only act when this profile is active).
    #[serde(default)]
    pub profile: Option<String>,
    /// When `true`, interpret all capture regions relative to the focused compositor window's
    /// `(x, y)` origin (via `hyprctl activewindow -j`), so HUD capture works identically in
    /// fullscreen and tiled/windowed modes.
    #[serde(default)]
    pub window_relative: bool,
    /// Screen region to capture with `grim` for discrete state-sync (optional when only `axis_holds` is used).
    #[serde(default)]
    pub region: Option<Region>,
    /// Color mask thresholds for separating HUD foreground from background.
    #[serde(default)]
    pub mask: ColorMaskConfig,
    /// Minimum IoU similarity score (`0.0..=1.0`) required to recognize a discrete state.
    #[serde(default = "default_min_score")]
    pub min_score: f32,
    /// CPit target string to cycle/toggle the HUD mode (e.g. `key:KEY_V`).
    #[serde(default)]
    pub cycle_key: Option<String>,
    /// Optional CPit target string to deploy/activate (e.g. `key:KEY_X`).
    #[serde(default)]
    pub deploy_key: Option<String>,
    /// Pulse duration in ms for `cycle_key`.
    #[serde(default = "default_tap_ms")]
    pub tap_ms: u32,
    /// Wait time in ms after tapping `cycle_key` before re-checking the HUD.
    #[serde(default = "default_switch_wait_ms")]
    pub switch_wait_ms: u64,
    /// Maximum number of `cycle_key` taps per trigger to avoid infinite loops.
    #[serde(default = "default_max_cycles")]
    pub max_cycles: u32,
    /// Map of `<state_name> -> <path to .ppm template>` (relative paths resolve from config file dir).
    #[serde(default)]
    pub states: BTreeMap<String, PathBuf>,
    /// Map of `<cpit_signal_name> -> SignalRule`.
    #[serde(default)]
    pub signals: BTreeMap<String, SignalRule>,
    /// Optional map of `<controller_name> -> AxisHoldConfig` for closed-loop HUD numeric controllers.
    #[serde(default)]
    pub axis_holds: BTreeMap<String, AxisHoldConfig>,
}

impl HudConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
        let mut cfg: Self = serde_yaml_ng::from_str(&text)
            .map_err(|e| format!("failed to parse '{}': {e}", path.display()))?;

        let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
        for tpl_path in cfg.states.values_mut() {
            if tpl_path.is_relative() {
                *tpl_path = base_dir.join(&*tpl_path);
            }
        }
        for hold in cfg.axis_holds.values_mut() {
            if hold.glyphs_dir.is_relative() {
                hold.glyphs_dir = base_dir.join(&hold.glyphs_dir);
            }
        }

        if !cfg.signals.is_empty() {
            if cfg.region.is_none() {
                return Err("config has `signals` but no `region` is configured".into());
            }
            if cfg.cycle_key.is_none() {
                return Err("config has `signals` but no `cycle_key` is configured".into());
            }
        }

        for (sig_name, rule) in &cfg.signals {
            if !cfg.states.contains_key(&rule.want_state) {
                return Err(format!(
                    "signal '{sig_name}' references unknown state '{}'",
                    rule.want_state
                ));
            }
            if rule.deploy_on_hold && cfg.deploy_key.is_none() {
                return Err(format!(
                    "signal '{sig_name}' has deploy_on_hold=true but no deploy_key is configured"
                ));
            }
        }

        for (name, hold) in &cfg.axis_holds {
            if hold.arm_min > hold.arm_max {
                return Err(format!(
                    "axis_holds.{name}: arm_min ({}) must be <= arm_max ({})",
                    hold.arm_min, hold.arm_max
                ));
            }
            if hold.min_output > hold.max_output
                || !(-1.0..=1.0).contains(&hold.min_output)
                || !(-1.0..=1.0).contains(&hold.max_output)
            {
                return Err(format!(
                    "axis_holds.{name}: min_output..=max_output ({}..={}) must lie in -1.0..=1.0",
                    hold.min_output, hold.max_output
                ));
            }
            if hold.poll_hz == 0 || hold.poll_hz > 60 {
                return Err(format!(
                    "axis_holds.{name}: poll_hz must be in 1..=60, got {}",
                    hold.poll_hz
                ));
            }
            if hold.ttl_ms < 50 || hold.ttl_ms > 5_000 {
                return Err(format!(
                    "axis_holds.{name}: ttl_ms must be in 50..=5000, got {}",
                    hold.ttl_ms
                ));
            }
            if hold.max_neg_rate <= 0.0 || hold.max_pos_rate <= 0.0 {
                return Err(format!(
                    "axis_holds.{name}: max_neg_rate and max_pos_rate must be > 0"
                ));
            }
            if hold.max_bad_frames == 0 {
                return Err(format!("axis_holds.{name}: max_bad_frames must be >= 1"));
            }
            if hold.alt_target.is_some() != hold.alt_target_signal.is_some() {
                return Err(format!(
                    "axis_holds.{name}: alt_target and alt_target_signal must be set together"
                ));
            }
        }

        Ok(cfg)
    }
}
