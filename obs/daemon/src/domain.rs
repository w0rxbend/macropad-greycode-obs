use std::collections::HashMap;
use std::sync::Arc;

use greycode_obs_protocol::{
    PadToHost, SetAudioState, SetConfirmOverlay, SetDeviceConfig, SetEdgeLeds, SetKeyLeds,
    SetMenuHeader, SetMenuItem, SetSceneSlot, SetToast, SetTopBar, KEY_COUNT,
    VOLUME_NEG_INF_DB_X10,
};

use crate::config::Config;

/// Current OBS WebSocket connection lifecycle state.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ObsConnectionState {
    #[default]
    Disconnected,
    Connecting,
    AuthFailed,
    Connected,
}

/// Discovered OBS audio input state.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioInputState {
    pub name: String,
    pub volume_db: f32,
    pub muted: bool,
    pub peak_pct: u8,
}

/// Full OBS state snapshot delivered on initial connection or scene-collection reload.
#[derive(Clone, Debug, Default)]
pub struct ObsSnapshot {
    pub scene_collection: String,
    /// OBS scenes ordered top-to-bottom (reversed from OBS `GetSceneList` bottom-to-top).
    pub scenes: Vec<String>,
    pub program_scene: Option<String>,
    pub preview_scene: Option<String>,
    pub studio_mode: bool,
    pub streaming: bool,
    pub stream_reconnecting: bool,
    pub stream_secs: u32,
    pub recording: bool,
    pub record_paused: bool,
    pub record_secs: u32,
    pub replay_buffer_available: bool,
    pub replay_buffer_active: bool,
    pub virtual_cam_active: bool,
    pub audio_inputs: Vec<AudioInputState>,
    /// Cached visibility for configured `toggle_source` `(scene, source)` pairs.
    pub source_visibility: HashMap<(String, String), bool>,
}

/// 1 Hz stats sample from OBS `GetStats` + `GetStreamStatus` / `GetRecordStatus`.
#[derive(Clone, Debug, Default)]
pub struct ObsStatsSample {
    pub active_fps: f64,
    pub cpu_pct: f64,
    pub render_skipped_frames: u32,
    pub render_total_frames: u32,
    pub output_skipped_frames: u32,
    pub output_total_frames: u32,
    pub stream_skipped_frames: Option<u32>,
    pub stream_total_frames: Option<u32>,
    pub stream_secs: Option<u32>,
    pub record_secs: Option<u32>,
}

/// Events produced by the OBS WebSocket actor.
#[derive(Clone, Debug)]
pub enum ObsEvent {
    ConnectionState(ObsConnectionState),
    Bootstrap(ObsSnapshot),
    SceneCollectionChanged(String),
    SceneListChanged(Vec<String>),
    ProgramSceneChanged(String),
    PreviewSceneChanged(Option<String>),
    StudioModeChanged(bool),
    StreamStateChanged {
        active: bool,
        reconnecting: bool,
    },
    RecordStateChanged {
        active: bool,
        paused: bool,
    },
    ReplayBufferStateChanged {
        active: bool,
    },
    VirtualCamStateChanged {
        active: bool,
    },
    SourceVisibilityChanged {
        scene: String,
        source: String,
        enabled: bool,
    },
    AudioInputsUpdated(Vec<AudioInputState>),
    InputVolumeChanged {
        name: String,
        db: f32,
    },
    InputMuteChanged {
        name: String,
        muted: bool,
    },
    InputPeakChanged {
        name: String,
        peak_pct: u8,
    },
    Stats(ObsStatsSample),
    Toast(SetToast),
}

/// All events fed into the pure [`crate::controller::Controller`].
#[derive(Clone, Debug)]
pub enum Event {
    Tick,
    ConfigReloaded(Arc<Config>),
    ConfigReloadFailed(String),
    PadConnected,
    PadDisconnected,
    Pad(PadToHost),
    Obs(ObsEvent),
}

/// Commands issued by the pure controller toward the OBS WebSocket actor.
#[derive(Clone, Debug, PartialEq)]
pub enum ObsCommand {
    SetProgramScene(String),
    SetPreviewScene(String),
    TriggerStudioTransition { transition: Option<String> },
    ToggleStream,
    ToggleRecord,
    ToggleRecordPause,
    SaveReplayBuffer,
    ToggleReplayBuffer,
    SetStudioMode(bool),
    ToggleVirtualCam,
    ToggleSource { scene: String, source: String },
    SetInputVolumeDb { input: String, db: f32 },
    ToggleInputMute { input: String },
    RefreshSnapshot,
}

/// Side-effect actions returned by [`crate::controller::Controller::handle`].
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Obs(ObsCommand),
    PadToast(SetToast),
    PadEnterBootloader,
    ForceFullPadSnapshot,
}

/// Complete declarative view of pad OLED + LED + hardware configuration state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PadView {
    pub device_config: SetDeviceConfig,
    pub top_bar: SetTopBar,
    pub scene_slots: [SetSceneSlot; KEY_COUNT],
    pub audio: SetAudioState,
    pub key_leds: SetKeyLeds,
    pub edge_leds: SetEdgeLeds,
    pub menu_header: SetMenuHeader,
    pub menu_items: Vec<SetMenuItem>,
    pub confirm_overlay: SetConfirmOverlay,
}

// ============================================================================
// Pure audio perceptual math helpers
// ============================================================================

/// Map OBS dB volume (`[-inf, 0.0]`) onto the 0..=100 OLED vertical gauge
/// using OBS Studio's perceptual cubic fader curve.
pub fn db_to_obs_meter_pct(db: f32) -> u8 {
    if !db.is_finite() || db <= -100.0 {
        return 0;
    }
    let mul = 10.0_f32.powf(db / 20.0);
    let pct = (mul.cbrt() * 100.0).round();
    pct.clamp(0.0, 100.0) as u8
}

/// Map an OBS `InputVolumeMeters` linear peak multiplier (`0.0..=1.0+`) onto
/// `0..=100` using the same perceptual cubic curve as the volume gauge.
pub fn mul_to_peak_pct(mul: f32) -> u8 {
    if !mul.is_finite() || mul <= 0.0 {
        return 0;
    }
    let pct = (mul.cbrt() * 100.0).round();
    pct.clamp(0.0, 100.0) as u8
}

/// Encode floating-point dB to wire `volume_db_x10: i16` (`-1000` sentinel for `-inf`).
pub fn db_to_wire_x10(db: f32) -> i16 {
    if !db.is_finite() || db <= -100.0 {
        VOLUME_NEG_INF_DB_X10
    } else {
        (db * 10.0).round().clamp(-999.0, 200.0) as i16
    }
}

/// Step volume in dB by signed encoder detents.
///
/// - Fast spin (`fast == true`) doubles `step_db`.
/// - Values `<= min_db` snap to `-inf`.
/// - Turning clockwise from `-inf` lifts cleanly above `min_db` (`min_db + step * detents`).
/// - Upper bound clamped to `max_db`.
pub fn step_volume_db(
    current_db: f32,
    detents: i8,
    step_db: f32,
    min_db: f32,
    max_db: f32,
    fast: bool,
) -> f32 {
    if detents == 0 {
        return current_db;
    }
    let step = if fast { step_db * 2.0 } else { step_db };
    let delta = f32::from(detents) * step;

    let base = if !current_db.is_finite() || current_db <= min_db {
        if detents < 0 {
            return f32::NEG_INFINITY;
        }
        min_db
    } else {
        current_db
    };

    let next = base + delta;
    if next <= min_db {
        f32::NEG_INFINITY
    } else {
        let clamped = next.min(max_db);
        // Round to 0.1 dB to avoid floating-point drift over long sessions.
        (clamped * 10.0).round() / 10.0
    }
}
