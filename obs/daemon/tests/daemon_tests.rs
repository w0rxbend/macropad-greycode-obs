use std::path::Path;
use std::sync::Arc;

use greycode_obs_protocol::{
    AudioFlags, ConfirmStyle, EdgeLedMode, EncoderButton, EncoderDelta, FrameFlags, HostToPad,
    KeyEvent, KeyModifiers, LedEffect, ObsState, PadCapabilities, PadHello, PadToHost, Rgb,
    SceneSlotFlags, SettingChanged, SettingId, ToastLevel, TopBarFlags, KEY_COUNT,
    MAX_BRIGHTNESS_CAP, VOLUME_NEG_INF_DB_X10,
};
use greycode_obsd::config::{
    expand_env_vars_with, Config, ConfigError, FnMode, HexColor, KeyAction, SecretString,
    StudioModeBehavior,
};
use greycode_obsd::controller::Controller;
use greycode_obsd::domain::{
    db_to_obs_meter_pct, db_to_wire_x10, mul_to_peak_pct, step_volume_db, Action, AudioInputState,
    Event, ObsCommand, ObsConnectionState, ObsEvent, ObsSnapshot, ObsStatsSample,
};
use greycode_obsd::obs_client::{parse_obs_ws_url, InspectReport};
use greycode_obsd::pad_sync::PadStateDiffer;

fn key_ev(key_num: u8, pressed: bool) -> Event {
    Event::Pad(PadToHost::KeyEvent(KeyEvent {
        key_idx: key_num - 1,
        pressed,
        held_ms: 0,
        modifiers: KeyModifiers::EMPTY,
    }))
}

fn enc_delta(delta: i8) -> Event {
    Event::Pad(PadToHost::EncoderDelta(EncoderDelta { delta }))
}

fn enc_btn(pressed: bool) -> Event {
    Event::Pad(PadToHost::EncoderButton(EncoderButton {
        pressed,
        held_ms: 0,
    }))
}

fn sample_snapshot() -> ObsSnapshot {
    ObsSnapshot {
        scene_collection: "Main".to_string(),
        scenes: vec![
            "Камера".to_string(),
            "Екран + Кам".to_string(),
            "Код / IDE".to_string(),
            "Слайди".to_string(),
            "Перерва (BRB)".to_string(),
            "Фінал".to_string(),
            "Intro".to_string(),
            "Outro".to_string(),
        ],
        program_scene: Some("Камера".to_string()),
        preview_scene: Some("Екран + Кам".to_string()),
        studio_mode: true,
        streaming: false,
        stream_reconnecting: false,
        stream_secs: 0,
        recording: false,
        record_paused: false,
        record_secs: 0,
        replay_buffer_available: true,
        replay_buffer_active: false,
        virtual_cam_active: false,
        audio_inputs: vec![
            AudioInputState {
                name: "Mic/Aux".to_string(),
                volume_db: -6.0,
                muted: false,
                peak_pct: 0,
            },
            AudioInputState {
                name: "Desktop Audio".to_string(),
                volume_db: -12.0,
                muted: false,
                peak_pct: 0,
            },
            AudioInputState {
                name: "Music".to_string(),
                volume_db: -18.0,
                muted: true,
                peak_pct: 0,
            },
        ],
        source_visibility: Default::default(),
    }
}

fn connected_controller(cfg: Config) -> Controller {
    let mut ctrl = Controller::new(Arc::new(cfg));
    ctrl.handle(Event::Obs(ObsEvent::Bootstrap(sample_snapshot())), 0);
    ctrl
}

// ============================================================================
// 1. Config Parsing, Env Expansion, Validation & Redaction
// ============================================================================

#[test]
fn config_parses_minimal_zero_config_yaml() {
    let yaml = r#"
schema_version: 1
obs:
  url: "ws://127.0.0.1:4455"
  password: "${OBS_WS_PASSWORD:-}"
"#;
    let cfg = Config::from_yaml_str_with_env(yaml, |_| None).expect("minimal YAML should parse");
    assert_eq!(cfg.schema_version, 1);
    assert_eq!(cfg.obs.url, "ws://127.0.0.1:4455");
    assert!(cfg.obs.password.is_empty());
    assert_eq!(cfg.hardware.oled_idle_dim_secs, 300);
    assert_eq!(cfg.hardware.oled_idle_sleep_secs, 900);
    assert_eq!(cfg.fn_config.key, 9);
    assert_eq!(cfg.fn_config.mode, FnMode::TapHold);
    assert_eq!(cfg.leds.max_brightness, MAX_BRIGHTNESS_CAP);
    assert!(cfg.audio.peak_meter);
    assert_eq!(cfg.audio.osd_ms, 2000);
}

#[test]
fn config_parses_full_example_yaml() {
    let example_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../config.example.yaml");
    let raw = std::fs::read_to_string(&example_path).expect("config.example.yaml must exist");
    let cfg = Config::from_yaml_str_with_env(&raw, |k| {
        if k == "OBS_WS_PASSWORD" {
            Some("super-secret-pass".to_string())
        } else {
            None
        }
    })
    .expect("config.example.yaml must parse and validate cleanly");

    assert_eq!(cfg.obs.password.expose(), "super-secret-pass");
    assert_eq!(format!("{:?}", cfg.obs.password), "\"[REDACTED]\"");
    assert_eq!(format!("{}", cfg.obs.password), "[REDACTED]");
    assert_eq!(cfg.controls.keys.len(), 9);
    assert_eq!(cfg.collections.len(), 2);
    assert!(cfg.collections.contains_key("Coding Stream"));
    assert!(cfg.collections.contains_key("Podcast"));
    assert_eq!(cfg.hardware.oled_idle_dim_secs, 300);
    assert_eq!(cfg.hardware.oled_idle_sleep_secs, 900);
    assert!(cfg.audio.peak_meter);
    assert_eq!(cfg.audio.peak_meter_hz, 15);
    assert_eq!(cfg.audio.osd_ms, 2000);
}

#[test]
fn env_expansion_handles_required_and_default_and_errors() {
    let expanded = expand_env_vars_with(
        "pw=${SECRET} opt=${MISSING:-fallback} empty=${EMPTY:-def}",
        |k| match k {
            "SECRET" => Some("s3cr3t".to_string()),
            "EMPTY" => Some(String::new()),
            _ => None,
        },
    )
    .unwrap();
    assert_eq!(expanded, "pw=s3cr3t opt=fallback empty=def");

    let missing = expand_env_vars_with("pw=${REQUIRED_VAR}", |_| None);
    assert!(matches!(missing, Err(ConfigError::MissingEnvVar { var }) if var == "REQUIRED_VAR"));

    let unterminated = expand_env_vars_with("pw=${OPEN", |_| None);
    assert!(matches!(unterminated, Err(ConfigError::UnterminatedEnvVar)));

    let sec = SecretString::new("top-secret");
    assert!(!format!("{sec:?}").contains("top-secret"));
    assert!(!format!("{sec}").contains("top-secret"));
}

#[test]
fn config_rejects_invalid_values_and_shell_actions() {
    // Brightness cap > 160
    let too_bright = r#"
schema_version: 1
leds:
  max_brightness: 200
  brightness: 100
"#;
    assert!(Config::from_yaml_str_with_env(too_bright, |_| None).is_err());

    // Key index out of range 1..=9
    let bad_key = r#"
schema_version: 1
controls:
  keys:
    10:
      tap: { type: "studio_cut" }
"#;
    assert!(Config::from_yaml_str_with_env(bad_key, |_| None).is_err());

    // Pulses per detent out of range 1..=8
    let bad_ppd = r#"
schema_version: 1
hardware:
  pulses_per_detent: 0
"#;
    assert!(Config::from_yaml_str_with_env(bad_ppd, |_| None).is_err());

    // Invalid hex color
    let bad_hex = r##"
schema_version: 1
leds:
  keys:
    active_scene: "#ZZZZZZ"
"##;
    assert!(Config::from_yaml_str_with_env(bad_hex, |_| None).is_err());
    assert!(HexColor::parse("00E5FF").is_err());
    assert!(HexColor::parse("#12345").is_err());

    // Strictly OBS-only: shell execution action must be rejected!
    let shell_action = r#"
schema_version: 1
controls:
  keys:
    1:
      tap: { type: "shell", command: "rm -rf /" }
"#;
    assert!(Config::from_yaml_str_with_env(shell_action, |_| None).is_err());

    // Broken YAML syntax produces line-numbered toast
    let bad_yaml = "schema_version: 1\nobs:\n  url: [unterminated\n";
    let err = Config::from_yaml_str_with_env(bad_yaml, |_| None).unwrap_err();
    let toast = err.to_oled_toast();
    assert!(toast.starts_with("! YAML ERR:"));

    // ConfigReloadFailed preserves previous config and emits Error toast
    let mut ctrl = connected_controller(Config::default());
    let prev_url = ctrl.config().obs.url.clone();
    let acts = ctrl.handle(Event::ConfigReloadFailed(toast.clone()), 100);
    assert_eq!(ctrl.config().obs.url, prev_url);
    assert!(matches!(
        acts.as_slice(),
        [Action::PadToast(t)] if t.level == ToastLevel::Error && t.text.as_str() == toast
    ));
}

// ============================================================================
// 2. Q3 Scene Collection Overrides + Fallback
// ============================================================================

#[test]
fn scene_collection_overrides_merge_and_fallback_seamlessly() {
    let example_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../config.example.yaml");
    let raw = std::fs::read_to_string(&example_path).unwrap();
    let cfg = Config::from_yaml_str_with_env(&raw, |_| None).unwrap();
    let mut ctrl = connected_controller(cfg);

    // Default collection ("Main") -> uses top-level controls.keys
    assert!(matches!(
        ctrl.resolve_key_action(1, false),
        KeyAction::Scene { ref scene, .. } if scene == "Камера"
    ));

    // Switch OBS Scene Collection to "Coding Stream"
    let acts = ctrl.handle(
        Event::Obs(ObsEvent::SceneCollectionChanged(
            "Coding Stream".to_string(),
        )),
        100,
    );
    assert!(acts.contains(&Action::Obs(ObsCommand::RefreshSnapshot)));

    // Key 1 tap & fn are overridden for "Coding Stream"
    assert!(matches!(
        ctrl.resolve_key_action(1, false),
        KeyAction::Scene { ref scene, .. } if scene == "IDE Full"
    ));
    assert_eq!(
        ctrl.resolve_key_action(1, true),
        KeyAction::ToggleVirtualCam
    );

    // Key 2 was NOT overridden in "Coding Stream" -> seamlessly falls back to top-level!
    assert!(matches!(
        ctrl.resolve_key_action(2, false),
        KeyAction::Scene { ref scene, .. } if scene == "Екран + Кам"
    ));
}

// ============================================================================
// 3. Q1 Dual-Role FN: Tap, Hold, Chord Promotion, Double-Tap Lock, Hold-Only
// ============================================================================

#[test]
fn fn_tap_hold_chord_and_double_tap_lock() {
    let mut cfg = Config::default();
    cfg.fn_config.mode = FnMode::TapHold;
    cfg.fn_config.hold_threshold_ms = 220;
    cfg.fn_config.double_tap_lock_ms = 350;
    cfg.fn_config.tap_action = KeyAction::SaveReplayBuffer;

    let mut ctrl = connected_controller(cfg);

    // A) Quick tap (<220ms) fires tap_action on KeyUp
    assert!(ctrl.handle(key_ev(9, true), 1000).is_empty());
    assert!(!ctrl.is_fn_active());
    let up_acts = ctrl.handle(key_ev(9, false), 1100);
    assert_eq!(up_acts, vec![Action::Obs(ObsCommand::SaveReplayBuffer)]);
    assert!(!ctrl.is_fn_locked());

    // B) Hold >= 220ms activates FN and does NOT fire tap_action on release
    ctrl.handle(key_ev(9, true), 2000);
    ctrl.handle(Event::Tick, 2220);
    assert!(ctrl.is_fn_active());
    assert!(ctrl
        .build_pad_view(2220)
        .top_bar
        .status_flags
        .contains(TopBarFlags::FN_HELD));
    let rel_acts = ctrl.handle(key_ev(9, false), 2300);
    assert!(rel_acts.is_empty());
    assert!(!ctrl.is_fn_active());

    // C) Fast chord (FN down + Key 8 down at +20ms) promotes immediately to OpenMenu & suppresses tap_action
    ctrl.handle(key_ev(9, true), 3000);
    ctrl.handle(key_ev(8, true), 3020);
    assert!(ctrl.is_menu_open());
    let rel_fn = ctrl.handle(key_ev(9, false), 3060);
    assert!(rel_fn.is_empty());
    ctrl.handle(key_ev(8, false), 3080);
    // Close menu via Key 8
    ctrl.handle(key_ev(8, true), 3200);
    ctrl.handle(key_ev(8, false), 3240);
    assert!(!ctrl.is_menu_open());

    // D) Double-tap within 350ms engages FN-lock; single tap unlocks
    ctrl.handle(key_ev(9, true), 5000);
    let first_tap = ctrl.handle(key_ev(9, false), 5060);
    assert_eq!(first_tap, vec![Action::Obs(ObsCommand::SaveReplayBuffer)]);
    ctrl.handle(key_ev(9, true), 5150);
    let second_tap = ctrl.handle(key_ev(9, false), 5200);
    assert!(second_tap.is_empty());
    assert!(ctrl.is_fn_locked());
    assert!(ctrl.is_fn_active());

    // While FN-locked, Key 8 directly opens Menu without holding FN
    ctrl.handle(key_ev(8, true), 5300);
    assert!(ctrl.is_menu_open());
    ctrl.handle(key_ev(8, false), 5350);
    ctrl.handle(key_ev(8, true), 5400);
    ctrl.handle(key_ev(8, false), 5450);

    // Single tap on Key 9 unlocks FN-lock without firing tap_action
    ctrl.handle(key_ev(9, true), 5600);
    assert!(!ctrl.is_fn_locked());
    let unlock_rel = ctrl.handle(key_ev(9, false), 5650);
    assert!(unlock_rel.is_empty());
    assert!(!ctrl.is_fn_active());
}

#[test]
fn fn_hold_only_mode_never_fires_tap_or_lock() {
    let mut cfg = Config::default();
    cfg.fn_config.mode = FnMode::HoldOnly;
    cfg.fn_config.tap_action = KeyAction::SaveReplayBuffer;
    let mut ctrl = connected_controller(cfg);

    // Instant activation on KeyDown
    ctrl.handle(key_ev(9, true), 100);
    assert!(ctrl.is_fn_active());
    let rel = ctrl.handle(key_ev(9, false), 140);
    assert!(rel.is_empty());
    assert!(!ctrl.is_fn_active());

    // Second quick tap must NOT engage FN-lock
    ctrl.handle(key_ev(9, true), 200);
    ctrl.handle(key_ev(9, false), 240);
    assert!(!ctrl.is_fn_locked());
}

// ============================================================================
// 4. Hold-to-Confirm: Abort, Progress, FN Release Tolerance, Commit & Lockout
// ============================================================================

#[test]
fn hold_to_confirm_stream_abort_and_commit_with_lockout() {
    let mut ctrl = connected_controller(Config::default());

    // Start FN + Key 7 (Stream 1200ms)
    ctrl.handle(key_ev(9, true), 1000);
    let start_acts = ctrl.handle(key_ev(7, true), 1020);
    assert!(start_acts.is_empty());
    assert!(ctrl.is_confirm_active());

    // Releasing FN mid-hold does NOT abort!
    ctrl.handle(key_ev(9, false), 1200);
    assert!(ctrl.is_confirm_active());
    let mid_view = ctrl.build_pad_view(1620);
    assert!(mid_view.confirm_overlay.active);
    assert_eq!(mid_view.confirm_overlay.duration_ms, 1200);
    assert_eq!(mid_view.confirm_overlay.elapsed_ms, 600);
    assert_eq!(mid_view.confirm_overlay.style, ConfirmStyle::Danger);
    assert_eq!(mid_view.key_leds.effect[6], LedEffect::PulseFast);

    // Release Key 7 early (at 1900ms, elapsed 880ms < 1200ms) -> ABORT, 0 OBS commands
    let abort_acts = ctrl.handle(key_ev(7, false), 1900);
    assert!(abort_acts.is_empty());
    assert!(!ctrl.is_confirm_active());

    // Retry and hold through full 1200ms -> commits ONCE
    ctrl.handle(key_ev(9, true), 3000);
    ctrl.handle(key_ev(7, true), 3000);
    assert!(ctrl.handle(Event::Tick, 4199).is_empty());
    let commit_acts = ctrl.handle(Event::Tick, 4200);
    assert_eq!(commit_acts, vec![Action::Obs(ObsCommand::ToggleStream)]);
    assert!(!ctrl.is_confirm_active());

    // Continuing to hold Key 7 must NOT re-trigger (post-commit lockout)
    assert!(ctrl.handle(Event::Tick, 6000).is_empty());
    ctrl.handle(key_ev(7, false), 6100);
    ctrl.handle(key_ev(9, false), 6100);
}

#[test]
fn menu_bootloader_hold_to_confirm_works_offline() {
    let mut ctrl = Controller::new(Arc::new(Config::default()));
    // Offline: open menu via FN + K8
    ctrl.handle(key_ev(9, true), 100);
    ctrl.handle(key_ev(8, true), 110);
    ctrl.handle(key_ev(8, false), 130);
    ctrl.handle(key_ev(9, false), 140);
    assert!(ctrl.is_menu_open());

    // Scroll to index 6 ("Enter Bootloader")
    ctrl.handle(enc_delta(6), 200);
    let view = ctrl.build_pad_view(200);
    assert_eq!(view.menu_header.selected_idx, 6);
    assert_eq!(view.key_leds.rgb[7], Rgb::new(0x80, 0x80, 0x80));

    // Press and hold knob for 1500ms -> Action::PadEnterBootloader
    ctrl.handle(enc_btn(true), 300);
    assert!(ctrl.is_confirm_active());
    assert!(ctrl.handle(Event::Tick, 1799).is_empty());
    let acts = ctrl.handle(Event::Tick, 1800);
    assert_eq!(acts, vec![Action::PadEnterBootloader]);
}

// ============================================================================
// 5. Studio Mode Preview->Cut, Fast Double-Tap, Race Guard & Direct Program
// ============================================================================

#[test]
fn studio_mode_preview_then_cut_and_triple_tap_guard() {
    let mut ctrl = connected_controller(Config::default());
    // Snapshot starts with program="Камера" (key 1), preview="Екран + Кам" (key 2), studio_mode=true

    // Tapping already-live Program scene (Key 1) is a safe no-op
    assert!(ctrl.handle(key_ev(1, true), 100).is_empty());

    // 1st tap on Key 3 ("Код / IDE") -> SetPreviewScene
    let tap1 = ctrl.handle(key_ev(3, true), 200);
    assert_eq!(
        tap1,
        vec![Action::Obs(ObsCommand::SetPreviewScene(
            "Код / IDE".to_string()
        ))]
    );

    // Fast 2nd tap on Key 3 BEFORE OBS replies -> pending_preview promotes to Cut!
    let tap2 = ctrl.handle(key_ev(3, true), 350);
    assert_eq!(
        tap2,
        vec![Action::Obs(ObsCommand::TriggerStudioTransition {
            transition: None
        })]
    );

    // Accidental 3rd tap within 1500ms in_flight guard -> blocked!
    let tap3 = ctrl.handle(key_ev(3, true), 500);
    assert!(tap3.is_empty());

    // ProgramSceneChanged clears in_flight guard
    ctrl.handle(
        Event::Obs(ObsEvent::ProgramSceneChanged("Код / IDE".to_string())),
        600,
    );
    let tap4 = ctrl.handle(key_ev(4, true), 650);
    assert_eq!(
        tap4,
        vec![Action::Obs(ObsCommand::SetPreviewScene(
            "Слайди".to_string()
        ))]
    );
}

#[test]
fn studio_mode_direct_program_cuts_on_first_tap() {
    let mut cfg = Config::default();
    cfg.studio_mode.behavior = StudioModeBehavior::DirectProgram;
    let mut ctrl = connected_controller(cfg);

    let tap = ctrl.handle(key_ev(3, true), 100);
    assert_eq!(
        tap,
        vec![Action::Obs(ObsCommand::SetProgramScene(
            "Код / IDE".to_string()
        ))]
    );
}

// ============================================================================
// 6. Audio dB Math, Coalescing, Echo Guard, Peak Meter & Switcher
// ============================================================================

#[test]
fn audio_volume_math_and_perceptual_curve() {
    assert_eq!(db_to_obs_meter_pct(0.0), 100);
    assert_eq!(db_to_obs_meter_pct(f32::NEG_INFINITY), 0);
    assert_eq!(db_to_obs_meter_pct(-100.0), 0);
    // -6 dB ≈ 0.501 mul -> cbrt(0.501) ≈ 0.794 -> 79%
    assert_eq!(db_to_obs_meter_pct(-6.0), 79);

    assert_eq!(mul_to_peak_pct(0.0), 0);
    assert_eq!(mul_to_peak_pct(1.0), 100);
    assert_eq!(mul_to_peak_pct(0.125), 50);

    assert_eq!(db_to_wire_x10(-6.0), -60);
    assert_eq!(db_to_wire_x10(f32::NEG_INFINITY), VOLUME_NEG_INF_DB_X10);

    // Normal & fast stepping + -inf snap
    assert_eq!(step_volume_db(-6.0, 1, 2.0, -60.0, 0.0, false), -4.0);
    assert_eq!(step_volume_db(-6.0, 1, 2.0, -60.0, 0.0, true), -2.0);
    assert_eq!(step_volume_db(-1.0, 2, 2.0, -60.0, 0.0, false), 0.0);
    assert!(step_volume_db(-59.0, -1, 2.0, -60.0, 0.0, false).is_infinite());
    assert_eq!(
        step_volume_db(f32::NEG_INFINITY, 1, 2.0, -60.0, 0.0, false),
        -58.0
    );
}

#[test]
fn knob_coalescing_echo_guard_osd_and_peak_meter() {
    let mut ctrl = connected_controller(Config::default());

    // First click after idle sends immediately (0 ms latency) and activates 2 s OSD
    let a1 = ctrl.handle(enc_delta(1), 1000);
    assert_eq!(
        a1,
        vec![Action::Obs(ObsCommand::SetInputVolumeDb {
            input: "Mic/Aux".to_string(),
            db: -4.0,
        })]
    );
    let v1 = ctrl.build_pad_view(1000);
    assert!(v1.audio.audio_flags.contains(AudioFlags::SHOW_OSD));
    assert!(v1.audio.audio_flags.contains(AudioFlags::HAS_PEAK));
    assert_eq!(v1.audio.volume_db_x10, -40);

    // Rapid turns within 50 ms are coalesced (fast-spin doubles step: -4 -> 0 -> 0)
    assert!(ctrl.handle(enc_delta(-1), 1015).is_empty()); // -4 - 4 = -8 (fast spin dt=15ms)
    assert!(ctrl.handle(enc_delta(-1), 1030).is_empty()); // -8 - 4 = -12
    assert!(ctrl.handle(Event::Tick, 1045).is_empty());
    let flushed = ctrl.handle(Event::Tick, 1055);
    assert_eq!(
        flushed,
        vec![Action::Obs(ObsCommand::SetInputVolumeDb {
            input: "Mic/Aux".to_string(),
            db: -12.0,
        })]
    );

    // Echo guard suppresses stale OBS echo within 250 ms
    ctrl.handle(
        Event::Obs(ObsEvent::InputVolumeChanged {
            name: "Mic/Aux".to_string(),
            db: -4.0,
        }),
        1150,
    );
    assert_eq!(ctrl.build_pad_view(1150).audio.volume_db_x10, -120);

    // After 250 ms echo guard expires, external OBS changes apply normally
    ctrl.handle(Event::Tick, 1400);
    ctrl.handle(
        Event::Obs(ObsEvent::InputVolumeChanged {
            name: "Mic/Aux".to_string(),
            db: -10.0,
        }),
        1400,
    );
    assert_eq!(ctrl.build_pad_view(1400).audio.volume_db_x10, -100);

    // Peak meter update flows into SetAudioState.peak_pct
    ctrl.handle(
        Event::Obs(ObsEvent::InputPeakChanged {
            name: "Mic/Aux".to_string(),
            peak_pct: 73,
        }),
        1450,
    );
    assert_eq!(ctrl.build_pad_view(1450).audio.peak_pct, 73);

    // OSD expires cleanly after 2000 ms (1030 + 2000 = 3030)
    ctrl.handle(Event::Tick, 3100);
    assert!(!ctrl
        .build_pad_view(3100)
        .audio
        .audio_flags
        .contains(AudioFlags::SHOW_OSD));

    // Push-hold 600 ms cycles to next audio input ("Desktop Audio")
    ctrl.handle(enc_btn(true), 4000);
    ctrl.handle(Event::Tick, 4600);
    assert_eq!(ctrl.active_audio_name(), Some("Desktop Audio"));
    ctrl.handle(enc_btn(false), 4650);

    // FN + Knob opens Audio Input Switcher overlay
    ctrl.handle(key_ev(9, true), 5000);
    ctrl.handle(enc_delta(1), 5010);
    assert_eq!(ctrl.active_audio_name(), Some("Music"));
    assert!(ctrl
        .build_pad_view(5010)
        .audio
        .audio_flags
        .contains(AudioFlags::SWITCHER_OVERLAY));
}

// ============================================================================
// 7. Rolling 3s Dropped-Frame Alert & LED Priority Matrix
// ============================================================================

#[test]
fn rolling_dropped_frame_alert_activates_and_autoclears() {
    let mut ctrl = connected_controller(Config::default());
    ctrl.handle(
        Event::Obs(ObsEvent::StreamStateChanged {
            active: true,
            reconnecting: false,
        }),
        1000,
    );

    // Live edge LED before drops
    let v_live = ctrl.build_pad_view(1000);
    assert_eq!(v_live.top_bar.obs_state, ObsState::Live);
    assert_eq!(v_live.edge_leds.mode, EdgeLedMode::Breathe);

    // Baseline sample at t=1000: 0 drops
    ctrl.handle(
        Event::Obs(ObsEvent::Stats(ObsStatsSample {
            active_fps: 60.0,
            stream_skipped_frames: Some(0),
            stream_total_frames: Some(1000),
            ..Default::default()
        })),
        1000,
    );
    assert!(!ctrl.is_dropped_alert_active());

    // Spike of 3 drops at t=2000 (>= alert_delta 2) -> FlashAlert red!
    ctrl.handle(
        Event::Obs(ObsEvent::Stats(ObsStatsSample {
            active_fps: 59.5,
            stream_skipped_frames: Some(3),
            stream_total_frames: Some(1060),
            ..Default::default()
        })),
        2000,
    );
    assert!(ctrl.is_dropped_alert_active());
    let v_drop = ctrl.build_pad_view(2000);
    assert_eq!(v_drop.edge_leds.mode, EdgeLedMode::FlashAlert);
    assert!(v_drop
        .top_bar
        .status_flags
        .contains(TopBarFlags::DROPPED_ALERT));

    // Drops stop; steady samples at t=3000, 4000, 5100 -> 3s window delta becomes 0 -> auto-clears!
    for ts in [3000_u64, 4000, 5100] {
        ctrl.handle(
            Event::Obs(ObsEvent::Stats(ObsStatsSample {
                active_fps: 60.0,
                stream_skipped_frames: Some(3),
                stream_total_frames: Some(1500),
                ..Default::default()
            })),
            ts,
        );
    }
    assert!(!ctrl.is_dropped_alert_active());
    assert_eq!(
        ctrl.build_pad_view(5100).edge_leds.mode,
        EdgeLedMode::Breathe
    );

    // Disconnect clears all stale LIVE tallies immediately
    ctrl.handle(
        Event::Obs(ObsEvent::ConnectionState(ObsConnectionState::Disconnected)),
        6000,
    );
    let v_off = ctrl.build_pad_view(6000);
    assert_eq!(v_off.top_bar.obs_state, ObsState::Offline);
    assert_eq!(v_off.edge_leds.mode, EdgeLedMode::SlowPulse);
    assert_eq!(v_off.key_leds.rgb, [Rgb::BLACK; KEY_COUNT]);
}

// ============================================================================
// 8. PadStateDiffer Snapshot, Minimal Deltas, Boot Nonce & SettingChanged
// ============================================================================

#[test]
fn pad_state_differ_emits_atomic_snapshot_and_minimal_deltas() {
    let mut ctrl = connected_controller(Config::default());
    let mut differ = PadStateDiffer::new();

    // First diff emits full SNAPSHOT_BEGIN .. SNAPSHOT_END burst
    let view1 = ctrl.build_pad_view(0);
    let snap = differ.diff(&view1);
    assert!(snap.len() >= 15);
    assert!(snap
        .first()
        .unwrap()
        .flags
        .contains(FrameFlags::SNAPSHOT_BEGIN));
    assert!(snap
        .last()
        .unwrap()
        .flags
        .contains(FrameFlags::SNAPSHOT_END));
    assert!(matches!(
        snap.first().unwrap().msg,
        HostToPad::SetDeviceConfig(_)
    ));
    assert!(matches!(
        snap.last().unwrap().msg,
        HostToPad::SetEdgeLeds(_)
    ));
    assert_eq!(differ.snapshot_epoch(), 1);

    // Identical view -> 0 frames
    assert!(differ.diff(&view1).is_empty());

    // Change only peak meter -> emits ONLY SetAudioState (1 frame!)
    ctrl.handle(
        Event::Obs(ObsEvent::InputPeakChanged {
            name: "Mic/Aux".to_string(),
            peak_pct: 55,
        }),
        50,
    );
    let delta_frames = differ.diff(&ctrl.build_pad_view(50));
    assert_eq!(delta_frames.len(), 1);
    assert!(matches!(delta_frames[0].msg, HostToPad::SetAudioState(_)));

    // SettingChanged from pad updates brightness clamped to max_brightness
    ctrl.handle(
        Event::Pad(PadToHost::SettingChanged(SettingChanged {
            setting_id: SettingId::Brightness,
            value: 255,
        })),
        100,
    );
    let v_bright = ctrl.build_pad_view(100);
    assert_eq!(v_bright.device_config.brightness, MAX_BRIGHTNESS_CAP);

    // PadHello with new boot_nonce forces full snapshot
    let hello_acts = ctrl.handle(
        Event::Pad(PadToHost::PadHello(PadHello {
            proto_ver: 1,
            fw_semver: [0, 1, 0],
            key_count: 9,
            edge_led_count: 6,
            caps: PadCapabilities::ALL,
            max_brightness_cap: MAX_BRIGHTNESS_CAP,
            curr_brightness: 112,
            pulses_per_detent: 2,
            uptime_ms: 100,
            boot_nonce: 0xBEEF,
        })),
        200,
    );
    assert_eq!(hello_acts, vec![Action::ForceFullPadSnapshot]);
    let snap2 = differ.build_snapshot(&ctrl.build_pad_view(200));
    assert!(snap2
        .first()
        .unwrap()
        .flags
        .contains(FrameFlags::SNAPSHOT_BEGIN));
    assert!(snap2
        .last()
        .unwrap()
        .flags
        .contains(FrameFlags::SNAPSHOT_END));
    assert_eq!(differ.snapshot_epoch(), 2);
}

#[test]
fn obs_url_parser_and_inspect_report_yaml_formatting() {
    let ep = parse_obs_ws_url("ws://127.0.0.1:4455").unwrap();
    assert_eq!(ep.host, "127.0.0.1");
    assert_eq!(ep.port, 4455);
    assert!(!ep.tls);

    let ep_default = parse_obs_ws_url("ws://localhost").unwrap();
    assert_eq!(ep_default.port, 4455);
    assert!(parse_obs_ws_url("http://127.0.0.1:4455").is_err());

    let report = InspectReport {
        url: "ws://127.0.0.1:4455".to_string(),
        obs_version: "30.2.3".to_string(),
        ws_version: "5.5.2".to_string(),
        current_collection: "Main".to_string(),
        collections: vec!["Main".to_string(), "Podcast".to_string()],
        scenes: vec!["Камера".to_string(), "IDE".to_string()],
        audio_inputs: vec![AudioInputState {
            name: "Mic/Aux".to_string(),
            volume_db: -6.0,
            muted: false,
            peak_pct: 0,
        }],
    };
    let yaml = report.format_yaml_snippet();
    assert!(yaml.contains("Камера"));
    assert!(yaml.contains("Mic/Aux"));
    assert!(yaml.contains("Podcast"));
}

#[test]
fn scene_slot_flags_reflect_program_and_preview_accurately() {
    let ctrl = connected_controller(Config::default());
    let view = ctrl.build_pad_view(0);
    assert!(view.scene_slots[0]
        .slot_flags
        .contains(SceneSlotFlags::IS_PROGRAM));
    assert!(view.scene_slots[1]
        .slot_flags
        .contains(SceneSlotFlags::IS_PREVIEW));
    assert_eq!(view.key_leds.rgb[0], Rgb::new(0x00, 0xE5, 0xFF));
    assert_eq!(view.key_leds.rgb[1], Rgb::new(0xFF, 0x9E, 0x00));
}

#[test]
fn live_and_recording_uses_split_edge_bar_and_menu_edits_brightness() {
    let mut ctrl = connected_controller(Config::default());
    ctrl.handle(
        Event::Obs(ObsEvent::StreamStateChanged {
            active: true,
            reconnecting: false,
        }),
        100,
    );
    ctrl.handle(
        Event::Obs(ObsEvent::RecordStateChanged {
            active: true,
            paused: false,
        }),
        100,
    );
    let view = ctrl.build_pad_view(100);
    assert_eq!(view.top_bar.obs_state, ObsState::LiveAndRecording);
    assert_eq!(view.edge_leds.mode, EdgeLedMode::Split);
    assert_eq!(view.edge_leds.per_led[0], Rgb::new(0xFF, 0x18, 0x18));
    assert_eq!(view.edge_leds.per_led[2], Rgb::new(0xFF, 0x18, 0x18));
    assert_eq!(view.edge_leds.per_led[3], Rgb::new(0xFF, 0x95, 0x00));
    assert_eq!(view.edge_leds.per_led[5], Rgb::new(0xFF, 0x95, 0x00));

    // Open Menu, navigate to index 5 (LED Brightness), press knob to edit, turn CW +10 -> clamped at 160
    ctrl.handle(key_ev(9, true), 200);
    ctrl.handle(key_ev(8, true), 210);
    ctrl.handle(key_ev(8, false), 220);
    ctrl.handle(key_ev(9, false), 230);
    ctrl.handle(enc_delta(5), 240);
    ctrl.handle(enc_btn(true), 250);
    ctrl.handle(enc_btn(false), 260);
    ctrl.handle(enc_delta(10), 270);
    assert_eq!(
        ctrl.build_pad_view(270).device_config.brightness,
        MAX_BRIGHTNESS_CAP
    );
}

#[test]
fn audio_whitelist_and_exclude_names_filter_properly() {
    let yaml = r#"
schema_version: 1
audio:
  mode: "whitelist"
  inputs:
    - { name: "Desktop Audio", alias: "Desk" }
    - { name: "Music", alias: "Муз" }
  exclude_names:
    - "Music"
"#;
    let cfg = Config::from_yaml_str_with_env(yaml, |_| None).unwrap();
    let ctrl = connected_controller(cfg);
    assert_eq!(ctrl.active_audio_name(), Some("Desktop Audio"));
    let view = ctrl.build_pad_view(0);
    assert_eq!(view.audio.input_count, 1);
    assert_eq!(view.audio.name.as_str(), "Desk");
}

#[tokio::test]
async fn config_watcher_handles_atomic_save_and_invalid_reload() {
    use greycode_obsd::config::{spawn_config_watcher, ConfigWatchEvent};
    use tokio::sync::mpsc;
    use tokio::time::{timeout, Duration};

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.yaml");
    std::fs::write(&cfg_path, "schema_version: 1\nleds:\n  brightness: 100\n").unwrap();

    let (tx, mut rx) = mpsc::channel(8);
    let _watcher = spawn_config_watcher(cfg_path.clone(), tx).expect("watcher must start");

    // Simulate atomic editor save-and-rename (vim/neovim style)
    let tmp_path = dir.path().join(".config.yaml.swp");
    std::fs::write(&tmp_path, "schema_version: 1\nleds:\n  brightness: 80\n").unwrap();
    std::fs::rename(&tmp_path, &cfg_path).unwrap();

    let ev = timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("watcher timed out on atomic rename")
        .expect("channel closed");
    match ev {
        ConfigWatchEvent::Reloaded(cfg) => assert_eq!(cfg.leds.brightness, 80),
        ConfigWatchEvent::Error { detail, .. } => panic!("unexpected reload error: {detail}"),
    }

    // Write broken YAML -> emits ConfigWatchEvent::Error with ! YAML ERR toast
    std::fs::write(&cfg_path, "schema_version: 1\nobs:\n  url: [broken\n").unwrap();
    let ev2 = timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("watcher timed out on broken YAML")
        .expect("channel closed");
    match ev2 {
        ConfigWatchEvent::Error { toast, .. } => assert!(toast.starts_with("! YAML ERR:")),
        ConfigWatchEvent::Reloaded(_) => panic!("broken YAML must be rejected"),
    }
}
