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
    /// Screen region to capture with `grim`.
    pub region: Region,
    /// Color mask thresholds for separating HUD foreground from background.
    #[serde(default)]
    pub mask: ColorMaskConfig,
    /// Minimum IoU similarity score (`0.0..=1.0`) required to recognize a state.
    #[serde(default = "default_min_score")]
    pub min_score: f32,
    /// CPit target string to cycle/toggle the HUD mode (e.g. `key:KEY_V`).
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
    pub states: BTreeMap<String, PathBuf>,
    /// Map of `<cpit_signal_name> -> SignalRule`.
    pub signals: BTreeMap<String, SignalRule>,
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

        Ok(cfg)
    }
}
