//! Re-syncs game state to a physical switch's last-seen position.
//!
//! CPit only reports switch *edges*, so a game that resets state at spawn (e.g. radar forced
//! on) is never corrected when the switch already sits in the opposite position. After each new
//! session starts this replays the HTTP command for the switch's position, read from the device
//! when `physical` is configured and otherwise taken from the last signal seen.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::config::{HttpCommandConfig, PhysicalSwitchConfig, TelemetrySwitchConfig};
use crate::telemetry::{post_json, TelemetryScalar, TelemetryStore};

/// Pure session/enforcement tracker, driven by one telemetry sample per tick.
#[derive(Debug, Default)]
pub struct SessionTracker {
    seen_field: bool,
    last_restart: Option<String>,
    window_until: Option<Instant>,
    last_post: Option<Instant>,
}

impl SessionTracker {
    /// Returns `true` when a corrective post should be made now.
    pub fn tick(
        &mut self,
        now: Instant,
        current: Option<&str>,
        restart: Option<&str>,
        desired: Option<&str>,
        cfg: &TelemetrySwitchConfig,
    ) -> bool {
        let present = current.is_some();
        let mut new_session = present && !self.seen_field;
        if let (Some(r), Some(prev)) = (restart, self.last_restart.as_deref()) {
            if r != prev {
                new_session = true;
            }
        }
        self.seen_field = present;
        if restart.is_some() {
            self.last_restart = restart.map(str::to_owned);
        }
        if new_session {
            self.window_until = Some(now + Duration::from_millis(cfg.settle_ms));
            self.last_post = None;
        }
        let in_window = cfg.settle_ms == 0 || self.window_until.is_some_and(|u| now < u);
        let (Some(cur), Some(want)) = (current, desired) else {
            return false;
        };
        if !in_window || cur == want {
            return false;
        }
        if self
            .last_post
            .is_some_and(|p| now.duration_since(p) < Duration::from_millis(cfg.retry_ms))
        {
            return false;
        }
        self.last_post = Some(now);
        true
    }
}

/// Maps the last-seen active signal to its expected field value.
pub fn desired_for_signal(cfg: &TelemetrySwitchConfig, signal: &str) -> Option<String> {
    cfg.signals.get(signal).cloned()
}

/// The signal for the position currently held, or `None` unless exactly one signal matches.
fn signal_for_held<'a>(cfg: &'a PhysicalSwitchConfig, held: impl Fn(u16) -> bool) -> Option<&'a str> {
    let mut found: Option<&str> = None;
    for (code, signal) in &cfg.keys {
        if held(*code) {
            if found.is_some_and(|f| f != signal) {
                return None;
            }
            found = Some(signal);
        }
    }
    found
}

/// Opens the node on every read so a replugged device is picked up without a restart.
fn read_physical(cfg: &PhysicalSwitchConfig) -> std::io::Result<Option<&str>> {
    let keys = evdev::Device::open(&cfg.path)?.get_key_state()?;
    Ok(signal_for_held(cfg, |code| keys.contains(evdev::KeyCode::new(code))))
}

pub struct SwitchSyncHandle {
    desired: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    cfg: TelemetrySwitchConfig,
}

impl SwitchSyncHandle {
    pub fn spawn(
        name: String,
        cfg: TelemetrySwitchConfig,
        commands: Vec<(String, HttpCommandConfig)>,
        store: TelemetryStore,
        verbose: bool,
    ) -> Self {
        let desired: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (w_desired, w_stop, w_cfg) = (Arc::clone(&desired), Arc::clone(&stop), cfg.clone());
        let handle = thread::Builder::new()
            .name(format!("cpit-hud-switch-{name}"))
            .spawn(move || {
                let mut tracker = SessionTracker::default();
                let mut read_failed = false;
                while !w_stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(w_cfg.poll_ms));
                    let current = match store.read_string(&w_cfg.field) {
                        TelemetryScalar::Fresh(v) => v,
                        _ => None,
                    };
                    let restart = w_cfg.restart_field.as_deref().and_then(|f| {
                        match store.read_string(f) {
                            TelemetryScalar::Fresh(v) => v,
                            _ => None,
                        }
                    });
                    let physical = w_cfg.physical.as_ref().and_then(|p| match read_physical(p) {
                        Ok(sig) => {
                            read_failed = false;
                            sig.and_then(|s| desired_for_signal(&w_cfg, s))
                        }
                        Err(e) => {
                            if !read_failed {
                                eprintln!("[cpit-hud] switch_sync '{name}': cannot read {}: {e}", p.path);
                                read_failed = true;
                            }
                            None
                        }
                    });
                    let want = physical.or_else(|| w_desired.lock().ok().and_then(|g| g.clone()));
                    if !tracker.tick(
                        Instant::now(),
                        current.as_deref(),
                        restart.as_deref(),
                        want.as_deref(),
                        &w_cfg,
                    ) {
                        continue;
                    }
                    let Some(want) = want else { continue };
                    let Some((sig, cmd)) = commands
                        .iter()
                        .find(|(s, _)| w_cfg.signals.get(s) == Some(&want))
                    else {
                        continue;
                    };
                    let bodies = if cmd.bodies.is_empty() {
                        cmd.body.iter().cloned().collect::<Vec<_>>()
                    } else {
                        cmd.bodies.clone()
                    };
                    eprintln!(
                        "[cpit-hud] switch_sync '{name}': {} is '{}', switch wants '{want}' -> replaying '{sig}'",
                        w_cfg.field,
                        current.as_deref().unwrap_or("?")
                    );
                    for body in bodies {
                        if let Err(e) = post_json(&cmd.url, &body, Duration::from_secs(1)) {
                            eprintln!("[cpit-hud] switch_sync '{name}' failed: {e}");
                            break;
                        } else if verbose {
                            eprintln!("[cpit-hud] switch_sync '{name}' -> {} {body}", cmd.url);
                        }
                    }
                }
            })
            .ok();
        Self { desired, stop, handle, cfg }
    }

    /// Records a rising signal edge (no-op for signals this switch doesn't own).
    pub fn on_signal(&self, signal: &str) {
        if let Some(v) = desired_for_signal(&self.cfg, signal) {
            if let Ok(mut g) = self.desired.lock() {
                *g = Some(v);
            }
        }
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn cfg() -> TelemetrySwitchConfig {
        TelemetrySwitchConfig {
            field: "radar".into(),
            signals: BTreeMap::from([("radar_on".into(), "true".into()), ("radar_off".into(), "false".into())]),
            restart_field: Some("playerId".into()),
            physical: None,
            settle_ms: 10_000,
            poll_ms: 500,
            retry_ms: 1_000,
        }
    }

    #[test]
    fn corrects_mismatch_at_session_start_then_stops_fighting() {
        let c = cfg();
        let mut t = SessionTracker::default();
        let t0 = Instant::now();
        assert!(!t.tick(t0, None, None, Some("false"), &c)); // menu
        assert!(t.tick(t0, Some("true"), Some("7"), Some("false"), &c)); // spawn: radar forced on
        assert!(!t.tick(t0 + Duration::from_millis(500), Some("true"), Some("7"), Some("false"), &c)); // retry gap
        assert!(t.tick(t0 + Duration::from_millis(1500), Some("true"), Some("7"), Some("false"), &c));
        assert!(!t.tick(t0 + Duration::from_secs(3), Some("false"), Some("7"), Some("false"), &c)); // matched
        // Pilot flips radar in game after window: not fought.
        assert!(!t.tick(t0 + Duration::from_secs(30), Some("true"), Some("7"), Some("false"), &c));
    }

    #[test]
    fn respawn_starts_new_window() {
        let c = cfg();
        let mut t = SessionTracker::default();
        let t0 = Instant::now();
        t.tick(t0, Some("false"), Some("7"), Some("false"), &c);
        assert!(!t.tick(t0 + Duration::from_secs(60), Some("true"), Some("7"), Some("false"), &c));
        assert!(t.tick(t0 + Duration::from_secs(61), Some("true"), Some("8"), Some("false"), &c));
    }

    #[test]
    fn held_key_picks_the_signal() {
        let p = PhysicalSwitchConfig {
            path: String::new(),
            keys: BTreeMap::from([(290, "radar_on".into()), (291, "radar_off".into()), (292, "radar_off".into())]),
        };
        assert_eq!(signal_for_held(&p, |c| c == 290), Some("radar_on"));
        assert_eq!(signal_for_held(&p, |c| c == 292), Some("radar_off"));
        assert_eq!(signal_for_held(&p, |_| false), None);
        assert_eq!(signal_for_held(&p, |c| c == 290 || c == 291), None);
    }

    #[test]
    fn unknown_switch_position_never_posts() {
        let c = cfg();
        let mut t = SessionTracker::default();
        assert!(!t.tick(Instant::now(), Some("true"), Some("7"), None, &c));
    }

    #[test]
    fn zero_settle_ms_reconciles_continuously() {
        let mut c = cfg();
        c.settle_ms = 0;
        let mut t = SessionTracker::default();
        let t0 = Instant::now();
        // On runway at spawn: gear is down, switch is up -> posts.
        assert!(t.tick(t0, Some("down"), Some("7"), Some("up"), &c));
        // Respects retry_ms gap.
        assert!(!t.tick(t0 + Duration::from_millis(500), Some("down"), Some("7"), Some("up"), &c));
        // Still reconciles minutes later after takeoff.
        assert!(t.tick(t0 + Duration::from_secs(300), Some("down"), Some("7"), Some("up"), &c));
        // Stops once matched.
        assert!(!t.tick(t0 + Duration::from_secs(302), Some("up"), Some("7"), Some("up"), &c));
    }
}
