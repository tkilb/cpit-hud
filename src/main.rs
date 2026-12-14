mod axis_hold;
mod config;
mod digits;
mod ipc;
mod vision;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};

use crate::axis_hold::{AxisHoldController, StepOutcome};
use crate::config::{AxisHoldConfig, ColorMaskConfig, HudConfig, Region};
use crate::digits::{extract_glyph_crops, glyph_filename, GlyphSet};
use crate::ipc::{
    default_socket_path, read_frame, CpitClient, TelemetryEvent, TelemetrySnapshot,
    EXPECTED_PROTOCOL_VERSION,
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

    let matcher = if !cfg.states.is_empty() {
        Some(TemplateMatcher::load(cfg.mask, cfg.min_score, &cfg.states)?)
    } else {
        None
    };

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

    if let (Some(region), Some(matcher)) = (cfg.region, matcher.as_ref()) {
        let region = region.offset(ox, oy);
        let t0 = Instant::now();
        let img = capture_region(region)?;
        let capture_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let result = matcher.classify(&img);
        let match_ms = t1.elapsed().as_secs_f64() * 1000.0;

        println!(
            "[state_sync] Capture: {:.2} ms | Match: {:.2} ms | Region: {}",
            capture_ms,
            match_ms,
            region.grim_geometry()
        );
        for (name, score) in &result.scores {
            println!("  - {name}: IoU = {score:.3}");
        }
        match result.best {
            Some((name, score)) => println!("  Detected state: {name} ({score:.3})"),
            None => println!(
                "  Detected state: (none above min_score {:.2})",
                cfg.min_score
            ),
        }
    }

    for (name, hold) in &cfg.axis_holds {
        let glyphs = &hold_glyphs[name];
        let val_region = hold.value_region.offset(ox, oy);
        let t0 = Instant::now();
        let val_img = capture_region(val_region)?;
        let cap_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let val_read = glyphs.read_number_trimmed(
            &val_img,
            hold.value_strip_prefix,
            hold.value_strip_suffix,
        );
        let parse_ms = t1.elapsed().as_secs_f64() * 1000.0;

        println!(
            "[axis_hold:{name}] value Capture: {:.2} ms | Parse: {:.2} ms | Region: {} | text='{}' -> {:?}",
            cap_ms,
            parse_ms,
            val_region.grim_geometry(),
            val_read.text,
            val_read.value
        );
        for (ch, score) in &val_read.glyphs {
            println!("  - '{ch}': IoU = {score:.3}");
        }

        if let Some(rate_region) = hold.rate_region {
            let rate_region = rate_region.offset(ox, oy);
            let t2 = Instant::now();
            let rate_img = capture_region(rate_region)?;
            let r_cap_ms = t2.elapsed().as_secs_f64() * 1000.0;
            let rate_read = glyphs.read_number_trimmed(
                &rate_img,
                hold.rate_strip_prefix,
                hold.rate_strip_suffix,
            );
            println!(
                "[axis_hold:{name}] rate  Capture: {:.2} ms | Region: {} | text='{}' -> {:?}",
                r_cap_ms,
                rate_region.grim_geometry(),
                rate_read.text,
                rate_read.value
            );
            for (ch, score) in &rate_read.glyphs {
                println!("  - '{ch}': IoU = {score:.3}");
            }
        }
    }

    Ok(())
}

struct RunningAxisHold {
    stop_flag: Arc<AtomicBool>,
    use_alt_target: Arc<AtomicBool>,
    axis: String,
    handle: Option<thread::JoinHandle<()>>,
}

impl RunningAxisHold {
    fn stop_and_zero(&mut self, client: &CpitClient) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = client.axis_offset(&self.axis, 0.0, 0);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Captures `value_region` and optional `rate_region`. When both regions sit within
/// a modest bounding box (<= 250k pixels), captures their union in a single `grim`
/// invocation and crops both sub-regions in memory so they share the exact same frame.
fn capture_hold_pair(
    val_region: Region,
    rate_region: Option<Region>,
) -> Option<(PpmImage, Option<PpmImage>)> {
    match rate_region {
        None => Some((capture_region(val_region).ok()?, None)),
        Some(rate_r) => {
            let bounds = val_region.union(rate_r);
            let area = u64::from(bounds.w) * u64::from(bounds.h);
            if area <= 250_000 {
                let combined = capture_region(bounds).ok()?;
                let val_img = combined.crop(
                    (val_region.x - bounds.x) as u32,
                    (val_region.y - bounds.y) as u32,
                    val_region.w,
                    val_region.h,
                )?;
                let rate_img = combined.crop(
                    (rate_r.x - bounds.x) as u32,
                    (rate_r.y - bounds.y) as u32,
                    rate_r.w,
                    rate_r.h,
                );
                Some((val_img, rate_img))
            } else {
                let val_img = capture_region(val_region).ok()?;
                let rate_img = capture_region(rate_r).ok();
                Some((val_img, rate_img))
            }
        }
    }
}

fn resolve_origin(window_relative: bool) -> (i32, i32) {
    if window_relative {
        active_window_origin()
    } else {
        (0, 0)
    }
}

fn spawn_axis_hold_worker(
    name: String,
    socket_path: PathBuf,
    cfg: AxisHoldConfig,
    glyphs: Arc<GlyphSet>,
    window_relative: bool,
    verbose: bool,
) -> RunningAxisHold {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_flag);
    let use_alt_target = Arc::new(AtomicBool::new(false));
    let worker_alt = Arc::clone(&use_alt_target);
    let axis = cfg.axis.clone();

    let handle = thread::spawn(move || {
        let client = CpitClient::new(&socket_path);
        let mut ctrl = AxisHoldController::new(cfg.clone());
        let period = Duration::from_secs_f64(1.0 / f64::from(cfg.poll_hz));

        // Initial arming check against value_region, retrying briefly if the HUD
        // is momentarily unreadable (e.g. a HUD element crossing the digits).
        let max_arm_attempts = cfg.max_bad_frames.max(1);
        let mut win_origin = resolve_origin(window_relative);
        let mut last_origin_refresh = Instant::now();
        let mut armed_val = None;
        for attempt in 1..=max_arm_attempts {
            if worker_stop.load(Ordering::SeqCst) {
                return;
            }
            if attempt > 1 {
                win_origin = resolve_origin(window_relative);
                last_origin_refresh = Instant::now();
            }
            let init_val = capture_region(cfg.value_region.offset(win_origin.0, win_origin.1))
                .ok()
                .and_then(|img| {
                    glyphs
                        .read_number_trimmed(&img, cfg.value_strip_prefix, cfg.value_strip_suffix)
                        .value
                });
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

        while !worker_stop.load(Ordering::SeqCst) {
            let loop_start = Instant::now();
            let dt_s = last_tick.elapsed().as_secs_f32().max(1e-3);
            last_tick = loop_start;

            if window_relative && last_origin_refresh.elapsed() >= Duration::from_secs(1) {
                win_origin = active_window_origin();
                last_origin_refresh = Instant::now();
            }

            let eff_val_region = cfg.value_region.offset(win_origin.0, win_origin.1);
            let eff_rate_region = cfg
                .rate_region
                .map(|r| r.offset(win_origin.0, win_origin.1));
            let (val_img, rate_img) = match capture_hold_pair(eff_val_region, eff_rate_region) {
                Some((v, r)) => (Some(v), r),
                None => (None, None),
            };
            let val_read = val_img.as_ref().map(|img| {
                glyphs.read_number_trimmed(img, cfg.value_strip_prefix, cfg.value_strip_suffix)
            });
            let value = val_read.as_ref().and_then(|r| r.value);
            if window_relative && value.is_none() {
                // Immediately refresh window origin on any unreadable frame so an accidental
                // fullscreen toggle recovers on the very next 50 ms tick.
                win_origin = active_window_origin();
                last_origin_refresh = Instant::now();
            }
            let rate_read = rate_img.as_ref().map(|img| {
                glyphs.read_number_trimmed(img, cfg.rate_strip_prefix, cfg.rate_strip_suffix)
            });
            let direct_rate = rate_read.as_ref().and_then(|r| r.value);

            if worker_stop.load(Ordering::SeqCst) {
                break;
            }

            if let Some(alt_t) = cfg.alt_target {
                let base_t = cfg.target.unwrap_or_else(|| ctrl.active_target());
                let active_target = if worker_alt.load(Ordering::Relaxed) {
                    alt_t
                } else {
                    base_t
                };
                ctrl.set_target(active_target);
            }

            let outcome = ctrl.step(value, direct_rate, dt_s);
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
                    if let Err(e) = client.axis_offset(&cfg.axis, offset, ttl_ms) {
                        eprintln!("[cpit-hud] axis_hold '{name}' IPC error: {e}");
                        break;
                    }
                }
                StepOutcome::HoldLast => {}
                StepOutcome::Occluded => {
                    let _ = client.axis_offset(&cfg.axis, 0.0, 0);
                    eprintln!(
                        "[cpit-hud] axis_hold '{name}' paused (HUD occluded, axis zeroed); watching for recovery..."
                    );
                    let standby_period = Duration::from_millis(250);
                    let mut recovered = false;
                    while !worker_stop.load(Ordering::SeqCst) {
                        thread::sleep(standby_period);
                        if worker_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        win_origin = resolve_origin(window_relative);
                        last_origin_refresh = Instant::now();
                        let probe =
                            capture_region(cfg.value_region.offset(win_origin.0, win_origin.1))
                                .ok()
                                .and_then(|img| {
                                    glyphs
                                        .read_number_trimmed(
                                            &img,
                                            cfg.value_strip_prefix,
                                            cfg.value_strip_suffix,
                                        )
                                        .value
                                });
                        if ctrl.try_arm(probe).is_ok() {
                            eprintln!(
                                "[cpit-hud] axis_hold '{name}' re-armed at {:?} -> holding {} on {}",
                                probe,
                                ctrl.active_target(),
                                cfg.axis
                            );
                            last_tick = Instant::now();
                            recovered = true;
                            break;
                        }
                    }
                    if !recovered {
                        break;
                    }
                    continue;
                }
                StepOutcome::Disarmed(reason) => {
                    eprintln!("[cpit-hud] axis_hold '{name}' safety disarm: {reason}");
                    break;
                }
            }

            if let Some(rem) = period.checked_sub(loop_start.elapsed()) {
                thread::sleep(rem);
            }
        }

        let _ = client.axis_offset(&cfg.axis, 0.0, 0);
        eprintln!("[cpit-hud] axis_hold '{name}' disarmed (axis zeroed).");
    });

    RunningAxisHold {
        stop_flag,
        use_alt_target,
        axis,
        handle: Some(handle),
    }
}

fn cmd_run(socket_path: &Path, config_path: &Path, verbose: bool) -> Result<(), String> {
    let cfg = HudConfig::load(config_path)?;
    let matcher = if !cfg.signals.is_empty() {
        Some(TemplateMatcher::load(cfg.mask, cfg.min_score, &cfg.states)?)
    } else {
        None
    };

    let mut hold_defs: BTreeMap<String, (String, AxisHoldConfig, Arc<GlyphSet>)> = BTreeMap::new();
    let mut alt_signal_to_primary: BTreeMap<String, String> = BTreeMap::new();
    let mut disarm_signal_to_primaries: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, hold) in &cfg.axis_holds {
        let mask = hold.mask.unwrap_or(cfg.mask);
        let glyphs = Arc::new(GlyphSet::load_dir(
            &hold.glyphs_dir,
            mask,
            hold.min_glyph_score,
        )?);
        if let Some(ref alt_sig) = hold.alt_target_signal {
            alt_signal_to_primary.insert(alt_sig.clone(), hold.signal.clone());
        }
        for disarm_sig in &hold.disarm_signals {
            disarm_signal_to_primaries
                .entry(disarm_sig.clone())
                .or_default()
                .push(hold.signal.clone());
        }
        hold_defs.insert(hold.signal.clone(), (name.clone(), hold.clone(), glyphs));
    }

    let client = CpitClient::new(socket_path);
    let (proto_ver, cpit_ver) = client.hello()?;
    if proto_ver != EXPECTED_PROTOCOL_VERSION {
        return Err(format!(
            "unsupported CPit IPC protocol version {proto_ver} (expected {EXPECTED_PROTOCOL_VERSION})"
        ));
    }
    eprintln!(
        "[cpit-hud] connected to cpit v{cpit_ver} (protocol v{proto_ver}), watching {} state signal(s) and {} axis_hold(s)",
        cfg.signals.len(),
        hold_defs.len()
    );

    let mut stream = client
        .connect_watch()
        .map_err(|e| format!("failed to subscribe to cpit watch: {e}"))?;

    let mut deploy_held_by: Option<String> = None;
    let mut active_holds: BTreeMap<String, RunningAxisHold> = BTreeMap::new();

    loop {
        let snap: TelemetrySnapshot = match read_frame(&mut stream) {
            Ok(s) => s,
            Err(e)
                if e.kind() == std::io::ErrorKind::UnexpectedEof
                    || e.kind() == std::io::ErrorKind::ConnectionReset =>
            {
                for mut h in active_holds.into_values() {
                    h.stop_and_zero(&client);
                }
                eprintln!("[cpit-hud] cpit daemon disconnected, exiting.");
                return Ok(());
            }
            Err(e) => {
                for mut h in active_holds.into_values() {
                    h.stop_and_zero(&client);
                }
                return Err(format!("watch stream error: {e}"));
            }
        };

        // If configured for a specific profile, ignore signals and disarm active holds when another profile is active.
        if let Some(ref want_profile) = cfg.profile {
            if snap.profile != *want_profile {
                deploy_held_by = None;
                for (_, mut h) in std::mem::take(&mut active_holds) {
                    h.stop_and_zero(&client);
                }
                continue;
            }
        }

        let Some(TelemetryEvent::Signal { name, active }) = snap.last_event else {
            continue;
        };

        // 1. Discrete state-sync signal handling.
        if let (Some(rule), Some(matcher)) = (cfg.signals.get(&name), matcher.as_ref()) {
            if active {
                ensure_hud_state(&client, &cfg, matcher, &rule.want_state);
                if rule.deploy_on_hold {
                    if let Some(ref deploy_key) = cfg.deploy_key {
                        if let Err(e) = client.hold(deploy_key, true) {
                            eprintln!("[cpit-hud] hold {deploy_key} on failed: {e}");
                        } else {
                            deploy_held_by = Some(name.clone());
                        }
                    }
                }
            } else if rule.deploy_on_hold && deploy_held_by.as_deref() == Some(name.as_str()) {
                deploy_held_by = None;
                if let Some(ref deploy_key) = cfg.deploy_key {
                    if let Err(e) = client.hold(deploy_key, false) {
                        eprintln!("[cpit-hud] hold {deploy_key} off failed: {e}");
                    }
                }
            }
        }

        // 2. Closed-loop `axis_holds` signal handling.
        if let Some((hold_name, hold_cfg, glyphs)) = hold_defs.get(&name) {
            if active {
                if let Some(mut existing) = active_holds.remove(&name) {
                    existing.stop_and_zero(&client);
                }
                let running = spawn_axis_hold_worker(
                    hold_name.clone(),
                    socket_path.to_path_buf(),
                    hold_cfg.clone(),
                    Arc::clone(glyphs),
                    cfg.window_relative,
                    verbose,
                );
                active_holds.insert(name.clone(), running);
            } else if let Some(mut existing) = active_holds.remove(&name) {
                existing.stop_and_zero(&client);
            }
        }

        // 3. Optional secondary target toggle signal for an active `axis_hold`.
        if active {
            if let Some(primary_sig) = alt_signal_to_primary.get(&name) {
                if let (Some(running), Some((hold_name, hold_cfg, _))) =
                    (active_holds.get(primary_sig), hold_defs.get(primary_sig))
                {
                    let was_alt = running.use_alt_target.fetch_xor(true, Ordering::SeqCst);
                    let new_target = if !was_alt {
                        hold_cfg.alt_target
                    } else {
                        hold_cfg.target
                    };
                    eprintln!("[cpit-hud] axis_hold '{hold_name}' target -> {new_target:?}");
                }
            }

            // 4. Optional external hard-disarm signals (e.g. stick breakout override).
            if let Some(primaries) = disarm_signal_to_primaries.get(&name) {
                for primary_sig in primaries {
                    if let Some(mut running) = active_holds.remove(primary_sig) {
                        let hold_name = hold_defs
                            .get(primary_sig)
                            .map(|(n, _, _)| n.as_str())
                            .unwrap_or(primary_sig.as_str());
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

fn ensure_hud_state(
    client: &CpitClient,
    cfg: &HudConfig,
    matcher: &TemplateMatcher,
    want_state: &str,
) {
    let (Some(region), Some(cycle_key)) = (cfg.region, cfg.cycle_key.as_deref()) else {
        return;
    };
    let (ox, oy) = resolve_origin(cfg.window_relative);
    let region = region.offset(ox, oy);
    for attempt in 0..=cfg.max_cycles {
        let img = match capture_region(region) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("[cpit-hud] capture failed: {e}");
                return;
            }
        };
        let best = matcher.classify(&img).best;
        match best {
            Some((ref current, score)) if current == want_state => {
                if attempt > 0 {
                    eprintln!(
                        "[cpit-hud] synced to '{want_state}' ({score:.2}) after {attempt} cycle(s)"
                    );
                }
                return;
            }
            Some((ref current, score)) => {
                if attempt == cfg.max_cycles {
                    eprintln!(
                        "[cpit-hud] still on '{current}' ({score:.2}) after max_cycles={}",
                        cfg.max_cycles
                    );
                    return;
                }
                eprintln!(
                    "[cpit-hud] HUD is '{current}' ({score:.2}), want '{want_state}' -> tapping {cycle_key}"
                );
                if let Err(e) = client.tap(cycle_key, cfg.tap_ms) {
                    eprintln!("[cpit-hud] tap {cycle_key} failed: {e}");
                    return;
                }
                // Wait for the tap duration PLUS post-release HUD render settle time
                // so the next capture never reads the pre-switch frame and double-flips.
                thread::sleep(Duration::from_millis(
                    u64::from(cfg.tap_ms) + cfg.switch_wait_ms,
                ));
            }
            None => {
                eprintln!("[cpit-hud] HUD state unrecognized (menu/hidden?), skipping cycle");
                return;
            }
        }
    }
}
