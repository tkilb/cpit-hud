mod axis_hold;
mod config;
mod digits;
mod ipc;
mod switch_sync;
mod telemetry;
mod vision;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};

use crate::axis_hold::{AxisHoldController, StepOutcome};
use crate::config::{
    AxisHoldConfig, ColorMaskConfig, HudConfig, ModeKeyword, ModeTarget, Region, ReturnToConfig,
    StateSyncGroupConfig,
};
use crate::digits::{extract_glyph_crops, glyph_filename, GlyphSet};
use crate::ipc::{
    default_socket_path, read_frame, CpitClient, TelemetryEvent, TelemetrySnapshot,
    EXPECTED_PROTOCOL_VERSION,
};
use crate::telemetry::{
    eval_telemetry_led, fetch_one_frame, lookup_f32, lookup_ratio, lookup_scalar_string, post_json,
    select_http_command_bodies, TelemetryRead, TelemetryScalar, TelemetryStore,
    TelemetrySubscriber,
};
use crate::vision::{active_window_origin, capture_region, BinaryMask, PpmImage, TemplateMatcher};

#[derive(Debug, Parser)]
#[command(
    name = "cpit-hud",
    version,
    about = "Lightweight Wayland/Hyprland HUD-state and closed-loop axis companion for CPit"
)]
struct Cli {
    /// Override CPit Unix domain socket path (defaults to $XDG_RUNTIME_DIR/cpit.sock).
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Connect to `cpit daemon`, watch configured `signal:` events, and drive HUD state-sync and `axis_holds`.
    Run {
        /// Path to `cpit-hud` YAML config file.
        #[arg(short, long)]
        config: PathBuf,
        /// Log per-tick telemetry for active `axis_holds`.
        #[arg(short, long, default_value_t = false)]
        verbose: bool,
    },

    /// Capture a cropped HUD region via `grim` and save it as a `.ppm` reference template.
    Capture {
        /// Screen region as `x,y,w,h` or `"x,y wxh"`.
        #[arg(long)]
        region: String,
        /// Destination `.ppm` template path.
        #[arg(short, long)]
        out: PathBuf,
        /// Optional delay in milliseconds before capturing (e.g. 3000 to alt-tab into the game).
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
    },

    /// Segment a captured numeric HUD `.ppm` into individual glyph templates (`0.ppm`..`9.ppm`, `minus.ppm`, `dot.ppm`).
    ExtractGlyphs {
        /// Input `.ppm` file captured from a numeric HUD region.
        #[arg(short = 'i', long = "in")]
        input: PathBuf,
        /// Destination directory for individual glyph `.ppm` templates.
        #[arg(short, long)]
        out_dir: PathBuf,
        /// Exact characters shown left-to-right in the capture (e.g. `045` or `-12.4`).
        #[arg(short, long, allow_hyphen_values = true)]
        labels: String,
        /// Minimum green channel intensity (`0..=255`).
        #[arg(long, default_value_t = 120)]
        min_green: u8,
        /// Minimum green dominance over red and blue (`0..=255`).
        #[arg(long, default_value_t = 35)]
        green_dominance: u8,
    },

    /// Capture once using `--config` and print match scores / parsed numbers without sending any IPC commands.
    Test {
        /// Path to `cpit-hud` YAML config file.
        #[arg(short, long)]
        config: PathBuf,
        /// Optional delay in milliseconds before capturing.
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let socket_path = cli.socket.unwrap_or_else(default_socket_path);

    let res = match cli.command {
        Commands::Run { config, verbose } => cmd_run(&socket_path, &config, verbose),
        Commands::Capture {
            region,
            out,
            delay_ms,
        } => cmd_capture(&region, &out, delay_ms),
        Commands::ExtractGlyphs {
            input,
            out_dir,
            labels,
            min_green,
            green_dominance,
        } => cmd_extract_glyphs(
            &input,
            &out_dir,
            &labels,
            ColorMaskConfig {
                mode: Default::default(),
                min_green,
                green_dominance,
            },
        ),
        Commands::Test { config, delay_ms } => cmd_test(&config, delay_ms),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[cpit-hud] error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_capture(region_str: &str, out: &Path, delay_ms: u64) -> Result<(), String> {
    let region = Region::parse(region_str)?;
    if delay_ms > 0 {
        eprintln!(
            "[cpit-hud] capturing {} in {delay_ms} ms...",
            region.grim_geometry()
        );
        thread::sleep(Duration::from_millis(delay_ms));
    }
    let img = capture_region(region)?;
    let mask = BinaryMask::from_ppm(&img, &ColorMaskConfig::default());
    img.save(out)
        .map_err(|e| format!("failed to write '{}': {e}", out.display()))?;
    println!(
        "Saved {}x{} template to {} ({} green foreground pixels)",
        img.width,
        img.height,
        out.display(),
        mask.active_pixels
    );
    Ok(())
}

fn cmd_extract_glyphs(
    input: &Path,
    out_dir: &Path,
    labels: &str,
    mask_cfg: ColorMaskConfig,
) -> Result<(), String> {
    let img = PpmImage::load(input)?;
    let crops = extract_glyph_crops(&img, &mask_cfg);
    let chars: Vec<char> = labels.chars().collect();
    if crops.len() != chars.len() {
        return Err(format!(
            "segmented {} glyph(s) from '{}', but --labels '{}' has {} character(s)",
            crops.len(),
            input.display(),
            labels,
            chars.len()
        ));
    }
    for (ch, crop) in chars.into_iter().zip(crops) {
        if ch == '_' {
            continue;
        }
        let filename = glyph_filename(ch)?;
        let dst = out_dir.join(filename);
        crop.save(&dst)
            .map_err(|e| format!("failed to save '{}': {e}", dst.display()))?;
        println!(
            "Saved glyph '{ch}' ({}x{}) -> {}",
            crop.width,
            crop.height,
            dst.display()
        );
    }
    Ok(())
}

fn cmd_test(config_path: &Path, delay_ms: u64) -> Result<(), String> {
    let cfg = HudConfig::load(config_path)?;

    let sync_groups = cfg.all_state_sync_groups();
    let mut group_matchers: Vec<(String, StateSyncGroupConfig, TemplateMatcher)> = Vec::new();
    for (group_name, group) in sync_groups {
        if !group.states.is_empty() {
            let mask = group.mask.unwrap_or(cfg.mask);
            let matcher = TemplateMatcher::load_with_dilate(
                mask,
                group.min_score,
                group.dilate,
                &group.states,
            )?;
            group_matchers.push((group_name, group, matcher));
        }
    }

    let mut hold_glyphs = BTreeMap::new();
    for (name, hold) in &cfg.axis_holds {
        let mask = hold.mask.unwrap_or(cfg.mask);
        let glyphs = GlyphSet::load_dir(&hold.glyphs_dir, mask, hold.min_glyph_score)?;
        hold_glyphs.insert(name.clone(), glyphs);
    }

    if delay_ms > 0 {
        eprintln!("[cpit-hud] testing in {delay_ms} ms...");
        thread::sleep(Duration::from_millis(delay_ms));
    }

    let (ox, oy) = if cfg.window_relative {
        active_window_origin()
    } else {
        (0, 0)
    };

    let telem_frame = if let Some(ref telem_cfg) = cfg.telemetry {
        match fetch_one_frame(telem_cfg, Duration::from_millis(1500)) {
            Ok(v) => {
                println!(
                    "[telemetry] Connected to {} (live SSE frame received)",
                    telem_cfg.url
                );
                Some(v)
            }
            Err(e) => {
                println!(
                    "[telemetry] {} unavailable ({e}); falling back to HUD OCR",
                    telem_cfg.url
                );
                None
            }
        }
    } else {
        None
    };

    for (group_name, group, matcher) in &group_matchers {
        if let (Some(ref frame), Some(ref sf)) = (&telem_frame, &group.state_field) {
            let raw = lookup_scalar_string(frame, sf);
            let matched = raw.as_deref().and_then(|r| {
                group
                    .state_values
                    .iter()
                    .find(|(_, v)| v.as_str() == r)
                    .map(|(k, _)| k.as_str())
            });
            println!(
                "[state_sync:{group_name}] [telemetry] {sf}={raw:?} -> {:?}",
                matched.or(group.absent_state.as_deref())
            );
            for (sig_name, rule) in &group.signals {
                if let Some(ref ret) = rule.return_to {
                    if let Some(ref rf) = ret.ready_field {
                        let ratio = lookup_ratio(frame, rf, ret.ready_max_field.as_deref());
                        let ready = ratio.is_some_and(|r| r >= ret.min_fill_ratio);
                        println!(
                            "[return_to:{group_name}:{sig_name} -> {}] [telemetry] {rf}/{:?} = {:?} (min {:.2}) -> {}",
                            ret.state,
                            ret.ready_max_field,
                            ratio,
                            ret.min_fill_ratio,
                            if ready { "READY" } else { "NOT READY" }
                        );
                    }
                }
            }
            continue;
        }
        let region = expand_region(
            group.region.offset(ox, oy),
            group.search_x_margin,
            group.search_y_margin,
        );
        let t0 = Instant::now();
        let img = capture_region(region)?;
        let capture_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let result = matcher.classify(&img);
        let match_ms = t1.elapsed().as_secs_f64() * 1000.0;

        println!(
            "[state_sync:{group_name}] Capture: {:.2} ms | Match: {:.2} ms | Region: {}",
            capture_ms,
            match_ms,
            region.grim_geometry()
        );
        for (name, score) in &result.scores {
            println!("  - {name}: IoU = {score:.3}");
        }
        match result.best {
            Some((name, score)) => println!("  Detected state: {name} ({score:.3})"),
            None => match group.absent_state.as_deref() {
                Some(absent) => println!(
                    "  Detected state: {absent} (absent; no template above min_score {:.2})",
                    group.min_score
                ),
                None => println!(
                    "  Detected state: (none above min_score {:.2})",
                    group.min_score
                ),
            },
        }

        let default_mask = group.mask.unwrap_or(cfg.mask);
        if let Some(ref rec) = group.reconcile {
            if let Some(guard_region) = rec.hud_present_region {
                let guard_region = guard_region.offset(ox, oy);
                let mask_cfg = rec.hud_present_mask.unwrap_or(default_mask);
                let t0 = Instant::now();
                let img = capture_region(guard_region)?;
                let cap_ms = t0.elapsed().as_secs_f64() * 1000.0;
                let fill = BinaryMask::from_ppm(&img, &mask_cfg).fill_ratio();
                let present = fill >= rec.hud_min_fill_ratio;
                println!(
                    "[reconcile_guard:{group_name}] Capture: {:.2} ms | Region: {} | fill = {:.3} (min {:.2}) -> {}",
                    cap_ms,
                    guard_region.grim_geometry(),
                    fill,
                    rec.hud_min_fill_ratio,
                    if present { "HUD PRESENT" } else { "HUD HIDDEN" }
                );
            }
        }
        for (sig_name, rule) in &group.signals {
            let Some(ref ret) = rule.return_to else {
                continue;
            };
            let Some(ready_region) = ret.ready_region else {
                continue;
            };
            let ready_region = ready_region.offset(ox, oy);
            let mask_cfg = ret.ready_mask.unwrap_or(default_mask);
            let t0 = Instant::now();
            let img = capture_region(ready_region)?;
            let cap_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let mask = BinaryMask::from_ppm(&img, &mask_cfg);
            let fill = mask.fill_ratio();
            let ready = fill >= ret.min_fill_ratio;
            println!(
                "[return_to:{group_name}:{sig_name} -> {}] Capture: {:.2} ms | Region: {} | fill = {:.3} (min {:.2}) -> {}",
                ret.state,
                cap_ms,
                ready_region.grim_geometry(),
                fill,
                ret.min_fill_ratio,
                if ready { "READY" } else { "NOT READY" }
            );
        }
    }

    if let Some(ref frame) = telem_frame {
        let af = cfg
            .telemetry
            .as_ref()
            .and_then(|t| t.active_field.as_deref());
        for led in &cfg.telemetry_leds {
            let val = eval_telemetry_led(led, frame, af);
            let raw = lookup_scalar_string(frame, &led.field);
            println!(
                "[telemetry_led:{}] {}={raw:?} (equals {:?}) -> brightness={val}",
                led.target, led.field, led.equals
            );
        }
    }

    for (name, hold) in &cfg.axis_holds {
        if let (Some(ref frame), Some(ref vf)) = (&telem_frame, &hold.value_field) {
            let val = lookup_f32(frame, vf);
            let rate = hold
                .rate_field
                .as_deref()
                .and_then(|f| lookup_f32(frame, f));
            let mon = hold
                .hold_below
                .as_ref()
                .and_then(|hb| hb.field.as_deref())
                .and_then(|f| lookup_f32(frame, f));
            println!(
                "[axis_hold:{name}] [telemetry] {vf}={val:?} rate={rate:?} hold_below={mon:?}"
            );
            continue;
        }
        let glyphs = &hold_glyphs[name];
        let t0 = Instant::now();
        let mut tracked_dy = 0i32;
        if let Some((val_read, rate_read, mon_read)) =
            read_hold_regions_tracked(hold, glyphs, (ox, oy), &mut tracked_dy)
        {
            let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let val_region = hold.value_region.offset(ox, oy + tracked_dy);
            println!(
                "[axis_hold:{name}] value Capture+Parse: {:.2} ms | dy={tracked_dy:+} | Region: {} | text='{}' -> {:?}",
                total_ms,
                val_region.grim_geometry(),
                val_read.text,
                val_read.value
            );
            for (ch, score) in &val_read.glyphs {
                println!("  - '{ch}': IoU = {score:.3}");
            }
            if let (Some(rate_region), Some(rate_read)) = (hold.rate_region, rate_read) {
                let rate_region = rate_region.offset(ox, oy + tracked_dy);
                println!(
                    "[axis_hold:{name}] rate  Region: {} | text='{}' -> {:?}",
                    rate_region.grim_geometry(),
                    rate_read.text,
                    rate_read.value
                );
                for (ch, score) in &rate_read.glyphs {
                    println!("  - '{ch}': IoU = {score:.3}");
                }
            }
            if let (Some(ref hb), Some(hb_read)) = (&hold.hold_below, mon_read) {
                let hb_region = hb.region.offset(ox, oy + tracked_dy);
                println!(
                    "[axis_hold:{name}] hold_below Region: {} | text='{}' -> {:?} (<= {} for {} ms -> latch {:+.2})",
                    hb_region.grim_geometry(),
                    hb_read.text,
                    hb_read.value,
                    hb.threshold,
                    hb.hold_ms,
                    hb.latch_axis_value
                );
                for (ch, score) in &hb_read.glyphs {
                    println!("  - '{ch}': IoU = {score:.3}");
                }
            }
        } else {
            println!("[axis_hold:{name}] capture failed");
        }
    }

    Ok(())
}

#[derive(Copy, Clone, Debug, PartialEq)]
enum LiveModeCmd {
    None,
    Latch,
    Rate(f32),
    MonitorTarget(f32),
}

struct RunningAxisHold {
    stop_flag: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    use_alt_target: Arc<AtomicBool>,
    live_mode: Arc<Mutex<LiveModeCmd>>,
    mode_gen: Arc<AtomicU64>,
    axis: String,
    handle: Option<thread::JoinHandle<()>>,
}

impl RunningAxisHold {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn set_live_mode(&self, cmd: LiveModeCmd) {
        if let Ok(mut guard) = self.live_mode.lock() {
            *guard = cmd;
        }
        self.mode_gen.fetch_add(1, Ordering::SeqCst);
    }

    fn stop_and_zero(&mut self, client: &CpitClient) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = client.axis_offset(&self.axis, 0.0, 0);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct AliveGuard(Arc<AtomicBool>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Pure tracker for `AxisHoldConfig::hold_below` (idle latch + optional conditional floor).
struct HoldBelowTracker {
    threshold: f32,
    hold_dur: Duration,
    min_floor: Option<f32>,
    floor_armed: Option<bool>,
    below_since: Option<Instant>,
    latched: bool,
}

impl HoldBelowTracker {
    fn new(threshold: f32, hold_ms: u64, min_floor: Option<f32>) -> Self {
        Self {
            threshold,
            hold_dur: Duration::from_millis(hold_ms),
            min_floor,
            floor_armed: None,
            below_since: None,
            latched: false,
        }
    }

    /// Updates the tracker with the latest parsed reading at `now`.
    /// Returns `true` on the tick that transitions into the latched state.
    fn update(&mut self, reading: Option<f32>, now: Instant) -> bool {
        if self.latched {
            return false;
        }
        let Some(v) = reading.filter(|x| x.is_finite()) else {
            self.below_since = None;
            return false;
        };
        if v <= self.threshold {
            let since = *self.below_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= self.hold_dur {
                self.latched = true;
                return true;
            }
        } else {
            self.below_since = None;
        }
        false
    }

    /// Evaluates the conditional `min_floor` guard during value-hold (`latch`) mode.
    /// Returns `Some(deficit)` (> 0.0) when the floor is armed and `reading < min_floor`.
    fn check_floor_deficit(&mut self, reading: Option<f32>) -> Option<f32> {
        let floor = self.min_floor?;
        let v = reading.filter(|x| x.is_finite())?;
        let armed = *self.floor_armed.get_or_insert(v >= floor);
        if armed && v < floor {
            Some(floor - v)
        } else {
            None
        }
    }

    fn reset_floor(&mut self) {
        self.floor_armed = None;
    }

    fn reset(&mut self) {
        self.below_since = None;
        self.latched = false;
        self.floor_armed = None;
    }
}

/// Captures `value_region` plus optional `rate_region` and `monitor_region`. When all active
/// regions sit within a modest bounding box (<= 250k pixels), captures their union in a single
/// `grim` invocation and crops each sub-region in memory so they share the exact same frame.
fn capture_hold_regions(
    val_region: Region,
    rate_region: Option<Region>,
    monitor_region: Option<Region>,
) -> Option<(PpmImage, Option<PpmImage>, Option<PpmImage>)> {
    if rate_region.is_none() && monitor_region.is_none() {
        return Some((capture_region(val_region).ok()?, None, None));
    }
    let mut bounds = val_region;
    if let Some(r) = rate_region {
        bounds = bounds.union(r);
    }
    if let Some(m) = monitor_region {
        bounds = bounds.union(m);
    }
    let area = u64::from(bounds.w) * u64::from(bounds.h);
    if area <= 250_000 {
        let combined = capture_region(bounds).ok()?;
        let crop_sub =
            |r: Region| combined.crop((r.x - bounds.x) as u32, (r.y - bounds.y) as u32, r.w, r.h);
        let val_img = crop_sub(val_region)?;
        let rate_img = rate_region.and_then(crop_sub);
        let mon_img = monitor_region.and_then(crop_sub);
        Some((val_img, rate_img, mon_img))
    } else {
        let val_img = capture_region(val_region).ok()?;
        let rate_img = rate_region.and_then(|r| capture_region(r).ok());
        let mon_img = monitor_region.and_then(|m| capture_region(m).ok());
        Some((val_img, rate_img, mon_img))
    }
}

fn resolve_origin(window_relative: bool) -> (i32, i32) {
    if window_relative {
        active_window_origin()
    } else {
        (0, 0)
    }
}

fn numeric_read_from_telemetry(value: Option<f32>) -> digits::NumericRead {
    digits::NumericRead {
        value,
        text: value.map_or_else(|| "none".to_string(), |v| format!("{v:.2}")),
        glyphs: Vec::new(),
    }
}

/// Reads `value`, optional `rate`, and optional `hold_below` for an `axis_hold` tick,
/// preferring live SSE JSON telemetry when configured and fresh, and falling back
/// automatically to `grim` HUD OCR when telemetry is disconnected or stale.
#[allow(clippy::type_complexity)]
fn read_hold_values(
    cfg: &AxisHoldConfig,
    glyphs: &GlyphSet,
    telemetry: Option<&TelemetryStore>,
    win_origin: (i32, i32),
    tracked_dy: &mut i32,
) -> Option<(
    digits::NumericRead,
    Option<digits::NumericRead>,
    Option<digits::NumericRead>,
)> {
    if let (Some(store), Some(ref val_field)) = (telemetry, &cfg.value_field) {
        let mon_field = cfg.hold_below.as_ref().and_then(|hb| hb.field.as_deref());
        match store.read_fields(val_field, cfg.rate_field.as_deref(), mon_field) {
            TelemetryRead::Fresh {
                value,
                rate,
                monitor,
            } => {
                // If `value_field` is missing in a fresh frame (e.g. menu ping frame), treat as inactive.
                let v = value?;
                let val_read = numeric_read_from_telemetry(Some(v));
                let rate_read = cfg
                    .rate_field
                    .as_ref()
                    .map(|_| numeric_read_from_telemetry(rate));
                let mon_read = mon_field.map(|_| numeric_read_from_telemetry(monitor));
                return Some((val_read, rate_read, mon_read));
            }
            TelemetryRead::Inactive => return None,
            TelemetryRead::Unavailable => {
                // Stream disconnected or stale -> fall back seamlessly to HUD OCR.
            }
        }
    }
    read_hold_regions_tracked(cfg, glyphs, win_origin, tracked_dy)
}

/// Captures all active regions for an `axis_hold` in a single `grim` call (when `search_y_margin > 0`,
/// padded vertically by `±search_y_margin`) and reads `value`, optional `rate`, and optional `hold_below`.
/// When `value` fails to parse at `*tracked_dy` and `search_y_margin > 0`, scans horizontal text bands
/// in memory to re-lock `*tracked_dy` across vertical HUD drift (preferring a `dy` where both `value`
/// and `rate` parse cleanly).
#[allow(clippy::type_complexity)]
fn read_hold_regions_tracked(
    cfg: &AxisHoldConfig,
    glyphs: &GlyphSet,
    win_origin: (i32, i32),
    tracked_dy: &mut i32,
) -> Option<(
    digits::NumericRead,
    Option<digits::NumericRead>,
    Option<digits::NumericRead>,
)> {
    let eff_val = cfg.value_region.offset(win_origin.0, win_origin.1);
    let eff_rate = cfg
        .rate_region
        .map(|r| r.offset(win_origin.0, win_origin.1));
    let eff_mon = cfg
        .hold_below
        .as_ref()
        .map(|hb| hb.region.offset(win_origin.0, win_origin.1));

    if cfg.search_y_margin == 0 {
        let (val_img, rate_img, mon_img) = capture_hold_regions(eff_val, eff_rate, eff_mon)?;
        let val_read =
            glyphs.read_number_trimmed(&val_img, cfg.value_strip_prefix, cfg.value_strip_suffix);
        let rate_read = rate_img.as_ref().map(|img| {
            glyphs.read_number_trimmed(img, cfg.rate_strip_prefix, cfg.rate_strip_suffix)
        });
        let mon_read = match (&cfg.hold_below, &mon_img) {
            (Some(hb), Some(img)) => {
                Some(glyphs.read_number_trimmed(img, hb.strip_prefix, hb.strip_suffix))
            }
            _ => None,
        };
        return Some((val_read, rate_read, mon_read));
    }

    let mut bounds = eff_val;
    if let Some(r) = eff_rate {
        bounds = bounds.union(r);
    }
    if let Some(m) = eff_mon {
        bounds = bounds.union(m);
    }
    let margin = cfg.search_y_margin as i32;
    let pad_y0 = (bounds.y - margin).max(0);
    let pad_y1 = bounds.y + bounds.h as i32 + margin;
    let padded = Region {
        x: bounds.x,
        y: pad_y0,
        w: bounds.w,
        h: (pad_y1 - pad_y0).max(1) as u32,
    };
    let combined = capture_region(padded).ok()?;

    let eval_at = |dy: i32| -> Option<(
        digits::NumericRead,
        Option<digits::NumericRead>,
        Option<digits::NumericRead>,
    )> {
        let crop_shifted = |r: Region| -> Option<PpmImage> {
            let rx = r.x - padded.x;
            let ry = r.y + dy - padded.y;
            if rx < 0 || ry < 0 {
                return None;
            }
            combined.crop(rx as u32, ry as u32, r.w, r.h)
        };
        let val_img = crop_shifted(eff_val)?;
        let val_read =
            glyphs.read_number_trimmed(&val_img, cfg.value_strip_prefix, cfg.value_strip_suffix);
        let rate_read = eff_rate.and_then(crop_shifted).map(|img| {
            glyphs.read_number_trimmed(&img, cfg.rate_strip_prefix, cfg.rate_strip_suffix)
        });
        let mon_read = match (&cfg.hold_below, eff_mon.and_then(crop_shifted)) {
            (Some(hb), Some(img)) => {
                Some(glyphs.read_number_trimmed(&img, hb.strip_prefix, hb.strip_suffix))
            }
            _ => None,
        };
        Some((val_read, rate_read, mon_read))
    };

    // Fast path: try the current tracked vertical offset first.
    let current = eval_at(*tracked_dy);
    if let Some(ref res) = current {
        let val_ok = res.0.value.is_some();
        let rate_ok = eff_rate.is_none() || res.1.as_ref().is_some_and(|r| r.value.is_some());
        if val_ok && rate_ok {
            return current;
        }
    }

    // Fallback: scan horizontal text bands inside the padded `eff_val` column slice.
    let slice_x = (eff_val.x - padded.x).max(0) as u32;
    let slice_w = eff_val.w.min(padded.w.saturating_sub(slice_x));
    let Some(val_strip) = combined.crop(slice_x, 0, slice_w, padded.h) else {
        return current;
    };
    let min_h = (eff_val.h / 3).clamp(8, 14);
    let max_h = eff_val.h.saturating_add(4);
    let bands = glyphs.find_line_bands(&val_strip, min_h, max_h, 3);
    let nominal_center_y = eff_val.y + (eff_val.h as i32) / 2;

    let mut best: Option<(
        u8,
        i32,
        (
            digits::NumericRead,
            Option<digits::NumericRead>,
            Option<digits::NumericRead>,
        ),
    )> = None;
    if let Some(cur) = current {
        if cur.0.value.is_some() {
            best = Some((1, *tracked_dy, cur));
        }
    }

    for band_cy in bands {
        let cand_dy = ((padded.y + band_cy) - nominal_center_y).clamp(-margin, margin);
        if cand_dy == *tracked_dy {
            continue;
        }
        let Some(res) = eval_at(cand_dy) else {
            continue;
        };
        if res.0.value.is_none() {
            continue;
        }
        let rate_ok = eff_rate.is_some() && res.1.as_ref().is_some_and(|r| r.value.is_some());
        let score = if rate_ok { 2 } else { 1 };
        let replace = match &best {
            None => true,
            Some((best_score, best_dy, _)) => {
                score > *best_score
                    || (score == *best_score
                        && (cand_dy - *tracked_dy).abs() < (*best_dy - *tracked_dy).abs())
            }
        };
        if replace {
            best = Some((score, cand_dy, res));
        }
    }

    if let Some((_, best_dy, res)) = best {
        *tracked_dy = best_dy;
        return Some(res);
    }

    eval_at(*tracked_dy)
}

const MONITOR_DROPOUT_FALLBACK_FRAMES: u32 = 5;

/// Tracks consecutive unreadable monitor frames in `MonitorTarget` mode before falling back
/// to a safe negative rate, preventing brief dropouts from clearing the jump baseline.
struct MonitorDropoutDebounce {
    threshold: u32,
    consecutive_none: u32,
}

impl MonitorDropoutDebounce {
    const fn new(threshold: u32) -> Self {
        Self {
            threshold,
            consecutive_none: 0,
        }
    }

    /// Records a missing monitor frame and returns `true` once `threshold` consecutive misses occur.
    fn on_missing(&mut self) -> bool {
        self.consecutive_none = self.consecutive_none.saturating_add(1);
        self.consecutive_none >= self.threshold
    }

    fn reset(&mut self) {
        self.consecutive_none = 0;
    }
}

/// Computes the additive CPit axis offset needed to hold `target_axis_value` given `base_axis`.
fn target_axis_offset(target_axis_value: f32, base_axis: f32) -> f32 {
    (target_axis_value - base_axis).clamp(-2.0, 2.0)
}

/// Holds an optional crash-safety `failsafe_axis_value` (with deadman TTL) and/or watches for
/// HUD recovery (`watch_recovery`). Returns `true` if `ctrl` successfully re-armed, or `false`
/// on manual axis breakout (`disarm_axis_delta`), mode-signal change, stop signal, or IPC error
/// (caller must zero axis).
#[allow(clippy::too_many_arguments)]
fn run_failsafe_or_standby(
    name: &str,
    client: &CpitClient,
    cfg: &AxisHoldConfig,
    ctrl: &mut AxisHoldController,
    glyphs: &GlyphSet,
    telemetry: Option<&TelemetryStore>,
    worker_stop: &AtomicBool,
    worker_mode_gen: &AtomicU64,
    entry_mode_gen: u64,
    armed_base_axis: Option<f32>,
    window_relative: bool,
    live_cmd: LiveModeCmd,
    use_monitor_source: bool,
    period: Duration,
    watch_recovery: bool,
    tracked_dy: &mut i32,
) -> bool {
    let failsafe = cfg.failsafe_axis_value;
    if failsafe.is_none() && !watch_recovery {
        return false;
    }

    let tick_period = if failsafe.is_some() || cfg.disarm_axis_delta.is_some() {
        period
    } else {
        Duration::from_millis(250)
    };
    let probe_interval = Duration::from_millis(250);
    let mut last_probe = Instant::now();

    while !worker_stop.load(Ordering::SeqCst) {
        let loop_start = Instant::now();

        if worker_mode_gen.load(Ordering::SeqCst) != entry_mode_gen {
            eprintln!(
                "[cpit-hud] axis_hold '{name}' exited standby/failsafe on mode signal"
            );
            return false;
        }

        if cfg.disarm_axis_delta.is_some() || failsafe.is_some() {
            match client.get_axis(&cfg.axis) {
                Ok(cur_base) => {
                    if let (Some(delta_lim), Some(armed_base)) =
                        (cfg.disarm_axis_delta, armed_base_axis)
                    {
                        if (cur_base - armed_base).abs() >= delta_lim {
                            eprintln!(
                                "[cpit-hud] axis_hold '{name}' disarmed from standby/failsafe by {} movement ({armed_base:+.3} -> {cur_base:+.3}, delta {:.3} >= {delta_lim:.3})",
                                cfg.axis,
                                (cur_base - armed_base).abs()
                            );
                            return false;
                        }
                    }
                    if let Some(fs_val) = failsafe {
                        let offset = target_axis_offset(fs_val, cur_base);
                        if let Err(e) = client.axis_offset(&cfg.axis, offset, cfg.ttl_ms) {
                            eprintln!(
                                "[cpit-hud] axis_hold '{name}' IPC error during failsafe hold: {e}"
                            );
                            return false;
                        }
                    }
                }
                Err(e) => {
                    eprintln!(
                        "[cpit-hud] axis_hold '{name}' disarmed from standby/failsafe: failed to query {}: {e}",
                        cfg.axis
                    );
                    return false;
                }
            }
        }

        if watch_recovery && last_probe.elapsed() >= probe_interval {
            last_probe = Instant::now();
            let win_origin = resolve_origin(window_relative);
            let probe = read_hold_values(cfg, glyphs, telemetry, win_origin, tracked_dy)
                .and_then(|(val_read, _, _)| val_read.value);
            if ctrl.try_arm(probe).is_ok() {
                if let LiveModeCmd::MonitorTarget(t) = live_cmd {
                    ctrl.switch_source_target(t);
                } else if use_monitor_source {
                    ctrl.clear_jump_baseline();
                }
                eprintln!(
                    "[cpit-hud] axis_hold '{name}' re-armed at {:?} -> holding {} on {}",
                    probe,
                    ctrl.active_target(),
                    cfg.axis
                );
                return true;
            }
        }

        if let Some(rem) = tick_period.checked_sub(loop_start.elapsed()) {
            thread::sleep(rem);
        }
    }

    false
}

#[allow(clippy::too_many_arguments)]
fn spawn_axis_hold_worker(
    name: String,
    socket_path: PathBuf,
    cfg: AxisHoldConfig,
    initial_mode: LiveModeCmd,
    glyphs: Arc<GlyphSet>,
    telemetry: Option<TelemetryStore>,
    window_relative: bool,
    verbose: bool,
) -> RunningAxisHold {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_flag);
    let alive = Arc::new(AtomicBool::new(true));
    let worker_alive = Arc::clone(&alive);
    let use_alt_target = Arc::new(AtomicBool::new(false));
    let worker_alt = Arc::clone(&use_alt_target);
    let live_mode = Arc::new(Mutex::new(initial_mode));
    let worker_live_mode = Arc::clone(&live_mode);
    let mode_gen = Arc::new(AtomicU64::new(0));
    let worker_mode_gen = Arc::clone(&mode_gen);
    let axis = cfg.axis.clone();

    let handle = thread::spawn(move || {
        let _alive_guard = AliveGuard(worker_alive);
        let client = CpitClient::new(&socket_path);
        let mut cfg = cfg;
        let period = Duration::from_secs_f64(1.0 / f64::from(cfg.poll_hz));

        // Optional physical/base axis arming gate & initial position latch for breakout detection.
        let armed_base_axis = if cfg.arm_axis_min.is_some()
            || cfg.arm_axis_max.is_some()
            || cfg.disarm_axis_delta.is_some()
            || cfg.hold_below.is_some()
            || cfg.failsafe_axis_value.is_some()
        {
            match client.get_axis(&cfg.axis) {
                Ok(base_val) => {
                    if let Some(min_val) = cfg.arm_axis_min {
                        if base_val < min_val {
                            eprintln!(
                                "[cpit-hud] axis_hold '{name}' refused to arm: base {}={base_val:+.3} < arm_axis_min {min_val:+.3}",
                                cfg.axis
                            );
                            return;
                        }
                    }
                    if let Some(max_val) = cfg.arm_axis_max {
                        if base_val > max_val {
                            eprintln!(
                                "[cpit-hud] axis_hold '{name}' refused to arm: base {}={base_val:+.3} > arm_axis_max {max_val:+.3}",
                                cfg.axis
                            );
                            return;
                        }
                    }
                    // Bound effective offset clamps to the true [-1.0 - base, +1.0 - base] travel
                    // so anti-windup stops cleanly at exact 0% and 100% virtual axis limits.
                    let (min_eff, max_eff) = if cfg.invert {
                        (
                            cfg.min_output.max(base_val - 1.0),
                            cfg.max_output.min(base_val + 1.0),
                        )
                    } else {
                        (
                            cfg.min_output.max(-1.0 - base_val),
                            cfg.max_output.min(1.0 - base_val),
                        )
                    };
                    if min_eff <= max_eff {
                        cfg.min_output = min_eff;
                        cfg.max_output = max_eff;
                    }
                    Some(base_val)
                }
                Err(e) => {
                    eprintln!(
                        "[cpit-hud] axis_hold '{name}' refused to arm: failed to query {}: {e}",
                        cfg.axis
                    );
                    return;
                }
            }
        } else {
            None
        };

        let mut ctrl = AxisHoldController::new(cfg.clone());
        let mut use_monitor_source = false;
        match initial_mode {
            LiveModeCmd::Rate(r) => ctrl.set_direct_rate(r),
            LiveModeCmd::MonitorTarget(t) => {
                use_monitor_source = true;
                ctrl.switch_source_target(t);
            }
            LiveModeCmd::Latch | LiveModeCmd::None => {}
        }

        // Initial arming check against value_region, retrying briefly (up to 3 ticks) if the HUD
        // is momentarily unreadable so crash-safety failsafe engages rapidly when configured.
        let max_arm_attempts = cfg.max_bad_frames.clamp(1, 3);
        let mut win_origin = resolve_origin(window_relative);
        let mut last_origin_refresh = Instant::now();
        let mut tracked_dy = 0i32;
        let mut armed_val = None;
        for attempt in 1..=max_arm_attempts {
            if worker_stop.load(Ordering::SeqCst) {
                return;
            }
            if attempt > 1 {
                win_origin = resolve_origin(window_relative);
                last_origin_refresh = Instant::now();
            }
            let init_val = read_hold_values(
                &cfg,
                &glyphs,
                telemetry.as_ref(),
                win_origin,
                &mut tracked_dy,
            )
            .and_then(|(val_read, _, _)| val_read.value);
            match ctrl.try_arm(init_val) {
                Ok(()) => {
                    armed_val = init_val;
                    break;
                }
                Err(reason) if init_val.is_none() && attempt < max_arm_attempts => {
                    if verbose {
                        eprintln!(
                            "[cpit-hud] [{name}] arm retry {attempt}/{max_arm_attempts}: {reason}"
                        );
                    }
                    thread::sleep(period);
                }
                Err(reason) => {
                    eprintln!(
                        "[cpit-hud] axis_hold '{name}' refused to arm (value={init_val:?}): {reason}"
                    );
                    return;
                }
            }
        }
        eprintln!(
            "[cpit-hud] axis_hold '{name}' armed at {:?} -> holding {} on {}",
            armed_val,
            ctrl.active_target(),
            cfg.axis
        );

        let mut last_tick = Instant::now();
        let mut last_commanded_offset: Option<f32> = None;
        let mut last_mode_gen = worker_mode_gen.load(Ordering::SeqCst);
        let mut monitor_dropout = MonitorDropoutDebounce::new(MONITOR_DROPOUT_FALLBACK_FRAMES);
        let mut hold_below_tracker = cfg
            .hold_below
            .as_ref()
            .map(|hb| HoldBelowTracker::new(hb.threshold, hb.hold_ms, hb.min_floor));

        while !worker_stop.load(Ordering::SeqCst) {
            let loop_start = Instant::now();
            let dt_s = last_tick.elapsed().as_secs_f32().max(1e-3);
            last_tick = loop_start;

            // Optional physical/base axis query for breakout detection and latched-idle offset math.
            let mut cur_base_axis = armed_base_axis;
            if cfg.disarm_axis_delta.is_some()
                || hold_below_tracker.as_ref().is_some_and(|t| t.latched)
            {
                match client.get_axis(&cfg.axis) {
                    Ok(cur_base) => {
                        cur_base_axis = Some(cur_base);
                        if let (Some(delta_lim), Some(armed_base)) =
                            (cfg.disarm_axis_delta, armed_base_axis)
                        {
                            if (cur_base - armed_base).abs() >= delta_lim {
                                eprintln!(
                                    "[cpit-hud] axis_hold '{name}' disarmed by {} movement ({armed_base:+.3} -> {cur_base:+.3}, delta {:.3} >= {delta_lim:.3})",
                                    cfg.axis,
                                    (cur_base - armed_base).abs()
                                );
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!(
                            "[cpit-hud] axis_hold '{name}' disarmed: failed to query {}: {e}",
                            cfg.axis
                        );
                        break;
                    }
                }
            }

            let cur_mode_gen = worker_mode_gen.load(Ordering::SeqCst);
            let mode_changed = cur_mode_gen != last_mode_gen;
            let mut just_unlatched = false;
            if mode_changed {
                last_mode_gen = cur_mode_gen;
                if let Some(ref mut tracker) = hold_below_tracker {
                    if tracker.latched {
                        tracker.reset();
                        just_unlatched = true;
                        eprintln!(
                            "[cpit-hud] axis_hold '{name}' unlatched by mode signal; resuming control"
                        );
                    }
                }
            }

            // While latched by `hold_below`, keep virtual axis pinned to `latch_axis_value`
            // (with deadman TTL) without running OCR or the PI loop.
            if let (Some(ref hb), Some(ref tracker)) = (&cfg.hold_below, &hold_below_tracker) {
                if tracker.latched {
                    let base = cur_base_axis.unwrap_or(0.0);
                    let offset = (hb.latch_axis_value - base).clamp(-2.0, 2.0);
                    if let Err(e) = client.axis_offset(&cfg.axis, offset, cfg.ttl_ms) {
                        eprintln!("[cpit-hud] axis_hold '{name}' IPC error while latched: {e}");
                        break;
                    }
                    if let Some(rem) = period.checked_sub(loop_start.elapsed()) {
                        thread::sleep(rem);
                    }
                    continue;
                }
            }

            if window_relative && last_origin_refresh.elapsed() >= Duration::from_secs(1) {
                win_origin = active_window_origin();
                last_origin_refresh = Instant::now();
            }

            let (val_read, rate_read, mon_read) = match read_hold_values(
                &cfg,
                &glyphs,
                telemetry.as_ref(),
                win_origin,
                &mut tracked_dy,
            ) {
                Some((v, r, m)) => (Some(v), r, m),
                None => (None, None, None),
            };
            let value = val_read.as_ref().and_then(|r| r.value);
            if window_relative && value.is_none() {
                // Immediately refresh window origin on any unreadable frame so an accidental
                // fullscreen toggle recovers on the very next tick.
                win_origin = active_window_origin();
                last_origin_refresh = Instant::now();
            }
            let direct_rate = rate_read.as_ref().and_then(|r| r.value);

            // Optional secondary `hold_below` monitor check (idle latch + conditional floor).
            // Skip idle-latch triggering when actively commanding a climb (`Rate(>0)`) or
            // targeting a higher monitor setpoint (`MonitorTarget(>threshold)`), so lifting off
            // from the ground never gets immediately cut back to idle.
            let live_cmd_now = worker_live_mode
                .lock()
                .map(|g| *g)
                .unwrap_or(LiveModeCmd::None);
            let climbing_off_deck = match live_cmd_now {
                LiveModeCmd::Rate(r) => r > 0.0,
                LiveModeCmd::MonitorTarget(t) => {
                    cfg.hold_below.as_ref().is_some_and(|hb| t > hb.threshold)
                }
                LiveModeCmd::Latch | LiveModeCmd::None => false,
            };
            let mut hb_monitor_val = None;
            if let (Some(ref hb), Some(ref mut tracker)) =
                (&cfg.hold_below, &mut hold_below_tracker)
            {
                let hb_val = mon_read.as_ref().and_then(|r| r.value);
                hb_monitor_val = hb_val;
                if climbing_off_deck {
                    tracker.below_since = None;
                } else if tracker.update(hb_val, Instant::now()) {
                    eprintln!(
                        "[cpit-hud] axis_hold '{name}' latching {} to {:+.2} (monitor {:?} <= {} for {} ms)",
                        cfg.axis, hb.latch_axis_value, hb_val, hb.threshold, hb.hold_ms
                    );
                    let base = cur_base_axis.unwrap_or(0.0);
                    let offset = (hb.latch_axis_value - base).clamp(-2.0, 2.0);
                    if let Err(e) = client.axis_offset(&cfg.axis, offset, cfg.ttl_ms) {
                        eprintln!("[cpit-hud] axis_hold '{name}' IPC error on latch: {e}");
                        break;
                    }
                    if let Some(rem) = period.checked_sub(loop_start.elapsed()) {
                        thread::sleep(rem);
                    }
                    continue;
                }
            }

            if worker_stop.load(Ordering::SeqCst) {
                break;
            }

            let live_cmd = live_cmd_now;
            match live_cmd {
                LiveModeCmd::Latch => {
                    if mode_changed
                        && (ctrl.is_direct_rate() || use_monitor_source || just_unlatched)
                    {
                        if use_monitor_source {
                            use_monitor_source = false;
                            ctrl.switch_source_latch();
                            eprintln!("[cpit-hud] axis_hold '{name}' returning to latched value");
                        } else {
                            ctrl.latch_current_value();
                            eprintln!(
                                "[cpit-hud] axis_hold '{name}' latched value -> {:.1}",
                                ctrl.active_target()
                            );
                        }
                        if let Some(ref mut tracker) = hold_below_tracker {
                            tracker.reset_floor();
                        }
                    }
                }
                LiveModeCmd::Rate(r) => {
                    if mode_changed {
                        if use_monitor_source {
                            use_monitor_source = false;
                            ctrl.clear_jump_baseline();
                        }
                        if let Some(ref mut tracker) = hold_below_tracker {
                            tracker.reset_floor();
                        }
                    }
                    ctrl.set_direct_rate(r);
                }
                LiveModeCmd::MonitorTarget(t) => {
                    if mode_changed || !use_monitor_source {
                        use_monitor_source = true;
                        ctrl.switch_source_target(t);
                        if let Some(ref mut tracker) = hold_below_tracker {
                            tracker.reset_floor();
                        }
                        eprintln!("[cpit-hud] axis_hold '{name}' monitor target -> {t:.1}");
                    }
                }
                LiveModeCmd::None => {
                    if let Some(alt_t) = cfg.alt_target {
                        let base_t = cfg.target.unwrap_or_else(|| ctrl.active_target());
                        let active_target = if worker_alt.load(Ordering::Relaxed) {
                            alt_t
                        } else {
                            base_t
                        };
                        ctrl.set_target(active_target);
                    }
                }
            }

            // Conditional floor guard: in primary value-hold (`!is_direct_rate && !use_monitor_source`),
            // if the secondary monitor drops below `min_floor`, raise target to clear it.
            if !ctrl.is_direct_rate() && !use_monitor_source {
                if let (Some(ref mut tracker), Some(cur_val)) = (&mut hold_below_tracker, value) {
                    if let Some(deficit) = tracker.check_floor_deficit(hb_monitor_val) {
                        let floor_target = cur_val + deficit;
                        if floor_target > ctrl.active_target() {
                            ctrl.set_target(floor_target);
                        }
                    }
                }
            }

            let step_value = if use_monitor_source {
                if hb_monitor_val.is_some() {
                    monitor_dropout.reset();
                    if ctrl.is_direct_rate() {
                        // Secondary monitor just came into range: switch cleanly back to tracking it.
                        if let LiveModeCmd::MonitorTarget(t) = live_cmd {
                            ctrl.switch_source_target(t);
                        }
                    }
                    hb_monitor_val
                } else if value.is_some() {
                    if monitor_dropout.on_missing() {
                        // Secondary monitor has been out of range for consecutive frames (e.g.
                        // above radar altimeter ceiling), while primary HUD is still readable:
                        // descend gently at -max_neg_rate until the secondary monitor appears.
                        if !ctrl.is_direct_rate() {
                            ctrl.clear_jump_baseline();
                        }
                        ctrl.set_direct_rate(-cfg.max_neg_rate);
                        value
                    } else {
                        // Hold current control mode/target during brief monitor dropouts without
                        // clearing the jump baseline or commanding direct descent.
                        None
                    }
                } else {
                    monitor_dropout.reset();
                    None
                }
            } else {
                monitor_dropout.reset();
                value
            };
            let outcome = ctrl.step(step_value, direct_rate, dt_s);
            if verbose {
                let outcome_str = match &outcome {
                    StepOutcome::Command { offset, .. } => format!("offset={offset:+.4}"),
                    StepOutcome::HoldLast => "HoldLast".to_string(),
                    StepOutcome::Occluded => "Occluded".to_string(),
                    StepOutcome::Disarmed(reason) => format!("Disarmed({reason})"),
                };
                eprintln!(
                    "[cpit-hud] [{name}] val={:?} ('{}') rate={:?} ('{}') -> {outcome_str}",
                    value,
                    val_read.as_ref().map(|r| r.text.as_str()).unwrap_or(""),
                    direct_rate,
                    rate_read.as_ref().map(|r| r.text.as_str()).unwrap_or(""),
                );
            }

            match outcome {
                StepOutcome::Command { offset, ttl_ms } => {
                    last_commanded_offset = Some(offset);
                    if let Err(e) = client.axis_offset(&cfg.axis, offset, ttl_ms) {
                        eprintln!("[cpit-hud] axis_hold '{name}' IPC error: {e}");
                        break;
                    }
                }
                StepOutcome::HoldLast => {
                    // Keep refreshing the last safe offset during brief HUD glitches/occlusions
                    // so CPit's deadman TTL does not expire early before `max_bad_frames`.
                    if let Some(offset) = last_commanded_offset {
                        if let Err(e) = client.axis_offset(&cfg.axis, offset, cfg.ttl_ms) {
                            eprintln!("[cpit-hud] axis_hold '{name}' IPC error on HoldLast: {e}");
                            break;
                        }
                    }
                }
                StepOutcome::Occluded => {
                    last_commanded_offset = None;
                    if let Some(fs_val) = cfg.failsafe_axis_value {
                        eprintln!(
                            "[cpit-hud] axis_hold '{name}' paused (HUD occluded, holding failsafe {fs_val:+.2} on {}); watching for recovery...",
                            cfg.axis
                        );
                    } else {
                        let _ = client.axis_offset(&cfg.axis, 0.0, 0);
                        eprintln!(
                            "[cpit-hud] axis_hold '{name}' paused (HUD occluded, axis zeroed); watching for recovery..."
                        );
                    }
                    let recovered = run_failsafe_or_standby(
                        &name,
                        &client,
                        &cfg,
                        &mut ctrl,
                        &glyphs,
                        telemetry.as_ref(),
                        &worker_stop,
                        &worker_mode_gen,
                        last_mode_gen,
                        armed_base_axis,
                        window_relative,
                        live_cmd,
                        use_monitor_source,
                        period,
                        true,
                        &mut tracked_dy,
                    );
                    if !recovered {
                        break;
                    }
                    monitor_dropout.reset();
                    win_origin = resolve_origin(window_relative);
                    last_origin_refresh = Instant::now();
                    last_tick = Instant::now();
                    continue;
                }
                StepOutcome::Disarmed(reason) => {
                    eprintln!("[cpit-hud] axis_hold '{name}' safety disarm: {reason}");
                    if let Some(fs_val) = cfg.failsafe_axis_value {
                        eprintln!(
                            "[cpit-hud] axis_hold '{name}' holding failsafe {fs_val:+.2} on {} until manual breakout or stop",
                            cfg.axis
                        );
                        let _ = run_failsafe_or_standby(
                            &name,
                            &client,
                            &cfg,
                            &mut ctrl,
                            &glyphs,
                            telemetry.as_ref(),
                            &worker_stop,
                            &worker_mode_gen,
                            last_mode_gen,
                            armed_base_axis,
                            window_relative,
                            live_cmd,
                            use_monitor_source,
                            period,
                            false,
                            &mut tracked_dy,
                        );
                    }
                    break;
                }
            }

            if let Some(rem) = period.checked_sub(loop_start.elapsed()) {
                thread::sleep(rem);
            }
        }

        let _ = client.axis_offset(&cfg.axis, 0.0, 0);
        if let (Some(url), Some(scmd)) = (cfg.status_url.as_deref(), cfg.status_cmd.as_deref()) {
            let body = serde_json::json!({ "cmd": scmd, "group": "" });
            let _ = telemetry::post_json(url, &body, Duration::from_millis(400));
        }
        eprintln!("[cpit-hud] axis_hold '{name}' disarmed (axis zeroed).");
    });

    RunningAxisHold {
        stop_flag,
        alive,
        use_alt_target,
        live_mode,
        mode_gen,
        axis,
        handle: Some(handle),
    }
}

fn cmd_run(socket_path: &Path, config_path: &Path, verbose: bool) -> Result<(), String> {
    let cfg = HudConfig::load(config_path)?;
    let mut loaded_sync_groups: Vec<(String, StateSyncGroupConfig, TemplateMatcher)> = Vec::new();
    for (group_name, group) in cfg.all_state_sync_groups() {
        if !group.signals.is_empty() {
            let mask = group.mask.unwrap_or(cfg.mask);
            let matcher = TemplateMatcher::load_with_dilate(
                mask,
                group.min_score,
                group.dilate,
                &group.states,
            )?;
            loaded_sync_groups.push((group_name, group, matcher));
        }
    }
    let total_state_signals: usize = loaded_sync_groups
        .iter()
        .map(|(_, g, _)| g.signals.len())
        .sum();

    // Map controller name -> (AxisHoldConfig, GlyphSet)
    let mut hold_by_name: BTreeMap<String, (AxisHoldConfig, Arc<GlyphSet>)> = BTreeMap::new();
    // Map primary hold/toggle signal -> controller name
    let mut signal_to_hold: BTreeMap<String, String> = BTreeMap::new();
    // Map idempotent mode signal -> (controller name, ModeTarget)
    let mut mode_signal_to_hold: BTreeMap<String, (String, ModeTarget)> = BTreeMap::new();
    // Map direct monitor-target signal -> (controller name, target value)
    let mut monitor_signal_to_hold: BTreeMap<String, (String, f32)> = BTreeMap::new();
    // Map stepped rate signal -> (controller name, step_up: bool)
    let mut step_signal_to_hold: BTreeMap<String, (String, bool)> = BTreeMap::new();
    // Map alt-target toggle signal -> controller name
    let mut alt_signal_to_hold: BTreeMap<String, String> = BTreeMap::new();
    // Map external disarm signal -> list of controller names
    let mut disarm_signal_to_holds: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (name, hold) in &cfg.axis_holds {
        let mask = hold.mask.unwrap_or(cfg.mask);
        let glyphs = Arc::new(GlyphSet::load_dir(
            &hold.glyphs_dir,
            mask,
            hold.min_glyph_score,
        )?);
        if let Some(ref sig) = hold.signal {
            signal_to_hold.insert(sig.clone(), name.clone());
        }
        for (mode_sig, &target_val) in &hold.mode_signals {
            mode_signal_to_hold.insert(mode_sig.clone(), (name.clone(), target_val));
        }
        for (mon_sig, &target_val) in &hold.monitor_signals {
            monitor_signal_to_hold.insert(mon_sig.clone(), (name.clone(), target_val));
        }
        if let Some(ref rs) = hold.rate_steps {
            step_signal_to_hold.insert(rs.minus_signal.clone(), (name.clone(), false));
            step_signal_to_hold.insert(rs.plus_signal.clone(), (name.clone(), true));
        }
        if let Some(ref alt_sig) = hold.alt_target_signal {
            alt_signal_to_hold.insert(alt_sig.clone(), name.clone());
        }
        for disarm_sig in &hold.disarm_signals {
            disarm_signal_to_holds
                .entry(disarm_sig.clone())
                .or_default()
                .push(name.clone());
        }
        hold_by_name.insert(name.clone(), (hold.clone(), glyphs));
    }

    let client = CpitClient::new(socket_path);
    let (proto_ver, cpit_ver) = client.hello()?;
    if proto_ver != EXPECTED_PROTOCOL_VERSION {
        return Err(format!(
            "unsupported CPit IPC protocol version {proto_ver} (expected {EXPECTED_PROTOCOL_VERSION})"
        ));
    }
    eprintln!(
        "[cpit-hud] connected to cpit v{cpit_ver} (protocol v{proto_ver}), watching {total_state_signals} state signal(s) across {} group(s) and {} axis_hold(s)",
        loaded_sync_groups.len(),
        hold_by_name.len()
    );

    let mut stream = client
        .connect_watch()
        .map_err(|e| format!("failed to subscribe to cpit watch: {e}"))?;

    let telemetry_sub = cfg.telemetry.clone().map(|tcfg| {
        TelemetrySubscriber::spawn(
            tcfg,
            cfg.telemetry_leds.clone(),
            socket_path.to_path_buf(),
            verbose,
        )
    });
    let telemetry_store = telemetry_sub.as_ref().map(TelemetrySubscriber::store);

    let switch_syncs: Vec<crate::switch_sync::SwitchSyncHandle> = match telemetry_store.as_ref() {
        Some(store) => cfg
            .telemetry_switches
            .iter()
            .map(|(name, sw)| {
                let cmds = sw
                    .signals
                    .keys()
                    .filter_map(|s| cfg.http_commands.get(s).map(|c| (s.clone(), c.clone())))
                    .collect();
                crate::switch_sync::SwitchSyncHandle::spawn(
                    name.clone(),
                    sw.clone(),
                    cmds,
                    store.clone(),
                    verbose,
                )
            })
            .collect(),
        None => Vec::new(),
    };

    let mut state_sync_actors: Vec<StateSyncActorHandle> = Vec::new();
    let mut signal_to_sync_actor: BTreeMap<String, usize> = BTreeMap::new();
    for (_group_name, group, matcher) in loaded_sync_groups {
        let actor_idx = state_sync_actors.len();
        for sig_name in group.signals.keys() {
            signal_to_sync_actor.insert(sig_name.clone(), actor_idx);
        }
        state_sync_actors.push(spawn_state_sync_actor(
            socket_path.to_path_buf(),
            group,
            matcher,
            telemetry_store.clone(),
            cfg.window_relative,
            verbose,
        ));
    }

    let mut active_holds: BTreeMap<String, RunningAxisHold> = BTreeMap::new();
    let mut step_rates: BTreeMap<String, f32> = BTreeMap::new();
    let mut last_double_tap: BTreeMap<String, Instant> = BTreeMap::new();

    loop {
        let snap: TelemetrySnapshot = match read_frame(&mut stream) {
            Ok(s) => s,
            Err(e)
                if e.kind() == std::io::ErrorKind::UnexpectedEof
                    || e.kind() == std::io::ErrorKind::ConnectionReset =>
            {
                for sw in switch_syncs {
                    sw.shutdown();
                }
                for actor in state_sync_actors {
                    actor.shutdown();
                }
                if let Some(sub) = telemetry_sub {
                    sub.shutdown();
                }
                for mut h in active_holds.into_values() {
                    h.stop_and_zero(&client);
                }
                eprintln!("[cpit-hud] cpit daemon disconnected, exiting.");
                return Ok(());
            }
            Err(e) => {
                for sw in switch_syncs {
                    sw.shutdown();
                }
                for actor in state_sync_actors {
                    actor.shutdown();
                }
                if let Some(sub) = telemetry_sub {
                    sub.shutdown();
                }
                for mut h in active_holds.into_values() {
                    h.stop_and_zero(&client);
                }
                return Err(format!("watch stream error: {e}"));
            }
        };

        // If configured for a specific profile, ignore signals and disarm active holds when another profile is active.
        if let Some(ref want_profile) = cfg.profile {
            if snap.profile != *want_profile {
                if let Some(ref sub) = telemetry_sub {
                    sub.set_profile_active(false);
                }
                for actor in &state_sync_actors {
                    actor.send(StateSyncMsg::ProfileMismatch);
                }
                for (_, mut h) in std::mem::take(&mut active_holds) {
                    h.stop_and_zero(&client);
                }
                continue;
            } else if let Some(ref sub) = telemetry_sub {
                sub.set_profile_active(true);
            }
        }

        let Some(TelemetryEvent::Signal { name, active }) = snap.last_event else {
            continue;
        };

        // 1. Discrete state-sync signal handling (serialized per group actor thread).
        if let Some(&actor_idx) = signal_to_sync_actor.get(&name) {
            state_sync_actors[actor_idx].send(StateSyncMsg::Signal {
                name: name.clone(),
                active,
            });
        }

        // 1a. Remember last-seen physical switch position for telemetry_switches.
        if active {
            for sw in &switch_syncs {
                sw.on_signal(&name);
            }
        }

        // 1b. Local HTTP JSON commands (rising edge; dispatched asynchronously so watch never stalls).
        if active {
            if let Some(http_cmd) = cfg.http_commands.get(&name) {
                let url = http_cmd.url.clone();
                let bodies = select_http_command_bodies(http_cmd, telemetry_store.as_ref());
                let sig_label = name.clone();
                thread::spawn(move || {
                    for body in bodies {
                        if let Err(e) = post_json(&url, &body, Duration::from_secs(1)) {
                            eprintln!("[cpit-hud] http_command '{sig_label}' failed: {e}");
                            break;
                        } else if verbose {
                            eprintln!("[cpit-hud] http_command '{sig_label}' -> {url} {body}");
                        }
                    }
                });
            }
        }

        // 2. Closed-loop `axis_holds` primary signal handling (active = arm, inactive = disarm).
        if let Some(hold_name) = signal_to_hold.get(&name) {
            if let Some((hold_cfg, glyphs)) = hold_by_name.get(hold_name) {
                if active {
                    if let Some(mut existing) = active_holds.remove(hold_name) {
                        existing.stop_and_zero(&client);
                    }
                    let running = spawn_axis_hold_worker(
                        hold_name.clone(),
                        socket_path.to_path_buf(),
                        hold_cfg.clone(),
                        LiveModeCmd::None,
                        Arc::clone(glyphs),
                        telemetry_store.clone(),
                        cfg.window_relative,
                        verbose,
                    );
                    active_holds.insert(hold_name.clone(), running);
                } else if let Some(mut existing) = active_holds.remove(hold_name) {
                    existing.stop_and_zero(&client);
                }
            }
        }

        // 2b. Idempotent multi-mode `axis_holds` signal handling (rising edge arms or sets target,
        // with optional double-tap -> `MonitorTarget`; never toggles off; falling edge ignored).
        if active {
            let mut dispatch_mode: Option<(String, LiveModeCmd)> = None;

            if let Some((hold_name, mode_target)) = mode_signal_to_hold.get(&name) {
                step_rates.insert(hold_name.clone(), 0.0);
                let mut cmd = match *mode_target {
                    ModeTarget::Keyword(ModeKeyword::Latch) => LiveModeCmd::Latch,
                    ModeTarget::Rate(r) => LiveModeCmd::Rate(r),
                };
                if let Some((hold_cfg, _)) = hold_by_name.get(hold_name) {
                    if let Some(ref dt) = hold_cfg.double_tap {
                        if dt.signal == name {
                            let now = Instant::now();
                            let is_double = last_double_tap.get(hold_name).is_some_and(|prev| {
                                now.duration_since(*prev) <= Duration::from_millis(dt.window_ms)
                            });
                            if is_double {
                                last_double_tap.remove(hold_name);
                                cmd = LiveModeCmd::MonitorTarget(dt.monitor_target);
                            } else {
                                last_double_tap.insert(hold_name.clone(), now);
                            }
                        }
                    }
                }
                dispatch_mode = Some((hold_name.clone(), cmd));
            } else if let Some((hold_name, target)) = monitor_signal_to_hold.get(&name) {
                step_rates.insert(hold_name.clone(), 0.0);
                last_double_tap.remove(hold_name);
                dispatch_mode = Some((hold_name.clone(), LiveModeCmd::MonitorTarget(*target)));
            } else if let Some((hold_name, step_up)) = step_signal_to_hold.get(&name) {
                last_double_tap.remove(hold_name);
                if let Some((hold_cfg, _)) = hold_by_name.get(hold_name) {
                    if let Some(ref rs) = hold_cfg.rate_steps {
                        let already_running = active_holds
                            .get(hold_name)
                            .is_some_and(RunningAxisHold::is_alive);
                        let base_rate = if already_running {
                            *step_rates.get(hold_name).unwrap_or(&0.0)
                        } else {
                            0.0
                        };
                        let next_rate = rs.next_rate(base_rate, *step_up);
                        step_rates.insert(hold_name.clone(), next_rate);
                        let cmd = if rs.zero_latches && next_rate.abs() < 1e-3 {
                            LiveModeCmd::Latch
                        } else {
                            LiveModeCmd::Rate(next_rate)
                        };
                        dispatch_mode = Some((hold_name.clone(), cmd));
                    }
                }
            }

            if let Some((hold_name, cmd)) = dispatch_mode {
                if let Some((hold_cfg, _)) = hold_by_name.get(&hold_name) {
                    if let (Some(url), Some(scmd)) =
                        (hold_cfg.status_url.clone(), hold_cfg.status_cmd.clone())
                    {
                        let label = match cmd {
                            LiveModeCmd::Rate(r) => {
                                let n = r.round() as i32;
                                if n > 0 { format!("+{n}") } else { format!("{n}") }
                            }
                            LiveModeCmd::MonitorTarget(t) => format!("{:.0}m", t),
                            LiveModeCmd::Latch => "HLD".to_string(),
                            LiveModeCmd::None => String::new(),
                        };
                        std::thread::spawn(move || {
                            let body = serde_json::json!({ "cmd": scmd, "group": label });
                            let _ = telemetry::post_json(&url, &body, Duration::from_millis(400));
                        });
                    }
                }
                let already_running = active_holds
                    .get(&hold_name)
                    .is_some_and(RunningAxisHold::is_alive);
                if already_running {
                    if let Some(running) = active_holds.get(&hold_name) {
                        running.set_live_mode(cmd);
                        eprintln!(
                            "[cpit-hud] axis_hold '{hold_name}' mode -> {cmd:?} (via '{name}')"
                        );
                    }
                } else if let Some((hold_cfg, glyphs)) = hold_by_name.get(&hold_name) {
                    if let Some(mut dead) = active_holds.remove(&hold_name) {
                        dead.stop_and_zero(&client);
                    }
                    let mut cfg_for_mode = hold_cfg.clone();
                    cfg_for_mode.target = None;
                    let running = spawn_axis_hold_worker(
                        hold_name.clone(),
                        socket_path.to_path_buf(),
                        cfg_for_mode,
                        cmd,
                        Arc::clone(glyphs),
                        telemetry_store.clone(),
                        cfg.window_relative,
                        verbose,
                    );
                    active_holds.insert(hold_name, running);
                }
            }

            // 3. Optional secondary target toggle signal for an active `axis_hold`.
            if let Some(hold_name) = alt_signal_to_hold.get(&name) {
                if let (Some(running), Some((hold_cfg, _))) =
                    (active_holds.get(hold_name), hold_by_name.get(hold_name))
                {
                    if running.is_alive() {
                        let was_alt = running.use_alt_target.fetch_xor(true, Ordering::SeqCst);
                        let new_target = if !was_alt {
                            hold_cfg.alt_target
                        } else {
                            hold_cfg.target
                        };
                        eprintln!("[cpit-hud] axis_hold '{hold_name}' target -> {new_target:?}");
                    }
                }
            }

            // 4. Optional external hard-disarm signals (e.g. stick breakout override).
            if let Some(hold_names) = disarm_signal_to_holds.get(&name) {
                for hold_name in hold_names {
                    if let Some(mut running) = active_holds.remove(hold_name) {
                        running.stop_and_zero(&client);
                        eprintln!(
                            "[cpit-hud] axis_hold '{hold_name}' disconnected by override signal '{name}'"
                        );
                    }
                }
            }
        }
    }
}

enum StateSyncMsg {
    Signal { name: String, active: bool },
    ProfileMismatch,
    Shutdown,
}

struct StateSyncActorHandle {
    tx: Sender<StateSyncMsg>,
    handle: Option<thread::JoinHandle<()>>,
}

impl StateSyncActorHandle {
    fn send(&self, msg: StateSyncMsg) {
        let _ = self.tx.send(msg);
    }

    fn shutdown(mut self) {
        let _ = self.tx.send(StateSyncMsg::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

trait StateSyncIo {
    fn resolve_origin(&self) -> (i32, i32);
    fn capture(&self, region: Region) -> Result<PpmImage, String>;
    fn tap(&self, target: &str, duration_ms: u32) -> Result<(), String>;
    fn hold(&self, target: &str, active: bool) -> Result<(), String>;
    fn sleep(&self, dur: Duration);
}

struct LiveStateSyncIo {
    client: CpitClient,
    window_relative: bool,
}

impl StateSyncIo for LiveStateSyncIo {
    fn resolve_origin(&self) -> (i32, i32) {
        resolve_origin(self.window_relative)
    }

    fn capture(&self, region: Region) -> Result<PpmImage, String> {
        capture_region(region)
    }

    fn tap(&self, target: &str, duration_ms: u32) -> Result<(), String> {
        self.client.tap(target, duration_ms)
    }

    fn hold(&self, target: &str, active: bool) -> Result<(), String> {
        self.client.hold(target, active)
    }

    fn sleep(&self, dur: Duration) {
        thread::sleep(dur);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReturnPhase {
    WaitingReady,
    Confirming { confirmed: u32 },
}

struct PendingReturn {
    source_signal: String,
    rule: ReturnToConfig,
    phase: ReturnPhase,
    started_at: Instant,
}

fn spawn_state_sync_actor(
    socket_path: PathBuf,
    group: StateSyncGroupConfig,
    matcher: TemplateMatcher,
    telemetry: Option<TelemetryStore>,
    window_relative: bool,
    verbose: bool,
) -> StateSyncActorHandle {
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let io = LiveStateSyncIo {
            client: CpitClient::new(&socket_path),
            window_relative,
        };
        run_state_sync_actor(&io, &group, &matcher, telemetry.as_ref(), &rx, verbose);
    });
    StateSyncActorHandle {
        tx,
        handle: Some(handle),
    }
}

#[derive(Default)]
struct ReconcileState {
    desired_state: Option<String>,
    cooldown_until: Option<Instant>,
}

fn run_state_sync_actor<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    matcher: &TemplateMatcher,
    telemetry: Option<&TelemetryStore>,
    rx: &Receiver<StateSyncMsg>,
    verbose: bool,
) {
    let mut deploy_held_by: Option<String> = None;
    let mut pending_return: Option<PendingReturn> = None;
    let mut reconcile_state = ReconcileState::default();

    loop {
        // Always drain any already-queued message before sleeping or polling so fresh
        // user input preempts any pending return-to-state or reconcile action.
        let next_msg = match rx.try_recv() {
            Ok(msg) => Some(msg),
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {
                if let Some(pr) = pending_return.as_ref() {
                    let max_wait = Duration::from_millis(pr.rule.max_wait_ms);
                    let elapsed = pr.started_at.elapsed();
                    if elapsed >= max_wait {
                        eprintln!(
                            "[cpit-hud] return_to '{}' (from '{}') timed out after {} ms",
                            pr.rule.state, pr.source_signal, pr.rule.max_wait_ms
                        );
                        pending_return = None;
                        continue;
                    }
                    let wait = Duration::from_millis(pr.rule.poll_ms).min(max_wait - elapsed);
                    match rx.recv_timeout(wait) {
                        Ok(msg) => Some(msg),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else if let (Some(rec), true) = (
                    cfg.reconcile.as_ref(),
                    reconcile_state.desired_state.is_some() && deploy_held_by.is_none(),
                ) {
                    let wait = Duration::from_millis(rec.poll_ms);
                    match rx.recv_timeout(wait) {
                        Ok(msg) => Some(msg),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(msg) => Some(msg),
                        Err(_) => break,
                    }
                }
            }
        };

        if let Some(msg) = next_msg {
            if handle_state_sync_msg(
                io,
                cfg,
                matcher,
                telemetry,
                msg,
                &mut deploy_held_by,
                &mut pending_return,
                &mut reconcile_state,
                verbose,
            ) {
                break;
            }
            continue;
        }

        // Poll tick for an active `pending_return` or slow `reconcile`.
        if pending_return.is_some() {
            if step_pending_return(
                io,
                cfg,
                matcher,
                telemetry,
                rx,
                &mut deploy_held_by,
                &mut pending_return,
                &mut reconcile_state,
                verbose,
            ) {
                break;
            }
        } else if step_reconcile(
            io,
            cfg,
            matcher,
            telemetry,
            rx,
            &mut deploy_held_by,
            &mut pending_return,
            &mut reconcile_state,
            verbose,
        ) {
            break;
        }
    }

    release_deploy(io, cfg, &mut deploy_held_by);
}

/// Processes a single incoming message on the state-sync actor. Returns `true` on `Shutdown`.
#[allow(clippy::too_many_arguments)]
fn handle_state_sync_msg<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    matcher: &TemplateMatcher,
    telemetry: Option<&TelemetryStore>,
    msg: StateSyncMsg,
    deploy_held_by: &mut Option<String>,
    pending_return: &mut Option<PendingReturn>,
    reconcile_state: &mut ReconcileState,
    verbose: bool,
) -> bool {
    match msg {
        StateSyncMsg::Shutdown => return true,
        StateSyncMsg::ProfileMismatch => {
            *pending_return = None;
            reconcile_state.desired_state = None;
            reconcile_state.cooldown_until = None;
            release_deploy(io, cfg, deploy_held_by);
        }
        StateSyncMsg::Signal { name, active } => {
            let Some(rule) = cfg.signals.get(&name) else {
                return false;
            };
            if active {
                if let Some(prev) = pending_return.take() {
                    if verbose {
                        eprintln!(
                            "[cpit-hud] cancelled pending return_to '{}' due to signal '{name}'",
                            prev.rule.state
                        );
                    }
                }
                reconcile_state.desired_state = Some(rule.want_state.clone());
                if let Some(ref rec) = cfg.reconcile {
                    reconcile_state.cooldown_until =
                        Some(Instant::now() + Duration::from_millis(rec.cooldown_ms));
                }
                let synced = ensure_hud_state(io, cfg, matcher, telemetry, &rule.want_state);
                if rule.deploy_on_hold && synced {
                    if let Some(ref deploy_key) = cfg.deploy_key {
                        if let Err(e) = io.hold(deploy_key, true) {
                            eprintln!("[cpit-hud] hold {deploy_key} on failed: {e}");
                        } else {
                            *deploy_held_by = Some(name);
                        }
                    }
                } else if rule.deploy_on_hold && !synced {
                    eprintln!(
                        "[cpit-hud] skipping deploy_key for '{name}': failed to confirm state '{}'",
                        rule.want_state
                    );
                }
            } else {
                if rule.deploy_on_hold && deploy_held_by.as_deref() == Some(name.as_str()) {
                    release_deploy(io, cfg, deploy_held_by);
                }
                if deploy_held_by.is_none() {
                    if let Some(ref ret) = rule.return_to {
                        if verbose {
                            eprintln!(
                                "[cpit-hud] armed return_to '{}' after '{name}' release (confirm_checks={})",
                                ret.state, ret.confirm_checks
                            );
                        }
                        *pending_return = Some(PendingReturn {
                            source_signal: name,
                            rule: ret.clone(),
                            phase: ReturnPhase::WaitingReady,
                            started_at: Instant::now(),
                        });
                    }
                }
            }
        }
    }
    false
}

fn release_deploy<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    deploy_held_by: &mut Option<String>,
) {
    if deploy_held_by.take().is_some() {
        if let Some(ref deploy_key) = cfg.deploy_key {
            if let Err(e) = io.hold(deploy_key, false) {
                eprintln!("[cpit-hud] hold {deploy_key} off failed: {e}");
            }
        }
    }
}

/// Advances an active `pending_return` by one poll tick. Returns `true` if a `Shutdown`
/// message was drained from `rx` during the tick.
#[allow(clippy::too_many_arguments)]
fn step_pending_return<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    matcher: &TemplateMatcher,
    telemetry: Option<&TelemetryStore>,
    rx: &Receiver<StateSyncMsg>,
    deploy_held_by: &mut Option<String>,
    pending_return: &mut Option<PendingReturn>,
    reconcile_state: &mut ReconcileState,
    verbose: bool,
) -> bool {
    let Some(pr) = pending_return.as_mut() else {
        return false;
    };

    if pr.started_at.elapsed() >= Duration::from_millis(pr.rule.max_wait_ms) {
        eprintln!(
            "[cpit-hud] return_to '{}' (from '{}') timed out after {} ms",
            pr.rule.state, pr.source_signal, pr.rule.max_wait_ms
        );
        *pending_return = None;
        return false;
    }

    match pr.phase {
        ReturnPhase::WaitingReady => {
            if !is_return_ready(io, cfg, &pr.rule, telemetry, verbose) {
                return false;
            }

            // Re-check for any incoming signal right before cycling the HUD so a fresh
            // press can never race with the return-to-state tap.
            if let Ok(msg) = rx.try_recv() {
                return handle_state_sync_msg(
                    io,
                    cfg,
                    matcher,
                    telemetry,
                    msg,
                    deploy_held_by,
                    pending_return,
                    reconcile_state,
                    verbose,
                );
            }

            let target_state = pr.rule.state.clone();
            let confirm_checks = pr.rule.confirm_checks;
            let synced = ensure_hud_state(io, cfg, matcher, telemetry, &target_state);
            if synced && confirm_checks <= 1 {
                eprintln!("[cpit-hud] return_to '{target_state}' confirmed (1/1); stopping poll.");
                *pending_return = None;
            } else {
                pr.phase = ReturnPhase::Confirming {
                    confirmed: u32::from(synced),
                };
            }
        }
        ReturnPhase::Confirming { confirmed } => {
            let best = detect_group_state(io, cfg, matcher, telemetry);
            match best {
                Some((ref current, score)) if current == &pr.rule.state => {
                    let next_confirmed = confirmed + 1;
                    if verbose {
                        eprintln!(
                            "[cpit-hud] return_to '{}' confirm {next_confirmed}/{} ({score:.2})",
                            pr.rule.state, pr.rule.confirm_checks
                        );
                    }
                    if next_confirmed >= pr.rule.confirm_checks {
                        eprintln!(
                            "[cpit-hud] return_to '{}' confirmed ({next_confirmed}/{}); stopping poll.",
                            pr.rule.state, pr.rule.confirm_checks
                        );
                        *pending_return = None;
                    } else {
                        pr.phase = ReturnPhase::Confirming {
                            confirmed: next_confirmed,
                        };
                    }
                }
                Some((ref current, score)) => {
                    // Re-check channel before retrying a cycle tap.
                    if let Ok(msg) = rx.try_recv() {
                        return handle_state_sync_msg(
                            io,
                            cfg,
                            matcher,
                            telemetry,
                            msg,
                            deploy_held_by,
                            pending_return,
                            reconcile_state,
                            verbose,
                        );
                    }
                    eprintln!(
                        "[cpit-hud] return_to '{}' saw '{current}' ({score:.2}) during confirm; retrying sync",
                        pr.rule.state
                    );
                    let target_state = pr.rule.state.clone();
                    let synced = ensure_hud_state(io, cfg, matcher, telemetry, &target_state);
                    pr.phase = ReturnPhase::Confirming {
                        confirmed: u32::from(synced),
                    };
                }
                None => {
                    if verbose {
                        eprintln!(
                            "[cpit-hud] return_to '{}' HUD unrecognized during confirm; resetting count",
                            pr.rule.state
                        );
                    }
                    pr.phase = ReturnPhase::Confirming { confirmed: 0 };
                }
            }
        }
    }
    false
}

/// Runs one slow background reconciliation tick if configured and outside cooldown.
/// Returns `true` if a `Shutdown` message was drained from `rx`.
#[allow(clippy::too_many_arguments)]
fn step_reconcile<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    matcher: &TemplateMatcher,
    telemetry: Option<&TelemetryStore>,
    rx: &Receiver<StateSyncMsg>,
    deploy_held_by: &mut Option<String>,
    pending_return: &mut Option<PendingReturn>,
    reconcile_state: &mut ReconcileState,
    verbose: bool,
) -> bool {
    let (Some(rec), Some(desired)) = (
        cfg.reconcile.as_ref(),
        reconcile_state.desired_state.clone(),
    ) else {
        return false;
    };
    if cfg.cycle_key.is_empty() {
        return false;
    }
    let now = Instant::now();
    if reconcile_state
        .cooldown_until
        .is_some_and(|until| now < until)
    {
        return false;
    }

    let (ox, oy) = io.resolve_origin();
    if let Some(guard_region) = rec.hud_present_region {
        let img = match io.capture(guard_region.offset(ox, oy)) {
            Ok(i) => i,
            Err(e) => {
                if verbose {
                    eprintln!("[cpit-hud] reconcile guard capture failed: {e}");
                }
                return false;
            }
        };
        let mask_cfg = rec.hud_present_mask.or(cfg.mask).unwrap_or_default();
        let fill = BinaryMask::from_ppm(&img, &mask_cfg).fill_ratio();
        if fill < rec.hud_min_fill_ratio {
            if verbose {
                eprintln!(
                    "[cpit-hud] reconcile skipped: HUD hidden (guard fill={fill:.3} < {:.2})",
                    rec.hud_min_fill_ratio
                );
            }
            return false;
        }
    }

    // Preempt if a fresh signal arrived while checking the guard.
    if let Ok(msg) = rx.try_recv() {
        return handle_state_sync_msg(
            io,
            cfg,
            matcher,
            telemetry,
            msg,
            deploy_held_by,
            pending_return,
            reconcile_state,
            verbose,
        );
    }

    if let Some((current, score)) = detect_group_state(io, cfg, matcher, telemetry) {
        if current != desired {
            eprintln!(
                "[cpit-hud] reconcile: HUD is '{current}' ({score:.2}), switch wants '{desired}' -> tapping {}",
                cfg.cycle_key
            );
            if let Err(e) = io.tap(&cfg.cycle_key, cfg.tap_ms) {
                eprintln!("[cpit-hud] reconcile tap {} failed: {e}", cfg.cycle_key);
            } else {
                reconcile_state.cooldown_until =
                    Some(Instant::now() + Duration::from_millis(rec.cooldown_ms));
            }
        }
    }
    false
}

fn expand_region(region: Region, search_x_margin: u32, search_y_margin: u32) -> Region {
    if search_x_margin == 0 && search_y_margin == 0 {
        return region;
    }
    let mx = search_x_margin as i32;
    let my = search_y_margin as i32;
    let x = (region.x - mx).max(0);
    let y = (region.y - my).max(0);
    let left_pad = (region.x - x) as u32;
    let top_pad = (region.y - y) as u32;
    Region {
        x,
        y,
        w: region.w + left_pad + search_x_margin,
        h: region.h + top_pad + search_y_margin,
    }
}

fn classify_with_absent(
    matcher: &TemplateMatcher,
    img: &PpmImage,
    absent_state: Option<&str>,
) -> Option<(String, f32)> {
    match matcher.classify(img).best {
        Some(hit) => Some(hit),
        None => absent_state.map(|s| (s.to_string(), 0.0)),
    }
}

/// Checks whether a `return_to` rule's readiness condition is satisfied, preferring
/// live telemetry (`ready_field` / `ready_max_field`) and falling back to `ready_region` OCR.
fn is_return_ready<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    ret: &ReturnToConfig,
    telemetry: Option<&TelemetryStore>,
    verbose: bool,
) -> bool {
    if let (Some(store), Some(ref rf)) = (telemetry, &ret.ready_field) {
        match store.read_ratio(rf, ret.ready_max_field.as_deref()) {
            TelemetryScalar::Fresh(Some(ratio)) => {
                if verbose {
                    eprintln!(
                        "[cpit-hud] return_to '{}' telemetry ready={ratio:.3} (min {:.2})",
                        ret.state, ret.min_fill_ratio
                    );
                }
                return ratio >= ret.min_fill_ratio;
            }
            TelemetryScalar::Fresh(None) | TelemetryScalar::Inactive => return false,
            TelemetryScalar::Unavailable => {
                // Fall back to ready_region screen capture.
            }
        }
    }
    let Some(ready_region) = ret.ready_region else {
        return true;
    };
    let (ox, oy) = io.resolve_origin();
    let img = match io.capture(ready_region.offset(ox, oy)) {
        Ok(i) => i,
        Err(e) => {
            if verbose {
                eprintln!("[cpit-hud] return_to ready capture failed: {e}");
            }
            return false;
        }
    };
    let mask_cfg = ret.ready_mask.or(cfg.mask).unwrap_or_default();
    let fill = BinaryMask::from_ppm(&img, &mask_cfg).fill_ratio();
    if verbose {
        eprintln!(
            "[cpit-hud] return_to '{}' ready fill={fill:.2} (min {:.2})",
            ret.state, ret.min_fill_ratio
        );
    }
    fill >= ret.min_fill_ratio
}

/// Detects the current discrete state for a `StateSyncGroupConfig`, preferring live
/// telemetry (`state_field` + `state_values`) and falling back to `grim` template matching.
fn detect_group_state<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    matcher: &TemplateMatcher,
    telemetry: Option<&TelemetryStore>,
) -> Option<(String, f32)> {
    if let (Some(store), Some(ref field)) = (telemetry, &cfg.state_field) {
        match store.read_string(field) {
            TelemetryScalar::Fresh(Some(raw)) => {
                if let Some((state_name, _)) = cfg
                    .state_values
                    .iter()
                    .find(|(_, expected)| expected.as_str() == raw.as_str())
                {
                    return Some((state_name.clone(), 1.0));
                }
                return cfg.absent_state.as_deref().map(|s| (s.to_string(), 0.0));
            }
            TelemetryScalar::Fresh(None) | TelemetryScalar::Inactive => return None,
            TelemetryScalar::Unavailable => {
                // Fall back to screen capture + template matching.
            }
        }
    }
    let (ox, oy) = io.resolve_origin();
    let region = expand_region(
        cfg.region.offset(ox, oy),
        cfg.search_x_margin,
        cfg.search_y_margin,
    );
    let img = match io.capture(region) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("[cpit-hud] capture failed: {e}");
            return None;
        }
    };
    classify_with_absent(matcher, &img, cfg.absent_state.as_deref())
}

fn ensure_hud_state<I: StateSyncIo>(
    io: &I,
    cfg: &StateSyncGroupConfig,
    matcher: &TemplateMatcher,
    telemetry: Option<&TelemetryStore>,
    want_state: &str,
) -> bool {
    if cfg.cycle_key.is_empty() {
        return false;
    }
    let cycle_key = cfg.cycle_key.as_str();
    for attempt in 0..=cfg.max_cycles {
        let best = detect_group_state(io, cfg, matcher, telemetry);
        match best {
            Some((ref current, score)) if current == want_state => {
                if attempt > 0 {
                    eprintln!(
                        "[cpit-hud] synced to '{want_state}' ({score:.2}) after {attempt} cycle(s)"
                    );
                }
                return true;
            }
            Some((ref current, score)) => {
                if attempt == cfg.max_cycles {
                    eprintln!(
                        "[cpit-hud] still on '{current}' ({score:.2}) after max_cycles={}",
                        cfg.max_cycles
                    );
                    return false;
                }
                eprintln!(
                    "[cpit-hud] HUD is '{current}' ({score:.2}), want '{want_state}' -> tapping {cycle_key}"
                );
                if let Err(e) = io.tap(cycle_key, cfg.tap_ms) {
                    eprintln!("[cpit-hud] tap {cycle_key} failed: {e}");
                    return false;
                }
                let total_wait = Duration::from_millis(u64::from(cfg.tap_ms) + cfg.switch_wait_ms);
                if telemetry.is_some() && cfg.state_field.is_some() {
                    // Poll in-memory telemetry every 15 ms so we break out the instant
                    // the game confirms the switch, while still waiting up to `total_wait`
                    // before ever retrying a second cycle tap.
                    let step = Duration::from_millis(15);
                    let mut elapsed = Duration::ZERO;
                    while elapsed < total_wait {
                        let nap = step.min(total_wait - elapsed);
                        io.sleep(nap);
                        elapsed += nap;
                        if let Some((ref cur, score)) =
                            detect_group_state(io, cfg, matcher, telemetry)
                        {
                            if cur == want_state {
                                eprintln!(
                                    "[cpit-hud] synced to '{want_state}' ({score:.2}) after {} cycle(s) ({} ms)",
                                    attempt + 1,
                                    elapsed.as_millis()
                                );
                                return true;
                            }
                        }
                    }
                } else {
                    // Wait for the tap duration PLUS post-release HUD render settle time
                    // so the next capture never reads the pre-switch frame and double-flips.
                    io.sleep(total_wait);
                }
            }
            None => {
                eprintln!("[cpit-hud] HUD state unrecognized (menu/hidden?), skipping cycle");
                return false;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SignalRule;
    use std::cell::RefCell;

    const STATE_REGION: Region = Region {
        x: 10,
        y: 10,
        w: 4,
        h: 2,
    };
    const READY_REGION: Region = Region {
        x: 50,
        y: 20,
        w: 4,
        h: 2,
    };

    fn make_state_img(left_green: bool) -> PpmImage {
        let mut rgb = Vec::with_capacity(4 * 2 * 3);
        for _y in 0..2 {
            for x in 0..4 {
                let is_green = if left_green { x < 2 } else { x >= 2 };
                if is_green {
                    rgb.extend_from_slice(&[0, 255, 0]);
                } else {
                    rgb.extend_from_slice(&[10, 10, 10]);
                }
            }
        }
        PpmImage {
            width: 4,
            height: 2,
            rgb,
        }
    }

    fn make_bar_img(full: bool) -> PpmImage {
        let px = if full {
            [99u8, 184, 99]
        } else {
            [99u8, 99, 99]
        };
        PpmImage {
            width: 4,
            height: 2,
            rgb: px.repeat(8),
        }
    }

    struct MockIo {
        state_a_active: RefCell<bool>,
        bar_ready: RefCell<bool>,
        taps: RefCell<Vec<String>>,
        holds: RefCell<Vec<(String, bool)>>,
        on_ready_capture: Option<Box<dyn Fn()>>,
    }

    impl MockIo {
        fn new(state_a_active: bool, bar_ready: bool) -> Self {
            Self {
                state_a_active: RefCell::new(state_a_active),
                bar_ready: RefCell::new(bar_ready),
                taps: RefCell::new(Vec::new()),
                holds: RefCell::new(Vec::new()),
                on_ready_capture: None,
            }
        }
    }

    impl StateSyncIo for MockIo {
        fn resolve_origin(&self) -> (i32, i32) {
            (0, 0)
        }

        fn capture(&self, region: Region) -> Result<PpmImage, String> {
            if region == STATE_REGION {
                Ok(make_state_img(*self.state_a_active.borrow()))
            } else if region == READY_REGION {
                if let Some(ref cb) = self.on_ready_capture {
                    cb();
                }
                Ok(make_bar_img(*self.bar_ready.borrow()))
            } else {
                Err(format!("unexpected region {region:?}"))
            }
        }

        fn tap(&self, target: &str, _duration_ms: u32) -> Result<(), String> {
            self.taps.borrow_mut().push(target.to_string());
            let mut cur = self.state_a_active.borrow_mut();
            *cur = !*cur;
            Ok(())
        }

        fn hold(&self, target: &str, active: bool) -> Result<(), String> {
            self.holds.borrow_mut().push((target.to_string(), active));
            Ok(())
        }

        fn sleep(&self, _dur: Duration) {}
    }

    fn test_cfg_and_matcher(max_wait_ms: u64) -> (StateSyncGroupConfig, TemplateMatcher) {
        let mask_cfg = ColorMaskConfig::default();
        let mut templates = BTreeMap::new();
        templates.insert(
            "state_a".to_string(),
            BinaryMask::from_ppm(&make_state_img(true), &mask_cfg),
        );
        templates.insert(
            "state_b".to_string(),
            BinaryMask::from_ppm(&make_state_img(false), &mask_cfg),
        );
        let matcher = TemplateMatcher::from_templates(mask_cfg, 0.45, templates);

        let mut signals = BTreeMap::new();
        signals.insert(
            "sig_a".to_string(),
            SignalRule {
                want_state: "state_a".to_string(),
                deploy_on_hold: true,
                return_to: None,
            },
        );
        signals.insert(
            "sig_b".to_string(),
            SignalRule {
                want_state: "state_b".to_string(),
                deploy_on_hold: true,
                return_to: Some(ReturnToConfig {
                    state: "state_a".to_string(),
                    ready_region: Some(READY_REGION),
                    ready_field: None,
                    ready_max_field: None,
                    ready_mask: None,
                    min_fill_ratio: 0.70,
                    poll_ms: 50,
                    confirm_checks: 3,
                    max_wait_ms,
                }),
            },
        );

        let cfg = StateSyncGroupConfig {
            region: STATE_REGION,
            mask: Some(mask_cfg),
            min_score: 0.45,
            cycle_key: "key:KEY_V".to_string(),
            deploy_key: Some("key:KEY_X".to_string()),
            tap_ms: 40,
            switch_wait_ms: 120,
            max_cycles: 2,
            states: BTreeMap::new(),
            state_field: None,
            state_values: BTreeMap::new(),
            absent_state: None,
            search_x_margin: 0,
            search_y_margin: 0,
            dilate: 0,
            reconcile: None,
            signals,
        };
        (cfg, matcher)
    }

    #[test]
    fn return_to_waits_for_ready_switches_and_stops_after_3_confirms() {
        let (cfg, matcher) = test_cfg_and_matcher(30_000);
        let io = MockIo::new(true, false);
        let (_tx, rx) = mpsc::channel();
        let mut deploy_held_by = None;
        let mut pending = None;
        let mut rec_state = ReconcileState::default();

        // Press sig_b -> switches from state_a to state_b and holds deploy.
        handle_state_sync_msg(
            &io,
            &cfg,
            &matcher,
            None,
            StateSyncMsg::Signal {
                name: "sig_b".into(),
                active: true,
            },
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert!(!*io.state_a_active.borrow());
        assert_eq!(io.taps.borrow().len(), 1);
        assert!(pending.is_none());

        // Release sig_b -> releases deploy and arms pending return_to state_a.
        handle_state_sync_msg(
            &io,
            &cfg,
            &matcher,
            None,
            StateSyncMsg::Signal {
                name: "sig_b".into(),
                active: false,
            },
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert!(pending.is_some());
        assert_eq!(pending.as_ref().unwrap().phase, ReturnPhase::WaitingReady);

        // Bar not ready yet -> stays in WaitingReady without tapping.
        step_pending_return(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert_eq!(io.taps.borrow().len(), 1);
        assert_eq!(pending.as_ref().unwrap().phase, ReturnPhase::WaitingReady);

        // Bar becomes ready -> switches back to state_a (check 1/3).
        *io.bar_ready.borrow_mut() = true;
        step_pending_return(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert!(*io.state_a_active.borrow());
        assert_eq!(io.taps.borrow().len(), 2);
        assert_eq!(
            pending.as_ref().unwrap().phase,
            ReturnPhase::Confirming { confirmed: 1 }
        );

        // Check 2/3.
        step_pending_return(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert_eq!(
            pending.as_ref().unwrap().phase,
            ReturnPhase::Confirming { confirmed: 2 }
        );

        // Check 3/3 -> clears pending_return so polling stops completely.
        step_pending_return(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert!(pending.is_none());
        assert_eq!(io.taps.borrow().len(), 2);
    }

    #[test]
    fn incoming_signal_preempts_return_before_cycle_tap() {
        let (cfg, matcher) = test_cfg_and_matcher(30_000);
        let (tx, rx) = mpsc::channel();
        let mut io = MockIo::new(false, true);
        // Simulate sig_b arriving right as the ready bar capture completes.
        let tx_clone = tx.clone();
        io.on_ready_capture = Some(Box::new(move || {
            let _ = tx_clone.send(StateSyncMsg::Signal {
                name: "sig_b".into(),
                active: true,
            });
        }));

        let mut deploy_held_by = None;
        let mut rec_state = ReconcileState::default();
        let mut pending = Some(PendingReturn {
            source_signal: "sig_b".into(),
            rule: cfg.signals["sig_b"].return_to.clone().unwrap(),
            phase: ReturnPhase::WaitingReady,
            started_at: Instant::now(),
        });

        step_pending_return(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );

        // Preempted: never tapped KEY_V to flip to state_a, stayed on state_b, held deploy!
        assert!(!*io.state_a_active.borrow());
        assert_eq!(io.taps.borrow().len(), 0);
        assert_eq!(deploy_held_by.as_deref(), Some("sig_b"));
        assert!(pending.is_none());
    }

    #[test]
    fn timeout_stops_polling() {
        let (cfg, matcher) = test_cfg_and_matcher(1);
        let io = MockIo::new(false, false);
        let (_tx, rx) = mpsc::channel();
        let mut deploy_held_by = None;
        let mut rec_state = ReconcileState::default();
        let mut pending = Some(PendingReturn {
            source_signal: "sig_b".into(),
            rule: cfg.signals["sig_b"].return_to.clone().unwrap(),
            phase: ReturnPhase::WaitingReady,
            started_at: Instant::now() - Duration::from_millis(10),
        });

        step_pending_return(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert!(pending.is_none());
        assert_eq!(io.taps.borrow().len(), 0);
    }

    #[test]
    fn hold_below_tracker_latches_after_duration_and_resets_above_threshold() {
        let mut tracker = HoldBelowTracker::new(1.0, 3_000, Some(40.0));
        let t0 = Instant::now();

        // Conditional floor: engaged at 55m (>=40m) -> armed, dipping to 32m yields 8m deficit.
        assert_eq!(tracker.check_floor_deficit(Some(55.0)), None);
        assert_eq!(tracker.check_floor_deficit(Some(32.0)), Some(8.0));
        // Reset and engage at 15m (<40m) -> floor stays disarmed so hovering low works.
        tracker.reset_floor();
        assert_eq!(tracker.check_floor_deficit(Some(15.0)), None);
        assert_eq!(tracker.check_floor_deficit(Some(10.0)), None);

        assert!(!tracker.update(Some(2.5), t0));
        assert!(!tracker.update(Some(1.0), t0 + Duration::from_millis(100)));
        // Brief climb above 1.0 resets the 3s timer.
        assert!(!tracker.update(Some(1.2), t0 + Duration::from_millis(2_000)));
        assert!(!tracker.update(Some(0.8), t0 + Duration::from_millis(2_500)));
        // Unreadable frame clears the hold timer so recovery requires a fresh 3.0s window.
        assert!(!tracker.update(None, t0 + Duration::from_millis(5_600)));
        // Recovery starts a fresh 3.0s window at +5.7s.
        assert!(!tracker.update(Some(0.7), t0 + Duration::from_millis(5_700)));
        assert!(!tracker.update(Some(0.7), t0 + Duration::from_millis(8_600)));
        // Reaches full 3.0s at +8.7s -> latches!
        assert!(tracker.update(Some(0.6), t0 + Duration::from_millis(8_700)));
        assert!(tracker.latched);
        // Subsequent ticks return false (already latched).
        assert!(!tracker.update(Some(0.6), t0 + Duration::from_millis(9_000)));
        // Explicit reset unlatches cleanly.
        tracker.reset();
        assert!(!tracker.latched);
    }

    #[test]
    fn hold_below_tracker_clears_timer_on_none_and_nan() {
        let mut tracker = HoldBelowTracker::new(1.0, 1_000, None);
        let t0 = Instant::now();

        // Start low timer at t0, then lose reading via None.
        assert!(!tracker.update(Some(0.5), t0));
        assert!(!tracker.update(None, t0 + Duration::from_millis(900)));
        assert!(tracker.below_since.is_none());
        // Recovery must wait a fresh 1000ms instead of latching immediately.
        assert!(!tracker.update(Some(0.5), t0 + Duration::from_millis(1_000)));
        assert!(!tracker.update(Some(0.5), t0 + Duration::from_millis(1_999)));
        // Non-finite reading (NaN) also clears below_since.
        assert!(!tracker.update(Some(f32::NAN), t0 + Duration::from_millis(2_000)));
        assert!(tracker.below_since.is_none());
        assert!(!tracker.update(Some(0.5), t0 + Duration::from_millis(2_100)));
        assert!(!tracker.update(Some(0.5), t0 + Duration::from_millis(3_099)));
        assert!(tracker.update(Some(0.5), t0 + Duration::from_millis(3_100)));
        assert!(tracker.latched);
    }

    #[test]
    fn monitor_dropout_debounce_requires_consecutive_missing_frames() {
        let mut debounce = MonitorDropoutDebounce::new(MONITOR_DROPOUT_FALLBACK_FRAMES);

        // Fewer than threshold consecutive None frames must not trigger fallback.
        for _ in 0..(MONITOR_DROPOUT_FALLBACK_FRAMES - 1) {
            assert!(!debounce.on_missing());
        }
        // A valid reading resets the consecutive miss counter.
        debounce.reset();
        for _ in 0..(MONITOR_DROPOUT_FALLBACK_FRAMES - 1) {
            assert!(!debounce.on_missing());
        }
        // Reaching the threshold triggers fallback.
        assert!(debounce.on_missing());
    }

    #[test]
    fn absent_state_syncs_two_position_switch_without_redundant_taps() {
        let mask_cfg = ColorMaskConfig::default();
        let present_img = make_state_img(true);
        let blank_img = PpmImage {
            width: 4,
            height: 2,
            rgb: [10u8, 10, 10].repeat(8),
        };

        let mut templates = BTreeMap::new();
        templates.insert(
            "down".to_string(),
            BinaryMask::from_ppm(&present_img, &mask_cfg),
        );
        let matcher = TemplateMatcher::from_templates(mask_cfg, 0.45, templates);

        let mut signals = BTreeMap::new();
        signals.insert(
            "gear_down".to_string(),
            SignalRule {
                want_state: "down".to_string(),
                deploy_on_hold: false,
                return_to: None,
            },
        );
        signals.insert(
            "gear_up".to_string(),
            SignalRule {
                want_state: "up".to_string(),
                deploy_on_hold: false,
                return_to: None,
            },
        );

        let group = StateSyncGroupConfig {
            region: STATE_REGION,
            mask: Some(mask_cfg),
            min_score: 0.45,
            cycle_key: "key:KEY_G".to_string(),
            deploy_key: None,
            tap_ms: 40,
            switch_wait_ms: 100,
            max_cycles: 1,
            states: BTreeMap::new(),
            state_field: None,
            state_values: BTreeMap::new(),
            absent_state: Some("up".to_string()),
            search_x_margin: 0,
            search_y_margin: 0,
            dilate: 0,
            reconcile: None,
            signals,
        };

        struct PresenceIo {
            present: RefCell<bool>,
            present_img: PpmImage,
            blank_img: PpmImage,
            taps: RefCell<Vec<String>>,
        }

        impl StateSyncIo for PresenceIo {
            fn resolve_origin(&self) -> (i32, i32) {
                (0, 0)
            }
            fn capture(&self, _region: Region) -> Result<PpmImage, String> {
                Ok(if *self.present.borrow() {
                    self.present_img.clone()
                } else {
                    self.blank_img.clone()
                })
            }
            fn tap(&self, target: &str, _duration_ms: u32) -> Result<(), String> {
                self.taps.borrow_mut().push(target.to_string());
                let mut p = self.present.borrow_mut();
                *p = !*p;
                Ok(())
            }
            fn hold(&self, _target: &str, _active: bool) -> Result<(), String> {
                Ok(())
            }
            fn sleep(&self, _dur: Duration) {}
        }

        let io = PresenceIo {
            present: RefCell::new(true), // starts gear down
            present_img,
            blank_img,
            taps: RefCell::new(Vec::new()),
        };

        // Already down -> requesting down sends NO tap.
        assert!(ensure_hud_state(&io, &group, &matcher, None, "down"));
        assert!(io.taps.borrow().is_empty());

        // Requesting up -> taps KEY_G once and confirms absent ("up").
        assert!(ensure_hud_state(&io, &group, &matcher, None, "up"));
        assert_eq!(*io.taps.borrow(), vec!["key:KEY_G".to_string()]);
        assert!(!*io.present.borrow());

        // Already up -> requesting up again sends NO tap.
        assert!(ensure_hud_state(&io, &group, &matcher, None, "up"));
        assert_eq!(io.taps.borrow().len(), 1);

        // Requesting down -> taps KEY_G once and confirms present ("down").
        assert!(ensure_hud_state(&io, &group, &matcher, None, "down"));
        assert_eq!(io.taps.borrow().len(), 2);
        assert!(*io.present.borrow());
    }

    #[test]
    fn reconcile_respects_hud_guard_and_cooldown() {
        let (mut cfg, matcher) = test_cfg_and_matcher(30_000);
        cfg.reconcile = Some(crate::config::ReconcileConfig {
            poll_ms: 2000,
            cooldown_ms: 2500,
            hud_present_region: Some(READY_REGION),
            hud_present_mask: None,
            hud_min_fill_ratio: 0.50,
        });

        // HUD starts in state_a, switch desires state_b, but HUD guard is dark (menu/map).
        let io = MockIo::new(true, false);
        let (_tx, rx) = mpsc::channel();
        let mut deploy_held_by = None;
        let mut pending = None;
        let mut rec_state = ReconcileState {
            desired_state: Some("state_b".into()),
            cooldown_until: None,
        };

        step_reconcile(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert_eq!(io.taps.borrow().len(), 0);

        // HUD becomes visible -> reconcile taps once to sync state_a -> state_b and sets cooldown.
        *io.bar_ready.borrow_mut() = true;
        step_reconcile(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert_eq!(io.taps.borrow().len(), 1);
        assert!(!*io.state_a_active.borrow());
        assert!(rec_state.cooldown_until.is_some());

        // Even if HUD drifted back during cooldown, reconcile does NOT double-tap.
        *io.state_a_active.borrow_mut() = true;
        step_reconcile(
            &io,
            &cfg,
            &matcher,
            None,
            &rx,
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );
        assert_eq!(io.taps.borrow().len(), 1);
    }

    #[test]
    fn state_sync_uses_telemetry_without_screen_capture() {
        let (mut cfg, matcher) = test_cfg_and_matcher(30_000);
        cfg.state_field = Some("cmCat".into());
        cfg.state_values.insert("state_a".into(), "1".into());
        cfg.state_values.insert("state_b".into(), "2".into());
        let ret = cfg
            .signals
            .get_mut("sig_b")
            .unwrap()
            .return_to
            .as_mut()
            .unwrap();
        ret.ready_field = Some("ewKJ".into());
        ret.ready_max_field = Some("ewKJMax".into());
        ret.min_fill_ratio = 0.95;

        struct NoCaptureIo;
        impl StateSyncIo for NoCaptureIo {
            fn resolve_origin(&self) -> (i32, i32) {
                (0, 0)
            }
            fn capture(&self, _region: Region) -> Result<PpmImage, String> {
                panic!("screen capture must not be called when telemetry is fresh");
            }
            fn tap(&self, _target: &str, _duration_ms: u32) -> Result<(), String> {
                Ok(())
            }
            fn hold(&self, _target: &str, _active: bool) -> Result<(), String> {
                Ok(())
            }
            fn sleep(&self, _dur: Duration) {}
        }

        let store_low = TelemetryStore::from_value_for_test(
            serde_json::json!({ "cmCat": 2, "ewKJ": 200.0, "ewKJMax": 400.0 }),
            None,
            1000,
        );
        assert_eq!(
            detect_group_state(&NoCaptureIo, &cfg, &matcher, Some(&store_low)),
            Some(("state_b".into(), 1.0))
        );
        let ret_cfg = cfg.signals["sig_b"].return_to.as_ref().unwrap();
        assert!(!is_return_ready(
            &NoCaptureIo,
            &cfg,
            ret_cfg,
            Some(&store_low),
            false
        ));

        let store_full = TelemetryStore::from_value_for_test(
            serde_json::json!({ "cmCat": 1, "ewKJ": 400.0, "ewKJMax": 400.0 }),
            None,
            1000,
        );
        assert_eq!(
            detect_group_state(&NoCaptureIo, &cfg, &matcher, Some(&store_full)),
            Some(("state_a".into(), 1.0))
        );
        assert!(is_return_ready(
            &NoCaptureIo,
            &cfg,
            ret_cfg,
            Some(&store_full),
            false
        ));
    }

    #[test]
    fn failed_state_sync_never_holds_deploy_key() {
        let (mut cfg, matcher) = test_cfg_and_matcher(30_000);
        cfg.state_field = Some("cmCat".into());
        cfg.state_values.insert("state_a".into(), "1".into());
        cfg.state_values.insert("state_b".into(), "2".into());

        // Telemetry stays stuck on state_a ("1") even after tapping KEY_V.
        let stuck_store =
            TelemetryStore::from_value_for_test(serde_json::json!({ "cmCat": 1 }), None, 1000);
        let io = MockIo::new(true, true);
        let mut deploy_held_by = None;
        let mut pending = None;
        let mut rec_state = ReconcileState::default();

        handle_state_sync_msg(
            &io,
            &cfg,
            &matcher,
            Some(&stuck_store),
            StateSyncMsg::Signal {
                name: "sig_b".into(),
                active: true,
            },
            &mut deploy_held_by,
            &mut pending,
            &mut rec_state,
            false,
        );

        // Must NOT hold deploy_key when want_state ("state_b") was never confirmed.
        assert!(io.holds.borrow().is_empty());
        assert!(deploy_held_by.is_none());
    }
}
