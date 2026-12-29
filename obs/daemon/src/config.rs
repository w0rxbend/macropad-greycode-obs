use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use greycode_obs_protocol::{
    clamp_brightness, EdgeLedMode, Rgb, DEFAULT_OLED_IDLE_DIM_S, DEFAULT_OLED_IDLE_SLEEP_S,
    DEFAULT_PULSES_PER_DETENT, KEY_COUNT, MAX_BRIGHTNESS_CAP, USB_PID, USB_VID,
};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

/// Environment variable overriding the default config file path.
pub const CONFIG_PATH_ENV: &str = "GREYCODE_OBS_CONFIG";

/// Configuration load, environment expansion, or schema validation error.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("missing required environment variable `${{{var}}}`")]
    MissingEnvVar { var: String },
    #[error("unterminated environment variable interpolation `${{...}}`")]
    UnterminatedEnvVar,
    #[error("YAML parse error{location}: {message}")]
    Yaml {
        line: Option<usize>,
        location: String,
        message: String,
    },
    #[error("invalid configuration: {0}")]
    Validation(String),
}

impl ConfigError {
    /// Compact error banner suitable for the 128x64 OLED toast (`! YAML ERR: ...`).
    pub fn to_oled_toast(&self) -> String {
        match self {
            Self::Yaml {
                line: Some(line), ..
            } => format!("! YAML ERR: L{line}"),
            Self::Yaml { line: None, .. } => "! YAML ERR: SYNTAX".to_string(),
            Self::MissingEnvVar { var } => format!("! ENV ERR: {var}"),
            Self::UnterminatedEnvVar => "! ENV ERR: SYNTAX".to_string(),
            Self::Validation(msg) => format!("! CFG ERR: {msg}"),
            Self::Io { .. } => "! CFG ERR: IO".to_string(),
        }
    }
}

/// Wrapper around sensitive strings (e.g., OBS WebSocket password) that redacts
/// its value in `Debug` and `Display` output.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_option(&self) -> Option<&str> {
        if self.0.is_empty() {
            None
        } else {
            Some(&self.0)
        }
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"[REDACTED]\"")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt = Option::<String>::deserialize(deserializer)?;
        Ok(Self(opt.unwrap_or_default()))
    }
}

impl Serialize for SecretString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str("[REDACTED]")
    }
}

/// `#RRGGBB` hex color wrapper validated during YAML deserialization.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct HexColor(pub Rgb);

impl HexColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self(Rgb::new(r, g, b))
    }

    pub const fn rgb(self) -> Rgb {
        self.0
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        let hex = s
            .strip_prefix('#')
            .ok_or_else(|| format!("expected `#RRGGBB` color, got `{raw}`"))?;
        if hex.len() != 6 || !hex.is_ascii() {
            return Err(format!("expected 6 hex digits in `#RRGGBB`, got `{raw}`"));
        }
        let r = u8::from_str_radix(&hex[0..2], 16)
            .map_err(|_| format!("invalid red hex channel in `{raw}`"))?;
        let g = u8::from_str_radix(&hex[2..4], 16)
            .map_err(|_| format!("invalid green hex channel in `{raw}`"))?;
        let b = u8::from_str_radix(&hex[4..6], 16)
            .map_err(|_| format!("invalid blue hex channel in `{raw}`"))?;
        Ok(Self(Rgb::new(r, g, b)))
    }
}

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

impl Serialize for HexColor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let s = format!("#{:02X}{:02X}{:02X}", self.0.r, self.0.g, self.0.b);
        serializer.serialize_str(&s)
    }
}

/// Top-level `greycode-obsd` YAML configuration.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub obs: ObsConfig,
    #[serde(default)]
    pub hardware: HardwareConfig,
    #[serde(default)]
    pub studio_mode: StudioModeConfig,
    #[serde(rename = "fn", default)]
    pub fn_config: FnConfig,
    #[serde(default)]
    pub controls: ControlsConfig,
    #[serde(default)]
    pub collections: BTreeMap<String, CollectionOverride>,
    #[serde(default)]
    pub audio: AudioConfig,
    #[serde(default)]
    pub leds: LedsConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            obs: ObsConfig::default(),
            hardware: HardwareConfig::default(),
            studio_mode: StudioModeConfig::default(),
            fn_config: FnConfig::default(),
            controls: ControlsConfig::default(),
            collections: BTreeMap::new(),
            audio: AudioConfig::default(),
            leds: LedsConfig::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObsConfig {
    #[serde(default = "default_obs_url")]
    pub url: String,
    #[serde(default)]
    pub password: SecretString,
    #[serde(default = "default_reconnect_initial_ms")]
    pub reconnect_initial_ms: u64,
    #[serde(default = "default_reconnect_max_ms")]
    pub reconnect_max_ms: u64,
    #[serde(default = "default_stats_poll_ms")]
    pub stats_poll_ms: u64,
    #[serde(default = "default_dropped_frames_warn_pct")]
    pub dropped_frames_warn_pct: f32,
    #[serde(default = "default_dropped_frames_alert_delta")]
    pub dropped_frames_alert_delta: u32,
}

impl Default for ObsConfig {
    fn default() -> Self {
        Self {
            url: default_obs_url(),
            password: SecretString::default(),
            reconnect_initial_ms: default_reconnect_initial_ms(),
            reconnect_max_ms: default_reconnect_max_ms(),
            stats_poll_ms: default_stats_poll_ms(),
            dropped_frames_warn_pct: default_dropped_frames_warn_pct(),
            dropped_frames_alert_delta: default_dropped_frames_alert_delta(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HardwareConfig {
    #[serde(default = "default_usb_vid")]
    pub usb_vid: u16,
    #[serde(default = "default_usb_pid")]
    pub usb_pid: u16,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default = "default_pulses_per_detent")]
    pub pulses_per_detent: u8,
    #[serde(default)]
    pub encoder_invert: bool,
    #[serde(default = "default_oled_contrast")]
    pub oled_contrast: u8,
    #[serde(default)]
    pub oled_flip_180: bool,
    #[serde(default = "default_oled_idle_dim_secs")]
    pub oled_idle_dim_secs: u16,
    #[serde(default = "default_oled_idle_sleep_secs")]
    pub oled_idle_sleep_secs: u16,
}

impl Default for HardwareConfig {
    fn default() -> Self {
        Self {
            usb_vid: default_usb_vid(),
            usb_pid: default_usb_pid(),
            serial: None,
            pulses_per_detent: default_pulses_per_detent(),
            encoder_invert: false,
            oled_contrast: default_oled_contrast(),
            oled_flip_180: false,
            oled_idle_dim_secs: default_oled_idle_dim_secs(),
            oled_idle_sleep_secs: default_oled_idle_sleep_secs(),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioModeBehavior {
    #[default]
    PreviewThenCut,
    DirectProgram,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudioModeConfig {
    #[serde(default)]
    pub behavior: StudioModeBehavior,
    #[serde(default)]
    pub cut_transition: Option<String>,
    #[serde(default = "default_true")]
    pub auto_assign_scenes: bool,
}

impl Default for StudioModeConfig {
    fn default() -> Self {
        Self {
            behavior: StudioModeBehavior::PreviewThenCut,
            cut_transition: None,
            auto_assign_scenes: true,
        }
    }
}

/// Q1 dual-role FN key operating mode.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FnMode {
    #[default]
    TapHold,
    HoldOnly,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FnConfig {
    #[serde(default = "default_fn_key")]
    pub key: u8,
    #[serde(default)]
    pub mode: FnMode,
    #[serde(default = "default_fn_hold_threshold_ms")]
    pub hold_threshold_ms: u64,
    #[serde(default = "default_fn_double_tap_lock_ms")]
    pub double_tap_lock_ms: u64,
    #[serde(default)]
    pub tap_action: KeyAction,
}

impl Default for FnConfig {
    fn default() -> Self {
        Self {
            key: default_fn_key(),
            mode: FnMode::TapHold,
            hold_threshold_ms: default_fn_hold_threshold_ms(),
            double_tap_lock_ms: default_fn_double_tap_lock_ms(),
            tap_action: KeyAction::None,
        }
    }
}

/// Strictly OBS-only action catalogue (Q4 — zero shell execution).
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeyAction {
    #[default]
    None,
    Scene {
        scene: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        color: Option<HexColor>,
    },
    SceneSlot {
        index: u8,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        color: Option<HexColor>,
    },
    ToggleStream {
        #[serde(default = "default_stream_confirm_ms")]
        confirm_hold_ms: u64,
    },
    ToggleRecord {
        #[serde(default = "default_record_confirm_ms")]
        confirm_hold_ms: u64,
    },
    PauseRecord,
    SaveReplayBuffer,
    ToggleReplayBuffer,
    ToggleMute {
        #[serde(default)]
        input: Option<String>,
    },
    ToggleSource {
        scene: String,
        source: String,
        #[serde(default)]
        label: Option<String>,
    },
    ToggleStudioMode,
    StudioCut,
    ToggleVirtualCam,
    OpenMenu,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyBinding {
    #[serde(default)]
    pub tap: Option<KeyAction>,
    #[serde(rename = "fn", default)]
    pub fn_action: Option<KeyAction>,
}

/// Q3 per-OBS-Scene-Collection key overrides.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionOverride {
    #[serde(default)]
    pub keys: BTreeMap<u8, KeyBinding>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlsConfig {
    #[serde(default = "default_key_bindings")]
    pub keys: BTreeMap<u8, KeyBinding>,
    #[serde(default)]
    pub knob: KnobConfig,
}

impl Default for ControlsConfig {
    fn default() -> Self {
        Self {
            keys: default_key_bindings(),
            knob: KnobConfig::default(),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnobPushAction {
    None,
    #[default]
    ToggleMute,
    NextAudioInput,
    PrevAudioInput,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnobFnTurn {
    #[default]
    CycleAudioInput,
    Volume,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnobFnPush {
    #[default]
    ToggleMute,
    NextAudioInput,
    None,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnobPushHoldConfig {
    #[serde(default = "default_knob_push_hold_ms")]
    pub hold_ms: u64,
    #[serde(default = "default_knob_push_hold_action")]
    pub action: KnobPushAction,
}

impl Default for KnobPushHoldConfig {
    fn default() -> Self {
        Self {
            hold_ms: default_knob_push_hold_ms(),
            action: default_knob_push_hold_action(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnobConfig {
    #[serde(default = "default_step_db")]
    pub step_db: f32,
    #[serde(default = "default_min_db")]
    pub min_db: f32,
    #[serde(default = "default_max_db")]
    pub max_db: f32,
    #[serde(default)]
    pub push_tap: KnobPushAction,
    #[serde(default)]
    pub push_hold: KnobPushHoldConfig,
    #[serde(default)]
    pub fn_turn: KnobFnTurn,
    #[serde(default)]
    pub fn_push: KnobFnPush,
}

impl Default for KnobConfig {
    fn default() -> Self {
        Self {
            step_db: default_step_db(),
            min_db: default_min_db(),
            max_db: default_max_db(),
            push_tap: KnobPushAction::ToggleMute,
            push_hold: KnobPushHoldConfig::default(),
            fn_turn: KnobFnTurn::CycleAudioInput,
            fn_push: KnobFnPush::ToggleMute,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioMode {
    #[default]
    AutoDiscover,
    Whitelist,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioInputAlias {
    pub name: String,
    #[serde(default)]
    pub alias: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioConfig {
    #[serde(default)]
    pub mode: AudioMode,
    #[serde(default)]
    pub inputs: Vec<AudioInputAlias>,
    #[serde(default)]
    pub exclude_names: Vec<String>,
    #[serde(default)]
    pub default_input: Option<String>,
    #[serde(default = "default_true")]
    pub peak_meter: bool,
    #[serde(default = "default_peak_meter_hz")]
    pub peak_meter_hz: u8,
    #[serde(default = "default_audio_osd_ms")]
    pub osd_ms: u64,
    #[serde(default = "default_switcher_osd_ms")]
    pub switcher_osd_ms: u64,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            mode: AudioMode::AutoDiscover,
            inputs: Vec::new(),
            exclude_names: Vec::new(),
            default_input: None,
            peak_meter: true,
            peak_meter_hz: default_peak_meter_hz(),
            osd_ms: default_audio_osd_ms(),
            switcher_osd_ms: default_switcher_osd_ms(),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgePattern {
    #[default]
    Solid,
    Breathe,
    Split,
    SplitBreathe,
    Flash,
    Pulse,
}

impl EdgePattern {
    pub const fn to_wire(self) -> EdgeLedMode {
        match self {
            Self::Solid => EdgeLedMode::Solid,
            Self::Breathe => EdgeLedMode::Breathe,
            Self::Split => EdgeLedMode::Split,
            Self::SplitBreathe => EdgeLedMode::SplitBreathe,
            Self::Flash => EdgeLedMode::FlashAlert,
            Self::Pulse => EdgeLedMode::SlowPulse,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeStateStyle {
    #[serde(default)]
    pub color: Option<HexColor>,
    #[serde(default)]
    pub colors: Option<[HexColor; 2]>,
    #[serde(default)]
    pub pattern: EdgePattern,
    #[serde(default)]
    pub speed_ms: u16,
}

impl EdgeStateStyle {
    pub fn primary_rgb(&self) -> Rgb {
        if let Some(c) = self.color {
            c.rgb()
        } else if let Some(pair) = self.colors {
            pair[0].rgb()
        } else {
            Rgb::BLACK
        }
    }

    pub fn secondary_rgb(&self) -> Rgb {
        if let Some(pair) = self.colors {
            pair[1].rgb()
        } else {
            self.primary_rgb()
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeLedsConfig {
    #[serde(default = "default_edge_live")]
    pub live: EdgeStateStyle,
    #[serde(default = "default_edge_recording")]
    pub recording: EdgeStateStyle,
    #[serde(default = "default_edge_live_and_recording")]
    pub live_and_recording: EdgeStateStyle,
    #[serde(default = "default_edge_idle")]
    pub idle: EdgeStateStyle,
    #[serde(default = "default_edge_dropped")]
    pub dropped_frames: EdgeStateStyle,
    #[serde(default = "default_edge_offline")]
    pub offline: EdgeStateStyle,
}

impl Default for EdgeLedsConfig {
    fn default() -> Self {
        Self {
            live: default_edge_live(),
            recording: default_edge_recording(),
            live_and_recording: default_edge_live_and_recording(),
            idle: default_edge_idle(),
            dropped_frames: default_edge_dropped(),
            offline: default_edge_offline(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyLedsPalette {
    #[serde(default = "default_key_active_scene")]
    pub active_scene: HexColor,
    #[serde(default = "default_key_preview_scene")]
    pub preview_scene: HexColor,
    #[serde(default = "default_key_mapped_inactive")]
    pub mapped_inactive: HexColor,
    #[serde(default = "default_key_action_inactive")]
    pub action_inactive: HexColor,
    #[serde(default = "default_key_action_active")]
    pub action_active: HexColor,
    #[serde(default = "default_key_fn_held")]
    pub fn_held: HexColor,
    #[serde(default = "default_key_confirm_fill")]
    pub confirm_fill: HexColor,
    #[serde(default = "default_key_unmapped")]
    pub unmapped: HexColor,
}

impl Default for KeyLedsPalette {
    fn default() -> Self {
        Self {
            active_scene: default_key_active_scene(),
            preview_scene: default_key_preview_scene(),
            mapped_inactive: default_key_mapped_inactive(),
            action_inactive: default_key_action_inactive(),
            action_active: default_key_action_active(),
            fn_held: default_key_fn_held(),
            confirm_fill: default_key_confirm_fill(),
            unmapped: default_key_unmapped(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedsConfig {
    #[serde(default = "default_max_brightness")]
    pub max_brightness: u8,
    #[serde(default = "default_brightness")]
    pub brightness: u8,
    #[serde(default)]
    pub edge: EdgeLedsConfig,
    #[serde(default)]
    pub keys: KeyLedsPalette,
}

impl Default for LedsConfig {
    fn default() -> Self {
        Self {
            max_brightness: default_max_brightness(),
            brightness: default_brightness(),
            edge: EdgeLedsConfig::default(),
            keys: KeyLedsPalette::default(),
        }
    }
}

impl Config {
    /// Load, expand `${ENV}` placeholders, parse YAML, and validate.
    pub fn load_from_path(path: &Path) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_yaml_str(&raw)
    }

    /// Expand `${ENV}` placeholders, parse YAML, and validate.
    pub fn from_yaml_str(raw: &str) -> Result<Self, ConfigError> {
        Self::from_yaml_str_with_env(raw, |k| env::var(k).ok())
    }

    /// Expand `${ENV}` placeholders inside YAML string values using a custom lookup
    /// function, parse YAML, and validate.
    ///
    /// Parsing to [`serde_yaml_ng::Value`] before expanding string leaves ensures:
    /// - `# ${VAR}` inside YAML comments is ignored,
    /// - passwords containing YAML metacharacters (`:`, `#`, quotes) cannot inject YAML,
    /// - YAML syntax errors report exact original file line/column numbers.
    pub fn from_yaml_str_with_env<F>(raw: &str, lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut value: serde_yaml_ng::Value = serde_yaml_ng::from_str(raw).map_err(|err| {
            let line = err.location().map(|loc| loc.line());
            let location = match err.location() {
                Some(loc) => format!(" at line {}, column {}", loc.line(), loc.column()),
                None => String::new(),
            };
            ConfigError::Yaml {
                line,
                location,
                message: err.to_string(),
            }
        })?;
        expand_yaml_value(&mut value, &lookup)?;
        let cfg: Config = serde_yaml_ng::from_value(value).map_err(|err| {
            let line = err.location().map(|loc| loc.line());
            let location = match err.location() {
                Some(loc) => format!(" at line {}, column {}", loc.line(), loc.column()),
                None => String::new(),
            };
            ConfigError::Yaml {
                line,
                location,
                message: err.to_string(),
            }
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Enforce all safety, range, and semantic invariants.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.schema_version != 1 {
            return Err(ConfigError::Validation(format!(
                "unsupported schema_version {} (expected 1)",
                self.schema_version
            )));
        }

        // Validate OBS URL
        let parsed_url = url::Url::parse(&self.obs.url).map_err(|e| {
            ConfigError::Validation(format!("invalid obs.url `{}`: {e}", self.obs.url))
        })?;
        if !matches!(parsed_url.scheme(), "ws" | "wss") {
            return Err(ConfigError::Validation(format!(
                "obs.url must use ws:// or wss:// scheme, got `{}`",
                parsed_url.scheme()
            )));
        }
        if self.obs.reconnect_initial_ms == 0 {
            return Err(ConfigError::Validation(
                "obs.reconnect_initial_ms must be > 0".into(),
            ));
        }
        if self.obs.reconnect_max_ms < self.obs.reconnect_initial_ms {
            return Err(ConfigError::Validation(
                "obs.reconnect_max_ms must be >= obs.reconnect_initial_ms".into(),
            ));
        }
        if self.obs.stats_poll_ms < 200 {
            return Err(ConfigError::Validation(
                "obs.stats_poll_ms must be >= 200 ms".into(),
            ));
        }

        // Hardware invariants
        if !(1..=8).contains(&self.hardware.pulses_per_detent) {
            return Err(ConfigError::Validation(format!(
                "hardware.pulses_per_detent must be in 1..=8, got {}",
                self.hardware.pulses_per_detent
            )));
        }
        if self.hardware.oled_idle_dim_secs > 0
            && self.hardware.oled_idle_sleep_secs > 0
            && self.hardware.oled_idle_sleep_secs < self.hardware.oled_idle_dim_secs
        {
            return Err(ConfigError::Validation(
                "hardware.oled_idle_sleep_secs must be >= oled_idle_dim_secs (or 0 to disable)"
                    .into(),
            ));
        }

        // FN invariants
        if !(1..=(KEY_COUNT as u8)).contains(&self.fn_config.key) {
            return Err(ConfigError::Validation(format!(
                "fn.key must be in 1..={KEY_COUNT}, got {}",
                self.fn_config.key
            )));
        }
        validate_action("fn.tap_action", &self.fn_config.tap_action)?;

        // Keys invariants
        validate_key_map("controls.keys", &self.controls.keys)?;
        for (coll_name, coll) in &self.collections {
            if coll_name.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "collections key cannot be empty".into(),
                ));
            }
            validate_key_map(&format!("collections.{coll_name}.keys"), &coll.keys)?;
        }

        // Knob invariants
        let k = &self.controls.knob;
        if !(k.step_db > 0.0 && k.step_db <= 24.0 && k.step_db.is_finite()) {
            return Err(ConfigError::Validation(format!(
                "controls.knob.step_db must be in (0.0, 24.0], got {}",
                k.step_db
            )));
        }
        if !(k.min_db.is_finite() && k.max_db.is_finite() && k.min_db < k.max_db) {
            return Err(ConfigError::Validation(format!(
                "controls.knob.min_db ({}) must be < max_db ({})",
                k.min_db, k.max_db
            )));
        }

        // Audio invariants
        if !(1..=30).contains(&self.audio.peak_meter_hz) {
            return Err(ConfigError::Validation(format!(
                "audio.peak_meter_hz must be in 1..=30, got {}",
                self.audio.peak_meter_hz
            )));
        }

        // LED power safety ceiling (500 mA PTC protection)
        if self.leds.max_brightness > MAX_BRIGHTNESS_CAP {
            return Err(ConfigError::Validation(format!(
                "leds.max_brightness ({}) exceeds hardware safety ceiling ({MAX_BRIGHTNESS_CAP})",
                self.leds.max_brightness
            )));
        }
        if self.leds.brightness > self.leds.max_brightness {
            return Err(ConfigError::Validation(format!(
                "leds.brightness ({}) exceeds leds.max_brightness ({})",
                self.leds.brightness, self.leds.max_brightness
            )));
        }

        validate_edge_style("leds.edge.live", &self.leds.edge.live)?;
        validate_edge_style("leds.edge.recording", &self.leds.edge.recording)?;
        validate_edge_style(
            "leds.edge.live_and_recording",
            &self.leds.edge.live_and_recording,
        )?;
        validate_edge_style("leds.edge.idle", &self.leds.edge.idle)?;
        validate_edge_style("leds.edge.dropped_frames", &self.leds.edge.dropped_frames)?;
        validate_edge_style("leds.edge.offline", &self.leds.edge.offline)?;

        Ok(())
    }

    /// Effective brightness clamped to both `leds.max_brightness` and `MAX_BRIGHTNESS_CAP`.
    pub fn effective_brightness(&self) -> u8 {
        clamp_brightness(self.leds.brightness.min(self.leds.max_brightness))
    }

    /// Effective max brightness clamped to `MAX_BRIGHTNESS_CAP`.
    pub fn effective_max_brightness(&self) -> u8 {
        clamp_brightness(self.leds.max_brightness)
    }

    /// Resolve effective binding for physical key `1..=9` under an optional active OBS scene collection.
    pub fn effective_key_binding(&self, collection: Option<&str>, key_num: u8) -> KeyBinding {
        let base = self.controls.keys.get(&key_num);
        let override_binding = collection
            .and_then(|name| self.collections.get(name))
            .and_then(|c| c.keys.get(&key_num));

        let tap = override_binding
            .and_then(|o| o.tap.clone())
            .or_else(|| base.and_then(|b| b.tap.clone()));
        let fn_action = override_binding
            .and_then(|o| o.fn_action.clone())
            .or_else(|| base.and_then(|b| b.fn_action.clone()));

        KeyBinding { tap, fn_action }
    }

    /// Look up configured display alias for an OBS audio input name, or synthesize a short label.
    pub fn audio_alias<'a>(&'a self, obs_name: &'a str) -> &'a str {
        self.audio
            .inputs
            .iter()
            .find(|a| a.name == obs_name)
            .and_then(|a| a.alias.as_deref())
            .unwrap_or(obs_name)
    }
}

fn validate_key_map(prefix: &str, keys: &BTreeMap<u8, KeyBinding>) -> Result<(), ConfigError> {
    for (&key_num, binding) in keys {
        if !(1..=(KEY_COUNT as u8)).contains(&key_num) {
            return Err(ConfigError::Validation(format!(
                "{prefix}: key index {key_num} out of range 1..={KEY_COUNT}"
            )));
        }
        if let Some(ref tap) = binding.tap {
            validate_action(&format!("{prefix}.{key_num}.tap"), tap)?;
        }
        if let Some(ref fn_act) = binding.fn_action {
            validate_action(&format!("{prefix}.{key_num}.fn"), fn_act)?;
        }
    }
    Ok(())
}

fn validate_action(ctx: &str, action: &KeyAction) -> Result<(), ConfigError> {
    match action {
        KeyAction::Scene { scene, .. } => {
            if scene.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "{ctx}: scene name cannot be empty"
                )));
            }
        }
        KeyAction::SceneSlot { index, .. } => {
            if !(1..=8).contains(index) {
                return Err(ConfigError::Validation(format!(
                    "{ctx}: scene_slot index must be in 1..=8, got {index}"
                )));
            }
        }
        KeyAction::ToggleSource { scene, source, .. } => {
            if scene.trim().is_empty() || source.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "{ctx}: toggle_source requires non-empty scene and source"
                )));
            }
        }
        KeyAction::ToggleStream { confirm_hold_ms }
        | KeyAction::ToggleRecord { confirm_hold_ms }
            if *confirm_hold_ms > 10_000 =>
        {
            return Err(ConfigError::Validation(format!(
                "{ctx}: confirm_hold_ms ({confirm_hold_ms}) exceeds max 10000 ms"
            )));
        }
        _ => {}
    }
    Ok(())
}

fn validate_edge_style(ctx: &str, style: &EdgeStateStyle) -> Result<(), ConfigError> {
    if style.color.is_none() && style.colors.is_none() {
        return Err(ConfigError::Validation(format!(
            "{ctx}: requires either `color` or `colors`"
        )));
    }
    Ok(())
}

fn expand_yaml_value<F>(val: &mut serde_yaml_ng::Value, lookup: &F) -> Result<(), ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    match val {
        serde_yaml_ng::Value::String(s) => {
            if s.contains("${") {
                *s = expand_env_vars_with(s, lookup)?;
            }
        }
        serde_yaml_ng::Value::Sequence(seq) => {
            for item in seq {
                expand_yaml_value(item, lookup)?;
            }
        }
        serde_yaml_ng::Value::Mapping(map) => {
            for (_, v) in map.iter_mut() {
                expand_yaml_value(v, lookup)?;
            }
        }
        serde_yaml_ng::Value::Tagged(tagged) => {
            expand_yaml_value(&mut tagged.value, lookup)?;
        }
        _ => {}
    }
    Ok(())
}

/// Expand `${VAR}` (required) and `${VAR:-default}` (optional with fallback) inside text.
pub fn expand_env_vars_with<F>(input: &str, lookup: F) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            let start = i + 2;
            let Some(rel_end) = input[start..].find('}') else {
                return Err(ConfigError::UnterminatedEnvVar);
            };
            let expr = &input[start..start + rel_end];
            if let Some((var, default_val)) = expr.split_once(":-") {
                let var = var.trim();
                match lookup(var) {
                    Some(v) if !v.is_empty() => out.push_str(&v),
                    _ => out.push_str(default_val),
                }
            } else {
                let var = expr.trim();
                match lookup(var) {
                    Some(v) => out.push_str(&v),
                    None => {
                        return Err(ConfigError::MissingEnvVar {
                            var: var.to_string(),
                        });
                    }
                }
            }
            i = start + rel_end + 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    Ok(out)
}

/// Resolve configuration path precedence:
/// 1. Explicit `--config <path>` CLI argument
/// 2. `$GREYCODE_OBS_CONFIG` environment variable
/// 3. `~/.config/greycode-obs/config.yaml` (platform config dir via `dirs::config_dir()`)
pub fn resolve_config_path(cli_override: Option<&Path>) -> (PathBuf, bool) {
    if let Some(path) = cli_override {
        return (path.to_path_buf(), true);
    }
    if let Ok(env_path) = env::var(CONFIG_PATH_ENV) {
        if !env_path.trim().is_empty() {
            return (PathBuf::from(env_path), true);
        }
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    (base.join("greycode-obs").join("config.yaml"), false)
}

/// Result emitted by the config hot-reload watcher.
#[derive(Debug)]
pub enum ConfigWatchEvent {
    Reloaded(Arc<Config>),
    Error { toast: String, detail: String },
}

/// Spawn a parent-directory `notify` watcher with 150 ms debounce so atomic
/// editor save-and-rename (vim/neovim/VS Code) always triggers reload.
pub fn spawn_config_watcher(
    config_path: PathBuf,
    tx: mpsc::Sender<ConfigWatchEvent>,
) -> Option<RecommendedWatcher> {
    let watch_dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    if !watch_dir.exists() {
        debug!(
            dir = %watch_dir.display(),
            "config directory does not exist yet; hot-reload watcher disabled"
        );
        return None;
    }

    let target_name = config_path.file_name().map(|n| n.to_os_string());
    let (raw_tx, mut raw_rx) = mpsc::channel::<()>(16);

    let watcher_res = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(event) = res else {
            return;
        };
        let relevant_kind = matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Any
        );
        if !relevant_kind {
            return;
        }
        let matches_target = match &target_name {
            Some(expected) => event
                .paths
                .iter()
                .any(|p| p.file_name() == Some(expected.as_os_str())),
            None => true,
        };
        if matches_target {
            let _ = raw_tx.try_send(());
        }
    });

    let mut watcher = match watcher_res {
        Ok(w) => w,
        Err(err) => {
            warn!(?err, "failed to initialize config file watcher");
            return None;
        }
    };

    if let Err(err) = watcher.watch(&watch_dir, RecursiveMode::NonRecursive) {
        warn!(
            ?err,
            dir = %watch_dir.display(),
            "failed to watch config directory for hot-reload"
        );
        return None;
    }

    info!(
        path = %config_path.display(),
        dir = %watch_dir.display(),
        "watching config parent directory for atomic hot-reload"
    );

    tokio::spawn(async move {
        while raw_rx.recv().await.is_some() {
            // 150 ms debounce window coalescing multi-event atomic saves.
            tokio::time::sleep(Duration::from_millis(150)).await;
            while raw_rx.try_recv().is_ok() {}

            match Config::load_from_path(&config_path) {
                Ok(cfg) => {
                    info!(path = %config_path.display(), "hot-reloaded configuration");
                    if tx
                        .send(ConfigWatchEvent::Reloaded(Arc::new(cfg)))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(err) => {
                    let toast = err.to_oled_toast();
                    let detail = err.to_string();
                    error!(%detail, "rejected invalid config on hot-reload; keeping previous config");
                    if tx
                        .send(ConfigWatchEvent::Error { toast, detail })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });

    Some(watcher)
}

// ============================================================================
// Defaults
// ============================================================================

const fn default_schema_version() -> u32 {
    1
}
fn default_obs_url() -> String {
    "ws://127.0.0.1:4455".to_string()
}
const fn default_reconnect_initial_ms() -> u64 {
    500
}
const fn default_reconnect_max_ms() -> u64 {
    15_000
}
const fn default_stats_poll_ms() -> u64 {
    1000
}
const fn default_dropped_frames_warn_pct() -> f32 {
    1.5
}
const fn default_dropped_frames_alert_delta() -> u32 {
    2
}
const fn default_usb_vid() -> u16 {
    USB_VID
}
const fn default_usb_pid() -> u16 {
    USB_PID
}
const fn default_pulses_per_detent() -> u8 {
    DEFAULT_PULSES_PER_DETENT
}
const fn default_oled_contrast() -> u8 {
    207
}
const fn default_oled_idle_dim_secs() -> u16 {
    DEFAULT_OLED_IDLE_DIM_S
}
const fn default_oled_idle_sleep_secs() -> u16 {
    DEFAULT_OLED_IDLE_SLEEP_S
}
const fn default_true() -> bool {
    true
}
const fn default_fn_key() -> u8 {
    9
}
const fn default_fn_hold_threshold_ms() -> u64 {
    220
}
const fn default_fn_double_tap_lock_ms() -> u64 {
    350
}
const fn default_stream_confirm_ms() -> u64 {
    1200
}
const fn default_record_confirm_ms() -> u64 {
    800
}
const fn default_knob_push_hold_ms() -> u64 {
    600
}
const fn default_knob_push_hold_action() -> KnobPushAction {
    KnobPushAction::NextAudioInput
}
const fn default_step_db() -> f32 {
    2.0
}
const fn default_min_db() -> f32 {
    -60.0
}
const fn default_max_db() -> f32 {
    0.0
}
const fn default_peak_meter_hz() -> u8 {
    15
}
const fn default_audio_osd_ms() -> u64 {
    2000
}
const fn default_switcher_osd_ms() -> u64 {
    1400
}
const fn default_max_brightness() -> u8 {
    MAX_BRIGHTNESS_CAP
}
const fn default_brightness() -> u8 {
    112
}

fn default_key_bindings() -> BTreeMap<u8, KeyBinding> {
    let mut keys = BTreeMap::new();
    keys.insert(
        7,
        KeyBinding {
            tap: None,
            fn_action: Some(KeyAction::ToggleStream {
                confirm_hold_ms: default_stream_confirm_ms(),
            }),
        },
    );
    keys.insert(
        8,
        KeyBinding {
            tap: None,
            fn_action: Some(KeyAction::OpenMenu),
        },
    );
    keys
}

fn default_edge_live() -> EdgeStateStyle {
    EdgeStateStyle {
        color: Some(HexColor::new(0xFF, 0x18, 0x18)),
        colors: None,
        pattern: EdgePattern::Breathe,
        speed_ms: 2400,
    }
}

fn default_edge_recording() -> EdgeStateStyle {
    EdgeStateStyle {
        color: Some(HexColor::new(0xFF, 0x95, 0x00)),
        colors: None,
        pattern: EdgePattern::Solid,
        speed_ms: 0,
    }
}

fn default_edge_live_and_recording() -> EdgeStateStyle {
    EdgeStateStyle {
        color: None,
        colors: Some([
            HexColor::new(0xFF, 0x18, 0x18),
            HexColor::new(0xFF, 0x95, 0x00),
        ]),
        pattern: EdgePattern::Split,
        speed_ms: 0,
    }
}

fn default_edge_idle() -> EdgeStateStyle {
    EdgeStateStyle {
        color: Some(HexColor::new(0x00, 0x66, 0x80)),
        colors: None,
        pattern: EdgePattern::Solid,
        speed_ms: 0,
    }
}

fn default_edge_dropped() -> EdgeStateStyle {
    EdgeStateStyle {
        color: Some(HexColor::new(0xFF, 0x00, 0x00)),
        colors: None,
        pattern: EdgePattern::Flash,
        speed_ms: 300,
    }
}

fn default_edge_offline() -> EdgeStateStyle {
    EdgeStateStyle {
        color: Some(HexColor::new(0x18, 0x48, 0xFF)),
        colors: None,
        pattern: EdgePattern::Pulse,
        speed_ms: 3200,
    }
}

const fn default_key_active_scene() -> HexColor {
    HexColor::new(0x00, 0xE5, 0xFF)
}
const fn default_key_preview_scene() -> HexColor {
    HexColor::new(0xFF, 0x9E, 0x00)
}
const fn default_key_mapped_inactive() -> HexColor {
    HexColor::new(0x18, 0x28, 0x34)
}
const fn default_key_action_inactive() -> HexColor {
    HexColor::new(0x1E, 0x1A, 0x30)
}
const fn default_key_action_active() -> HexColor {
    HexColor::new(0x22, 0xC5, 0x5E)
}
const fn default_key_fn_held() -> HexColor {
    HexColor::new(0xFF, 0xD0, 0x00)
}
const fn default_key_confirm_fill() -> HexColor {
    HexColor::new(0xFF, 0x3B, 0x30)
}
const fn default_key_unmapped() -> HexColor {
    HexColor::new(0x00, 0x00, 0x00)
}
