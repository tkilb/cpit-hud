mod config;
mod ipc;
mod vision;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};

use crate::config::{ColorMaskConfig, HudConfig, Region};
use crate::ipc::{
    default_socket_path, read_frame, CpitClient, TelemetryEvent, TelemetrySnapshot,
    EXPECTED_PROTOCOL_VERSION,
};
use crate::vision::{capture_region, BinaryMask, TemplateMatcher};

#[derive(Debug, Parser)]
#[command(
    name = "cpit-hud",
    version,
    about = "Lightweight Wayland/Hyprland HUD-state companion for CPit"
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
    /// Connect to `cpit daemon`, watch configured `signal:` events, and sync HUD state via Tap/Hold.
    Run {
        /// Path to `cpit-hud` YAML config file.
        #[arg(short, long)]
        config: PathBuf,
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

    /// Capture once using `--config` and print match scores and latency without sending any keys.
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
        Commands::Run { config } => cmd_run(&socket_path, &config),
        Commands::Capture {
            region,
            out,
            delay_ms,
        } => cmd_capture(&region, &out, delay_ms),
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

fn cmd_test(config_path: &Path, delay_ms: u64) -> Result<(), String> {
    let cfg = HudConfig::load(config_path)?;
    let matcher = TemplateMatcher::load(cfg.mask, cfg.min_score, &cfg.states)?;

    if delay_ms > 0 {
        eprintln!(
            "[cpit-hud] testing {} in {delay_ms} ms...",
            cfg.region.grim_geometry()
        );
        thread::sleep(Duration::from_millis(delay_ms));
    }

    let t0 = Instant::now();
    let img = capture_region(cfg.region)?;
    let capture_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let result = matcher.classify(&img);
    let match_ms = t1.elapsed().as_secs_f64() * 1000.0;

    println!(
        "Capture: {:.2} ms | Match: {:.2} ms | Region: {}",
        capture_ms,
        match_ms,
        cfg.region.grim_geometry()
    );
    for (name, score) in &result.scores {
        println!("  - {name}: IoU = {score:.3}");
    }
    match result.best {
        Some((name, score)) => println!("Detected state: {name} ({score:.3})"),
        None => println!(
            "Detected state: (none above min_score {:.2})",
            cfg.min_score
        ),
    }
    Ok(())
}

fn cmd_run(socket_path: &Path, config_path: &Path) -> Result<(), String> {
    let cfg = HudConfig::load(config_path)?;
    let matcher = TemplateMatcher::load(cfg.mask, cfg.min_score, &cfg.states)?;
    let client = CpitClient::new(socket_path);

    let (proto_ver, cpit_ver) = client.hello()?;
    if proto_ver != EXPECTED_PROTOCOL_VERSION {
        return Err(format!(
            "unsupported CPit IPC protocol version {proto_ver} (expected {EXPECTED_PROTOCOL_VERSION})"
        ));
    }
    eprintln!(
        "[cpit-hud] connected to cpit v{cpit_ver} (protocol v{proto_ver}), watching {} signal(s)",
        cfg.signals.len()
    );

    let mut stream = client
        .connect_watch()
        .map_err(|e| format!("failed to subscribe to cpit watch: {e}"))?;

    let mut deploy_held_by: Option<String> = None;

    loop {
        let snap: TelemetrySnapshot = match read_frame(&mut stream) {
            Ok(s) => s,
            Err(e)
                if e.kind() == std::io::ErrorKind::UnexpectedEof
                    || e.kind() == std::io::ErrorKind::ConnectionReset =>
            {
                eprintln!("[cpit-hud] cpit daemon disconnected, exiting.");
                return Ok(());
            }
            Err(e) => return Err(format!("watch stream error: {e}")),
        };

        // If configured for a specific profile, ignore signals when another profile is active.
        if let Some(ref want_profile) = cfg.profile {
            if snap.profile != *want_profile {
                deploy_held_by = None;
                continue;
            }
        }

        let Some(TelemetryEvent::Signal { name, active }) = snap.last_event else {
            continue;
        };
        let Some(rule) = cfg.signals.get(&name) else {
            continue;
        };

        if active {
            ensure_hud_state(&client, &cfg, &matcher, &rule.want_state);
            if rule.deploy_on_hold {
                if let Some(ref deploy_key) = cfg.deploy_key {
                    if let Err(e) = client.hold(deploy_key, true) {
                        eprintln!("[cpit-hud] hold {deploy_key} on failed: {e}");
                    } else {
                        deploy_held_by = Some(name);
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
}

fn ensure_hud_state(
    client: &CpitClient,
    cfg: &HudConfig,
    matcher: &TemplateMatcher,
    want_state: &str,
) {
    for attempt in 0..=cfg.max_cycles {
        let img = match capture_region(cfg.region) {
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
                    "[cpit-hud] HUD is '{current}' ({score:.2}), want '{want_state}' -> tapping {}",
                    cfg.cycle_key
                );
                if let Err(e) = client.tap(&cfg.cycle_key, cfg.tap_ms) {
                    eprintln!("[cpit-hud] tap {} failed: {e}", cfg.cycle_key);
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
