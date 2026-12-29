use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use greycode_obs_protocol::{EnterBootloader, FrameFlags, HostToPad};
use greycode_obsd::config::{
    resolve_config_path, spawn_config_watcher, Config, ConfigWatchEvent, SecretString,
};
use greycode_obsd::controller::Controller;
use greycode_obsd::domain::{Action, Event, ObsCommand};
use greycode_obsd::obs_client::{inspect_obs, run_obs_actor};
use greycode_obsd::pad_sync::PadStateDiffer;
use greycode_obsd::usb_hid::{spawn_hid_worker, HidTarget, UsbEvent};
use tokio::sync::{mpsc, watch};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "greycode-obsd",
    version,
    about = "Cross-platform host daemon for the greycode-obs OBS Studio broadcast controller"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to YAML configuration file (also accepted on `run`).
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the broadcast controller daemon (default when no subcommand is given).
    Run,
    /// Connect to OBS WebSocket v5 and print scene collections, scenes, and audio inputs as YAML.
    Inspect(InspectArgs),
    /// Validate a YAML configuration file offline without connecting to OBS or USB hardware.
    Check,
}

#[derive(Args, Debug)]
struct InspectArgs {
    /// Override OBS WebSocket URL (e.g. ws://127.0.0.1:4455).
    #[arg(long, value_name = "WS_URL")]
    url: Option<String>,
    /// Override OBS WebSocket password (or set OBS_WS_PASSWORD).
    #[arg(long, env = "OBS_WS_PASSWORD", hide_env_values = true)]
    password: Option<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command.unwrap_or(Command::Run) {
        Command::Check => cmd_check(cli.config.as_deref()),
        Command::Inspect(args) => cmd_inspect(cli.config.as_deref(), args).await,
        Command::Run => {
            init_tracing();
            match cmd_run(cli.config.as_deref()).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    error!("{err:#}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("greycode_obsd=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn cmd_check(cli_config: Option<&std::path::Path>) -> ExitCode {
    let (path, _explicit) = resolve_config_path(cli_config);
    match Config::load_from_path(&path) {
        Ok(cfg) => {
            println!("OK: {}", path.display());
            println!("  schema_version : {}", cfg.schema_version);
            println!("  obs.url        : {}", cfg.obs.url);
            println!(
                "  hardware       : {:04x}:{:04x} (ppd={}, dim={}s, sleep={}s)",
                cfg.hardware.usb_vid,
                cfg.hardware.usb_pid,
                cfg.hardware.pulses_per_detent,
                cfg.hardware.oled_idle_dim_secs,
                cfg.hardware.oled_idle_sleep_secs
            );
            println!(
                "  fn             : key={} mode={:?} hold={}ms double_tap={}ms",
                cfg.fn_config.key,
                cfg.fn_config.mode,
                cfg.fn_config.hold_threshold_ms,
                cfg.fn_config.double_tap_lock_ms
            );
            println!(
                "  controls       : {} global keys, {} scene collections",
                cfg.controls.keys.len(),
                cfg.collections.len()
            );
            println!(
                "  audio          : mode={:?} peak_meter={} ({} Hz) osd={}ms",
                cfg.audio.mode, cfg.audio.peak_meter, cfg.audio.peak_meter_hz, cfg.audio.osd_ms
            );
            println!(
                "  leds           : brightness={}/{} (hardware cap 160)",
                cfg.effective_brightness(),
                cfg.effective_max_brightness()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("ERROR ({}): {err}", path.display());
            ExitCode::FAILURE
        }
    }
}

async fn cmd_inspect(cli_config: Option<&std::path::Path>, args: InspectArgs) -> ExitCode {
    let (path, explicit) = resolve_config_path(cli_config);
    let base_cfg = if path.exists() {
        match Config::load_from_path(&path) {
            Ok(c) => Some(c),
            Err(err) if explicit => {
                eprintln!("ERROR loading {}: {err}", path.display());
                return ExitCode::FAILURE;
            }
            Err(_) => None,
        }
    } else if explicit {
        eprintln!("ERROR: config file not found: {}", path.display());
        return ExitCode::FAILURE;
    } else {
        None
    };

    let url = args
        .url
        .or_else(|| base_cfg.as_ref().map(|c| c.obs.url.clone()))
        .unwrap_or_else(|| "ws://127.0.0.1:4455".to_string());
    let password = args
        .password
        .map(SecretString::new)
        .or_else(|| base_cfg.as_ref().map(|c| c.obs.password.clone()))
        .unwrap_or_default();

    match inspect_obs(&url, password.as_option()).await {
        Ok(report) => {
            print!("{}", report.format_yaml_snippet());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("ERROR: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn cmd_run(cli_config: Option<&std::path::Path>) -> Result<()> {
    let (config_path, explicit) = resolve_config_path(cli_config);
    let initial_cfg = if config_path.exists() {
        info!(path = %config_path.display(), "loading configuration");
        Config::load_from_path(&config_path)?
    } else if explicit {
        anyhow::bail!(
            "explicitly requested config file does not exist: {}",
            config_path.display()
        );
    } else {
        info!(
            path = %config_path.display(),
            "no config file found; starting in zero-config mode (Keys 1..8 auto-assign OBS scenes, Key 9 = FN)"
        );
        Config::default()
    };

    let initial_cfg = Arc::new(initial_cfg);
    let (cfg_watch_tx, cfg_watch_rx) = watch::channel(Arc::clone(&initial_cfg));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Config hot-reload watcher (keep `_watcher` alive for daemon lifetime)
    let (reload_tx, mut reload_rx) = mpsc::channel::<ConfigWatchEvent>(8);
    let _watcher = spawn_config_watcher(config_path, reload_tx);

    // OBS WebSocket actor
    let (obs_cmd_tx, obs_cmd_rx) = mpsc::channel::<ObsCommand>(64);
    let (obs_ev_tx, mut obs_ev_rx) = mpsc::channel(256);
    let obs_handle = tokio::spawn(run_obs_actor(
        cfg_watch_rx,
        obs_cmd_rx,
        obs_ev_tx,
        shutdown_rx.clone(),
    ));

    // USB Raw HID dedicated blocking thread
    let (hid_out_tx, hid_out_rx) = std::sync::mpsc::channel();
    let (hid_in_tx, mut hid_in_rx) = mpsc::channel::<UsbEvent>(128);
    let hid_target = HidTarget {
        vid: initial_cfg.hardware.usb_vid,
        pid: initial_cfg.hardware.usb_pid,
        serial: initial_cfg.hardware.serial.clone(),
    };
    let hid_handle = spawn_hid_worker(hid_target, hid_out_rx, hid_in_tx)?;

    // Pure controller + wire differ
    let mut controller = Controller::new(initial_cfg);
    let mut differ = PadStateDiffer::new();
    let mut pad_connected = false;
    let start = Instant::now();

    let mut tick_interval = tokio::time::interval(Duration::from_millis(25));
    tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    info!("greycode-obsd running (Ctrl-C to exit)");

    loop {
        let now_ms = start.elapsed().as_millis() as u64;

        let maybe_event = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("received shutdown signal");
                let _ = shutdown_tx.send(true);
                break;
            }
            _ = tick_interval.tick() => Some(Event::Tick),
            Some(watch_ev) = reload_rx.recv() => {
                match watch_ev {
                    ConfigWatchEvent::Reloaded(new_cfg) => {
                        let _ = cfg_watch_tx.send(Arc::clone(&new_cfg));
                        Some(Event::ConfigReloaded(new_cfg))
                    }
                    ConfigWatchEvent::Error { toast, .. } => {
                        Some(Event::ConfigReloadFailed(toast))
                    }
                }
            }
            Some(obs_ev) = obs_ev_rx.recv() => Some(Event::Obs(obs_ev)),
            Some(usb_ev) = hid_in_rx.recv() => {
                match usb_ev {
                    UsbEvent::Connected { serial } => {
                        debug!(?serial, "pad connected; resetting wire differ");
                        pad_connected = true;
                        differ.reset();
                        Some(Event::PadConnected)
                    }
                    UsbEvent::Disconnected => {
                        pad_connected = false;
                        differ.reset();
                        Some(Event::PadDisconnected)
                    }
                    UsbEvent::Frame(msg) => Some(Event::Pad(msg)),
                }
            }
        };

        let Some(event) = maybe_event else {
            continue;
        };

        let actions = controller.handle(event, now_ms);
        let mut force_snapshot = false;

        for action in actions {
            match action {
                Action::Obs(cmd) => {
                    if let Err(err) = obs_cmd_tx.try_send(cmd) {
                        warn!(?err, "OBS command queue full; dropping command");
                    }
                }
                Action::PadToast(toast) => {
                    if pad_connected {
                        let frame =
                            differ.make_frame(FrameFlags::EMPTY, HostToPad::SetToast(toast));
                        let _ = hid_out_tx.send(frame);
                    }
                }
                Action::PadEnterBootloader => {
                    if pad_connected {
                        let frame = differ.make_frame(
                            FrameFlags::EMPTY,
                            HostToPad::EnterBootloader(EnterBootloader::armed()),
                        );
                        let _ = hid_out_tx.send(frame);
                    }
                }
                Action::ForceFullPadSnapshot => {
                    force_snapshot = true;
                }
            }
        }

        if pad_connected {
            let view = controller.build_pad_view(now_ms);
            let frames = if force_snapshot {
                differ.build_snapshot(&view)
            } else {
                differ.diff(&view)
            };
            hid_handle.set_snapshot_epoch(differ.snapshot_epoch());
            for frame in frames {
                let _ = hid_out_tx.send(frame);
            }
        }
    }

    hid_handle.stop();
    let _ = obs_handle.await;
    Ok(())
}
