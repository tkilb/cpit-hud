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

/// Channel-selection mode for [`ColorMaskConfig`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMaskMode {
    /// Green-dominant HUD pixels (`g >= min_green && g >= r + dom && g >= b + dom`).
    #[default]
    Green,
    /// Warm-or-green HUD pixels (green, yellow, orange, red):
    /// `max(r, g) >= min_green && max(r, g) >= b + dom`.
    WarmOrGreen,
}

/// Color thresholding parameters for extracting HUD icons/labels into a binary mask.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorMaskConfig {
    /// Foreground color selection mode (`green` default, or `warm_or_green`).
    #[serde(default)]
    pub mode: ColorMaskMode,
    /// Minimum channel intensity (`0..=255`).
    #[serde(default = "default_min_green")]
    pub min_green: u8,
    /// Required dominance over non-matching channels (`g >= r + d && g >= b + d`, or `max(r, g) >= b + d`).
    #[serde(default = "default_green_dominance")]
    pub green_dominance: u8,
}

impl Default for ColorMaskConfig {
    fn default() -> Self {
        Self {
            mode: ColorMaskMode::Green,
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

const fn default_min_fill_ratio() -> f32 {
    0.70
}

const fn default_return_poll_ms() -> u64 {
    250
}

const fn default_confirm_checks() -> u32 {
    3
}

const fn default_max_wait_ms() -> u64 {
    30_000
}

const fn default_latch_axis_value() -> f32 {
    -1.0
}

const fn default_reconcile_cooldown_ms() -> u64 {
    2_500
}

const fn default_hud_min_fill_ratio() -> f32 {
    0.02
}

const fn default_telemetry_stale_ms() -> u64 {
    1_000
}

const fn default_led_on() -> u32 {
    1
}

/// Generic CPit `signal:<name>` -> local HTTP POST JSON command rule (`http_commands:`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HttpCommandConfig {
    /// Local HTTP endpoint URL (e.g. `http://127.0.0.1:5005/command`).
    pub url: String,
    /// Single JSON payload posted on signal rising edge (mutually exclusive with `bodies`).
    #[serde(default)]
    pub body: Option<serde_json::Value>,
    /// Ordered sequence of JSON payloads posted on signal rising edge (mutually exclusive with `body`).
    #[serde(default)]
    pub bodies: Vec<serde_json::Value>,
    /// Optional telemetry dot-path field checked before posting; if its stringified value
    /// already equals `toggle_when_equals`, posts `toggle_body`/`toggle_bodies` instead.
    #[serde(default)]
    pub toggle_field: Option<String>,
    #[serde(default)]
    pub toggle_when_equals: Option<String>,
    #[serde(default)]
    pub toggle_body: Option<serde_json::Value>,
    #[serde(default)]
    pub toggle_bodies: Vec<serde_json::Value>,
}

const fn default_switch_settle_ms() -> u64 {
    15_000
}

const fn default_switch_poll_ms() -> u64 {
    500
}

const fn default_switch_retry_ms() -> u64 {
    1_000
}

/// Keeps a game state field aligned with a physical switch's last-seen position
/// (`telemetry_switches:`). Each listed CPit signal is the switch position that fires it;
/// the value is the telemetry `field` value that position expects. The signal's
/// `http_commands` entry is replayed when the game disagrees with the switch.
///
/// Enforcement only runs for `settle_ms` after a new session begins (field first appears,
/// or `restart_field` changes), so in-game changes made afterwards are never fought.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySwitchConfig {
    /// Telemetry dot-path field to compare (e.g. `radar`).
    pub field: String,
    /// `<cpit_signal_name> -> expected stringified field value` (e.g. `radar_on: "true"`).
    pub signals: BTreeMap<String, String>,
    /// Optional field whose change marks a new session (e.g. `playerId`, new on every spawn).
    #[serde(default)]
    pub restart_field: Option<String>,
    /// Optional physical switch to read directly. CPit reports only edges, so without this the
    /// position is unknown until the switch first moves.
    #[serde(default)]
    pub physical: Option<PhysicalSwitchConfig>,
    /// Enforcement window after a new session starts (`0` = always reconcile, or `1000..=120000`, default `15000`).
    #[serde(default = "default_switch_settle_ms")]
    pub settle_ms: u64,
    /// Telemetry poll interval (`100..=5000`, default `500`).
    #[serde(default = "default_switch_poll_ms")]
    pub poll_ms: u64,
    /// Minimum gap between repeated corrective posts (`250..=10000`, default `1000`).
    #[serde(default = "default_switch_retry_ms")]
    pub retry_ms: u64,
}

/// An evdev switch whose held key tells its position. Reading key state works while CPit holds
/// an exclusive grab on the device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalSwitchConfig {
    /// Event node, preferably the stable `/dev/input/by-id/...-event-joystick` link.
    pub path: String,
    /// `<evdev key code> -> signal name` for each switch position (names from `signals`).
    pub keys: BTreeMap<u16, String>,
}

/// Generic telemetry-driven CPit `sysfs` LED rule (`telemetry_leds:` list).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryLedConfig {
    /// CPit LED target (`<device_id>.<led_name>`, e.g. `orion2.a-a`).
    pub target: String,
    /// Telemetry JSON dot-path field (e.g. `combatMode`, `gear`, `radar`).
    pub field: String,
    /// Expected stringified JSON value that turns the LED on (e.g. `"aa"`, `"ag"`, `"true"`).
    pub equals: String,
    /// Brightness when matched (default `1`).
    #[serde(default = "default_led_on")]
    pub on: u32,
    /// Brightness when not matched or inactive (default `0`).
    #[serde(default)]
    pub off: u32,
}

/// Optional generic local HTTP SSE JSON telemetry source (e.g. `http://127.0.0.1:5005/stream`).
///
/// When connected and fresh, `axis_holds` with `value_field` read exact floating-point
/// values directly from telemetry with zero screen captures; if disconnected or stale,
/// `cpit-hud` automatically falls back to `grim` HUD OCR.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// Local HTTP SSE stream URL (`http://<host>:<port><path>`).
    pub url: String,
    /// Optional SSE event name filter (default: unnamed `"message"` events).
    #[serde(default)]
    pub event: Option<String>,
    /// Optional dot-path boolean field; when explicitly `false`, telemetry is treated as inactive (e.g. menu).
    #[serde(default)]
    pub active_field: Option<String>,
    /// Maximum age in milliseconds before telemetry is considered stale and falls back to OCR (`100..=30000`, default `1000`).
    #[serde(default = "default_telemetry_stale_ms")]
    pub stale_ms: u64,
}

/// Optional secondary numeric HUD monitor that latches the controlled axis to a fixed
/// normalized value (e.g. `-1.0` for 0% idle) once the monitored readout stays `<= threshold`
/// for `hold_ms` consecutive milliseconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoldBelowConfig {
    /// HUD numeric region to monitor (e.g. secondary altitude/clearance readout).
    pub region: Region,
    /// Optional telemetry JSON dot-path field (e.g. `agl`) used instead of OCR when telemetry is fresh.
    #[serde(default)]
    pub field: Option<String>,
    /// Optional number of leading non-numeric spans to strip (e.g. `2` for `R[1.0m]`).
    #[serde(default)]
    pub strip_prefix: usize,
    /// Optional number of trailing non-numeric spans to strip (e.g. `2` for `m]`).
    #[serde(default)]
    pub strip_suffix: usize,
    /// Threshold value: hold timer runs while `measured <= threshold`.
    pub threshold: f32,
    /// Consecutive duration in ms the reading must stay `<= threshold` before latching.
    pub hold_ms: u64,
    /// Normalized virtual axis value (`-1.0..=1.0`) to hold once latched (default `-1.0`).
    #[serde(default = "default_latch_axis_value")]
    pub latch_axis_value: f32,
    /// Optional conditional minimum floor on the monitored `region` during value-hold (`latch`) mode.
    /// Activated whenever value-hold starts with `monitored >= min_floor`; if `monitored` subsequently
    /// drops below `min_floor`, raises the live target to maintain at least `min_floor`.
    #[serde(default)]
    pub min_floor: Option<f32>,
}

/// Keyword mode for `AxisHoldConfig::mode_signals`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeKeyword {
    /// Latch the current `value_region` reading and hold it via the cascaded value-to-rate loop.
    Latch,
}

/// Target mode for an entry in `AxisHoldConfig::mode_signals`.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ModeTarget {
    /// Hold a direct rate setpoint (e.g. `-2.0` or `2.0`).
    Rate(f32),
    /// Keyword mode (e.g. `latch`).
    Keyword(ModeKeyword),
}

/// Optional stepped rate-encoder configuration on an `AxisHoldConfig`.
///
/// `minus_signal` / `plus_signal` step a live rate setpoint either through an explicit
/// ascending `steps` list (e.g. `[-4.0, -2.0, -1.0, 0.0, 2.0, 4.0, 6.0]`) or uniformly by
/// `step` within `min..=max`. Stepping onto `0.0` transitions into `latch` (value-hold) mode.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RateStepConfig {
    /// CPit `signal:<name>` whose rising edge steps down one notch.
    pub minus_signal: String,
    /// CPit `signal:<name>` whose rising edge steps up one notch.
    pub plus_signal: String,
    /// Optional explicit ascending list of rate steps (overrides `step`/`min`/`max`).
    #[serde(default)]
    pub steps: Vec<f32>,
    /// Positive step size per click when `steps` is empty (e.g. `2.0`).
    #[serde(default)]
    pub step: f32,
    /// Minimum rate clamp when `steps` is empty (e.g. `-6.0`).
    #[serde(default)]
    pub min: f32,
    /// Maximum rate clamp when `steps` is empty (e.g. `6.0`).
    #[serde(default)]
    pub max: f32,
    /// When `true`, stepping onto `0.0` switches to `latch` (value-hold) mode instead of direct `0.0` rate hold.
    #[serde(default)]
    pub zero_latches: bool,
}

impl RateStepConfig {
    /// Returns the next rate after stepping `up` (`true`) or down (`false`) from `current`.
    pub fn next_rate(&self, current: f32, up: bool) -> f32 {
        if !self.steps.is_empty() {
            if up {
                self.steps
                    .iter()
                    .copied()
                    .find(|&v| v > current + 1e-3)
                    .unwrap_or_else(|| *self.steps.last().unwrap())
            } else {
                self.steps
                    .iter()
                    .rev()
                    .copied()
                    .find(|&v| v < current - 1e-3)
                    .unwrap_or_else(|| *self.steps.first().unwrap())
            }
        } else {
            let delta = if up { self.step } else { -self.step };
            (current + delta).clamp(self.min, self.max)
        }
    }
}

/// Optional double-tap rule on a `mode_signals` trigger to target `hold_below.region` directly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DoubleTapConfig {
    /// CPit `signal:<name>` to watch for a double-tap (must also exist in `mode_signals`).
    pub signal: String,
    /// Maximum interval in milliseconds between two rising edges to count as a double-tap.
    pub window_ms: u64,
    /// Target value to hold on `hold_below.region` when double-tapped (e.g. `40.0`).
    pub monitor_target: f32,
}

/// Generic closed-loop HUD numeric controller driving an additive CPit virtual axis offset.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AxisHoldConfig {
    /// Optional CPit `signal:<name>` that arms/runs this controller while active and disarms on off.
    #[serde(default)]
    pub signal: Option<String>,
    /// Optional map of `<cpit_signal_name> -> <target_value | latch>` for idempotent multi-mode arming/switching.
    /// Rising edges arm (if off) or update the live target (if on) without ever toggling off; falling edges are ignored.
    #[serde(default)]
    pub mode_signals: BTreeMap<String, ModeTarget>,
    /// Optional map of `<cpit_signal_name> -> <target>` where a single rising edge directly engages
    /// a hold on `hold_below.region` at the target value (same as a `double_tap` hit, no tap needed).
    #[serde(default)]
    pub monitor_signals: BTreeMap<String, f32>,
    /// Optional stepped rate encoder (`minus_signal` / `plus_signal`) for incremental rate selection.
    #[serde(default)]
    pub rate_steps: Option<RateStepConfig>,
    /// Optional double-tap rule on a mode signal to target `hold_below.region` directly.
    #[serde(default)]
    pub double_tap: Option<DoubleTapConfig>,
    /// CPit virtual axis target (e.g. `joy_axis:ABS_Y`).
    pub axis: String,
    /// Invert output sign if positive axis values reduce the measured HUD value.
    #[serde(default)]
    pub invert: bool,
    /// When `true`, `value_region` directly measures the controlled rate (bypassing the outer flare curve).
    #[serde(default)]
    pub direct_rate: bool,
    /// Primary HUD numeric region (e.g. integer altimeter).
    pub value_region: Region,
    /// Optional telemetry JSON dot-path field for primary value (e.g. `world.y` or `agl`).
    #[serde(default)]
    pub value_field: Option<String>,
    /// Optional number of leading non-numeric spans to strip from `value_region` (e.g. `2` for `R[15m]`).
    #[serde(default)]
    pub value_strip_prefix: usize,
    /// Optional number of trailing non-numeric spans to strip from `value_region` (e.g. `1` for `17m`).
    #[serde(default)]
    pub value_strip_suffix: usize,
    /// Optional secondary HUD numeric region for direct rate-of-change readout (e.g. VSI in 0.1 m/s).
    #[serde(default)]
    pub rate_region: Option<Region>,
    /// Optional telemetry JSON dot-path field for rate-of-change (e.g. `att.vs`).
    #[serde(default)]
    pub rate_field: Option<String>,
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
    /// Optional minimum physical/base axis value (`-1.0..=1.0`, queried from CPit) allowed to arm.
    #[serde(default)]
    pub arm_axis_min: Option<f32>,
    /// Optional maximum physical/base axis value (`-1.0..=1.0`, queried from CPit) allowed to arm.
    #[serde(default)]
    pub arm_axis_max: Option<f32>,
    /// Optional maximum physical/base axis movement (`0.0..=2.0` normalized units) from the armed
    /// position before immediately hard-disarming and zeroing the axis with no auto-rearm.
    #[serde(default)]
    pub disarm_axis_delta: Option<f32>,
    /// Optional secondary numeric HUD monitor that latches the axis to `latch_axis_value`
    /// after remaining `<= threshold` for `hold_ms` ms (keeping breakout and mode_signals live).
    #[serde(default)]
    pub hold_below: Option<HoldBelowConfig>,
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
    /// Optional inner rate-loop derivative (acceleration damping) gain (`output_units * s / rate_unit`).
    #[serde(default)]
    pub kd: f32,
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
    /// Optional normalized virtual axis value (`-1.0..=1.0`) to hold as a crash-safety failsafe
    /// if the controller fails to arm, becomes occluded, or hits a safety disarm (instead of
    /// zeroing the offset). Immediately zeroes on manual breakout (`disarm_axis_delta`),
    /// `disarm_signals`, signal off, profile switch, or stop; does not affect `hold_below`.
    #[serde(default)]
    pub failsafe_axis_value: Option<f32>,
    /// Optional vertical search margin in pixels (`0..=400`, default `0`) for tracking a rigid
    /// stack of HUD numeric regions (`value_region` / `rate_region` / `hold_below.region`) when
    /// camera pitch, FOV, or head-bob shifts the HUD vertically.
    #[serde(default)]
    pub search_y_margin: u32,
    /// Optional local HTTP endpoint URL (e.g. `http://127.0.0.1:5005/command`) notified on mode changes.
    #[serde(default)]
    pub status_url: Option<String>,
    /// Optional command name paired with `status_url`; posts `{"cmd": <status_cmd>, "group": <label>}`.
    #[serde(default)]
    pub status_cmd: Option<String>,
}

/// Optional post-release state-return rule on a discrete `SignalRule`.
///
/// After the signal turns off, waits (optionally polling `ready_region` until its
/// color-masked pixel fill ratio reaches `min_fill_ratio`), cycles the HUD back to
/// `state`, and confirms `state` for `confirm_checks` consecutive polls before going idle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReturnToConfig {
    /// Target HUD state to return to after the signal is released (must exist in `states`).
    pub state: String,
    /// Optional HUD region to poll for readiness (e.g. the right tip of a recharge bar).
    /// When omitted, returns immediately upon signal release.
    #[serde(default)]
    pub ready_region: Option<Region>,
    /// Optional telemetry JSON dot-path field for readiness value (e.g. `ewKJ`), divided by
    /// `ready_max_field` (if set) and compared against `min_fill_ratio`. Falls back to `ready_region`.
    #[serde(default)]
    pub ready_field: Option<String>,
    /// Optional telemetry JSON dot-path field for maximum readiness value (e.g. `ewKJMax`).
    #[serde(default)]
    pub ready_max_field: Option<String>,
    /// Optional color mask override for `ready_region` (defaults to top-level `mask`).
    #[serde(default)]
    pub ready_mask: Option<ColorMaskConfig>,
    /// Minimum fraction (`0.0..=1.0`) of masked foreground pixels in `ready_region` to be considered ready.
    #[serde(default = "default_min_fill_ratio")]
    pub min_fill_ratio: f32,
    /// Polling interval in ms while waiting for readiness and while confirming the returned state.
    #[serde(default = "default_return_poll_ms")]
    pub poll_ms: u64,
    /// Number of consecutive checks confirming `state` before stopping polling.
    #[serde(default = "default_confirm_checks")]
    pub confirm_checks: u32,
    /// Maximum total wait duration in ms before giving up (prevents unbounded polling if HUD is occluded).
    #[serde(default = "default_max_wait_ms")]
    pub max_wait_ms: u64,
}

/// Action to run when a named CPit `signal:<name>` transitions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalRule {
    /// Target HUD state name (must exist in `states`).
    pub want_state: String,
    /// When `true` (default), holds `deploy_key` while the signal is active and releases it on signal off.
    #[serde(default = "default_true")]
    pub deploy_on_hold: bool,
    /// Optional rule to automatically return the HUD to a default state after this signal is released.
    #[serde(default)]
    pub return_to: Option<ReturnToConfig>,
}

/// Optional slow background reconciliation for latching physical switches
/// (e.g. a 2-position hardware lever synced against an in-game toggle).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReconcileConfig {
    /// Polling interval in milliseconds (`250..=30000`, e.g. `2000` for 0.5 Hz).
    pub poll_ms: u64,
    /// Minimum cooldown in milliseconds after tapping `cycle_key` before reconciling again
    /// (prevents double-tapping while an in-game animation is in progress; default `2500`).
    #[serde(default = "default_reconcile_cooldown_ms")]
    pub cooldown_ms: u64,
    /// Optional HUD-presence guard region: reconciliation only runs when this region's
    /// foreground fill ratio is `>= hud_min_fill_ratio` (prevents false triggers in menus/maps).
    #[serde(default)]
    pub hud_present_region: Option<Region>,
    /// Optional color mask override for `hud_present_region` (defaults to group/top-level mask).
    #[serde(default)]
    pub hud_present_mask: Option<ColorMaskConfig>,
    /// Minimum foreground pixel fill ratio (`(0.0, 1.0]`, default `0.02`) in `hud_present_region`.
    #[serde(default = "default_hud_min_fill_ratio")]
    pub hud_min_fill_ratio: f32,
}

/// Configuration for a single named discrete HUD state-sync group (`state_syncs.<name>`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateSyncGroupConfig {
    /// Screen region to capture with `grim`.
    pub region: Region,
    /// Optional color mask override (defaults to top-level `mask`).
    #[serde(default)]
    pub mask: Option<ColorMaskConfig>,
    /// Minimum IoU similarity score (`0.0..=1.0`) required to recognize a discrete state.
    #[serde(default = "default_min_score")]
    pub min_score: f32,
    /// CPit target string to cycle/toggle the HUD mode (e.g. `key:KEY_G`).
    pub cycle_key: String,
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
    /// Optional telemetry JSON dot-path field identifying the current discrete state (e.g. `cmCat`, `gear`).
    #[serde(default)]
    pub state_field: Option<String>,
    /// Map of `<state_name> -> <expected stringified JSON value>` when `state_field` is used.
    #[serde(default)]
    pub state_values: BTreeMap<String, String>,
    /// Optional state name assumed when no template in `states` matches above `min_score`
    /// (e.g. a single HUD indicator that appears when active and disappears when inactive).
    #[serde(default)]
    pub absent_state: Option<String>,
    /// Optional horizontal search margin in pixels (`0..=400`, default `0`) for matching
    /// HUD-projected icons that shift horizontally with camera sway/head-bob.
    #[serde(default)]
    pub search_x_margin: u32,
    /// Optional vertical search margin in pixels (`0..=400`, default `0`) for matching
    /// HUD-projected icons that shift vertically with pitch/FOV/head-bob.
    #[serde(default)]
    pub search_y_margin: u32,
    /// Optional morphological dilation radius in pixels (`0..=3`, default `0`) applied to
    /// templates and live masks before IoU scoring (stabilizes thin 1-2px wireframe icons).
    #[serde(default)]
    pub dilate: u32,
    /// Optional slow background reconciliation to re-sync latching switches after animations or respawns.
    #[serde(default)]
    pub reconcile: Option<ReconcileConfig>,
    /// Map of `<cpit_signal_name> -> SignalRule`.
    #[serde(default)]
    pub signals: BTreeMap<String, SignalRule>,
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
    /// Optional telemetry JSON dot-path field identifying the current discrete state (e.g. `cmCat`).
    #[serde(default)]
    pub state_field: Option<String>,
    /// Map of `<state_name> -> <expected stringified JSON value>` when `state_field` is used.
    #[serde(default)]
    pub state_values: BTreeMap<String, String>,
    /// Optional state name assumed when no top-level template matches above `min_score`.
    #[serde(default)]
    pub absent_state: Option<String>,
    /// Map of `<cpit_signal_name> -> SignalRule`.
    #[serde(default)]
    pub signals: BTreeMap<String, SignalRule>,
    /// Optional map of `<group_name> -> StateSyncGroupConfig` for multiple independent
    /// discrete HUD state-sync controls (e.g. countermeasures + landing gear).
    #[serde(default)]
    pub state_syncs: BTreeMap<String, StateSyncGroupConfig>,
    /// Optional local HTTP SSE JSON telemetry source (eliminates screen capture when connected).
    #[serde(default)]
    pub telemetry: Option<TelemetryConfig>,
    /// Optional list of telemetry-driven CPit `sysfs` LED rules (driven on SSE value change).
    #[serde(default)]
    pub telemetry_leds: Vec<TelemetryLedConfig>,
    /// Optional map of `<name> -> TelemetrySwitchConfig` re-syncing game state to physical switches.
    #[serde(default)]
    pub telemetry_switches: BTreeMap<String, TelemetrySwitchConfig>,
    /// Optional map of `<cpit_signal_name> -> HttpCommandConfig` for local HTTP JSON commands.
    #[serde(default)]
    pub http_commands: BTreeMap<String, HttpCommandConfig>,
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
        for group in cfg.state_syncs.values_mut() {
            for tpl_path in group.states.values_mut() {
                if tpl_path.is_relative() {
                    *tpl_path = base_dir.join(&*tpl_path);
                }
            }
        }
        for hold in cfg.axis_holds.values_mut() {
            if hold.glyphs_dir.is_relative() {
                hold.glyphs_dir = base_dir.join(&hold.glyphs_dir);
            }
        }

        if let Some(ref absent) = cfg.absent_state {
            if absent.trim().is_empty() {
                return Err("absent_state must not be empty".into());
            }
            if cfg.states.contains_key(absent) {
                return Err(format!(
                    "absent_state '{absent}' cannot also be listed in `states`"
                ));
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

        if cfg.state_field.is_some() != !cfg.state_values.is_empty() {
            return Err("`state_field` and `state_values` must be configured together".into());
        }

        let mut seen_signals: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for (sig_name, rule) in &cfg.signals {
            seen_signals.insert(sig_name.clone());
            validate_signal_rule(
                "top-level",
                sig_name,
                rule,
                &cfg.states,
                &cfg.state_values,
                cfg.absent_state.as_deref(),
                cfg.deploy_key.as_deref(),
            )?;
        }

        for (group_name, group) in &cfg.state_syncs {
            if group.states.is_empty() && group.state_values.is_empty() {
                return Err(format!(
                    "state_syncs.{group_name}: must define at least one template in `states` or mapping in `state_values`"
                ));
            }
            if group.state_field.is_some() != !group.state_values.is_empty() {
                return Err(format!(
                    "state_syncs.{group_name}: `state_field` and `state_values` must be configured together"
                ));
            }
            if group.cycle_key.trim().is_empty() {
                return Err(format!(
                    "state_syncs.{group_name}: `cycle_key` must not be empty"
                ));
            }
            if group.search_x_margin > 400 {
                return Err(format!(
                    "state_syncs.{group_name}: search_x_margin ({}) must be <= 400",
                    group.search_x_margin
                ));
            }
            if group.search_y_margin > 400 {
                return Err(format!(
                    "state_syncs.{group_name}: search_y_margin ({}) must be <= 400",
                    group.search_y_margin
                ));
            }
            if group.dilate > 3 {
                return Err(format!(
                    "state_syncs.{group_name}: dilate ({}) must be <= 3",
                    group.dilate
                ));
            }
            if let Some(ref rec) = group.reconcile {
                if rec.poll_ms < 250 || rec.poll_ms > 30_000 {
                    return Err(format!(
                        "state_syncs.{group_name}: reconcile.poll_ms ({}) must be in 250..=30000",
                        rec.poll_ms
                    ));
                }
                if !(rec.hud_min_fill_ratio > 0.0 && rec.hud_min_fill_ratio <= 1.0) {
                    return Err(format!(
                        "state_syncs.{group_name}: reconcile.hud_min_fill_ratio ({}) must be in (0.0, 1.0]",
                        rec.hud_min_fill_ratio
                    ));
                }
            }
            if let Some(ref absent) = group.absent_state {
                if absent.trim().is_empty() {
                    return Err(format!(
                        "state_syncs.{group_name}: `absent_state` must not be empty"
                    ));
                }
                if group.states.contains_key(absent) {
                    return Err(format!(
                        "state_syncs.{group_name}: absent_state '{absent}' cannot also be listed in `states`"
                    ));
                }
            }
            for (sig_name, rule) in &group.signals {
                if !seen_signals.insert(sig_name.clone()) {
                    return Err(format!(
                        "state_syncs.{group_name}: duplicate signal '{sig_name}' already claimed by another state_sync group"
                    ));
                }
                validate_signal_rule(
                    &format!("state_syncs.{group_name}"),
                    sig_name,
                    rule,
                    &group.states,
                    &group.state_values,
                    group.absent_state.as_deref(),
                    group.deploy_key.as_deref(),
                )?;
            }
        }

        if let Some(ref telem) = cfg.telemetry {
            if !telem.url.starts_with("http://") {
                return Err(format!(
                    "telemetry.url '{}' must start with 'http://'",
                    telem.url
                ));
            }
            if telem.stale_ms < 100 || telem.stale_ms > 30_000 {
                return Err(format!(
                    "telemetry.stale_ms ({}) must be in 100..=30000",
                    telem.stale_ms
                ));
            }
        }

        if !cfg.telemetry_leds.is_empty() && cfg.telemetry.is_none() {
            return Err(
                "config has `telemetry_leds` but no `telemetry` source is configured".into(),
            );
        }
        for (idx, led) in cfg.telemetry_leds.iter().enumerate() {
            if !led.target.contains('.') || led.target.trim().is_empty() {
                return Err(format!(
                    "telemetry_leds[{idx}]: target '{}' must be '<device_id>.<led_name>'",
                    led.target
                ));
            }
            if led.field.trim().is_empty() {
                return Err(format!("telemetry_leds[{idx}]: `field` must not be empty"));
            }
        }

        for (sig_name, cmd) in &cfg.http_commands {
            if !cmd.url.starts_with("http://") {
                return Err(format!(
                    "http_commands.{sig_name}: url '{}' must start with 'http://'",
                    cmd.url
                ));
            }
            if cmd.body.is_some() == !cmd.bodies.is_empty() {
                return Err(format!(
                    "http_commands.{sig_name}: specify exactly one of `body` or non-empty `bodies`"
                ));
            }
            if cmd.toggle_body.is_some() && !cmd.toggle_bodies.is_empty() {
                return Err(format!(
                    "http_commands.{sig_name}: `toggle_body` and `toggle_bodies` are mutually exclusive"
                ));
            }
            let has_toggle_payload = cmd.toggle_body.is_some() || !cmd.toggle_bodies.is_empty();
            let toggle_count = usize::from(cmd.toggle_field.is_some())
                + usize::from(cmd.toggle_when_equals.is_some())
                + usize::from(has_toggle_payload);
            if toggle_count != 0 && toggle_count != 3 {
                return Err(format!(
                    "http_commands.{sig_name}: toggle_field, toggle_when_equals, and toggle_body/toggle_bodies must be set together"
                ));
            }
        }

        for (name, sw) in &cfg.telemetry_switches {
            if cfg.telemetry.is_none() {
                return Err(format!("telemetry_switches.{name}: requires a `telemetry:` source"));
            }
            if sw.signals.len() < 2 {
                return Err(format!(
                    "telemetry_switches.{name}: `signals` needs at least 2 entries"
                ));
            }
            for sig in sw.signals.keys() {
                match cfg.http_commands.get(sig) {
                    Some(c) if c.toggle_field.is_none() => {}
                    Some(_) => {
                        return Err(format!(
                            "telemetry_switches.{name}: http_commands.{sig} must not use toggle_field"
                        ))
                    }
                    None => {
                        return Err(format!(
                            "telemetry_switches.{name}: signal '{sig}' has no http_commands entry"
                        ))
                    }
                }
            }
            if let Some(ref phys) = sw.physical {
                if phys.keys.is_empty() {
                    return Err(format!("telemetry_switches.{name}: `physical.keys` is empty"));
                }
                if let Some(sig) = phys.keys.values().find(|s| !sw.signals.contains_key(*s)) {
                    return Err(format!(
                        "telemetry_switches.{name}: physical key signal '{sig}' is not in `signals`"
                    ));
                }
            }
            if (sw.settle_ms != 0 && !(1_000..=120_000).contains(&sw.settle_ms))
                || !(100..=5_000).contains(&sw.poll_ms)
                || !(250..=10_000).contains(&sw.retry_ms)
            {
                return Err(format!(
                    "telemetry_switches.{name}: settle_ms/poll_ms/retry_ms out of range"
                ));
            }
        }

        for (name, hold) in &cfg.axis_holds {
            if hold.signal.is_none()
                && hold.mode_signals.is_empty()
                && hold.monitor_signals.is_empty()
                && hold.rate_steps.is_none()
            {
                return Err(format!(
                    "axis_holds.{name}: must specify `signal`, `mode_signals`, or `rate_steps`"
                ));
            }
            if let Some(ref rs) = hold.rate_steps {
                if !rs.steps.is_empty() {
                    if rs.steps.len() < 2 {
                        return Err(format!(
                            "axis_holds.{name}: rate_steps.steps must have at least 2 entries"
                        ));
                    }
                    for w in rs.steps.windows(2) {
                        if !w[0].is_finite() || !w[1].is_finite() || w[0] >= w[1] {
                            return Err(format!(
                                "axis_holds.{name}: rate_steps.steps must be strictly ascending finite numbers"
                            ));
                        }
                    }
                } else {
                    if !rs.step.is_finite() || rs.step <= 0.0 {
                        return Err(format!(
                            "axis_holds.{name}: rate_steps.step ({}) must be finite and > 0",
                            rs.step
                        ));
                    }
                    if !rs.min.is_finite() || !rs.max.is_finite() || rs.min >= rs.max {
                        return Err(format!(
                            "axis_holds.{name}: rate_steps.min ({}) must be < max ({})",
                            rs.min, rs.max
                        ));
                    }
                }
            }
            if let Some(ref dt) = hold.double_tap {
                if dt.window_ms < 50 || dt.window_ms > 2_000 {
                    return Err(format!(
                        "axis_holds.{name}: double_tap.window_ms ({}) must be in 50..=2000",
                        dt.window_ms
                    ));
                }
                if !dt.monitor_target.is_finite() {
                    return Err(format!(
                        "axis_holds.{name}: double_tap.monitor_target must be finite"
                    ));
                }
                if hold.hold_below.is_none() {
                    return Err(format!(
                        "axis_holds.{name}: double_tap requires `hold_below` region to be configured"
                    ));
                }
            }
            for (sig, &target) in &hold.monitor_signals {
                if !target.is_finite() {
                    return Err(format!(
                        "axis_holds.{name}: monitor_signals.{sig} target must be finite"
                    ));
                }
                if hold.hold_below.is_none() {
                    return Err(format!(
                        "axis_holds.{name}: monitor_signals requires `hold_below` region to be configured"
                    ));
                }
            }
            for (sig, &mode) in &hold.mode_signals {
                if let ModeTarget::Rate(val) = mode {
                    if !val.is_finite() {
                        return Err(format!(
                            "axis_holds.{name}: mode_signals.{sig} target must be finite"
                        ));
                    }
                }
            }
            if let Some(min_ax) = hold.arm_axis_min {
                if !min_ax.is_finite() || !(-1.0..=1.0).contains(&min_ax) {
                    return Err(format!(
                        "axis_holds.{name}: arm_axis_min ({min_ax}) must be in -1.0..=1.0"
                    ));
                }
            }
            if let Some(max_ax) = hold.arm_axis_max {
                if !max_ax.is_finite() || !(-1.0..=1.0).contains(&max_ax) {
                    return Err(format!(
                        "axis_holds.{name}: arm_axis_max ({max_ax}) must be in -1.0..=1.0"
                    ));
                }
            }
            if let (Some(min_ax), Some(max_ax)) = (hold.arm_axis_min, hold.arm_axis_max) {
                if min_ax > max_ax {
                    return Err(format!(
                        "axis_holds.{name}: arm_axis_min ({min_ax}) must be <= arm_axis_max ({max_ax})"
                    ));
                }
            }
            if let Some(delta) = hold.disarm_axis_delta {
                if !delta.is_finite() || delta <= 0.0 || delta > 2.0 {
                    return Err(format!(
                        "axis_holds.{name}: disarm_axis_delta ({delta}) must be in (0.0, 2.0]"
                    ));
                }
            }
            if let Some(ref hb) = hold.hold_below {
                if !hb.threshold.is_finite() {
                    return Err(format!(
                        "axis_holds.{name}: hold_below.threshold must be finite"
                    ));
                }
                if hb.hold_ms == 0 {
                    return Err(format!(
                        "axis_holds.{name}: hold_below.hold_ms must be >= 1"
                    ));
                }
                if !hb.latch_axis_value.is_finite() || !(-1.0..=1.0).contains(&hb.latch_axis_value)
                {
                    return Err(format!(
                        "axis_holds.{name}: hold_below.latch_axis_value ({}) must be in -1.0..=1.0",
                        hb.latch_axis_value
                    ));
                }
                if let Some(floor) = hb.min_floor {
                    if !floor.is_finite() || floor <= hb.threshold {
                        return Err(format!(
                            "axis_holds.{name}: hold_below.min_floor ({floor}) must be finite and > threshold ({})",
                            hb.threshold
                        ));
                    }
                }
            }
            if hold.arm_min > hold.arm_max {
                return Err(format!(
                    "axis_holds.{name}: arm_min ({}) must be <= arm_max ({})",
                    hold.arm_min, hold.arm_max
                ));
            }
            if hold.min_output > hold.max_output
                || !(-2.0..=2.0).contains(&hold.min_output)
                || !(-2.0..=2.0).contains(&hold.max_output)
            {
                return Err(format!(
                    "axis_holds.{name}: min_output..=max_output ({}..={}) must lie in -2.0..=2.0",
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
            if let Some(fs_val) = hold.failsafe_axis_value {
                if !fs_val.is_finite() || !(-1.0..=1.0).contains(&fs_val) {
                    return Err(format!(
                        "axis_holds.{name}: failsafe_axis_value ({fs_val}) must be in -1.0..=1.0"
                    ));
                }
            }
            if hold.search_y_margin > 400 {
                return Err(format!(
                    "axis_holds.{name}: search_y_margin ({}) must be <= 400",
                    hold.search_y_margin
                ));
            }
        }

        Ok(cfg)
    }

    /// Returns all configured discrete state-sync groups, including the legacy
    /// top-level group (named `"default"`) if configured, followed by every entry
    /// in `state_syncs:`.
    pub fn all_state_sync_groups(&self) -> Vec<(String, StateSyncGroupConfig)> {
        let mut groups = Vec::new();
        if let Some(region) = self.region {
            if !self.states.is_empty() || !self.signals.is_empty() {
                groups.push((
                    "default".to_string(),
                    StateSyncGroupConfig {
                        region,
                        mask: Some(self.mask),
                        min_score: self.min_score,
                        cycle_key: self.cycle_key.clone().unwrap_or_default(),
                        deploy_key: self.deploy_key.clone(),
                        tap_ms: self.tap_ms,
                        switch_wait_ms: self.switch_wait_ms,
                        max_cycles: self.max_cycles,
                        states: self.states.clone(),
                        state_field: self.state_field.clone(),
                        state_values: self.state_values.clone(),
                        absent_state: self.absent_state.clone(),
                        search_x_margin: 0,
                        search_y_margin: 0,
                        dilate: 0,
                        reconcile: None,
                        signals: self.signals.clone(),
                    },
                ));
            }
        }
        for (name, group) in &self.state_syncs {
            let mut resolved = group.clone();
            if resolved.mask.is_none() {
                resolved.mask = Some(self.mask);
            }
            groups.push((name.clone(), resolved));
        }
        groups
    }
}

fn validate_signal_rule(
    scope: &str,
    sig_name: &str,
    rule: &SignalRule,
    states: &BTreeMap<String, PathBuf>,
    state_values: &BTreeMap<String, String>,
    absent_state: Option<&str>,
    deploy_key: Option<&str>,
) -> Result<(), String> {
    let has_state =
        |s: &str| states.contains_key(s) || state_values.contains_key(s) || absent_state == Some(s);
    if !has_state(&rule.want_state) {
        return Err(format!(
            "{scope} signal '{sig_name}' references unknown state '{}'",
            rule.want_state
        ));
    }
    if rule.deploy_on_hold && deploy_key.is_none() {
        return Err(format!(
            "{scope} signal '{sig_name}' has deploy_on_hold=true but no deploy_key is configured"
        ));
    }
    if let Some(ref ret) = rule.return_to {
        if !has_state(&ret.state) {
            return Err(format!(
                "{scope} signal '{sig_name}' return_to references unknown state '{}'",
                ret.state
            ));
        }
        if !(ret.min_fill_ratio > 0.0 && ret.min_fill_ratio <= 1.0) {
            return Err(format!(
                "{scope} signal '{sig_name}' return_to.min_fill_ratio ({}) must be in (0.0, 1.0]",
                ret.min_fill_ratio
            ));
        }
        if ret.poll_ms < 50 || ret.poll_ms > 5_000 {
            return Err(format!(
                "{scope} signal '{sig_name}' return_to.poll_ms ({}) must be in 50..=5000",
                ret.poll_ms
            ));
        }
        if ret.confirm_checks == 0 {
            return Err(format!(
                "{scope} signal '{sig_name}' return_to.confirm_checks must be >= 1"
            ));
        }
        if ret.max_wait_ms == 0 {
            return Err(format!(
                "{scope} signal '{sig_name}' return_to.max_wait_ms must be >= 1"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_yaml(yaml: &str) -> Result<HudConfig, String> {
        let dir = std::env::temp_dir().join(format!(
            "cpit-hud-cfg-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.yaml");
        fs::write(&path, yaml).unwrap();
        let res = HudConfig::load(&path);
        let _ = fs::remove_dir_all(&dir);
        res
    }

    #[test]
    fn parses_return_to_with_defaults() {
        let cfg = load_yaml(
            r#"
region: { x: 10, y: 10, w: 50, h: 20 }
cycle_key: key:KEY_V
deploy_key: key:KEY_X
states:
  state_a: a.ppm
  state_b: b.ppm
signals:
  sig_b:
    want_state: state_b
    return_to:
      state: state_a
      ready_region: { x: 100, y: 20, w: 12, h: 10 }
"#,
        )
        .expect("valid config");
        let ret = cfg.signals["sig_b"].return_to.as_ref().unwrap();
        assert_eq!(ret.state, "state_a");
        assert_eq!(
            ret.ready_region,
            Some(Region {
                x: 100,
                y: 20,
                w: 12,
                h: 10
            })
        );
        assert_eq!(ret.confirm_checks, 3);
        assert_eq!(ret.poll_ms, 250);
        assert_eq!(ret.max_wait_ms, 30_000);
        assert!((ret.min_fill_ratio - 0.70).abs() < 1e-6);
    }

    #[test]
    fn rejects_invalid_return_to_configs() {
        let base = |ret_yaml: &str| {
            format!(
                r#"
region: {{ x: 10, y: 10, w: 50, h: 20 }}
cycle_key: key:KEY_V
deploy_key: key:KEY_X
states:
  state_a: a.ppm
  state_b: b.ppm
signals:
  sig_b:
    want_state: state_b
    return_to:
{ret_yaml}
"#
            )
        };

        assert!(load_yaml(&base("      state: missing")).is_err());
        assert!(load_yaml(&base("      state: state_a\n      min_fill_ratio: 0.0")).is_err());
        assert!(load_yaml(&base("      state: state_a\n      min_fill_ratio: 1.5")).is_err());
        assert!(load_yaml(&base("      state: state_a\n      poll_ms: 10")).is_err());
        assert!(load_yaml(&base("      state: state_a\n      confirm_checks: 0")).is_err());
        assert!(load_yaml(&base("      state: state_a\n      max_wait_ms: 0")).is_err());
    }

    #[test]
    fn validates_monitor_signals() {
        let base = |extra: &str| {
            format!(
                r#"
axis_holds:
  h:
    monitor_signals: {{ hover_40: 40.0 }}
    axis: joy_axis:ABS_THROTTLE
    value_region: {{ x: 10, y: 10, w: 100, h: 20 }}
    glyphs_dir: digits
    arm_min: -5.0
    arm_max: 100.0
{extra}"#
            )
        };
        let hb = "    hold_below:\n      field: agl\n      region: { x: 0, y: 0, w: 50, h: 20 }\n      threshold: 2.0\n      hold_ms: 150\n      latch_axis_value: -1.0\n";
        let ok = load_yaml(&base(hb)).expect("valid monitor_signals");
        assert_eq!(ok.axis_holds["h"].monitor_signals["hover_40"], 40.0);
        // monitor_signals without hold_below is rejected.
        assert!(load_yaml(&base("")).is_err());
    }

    #[test]
    fn validates_mode_signals_and_axis_guards() {
        let valid = load_yaml(
            r#"
axis_holds:
  rate_assist:
    mode_signals:
      rate_zero: latch
      rate_down: -2.0
      rate_up: 2.0
    axis: joy_axis:ABS_THROTTLE
    direct_rate: true
    value_region: { x: 10, y: 10, w: 100, h: 20 }
    glyphs_dir: digits
    arm_min: -50.0
    arm_max: 50.0
    arm_axis_max: 0.80
    disarm_axis_delta: 0.10
"#,
        )
        .expect("valid mode_signals config");
        let hold = &valid.axis_holds["rate_assist"];
        assert!(hold.direct_rate);
        assert_eq!(hold.mode_signals.len(), 3);
        assert_eq!(hold.arm_axis_max, Some(0.80));
        assert_eq!(hold.disarm_axis_delta, Some(0.10));

        // Reject missing both `signal` and `mode_signals`.
        assert!(load_yaml(
            r#"
axis_holds:
  broken:
    axis: joy_axis:ABS_THROTTLE
    value_region: { x: 10, y: 10, w: 100, h: 20 }
    glyphs_dir: digits
    arm_min: -50.0
    arm_max: 50.0
"#,
        )
        .is_err());

        // Reject out-of-range arm_axis_max / disarm_axis_delta.
        assert!(load_yaml(
            r#"
axis_holds:
  broken:
    mode_signals: { a: 0.0 }
    axis: joy_axis:ABS_THROTTLE
    value_region: { x: 10, y: 10, w: 100, h: 20 }
    glyphs_dir: digits
    arm_min: -50.0
    arm_max: 50.0
    arm_axis_max: 1.5
"#,
        )
        .is_err());
        assert!(load_yaml(
            r#"
axis_holds:
  broken:
    mode_signals: { a: 0.0 }
    axis: joy_axis:ABS_THROTTLE
    value_region: { x: 10, y: 10, w: 100, h: 20 }
    glyphs_dir: digits
    arm_min: -50.0
    arm_max: 50.0
    disarm_axis_delta: 0.0
"#,
        )
        .is_err());

        // Accept valid failsafe_axis_value and reject out-of-range values.
        let fs_ok = load_yaml(
            r#"
axis_holds:
  safe_hold:
    mode_signals: { a: 0.0 }
    axis: joy_axis:ABS_THROTTLE
    value_region: { x: 10, y: 10, w: 100, h: 20 }
    glyphs_dir: digits
    arm_min: -50.0
    arm_max: 50.0
    failsafe_axis_value: 0.80
"#,
        )
        .expect("valid failsafe_axis_value");
        assert_eq!(
            fs_ok.axis_holds["safe_hold"].failsafe_axis_value,
            Some(0.80)
        );
        assert!(load_yaml(
            r#"
axis_holds:
  broken:
    mode_signals: { a: 0.0 }
    axis: joy_axis:ABS_THROTTLE
    value_region: { x: 10, y: 10, w: 100, h: 20 }
    glyphs_dir: digits
    arm_min: -50.0
    arm_max: 50.0
    failsafe_axis_value: 1.5
"#,
        )
        .is_err());
    }

    #[test]
    fn parses_and_validates_multi_group_state_syncs_and_absent_state() {
        let cfg = load_yaml(
            r#"
region: { x: 10, y: 10, w: 100, h: 20 }
cycle_key: key:KEY_V
deploy_key: key:KEY_X
states:
  state_a: a.ppm
  state_b: b.ppm
signals:
  sig_a:
    want_state: state_a
state_syncs:
  gear:
    region: { x: 200, y: 300, w: 60, h: 24 }
    cycle_key: key:KEY_G
    states:
      down: gear_down.ppm
    absent_state: up
    signals:
      gear_down:
        want_state: down
        deploy_on_hold: false
      gear_up:
        want_state: up
        deploy_on_hold: false
"#,
        )
        .expect("valid multi-group state_syncs config");

        let groups = cfg.all_state_sync_groups();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "default");
        assert_eq!(groups[1].0, "gear");
        assert_eq!(groups[1].1.absent_state.as_deref(), Some("up"));
        assert!(groups[1].1.states.contains_key("down"));

        // Reject duplicate signal across top-level and state_syncs.
        assert!(load_yaml(
            r#"
region: { x: 10, y: 10, w: 100, h: 20 }
cycle_key: key:KEY_V
deploy_key: key:KEY_X
states:
  state_a: a.ppm
signals:
  dup_sig:
    want_state: state_a
state_syncs:
  other:
    region: { x: 20, y: 20, w: 40, h: 20 }
    cycle_key: key:KEY_G
    states:
      down: down.ppm
    signals:
      dup_sig:
        want_state: down
        deploy_on_hold: false
"#,
        )
        .is_err());

        // Reject absent_state colliding with states key.
        assert!(load_yaml(
            r#"
state_syncs:
  gear:
    region: { x: 20, y: 20, w: 40, h: 20 }
    cycle_key: key:KEY_G
    states:
      down: down.ppm
    absent_state: down
    signals:
      gear_down:
        want_state: down
        deploy_on_hold: false
"#,
        )
        .is_err());
    }
}
