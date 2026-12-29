use core::fmt;
use core::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

/// Wire frame magic byte (distinct from stock greycode `0xC7` and Vial).
pub const PROTOCOL_MAGIC: u8 = 0xD7;
/// Current wire protocol version.
pub const PROTOCOL_VERSION: u8 = 0x01;
/// Fixed Vendor Raw HID report size in bytes (no Report ID on the wire).
pub const REPORT_SIZE: usize = 64;
/// Fixed frame header size: `[magic, version, msg_type, flags, seq, payload_len]`.
pub const HEADER_SIZE: usize = 6;
/// Maximum payload bytes per 64-byte frame.
pub const MAX_PAYLOAD_LEN: usize = REPORT_SIZE - HEADER_SIZE;

/// Distinct USB identity for `greycode-obs` (coexists with stock `1209:0001`).
pub const USB_VID: u16 = 0x1209;
pub const USB_PID: u16 = 0x0002;
/// Vendor Raw HID Usage Page and Usage.
pub const HID_USAGE_PAGE: u16 = 0xFF60;
pub const HID_USAGE: u16 = 0x0061;

/// Hardware power-safety ceiling (out of 255) for 500 mA `nSMD050` PTC protection.
/// Enforced in protocol, daemon, and firmware (together with firmware's 320 mA clamp).
pub const MAX_BRIGHTNESS_CAP: u8 = 160;
/// Number of mechanical keys / per-key SK6812MINI-E LEDs.
pub const KEY_COUNT: usize = 9;
/// Number of front-edge SK6812 SIDE-A tally LEDs.
pub const EDGE_LED_COUNT: usize = 6;
/// Total SK6812 LEDs on GP16 (`0..=8` keys, `9..=14` front edge).
pub const TOTAL_LED_COUNT: usize = KEY_COUNT + EDGE_LED_COUNT;

/// 4-byte guard sequence required by `EnterBootloader` (`0x0D`).
pub const BOOTLOADER_GUARD: [u8; 4] = [0xB0, 0x07, 0x10, 0xAD];

/// Default host heartbeat watchdog timeout in milliseconds.
pub const DEFAULT_HEARTBEAT_TIMEOUT_MS: u16 = 5000;
/// Default quadrature pulses per detent for Alps EC11E18244AU.
pub const DEFAULT_PULSES_PER_DETENT: u8 = 2;
/// Default OLED IDLE auto-dim timeout in seconds (5 minutes; `0` disables).
pub const DEFAULT_OLED_IDLE_DIM_S: u16 = 300;
/// Default OLED IDLE panel-sleep timeout in seconds (15 minutes; `0` disables).
pub const DEFAULT_OLED_IDLE_SLEEP_S: u16 = 900;
/// Sentinel `volume_db_x10` value representing `-inf` dB (full attenuation).
pub const VOLUME_NEG_INF_DB_X10: i16 = -1000;

/// Maximum UTF-8 byte lengths for string fields in wire messages.
pub const MAX_SCENE_NAME_LEN: usize = 40;
pub const MAX_AUDIO_NAME_LEN: usize = 36;
pub const MAX_MENU_TITLE_LEN: usize = 24;
pub const MAX_MENU_LABEL_LEN: usize = 32;
pub const MAX_MENU_VALUE_LEN: usize = 16;
pub const MAX_CONFIRM_LABEL_LEN: usize = 40;
pub const MAX_TOAST_TEXT_LEN: usize = 48;
pub const MAX_MENU_ITEMS: usize = 16;

/// Fixed 64-byte HID frame buffer.
pub type RawFrame = [u8; REPORT_SIZE];

/// Enforce the hard `MAX_BRIGHTNESS_CAP` (`160`) ceiling.
#[inline]
pub const fn clamp_brightness(raw: u8) -> u8 {
    if raw > MAX_BRIGHTNESS_CAP {
        MAX_BRIGHTNESS_CAP
    } else {
        raw
    }
}

/// Wire framing and payload decode error.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CodecError {
    InvalidMagic(u8),
    UnsupportedVersion(u8),
    PayloadTooLarge(u8),
    UnknownMessageType(u8),
    InvalidPayloadLength { expected: usize, actual: usize },
    InvalidFieldValue { field: &'static str, value: u8 },
    InvalidUtf8,
    InvalidBootloaderGuard,
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidMagic(got) => {
                write!(
                    f,
                    "invalid frame magic: expected 0x{PROTOCOL_MAGIC:02X}, got 0x{got:02X}"
                )
            }
            Self::UnsupportedVersion(ver) => {
                write!(
                    f,
                    "unsupported protocol version: expected {PROTOCOL_VERSION}, got {ver}"
                )
            }
            Self::PayloadTooLarge(len) => {
                write!(f, "payload length {len} exceeds max {MAX_PAYLOAD_LEN}")
            }
            Self::UnknownMessageType(ty) => write!(f, "unknown message type: 0x{ty:02X}"),
            Self::InvalidPayloadLength { expected, actual } => {
                write!(
                    f,
                    "invalid payload length: expected {expected}, got {actual}"
                )
            }
            Self::InvalidFieldValue { field, value } => {
                write!(f, "invalid value {value} for field `{field}`")
            }
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 sequence in text field"),
            Self::InvalidBootloaderGuard => write!(f, "invalid EnterBootloader guard sequence"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for CodecError {}

/// 24-bit RGB color (wire order: R, G, B).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
    };

    #[inline]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    #[inline]
    pub const fn to_bytes(self) -> [u8; 3] {
        [self.r, self.g, self.b]
    }

    #[inline]
    pub const fn from_bytes(bytes: [u8; 3]) -> Self {
        Self {
            r: bytes[0],
            g: bytes[1],
            b: bytes[2],
        }
    }
}

macro_rules! define_flags {
    (
        $(#[$meta:meta])*
        pub struct $name:ident(u8);
        const ALL_MASK = $all:expr;
        $(
            $(#[$flag_meta:meta])*
            const $flag:ident = $val:expr;
        )*
    ) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
        pub struct $name(u8);

        impl $name {
            pub const EMPTY: Self = Self(0);
            pub const ALL: Self = Self($all);

            $(
                $(#[$flag_meta])*
                pub const $flag: Self = Self($val);
            )*

            #[inline]
            pub const fn from_bits_truncate(bits: u8) -> Self {
                Self(bits & $all)
            }

            #[inline]
            pub const fn from_bits_retain(bits: u8) -> Self {
                Self(bits)
            }

            #[inline]
            pub const fn bits(self) -> u8 {
                self.0
            }

            #[inline]
            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }

            #[inline]
            pub const fn contains(self, other: Self) -> bool {
                (self.0 & other.0) == other.0
            }

            #[inline]
            pub const fn union(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }

            #[inline]
            pub fn insert(&mut self, other: Self) {
                self.0 |= other.0;
            }

            #[inline]
            pub fn remove(&mut self, other: Self) {
                self.0 &= !other.0;
            }
        }

        impl BitOr for $name {
            type Output = Self;

            #[inline]
            fn bitor(self, rhs: Self) -> Self::Output {
                Self(self.0 | rhs.0)
            }
        }

        impl BitOrAssign for $name {
            #[inline]
            fn bitor_assign(&mut self, rhs: Self) {
                self.0 |= rhs.0;
            }
        }

        impl BitAnd for $name {
            type Output = Self;

            #[inline]
            fn bitand(self, rhs: Self) -> Self::Output {
                Self(self.0 & rhs.0)
            }
        }

        impl BitAndAssign for $name {
            #[inline]
            fn bitand_assign(&mut self, rhs: Self) {
                self.0 &= rhs.0;
            }
        }
    };
}

define_flags! {
    /// Common 64-byte frame header flags (`frame[3]`).
    pub struct FrameFlags(u8);
    const ALL_MASK = 0x0F;
    /// Request an `Ack` (`0x8F`) reply for this frame.
    const ACK_REQ = 0x01;
    /// First frame of an atomic state snapshot burst (firmware defers OLED flush).
    const SNAPSHOT_BEGIN = 0x02;
    /// Last frame of an atomic state snapshot burst (firmware triggers OLED flush).
    const SNAPSHOT_END = 0x04;
    /// Frame is a retry of a previously sent sequence number.
    const IS_RETRY = 0x08;
}

define_flags! {
    /// Flags for `HostHello` (`0x01`).
    pub struct HostHelloFlags(u8);
    const ALL_MASK = 0x01;
    /// Ask the pad to immediately respond with `PadHello` (`0x81`).
    const REQ_PAD_HELLO = 0x01;
}

define_flags! {
    /// Hardware configuration flags for `SetDeviceConfig` (`0x03`, `p[7]`).
    pub struct DeviceConfigFlags(u8);
    const ALL_MASK = 0x03;
    /// Invert EC11 rotary encoder direction.
    const ENCODER_INVERT = 0x01;
    /// Rotate 1.3" SH1106 display 180 degrees.
    const OLED_FLIP_180 = 0x02;
}

define_flags! {
    /// Broadcast status flags for `SetTopBar` (`0x04`, `p[1]`).
    pub struct TopBarFlags(u8);
    const ALL_MASK = 0xFF;
    const STREAMING = 0x01;
    const RECONNECTING = 0x02;
    const RECORDING = 0x04;
    const RECORD_PAUSED = 0x08;
    const REPLAY_ACTIVE = 0x10;
    const STUDIO_MODE = 0x20;
    const DROPPED_ALERT = 0x40;
    /// Set when FN is held or FN-locked (shows `[FN]` badge in top bar).
    const FN_HELD = 0x80;
}

define_flags! {
    /// Slot attribute flags for `SetSceneSlot` (`0x05`, `p[1]`).
    pub struct SceneSlotFlags(u8);
    const ALL_MASK = 0x3F;
    /// Slot has a mapped scene or action (if cleared, slot renders blank).
    const PRESENT = 0x01;
    /// Active OBS Program scene (inverted row + cyan key LED).
    const IS_PROGRAM = 0x02;
    /// Active OBS Studio Mode Preview scene (hollow box + amber key LED).
    const IS_PREVIEW = 0x04;
    /// Configured scene/source is currently missing in OBS.
    const UNAVAILABLE = 0x08;
    /// Slot represents a non-scene OBS action rather than a scene.
    const IS_ACTION = 0x10;
    /// Action state is currently active (e.g., source visible or virtual cam on).
    const ACTION_ACTIVE = 0x20;
}

define_flags! {
    /// Audio status and overlay flags for `SetAudioState` (`0x06`, `p[2]`).
    pub struct AudioFlags(u8);
    const ALL_MASK = 0x1F;
    /// Active audio input is muted.
    const MUTED = 0x01;
    /// Display the FN + Knob audio input switcher overlay.
    const SWITCHER_OVERLAY = 0x02;
    /// At least one OBS audio input is available.
    const HAS_AUDIO = 0x04;
    /// Trigger the 2-second volume/mute OSD banner (Q2).
    const SHOW_OSD = 0x08;
    /// `peak_pct` carries a live OBS `InputVolumeMeters` reading (Q2).
    const HAS_PEAK = 0x10;
}

define_flags! {
    /// Attribute flags for `SetMenuItem` (`0x0A`, `p[1]`).
    pub struct MenuItemFlags(u8);
    const ALL_MASK = 0x1F;
    const ENABLED = 0x01;
    const CHECKED = 0x02;
    const SUBMENU = 0x04;
    const DANGER = 0x08;
    const TOGGLE = 0x10;
}

define_flags! {
    /// Firmware capability bits reported in `PadHello` (`0x81`, `p[6]`).
    pub struct PadCapabilities(u8);
    const ALL_MASK = 0x0F;
    const CYRILLIC_FONT = 0x01;
    const LOCAL_CONFIRM_ANIM = 0x02;
    const OFFLINE_BOOT_MENU = 0x04;
    const CURRENT_CLAMP_320MA = 0x08;
}

define_flags! {
    /// Modifier bitfield reported in `KeyEvent` (`0x82`, `p[4]`).
    pub struct KeyModifiers(u8);
    const ALL_MASK = 0x01;
    const KNOB_HELD = 0x01;
}

/// Top-level OBS broadcast state (`SetTopBar.obs_state`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum ObsState {
    #[default]
    Offline = 0,
    Connecting = 1,
    Idle = 2,
    Live = 3,
    Recording = 4,
    LiveAndRecording = 5,
}

impl ObsState {
    /// Returns `true` when OBS is actively streaming or recording.
    /// Used by firmware to enforce Q5: never dim/sleep OLED while LIVE or REC.
    #[inline]
    pub const fn is_on_air(self) -> bool {
        matches!(self, Self::Live | Self::Recording | Self::LiveAndRecording)
    }

    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn from_u8(value: u8) -> Result<Self, CodecError> {
        match value {
            0 => Ok(Self::Offline),
            1 => Ok(Self::Connecting),
            2 => Ok(Self::Idle),
            3 => Ok(Self::Live),
            4 => Ok(Self::Recording),
            5 => Ok(Self::LiveAndRecording),
            _ => Err(CodecError::InvalidFieldValue {
                field: "obs_state",
                value,
            }),
        }
    }
}

/// Per-key LED animation effect (`SetKeyLeds.effect`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum LedEffect {
    #[default]
    Solid = 0,
    PulseSlow = 1,
    PulseFast = 2,
    Blink = 3,
}

impl LedEffect {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn from_u8(value: u8) -> Result<Self, CodecError> {
        match value {
            0 => Ok(Self::Solid),
            1 => Ok(Self::PulseSlow),
            2 => Ok(Self::PulseFast),
            3 => Ok(Self::Blink),
            _ => Err(CodecError::InvalidFieldValue {
                field: "led_effect",
                value,
            }),
        }
    }
}

/// Front-edge 6-LED tally animation mode (`SetEdgeLeds.mode`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum EdgeLedMode {
    #[default]
    Solid = 0,
    Breathe = 1,
    Split = 2,
    SplitBreathe = 3,
    FlashAlert = 4,
    SlowPulse = 5,
    Custom = 6,
}

impl EdgeLedMode {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn from_u8(value: u8) -> Result<Self, CodecError> {
        match value {
            0 => Ok(Self::Solid),
            1 => Ok(Self::Breathe),
            2 => Ok(Self::Split),
            3 => Ok(Self::SplitBreathe),
            4 => Ok(Self::FlashAlert),
            5 => Ok(Self::SlowPulse),
            6 => Ok(Self::Custom),
            _ => Err(CodecError::InvalidFieldValue {
                field: "edge_led_mode",
                value,
            }),
        }
    }
}

/// Visual style for the Hold-to-Confirm modal (`SetConfirmOverlay.style`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum ConfirmStyle {
    #[default]
    Normal = 0,
    Danger = 1,
    Bootloader = 2,
}

impl ConfirmStyle {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn from_u8(value: u8) -> Result<Self, CodecError> {
        match value {
            0 => Ok(Self::Normal),
            1 => Ok(Self::Danger),
            2 => Ok(Self::Bootloader),
            _ => Err(CodecError::InvalidFieldValue {
                field: "confirm_style",
                value,
            }),
        }
    }
}

/// Severity/style for transient OLED bottom toasts (`SetToast.level`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum ToastLevel {
    #[default]
    Clear = 0,
    Info = 1,
    Ok = 2,
    Warn = 3,
    Error = 4,
}

impl ToastLevel {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn from_u8(value: u8) -> Result<Self, CodecError> {
        match value {
            0 => Ok(Self::Clear),
            1 => Ok(Self::Info),
            2 => Ok(Self::Ok),
            3 => Ok(Self::Warn),
            4 => Ok(Self::Error),
            _ => Err(CodecError::InvalidFieldValue {
                field: "toast_level",
                value,
            }),
        }
    }
}

/// Device setting identifier reported by `SettingChanged` (`0x85`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum SettingId {
    Brightness = 1,
    PulsesPerDetent = 2,
}

impl SettingId {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn from_u8(value: u8) -> Result<Self, CodecError> {
        match value {
            1 => Ok(Self::Brightness),
            2 => Ok(Self::PulsesPerDetent),
            _ => Err(CodecError::InvalidFieldValue {
                field: "setting_id",
                value,
            }),
        }
    }
}

/// Status code returned in `Ack` (`0x8F`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum AckStatus {
    #[default]
    Ok = 0,
    Unknown = 1,
    BadVersion = 2,
    BadPayload = 3,
    Rejected = 4,
}

impl AckStatus {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub fn from_u8(value: u8) -> Result<Self, CodecError> {
        match value {
            0 => Ok(Self::Ok),
            1 => Ok(Self::Unknown),
            2 => Ok(Self::BadVersion),
            3 => Ok(Self::BadPayload),
            4 => Ok(Self::Rejected),
            _ => Err(CodecError::InvalidFieldValue {
                field: "ack_status",
                value,
            }),
        }
    }
}

/// Parsed 6-byte common header of a 64-byte HID frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    pub msg_type: u8,
    pub flags: FrameFlags,
    pub seq: u8,
    pub payload_len: u8,
}
