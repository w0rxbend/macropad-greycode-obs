use crate::text::BoundedStr;
use crate::types::{
    clamp_brightness, AckStatus, AudioFlags, CodecError, ConfirmStyle, DeviceConfigFlags,
    EdgeLedMode, FrameFlags, FrameHeader, HostHelloFlags, KeyModifiers, LedEffect, MenuItemFlags,
    ObsState, PadCapabilities, RawFrame, Rgb, SceneSlotFlags, SettingId, ToastLevel, TopBarFlags,
    BOOTLOADER_GUARD, EDGE_LED_COUNT, HEADER_SIZE, KEY_COUNT, MAX_AUDIO_NAME_LEN,
    MAX_CONFIRM_LABEL_LEN, MAX_MENU_ITEMS, MAX_MENU_LABEL_LEN, MAX_MENU_TITLE_LEN,
    MAX_MENU_VALUE_LEN, MAX_PAYLOAD_LEN, MAX_SCENE_NAME_LEN, MAX_TOAST_TEXT_LEN, PROTOCOL_MAGIC,
    PROTOCOL_VERSION, REPORT_SIZE,
};

/// Wire message type IDs (`frame[2]`).
pub mod msg_type {
    // Host -> Pad (0x01..=0x0D)
    pub const HOST_HELLO: u8 = 0x01;
    pub const HEARTBEAT: u8 = 0x02;
    pub const SET_DEVICE_CONFIG: u8 = 0x03;
    pub const SET_TOP_BAR: u8 = 0x04;
    pub const SET_SCENE_SLOT: u8 = 0x05;
    pub const SET_AUDIO_STATE: u8 = 0x06;
    pub const SET_KEY_LEDS: u8 = 0x07;
    pub const SET_EDGE_LEDS: u8 = 0x08;
    pub const SET_MENU_HEADER: u8 = 0x09;
    pub const SET_MENU_ITEM: u8 = 0x0A;
    pub const SET_CONFIRM_OVERLAY: u8 = 0x0B;
    pub const SET_TOAST: u8 = 0x0C;
    pub const ENTER_BOOTLOADER: u8 = 0x0D;

    // Pad -> Host (0x81..=0x8F)
    pub const PAD_HELLO: u8 = 0x81;
    pub const KEY_EVENT: u8 = 0x82;
    pub const ENCODER_DELTA: u8 = 0x83;
    pub const ENCODER_BUTTON: u8 = 0x84;
    pub const SETTING_CHANGED: u8 = 0x85;
    pub const ACK: u8 = 0x8F;
}

// ============================================================================
// Host -> Pad payload structs (0x01..=0x0D)
// ============================================================================

/// `0x01` `HostHello` (`len = 4`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HostHello {
    pub proto_ver: u8,
    pub flags: HostHelloFlags,
    pub heartbeat_timeout_ms: u16,
}

/// `0x02` `Heartbeat` (`len = 5`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Heartbeat {
    pub host_uptime_ms: u32,
    pub snapshot_epoch: u8,
}

/// `0x03` `SetDeviceConfig` (`len = 8`).
///
/// `brightness` is clamped to `<= MAX_BRIGHTNESS_CAP` (`160`) on both encode and decode.
/// `oled_idle_dim_s` and `oled_idle_sleep_s` apply ONLY while `ObsState::Idle` (`0` disables).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SetDeviceConfig {
    pub brightness: u8,
    pub pulses_per_detent: u8,
    pub oled_contrast: u8,
    pub oled_idle_dim_s: u16,
    pub oled_idle_sleep_s: u16,
    pub flags: DeviceConfigFlags,
}

/// `0x04` `SetTopBar` (`len = 16`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetTopBar {
    pub obs_state: ObsState,
    pub status_flags: TopBarFlags,
    pub fps_x10: u16,
    pub dropped_pct_x10: u16,
    pub stream_secs: u32,
    pub record_secs: u32,
    pub cpu_pct: u8,
    pub scene_scroll_offset: u8,
}

/// `0x05` `SetSceneSlot` (`len = 4 + name.len()`, `name.len() <= 40`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetSceneSlot {
    pub slot_idx: u8,
    pub slot_flags: SceneSlotFlags,
    pub display_num: u8,
    pub name: BoundedStr<MAX_SCENE_NAME_LEN>,
}

/// `0x06` `SetAudioState` (`len = 8 + name.len()`, `name.len() <= 36`).
///
/// Carries `peak_pct` (`0..=100`) and `AudioFlags::SHOW_OSD` / `AudioFlags::HAS_PEAK` (Q2).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetAudioState {
    pub input_idx: u8,
    pub input_count: u8,
    pub audio_flags: AudioFlags,
    pub volume_db_x10: i16,
    pub meter_pct: u8,
    pub peak_pct: u8,
    pub name: BoundedStr<MAX_AUDIO_NAME_LEN>,
}

/// `0x07` `SetKeyLeds` (`len = 36`, atomic update for all 9 per-key LEDs).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetKeyLeds {
    pub rgb: [Rgb; KEY_COUNT],
    pub effect: [LedEffect; KEY_COUNT],
}

/// `0x08` `SetEdgeLeds` (`len = 27`, atomic update for all 6 front-edge LEDs).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetEdgeLeds {
    pub mode: EdgeLedMode,
    pub primary: Rgb,
    pub secondary: Rgb,
    pub period_ms: u16,
    pub per_led: [Rgb; EDGE_LED_COUNT],
}

/// `0x09` `SetMenuHeader` (`len = 5 + title.len()`, `title.len() <= 24`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetMenuHeader {
    pub active: bool,
    pub selected_idx: u8,
    pub item_count: u8,
    pub scroll_offset: u8,
    pub title: BoundedStr<MAX_MENU_TITLE_LEN>,
}

/// `0x0A` `SetMenuItem` (`len = 4 + label.len() + value.len()`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetMenuItem {
    pub item_idx: u8,
    pub item_flags: MenuItemFlags,
    pub label: BoundedStr<MAX_MENU_LABEL_LEN>,
    pub value: BoundedStr<MAX_MENU_VALUE_LEN>,
}

/// `0x0B` `SetConfirmOverlay` (`len = 7 + label.len()`, `label.len() <= 40`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetConfirmOverlay {
    pub active: bool,
    pub duration_ms: u16,
    pub elapsed_ms: u16,
    pub style: ConfirmStyle,
    pub label: BoundedStr<MAX_CONFIRM_LABEL_LEN>,
}

/// `0x0C` `SetToast` (`len = 4 + text.len()`, `text.len() <= 48`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SetToast {
    pub level: ToastLevel,
    pub duration_ms: u16,
    pub text: BoundedStr<MAX_TOAST_TEXT_LEN>,
}

/// `0x0D` `EnterBootloader` (`len = 4`, guarded by `BOOTLOADER_GUARD`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EnterBootloader {
    pub guard: [u8; 4],
}

impl Default for EnterBootloader {
    #[inline]
    fn default() -> Self {
        Self::armed()
    }
}

impl EnterBootloader {
    #[inline]
    pub const fn armed() -> Self {
        Self {
            guard: BOOTLOADER_GUARD,
        }
    }

    #[inline]
    pub const fn is_valid_guard(&self) -> bool {
        self.guard[0] == BOOTLOADER_GUARD[0]
            && self.guard[1] == BOOTLOADER_GUARD[1]
            && self.guard[2] == BOOTLOADER_GUARD[2]
            && self.guard[3] == BOOTLOADER_GUARD[3]
    }
}

/// All Host -> Pad messages (`0x01..=0x0D`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostToPad {
    HostHello(HostHello),
    Heartbeat(Heartbeat),
    SetDeviceConfig(SetDeviceConfig),
    SetTopBar(SetTopBar),
    SetSceneSlot(SetSceneSlot),
    SetAudioState(SetAudioState),
    SetKeyLeds(SetKeyLeds),
    SetEdgeLeds(SetEdgeLeds),
    SetMenuHeader(SetMenuHeader),
    SetMenuItem(SetMenuItem),
    SetConfirmOverlay(SetConfirmOverlay),
    SetToast(SetToast),
    EnterBootloader(EnterBootloader),
}

impl HostToPad {
    #[inline]
    pub const fn msg_type(&self) -> u8 {
        match self {
            Self::HostHello(_) => msg_type::HOST_HELLO,
            Self::Heartbeat(_) => msg_type::HEARTBEAT,
            Self::SetDeviceConfig(_) => msg_type::SET_DEVICE_CONFIG,
            Self::SetTopBar(_) => msg_type::SET_TOP_BAR,
            Self::SetSceneSlot(_) => msg_type::SET_SCENE_SLOT,
            Self::SetAudioState(_) => msg_type::SET_AUDIO_STATE,
            Self::SetKeyLeds(_) => msg_type::SET_KEY_LEDS,
            Self::SetEdgeLeds(_) => msg_type::SET_EDGE_LEDS,
            Self::SetMenuHeader(_) => msg_type::SET_MENU_HEADER,
            Self::SetMenuItem(_) => msg_type::SET_MENU_ITEM,
            Self::SetConfirmOverlay(_) => msg_type::SET_CONFIRM_OVERLAY,
            Self::SetToast(_) => msg_type::SET_TOAST,
            Self::EnterBootloader(_) => msg_type::ENTER_BOOTLOADER,
        }
    }
}

// ============================================================================
// Pad -> Host payload structs (0x81..=0x8F)
// ============================================================================

/// `0x81` `PadHello` (`len = 16`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PadHello {
    pub proto_ver: u8,
    pub fw_semver: [u8; 3],
    pub key_count: u8,
    pub edge_led_count: u8,
    pub caps: PadCapabilities,
    pub max_brightness_cap: u8,
    pub curr_brightness: u8,
    pub pulses_per_detent: u8,
    pub uptime_ms: u32,
    pub boot_nonce: u16,
}

/// `0x82` `KeyEvent` (`len = 5`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KeyEvent {
    pub key_idx: u8,
    pub pressed: bool,
    pub held_ms: u16,
    pub modifiers: KeyModifiers,
}

/// `0x83` `EncoderDelta` (`len = 1`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EncoderDelta {
    pub delta: i8,
}

/// `0x84` `EncoderButton` (`len = 3`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EncoderButton {
    pub pressed: bool,
    pub held_ms: u16,
}

/// `0x85` `SettingChanged` (`len = 2`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SettingChanged {
    pub setting_id: SettingId,
    pub value: u8,
}

/// `0x8F` `Ack` (`len = 3`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Ack {
    pub acked_seq: u8,
    pub acked_msg_type: u8,
    pub status: AckStatus,
}

/// All Pad -> Host messages (`0x81..=0x8F`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PadToHost {
    PadHello(PadHello),
    KeyEvent(KeyEvent),
    EncoderDelta(EncoderDelta),
    EncoderButton(EncoderButton),
    SettingChanged(SettingChanged),
    Ack(Ack),
}

impl PadToHost {
    #[inline]
    pub const fn msg_type(&self) -> u8 {
        match self {
            Self::PadHello(_) => msg_type::PAD_HELLO,
            Self::KeyEvent(_) => msg_type::KEY_EVENT,
            Self::EncoderDelta(_) => msg_type::ENCODER_DELTA,
            Self::EncoderButton(_) => msg_type::ENCODER_BUTTON,
            Self::SettingChanged(_) => msg_type::SETTING_CHANGED,
            Self::Ack(_) => msg_type::ACK,
        }
    }
}

// ============================================================================
// Framed envelopes
// ============================================================================

/// Complete framed Host -> Pad packet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostFrame {
    pub flags: FrameFlags,
    pub seq: u8,
    pub msg: HostToPad,
}

impl HostFrame {
    #[inline]
    pub fn new(seq: u8, flags: FrameFlags, msg: HostToPad) -> Self {
        Self { flags, seq, msg }
    }

    #[inline]
    pub fn encode(&self) -> RawFrame {
        encode_host_frame(self.seq, self.flags, &self.msg)
    }

    #[inline]
    pub fn encode_into(&self, out: &mut RawFrame) -> usize {
        encode_host_frame_into(self.seq, self.flags, &self.msg, out)
    }

    #[inline]
    pub fn decode(frame: &RawFrame) -> Result<Self, CodecError> {
        decode_host_frame(frame)
    }
}

/// Complete framed Pad -> Host packet.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PadFrame {
    pub flags: FrameFlags,
    pub seq: u8,
    pub msg: PadToHost,
}

impl PadFrame {
    #[inline]
    pub const fn new(seq: u8, flags: FrameFlags, msg: PadToHost) -> Self {
        Self { flags, seq, msg }
    }

    #[inline]
    pub fn encode(&self) -> RawFrame {
        encode_pad_frame(self.seq, self.flags, &self.msg)
    }

    #[inline]
    pub fn encode_into(&self, out: &mut RawFrame) -> usize {
        encode_pad_frame_into(self.seq, self.flags, &self.msg, out)
    }

    #[inline]
    pub fn decode(frame: &RawFrame) -> Result<Self, CodecError> {
        decode_pad_frame(frame)
    }
}

// ============================================================================
// Wire encoding & decoding helpers
// ============================================================================

#[inline]
fn write_header(out: &mut RawFrame, msg_type: u8, flags: FrameFlags, seq: u8, payload_len: usize) {
    debug_assert!(payload_len <= MAX_PAYLOAD_LEN);
    out[0] = PROTOCOL_MAGIC;
    out[1] = PROTOCOL_VERSION;
    out[2] = msg_type;
    out[3] = flags.bits();
    out[4] = seq;
    out[5] = payload_len as u8;
}

/// Validate and inspect the 6-byte common header of a 64-byte frame.
pub fn peek_header(frame: &RawFrame) -> Result<FrameHeader, CodecError> {
    if frame[0] != PROTOCOL_MAGIC {
        return Err(CodecError::InvalidMagic(frame[0]));
    }
    if frame[1] != PROTOCOL_VERSION {
        return Err(CodecError::UnsupportedVersion(frame[1]));
    }
    let payload_len = frame[5];
    if usize::from(payload_len) > MAX_PAYLOAD_LEN {
        return Err(CodecError::PayloadTooLarge(payload_len));
    }
    Ok(FrameHeader {
        msg_type: frame[2],
        flags: FrameFlags::from_bits_retain(frame[3]),
        seq: frame[4],
        payload_len,
    })
}

#[inline]
fn expect_len(payload: &[u8], expected: usize) -> Result<(), CodecError> {
    if payload.len() != expected {
        return Err(CodecError::InvalidPayloadLength {
            expected,
            actual: payload.len(),
        });
    }
    Ok(())
}

#[inline]
fn decode_bool(value: u8, field: &'static str) -> Result<bool, CodecError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(CodecError::InvalidFieldValue { field, value }),
    }
}

#[inline]
fn read_u16_le(slice: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([slice[offset], slice[offset + 1]])
}

#[inline]
fn read_i16_le(slice: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([slice[offset], slice[offset + 1]])
}

#[inline]
fn read_u32_le(slice: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
    ])
}

#[inline]
fn write_u16_le(dst: &mut [u8], offset: usize, val: u16) {
    dst[offset..offset + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn write_i16_le(dst: &mut [u8], offset: usize, val: i16) {
    dst[offset..offset + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn write_u32_le(dst: &mut [u8], offset: usize, val: u32) {
    dst[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
}

// ============================================================================
// Host -> Pad codec
// ============================================================================

/// Encode a `HostToPad` message into a freshly zero-padded 64-byte frame.
pub fn encode_host_frame(seq: u8, flags: FrameFlags, msg: &HostToPad) -> RawFrame {
    let mut frame = [0u8; REPORT_SIZE];
    encode_host_frame_into(seq, flags, msg, &mut frame);
    frame
}

/// Encode a `HostToPad` message into `out`, zeroing all trailing pad bytes.
/// Returns `HEADER_SIZE + payload_len`.
pub fn encode_host_frame_into(
    seq: u8,
    flags: FrameFlags,
    msg: &HostToPad,
    out: &mut RawFrame,
) -> usize {
    out.fill(0);
    let p = &mut out[HEADER_SIZE..];
    let payload_len = match msg {
        HostToPad::HostHello(m) => {
            p[0] = m.proto_ver;
            p[1] = m.flags.bits();
            write_u16_le(p, 2, m.heartbeat_timeout_ms);
            4
        }
        HostToPad::Heartbeat(m) => {
            write_u32_le(p, 0, m.host_uptime_ms);
            p[4] = m.snapshot_epoch;
            5
        }
        HostToPad::SetDeviceConfig(m) => {
            p[0] = clamp_brightness(m.brightness);
            p[1] = m.pulses_per_detent;
            p[2] = m.oled_contrast;
            write_u16_le(p, 3, m.oled_idle_dim_s);
            write_u16_le(p, 5, m.oled_idle_sleep_s);
            p[7] = m.flags.bits();
            8
        }
        HostToPad::SetTopBar(m) => {
            p[0] = m.obs_state.to_u8();
            p[1] = m.status_flags.bits();
            write_u16_le(p, 2, m.fps_x10);
            write_u16_le(p, 4, m.dropped_pct_x10);
            write_u32_le(p, 6, m.stream_secs);
            write_u32_le(p, 10, m.record_secs);
            p[14] = m.cpu_pct;
            p[15] = m.scene_scroll_offset;
            16
        }
        HostToPad::SetSceneSlot(m) => {
            let bytes = m.name.as_bytes();
            p[0] = m.slot_idx;
            p[1] = m.slot_flags.bits();
            p[2] = m.display_num;
            p[3] = bytes.len() as u8;
            p[4..4 + bytes.len()].copy_from_slice(bytes);
            4 + bytes.len()
        }
        HostToPad::SetAudioState(m) => {
            let bytes = m.name.as_bytes();
            p[0] = m.input_idx;
            p[1] = m.input_count;
            p[2] = m.audio_flags.bits();
            write_i16_le(p, 3, m.volume_db_x10);
            p[5] = m.meter_pct.min(100);
            p[6] = m.peak_pct.min(100);
            p[7] = bytes.len() as u8;
            p[8..8 + bytes.len()].copy_from_slice(bytes);
            8 + bytes.len()
        }
        HostToPad::SetKeyLeds(m) => {
            for (i, rgb) in m.rgb.iter().enumerate() {
                p[i * 3..i * 3 + 3].copy_from_slice(&rgb.to_bytes());
            }
            for (i, eff) in m.effect.iter().enumerate() {
                p[KEY_COUNT * 3 + i] = eff.to_u8();
            }
            KEY_COUNT * 4
        }
        HostToPad::SetEdgeLeds(m) => {
            p[0] = m.mode.to_u8();
            p[1..4].copy_from_slice(&m.primary.to_bytes());
            p[4..7].copy_from_slice(&m.secondary.to_bytes());
            write_u16_le(p, 7, m.period_ms);
            for (i, rgb) in m.per_led.iter().enumerate() {
                p[9 + i * 3..9 + i * 3 + 3].copy_from_slice(&rgb.to_bytes());
            }
            9 + EDGE_LED_COUNT * 3
        }
        HostToPad::SetMenuHeader(m) => {
            let bytes = m.title.as_bytes();
            p[0] = u8::from(m.active);
            p[1] = m.selected_idx;
            p[2] = m.item_count;
            p[3] = m.scroll_offset;
            p[4] = bytes.len() as u8;
            p[5..5 + bytes.len()].copy_from_slice(bytes);
            5 + bytes.len()
        }
        HostToPad::SetMenuItem(m) => {
            let label = m.label.as_bytes();
            let value = m.value.as_bytes();
            p[0] = m.item_idx;
            p[1] = m.item_flags.bits();
            p[2] = label.len() as u8;
            p[3] = value.len() as u8;
            p[4..4 + label.len()].copy_from_slice(label);
            p[4 + label.len()..4 + label.len() + value.len()].copy_from_slice(value);
            4 + label.len() + value.len()
        }
        HostToPad::SetConfirmOverlay(m) => {
            let bytes = m.label.as_bytes();
            p[0] = u8::from(m.active);
            write_u16_le(p, 1, m.duration_ms);
            write_u16_le(p, 3, m.elapsed_ms);
            p[5] = m.style.to_u8();
            p[6] = bytes.len() as u8;
            p[7..7 + bytes.len()].copy_from_slice(bytes);
            7 + bytes.len()
        }
        HostToPad::SetToast(m) => {
            let bytes = m.text.as_bytes();
            p[0] = m.level.to_u8();
            write_u16_le(p, 1, m.duration_ms);
            p[3] = bytes.len() as u8;
            p[4..4 + bytes.len()].copy_from_slice(bytes);
            4 + bytes.len()
        }
        HostToPad::EnterBootloader(m) => {
            p[0..4].copy_from_slice(&m.guard);
            4
        }
    };

    write_header(out, msg.msg_type(), flags, seq, payload_len);
    HEADER_SIZE + payload_len
}

/// Decode and strictly validate a 64-byte Host -> Pad frame.
pub fn decode_host_frame(frame: &RawFrame) -> Result<HostFrame, CodecError> {
    let hdr = peek_header(frame)?;
    let p = &frame[HEADER_SIZE..HEADER_SIZE + usize::from(hdr.payload_len)];

    let msg = match hdr.msg_type {
        msg_type::HOST_HELLO => {
            expect_len(p, 4)?;
            HostToPad::HostHello(HostHello {
                proto_ver: p[0],
                flags: HostHelloFlags::from_bits_retain(p[1]),
                heartbeat_timeout_ms: read_u16_le(p, 2),
            })
        }
        msg_type::HEARTBEAT => {
            expect_len(p, 5)?;
            HostToPad::Heartbeat(Heartbeat {
                host_uptime_ms: read_u32_le(p, 0),
                snapshot_epoch: p[4],
            })
        }
        msg_type::SET_DEVICE_CONFIG => {
            expect_len(p, 8)?;
            if p[1] == 0 || p[1] > 8 {
                return Err(CodecError::InvalidFieldValue {
                    field: "pulses_per_detent",
                    value: p[1],
                });
            }
            HostToPad::SetDeviceConfig(SetDeviceConfig {
                brightness: clamp_brightness(p[0]),
                pulses_per_detent: p[1],
                oled_contrast: p[2],
                oled_idle_dim_s: read_u16_le(p, 3),
                oled_idle_sleep_s: read_u16_le(p, 5),
                flags: DeviceConfigFlags::from_bits_retain(p[7]),
            })
        }
        msg_type::SET_TOP_BAR => {
            expect_len(p, 16)?;
            let obs_state = ObsState::from_u8(p[0])?;
            if p[15] > 3 {
                return Err(CodecError::InvalidFieldValue {
                    field: "scene_scroll_offset",
                    value: p[15],
                });
            }
            HostToPad::SetTopBar(SetTopBar {
                obs_state,
                status_flags: TopBarFlags::from_bits_retain(p[1]),
                fps_x10: read_u16_le(p, 2),
                dropped_pct_x10: read_u16_le(p, 4),
                stream_secs: read_u32_le(p, 6),
                record_secs: read_u32_le(p, 10),
                cpu_pct: p[14],
                scene_scroll_offset: p[15],
            })
        }
        msg_type::SET_SCENE_SLOT => {
            if p.len() < 4 {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 4,
                    actual: p.len(),
                });
            }
            if usize::from(p[0]) >= KEY_COUNT {
                return Err(CodecError::InvalidFieldValue {
                    field: "slot_idx",
                    value: p[0],
                });
            }
            if p[2] == 0 || usize::from(p[2]) > KEY_COUNT {
                return Err(CodecError::InvalidFieldValue {
                    field: "display_num",
                    value: p[2],
                });
            }
            let name_len = usize::from(p[3]);
            if name_len > MAX_SCENE_NAME_LEN {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 4 + MAX_SCENE_NAME_LEN,
                    actual: p.len(),
                });
            }
            expect_len(p, 4 + name_len)?;
            let name = BoundedStr::from_utf8_bytes(&p[4..4 + name_len])?;
            HostToPad::SetSceneSlot(SetSceneSlot {
                slot_idx: p[0],
                slot_flags: SceneSlotFlags::from_bits_retain(p[1]),
                display_num: p[2],
                name,
            })
        }
        msg_type::SET_AUDIO_STATE => {
            if p.len() < 8 {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 8,
                    actual: p.len(),
                });
            }
            if p[5] > 100 {
                return Err(CodecError::InvalidFieldValue {
                    field: "meter_pct",
                    value: p[5],
                });
            }
            if p[6] > 100 {
                return Err(CodecError::InvalidFieldValue {
                    field: "peak_pct",
                    value: p[6],
                });
            }
            let name_len = usize::from(p[7]);
            if name_len > MAX_AUDIO_NAME_LEN {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 8 + MAX_AUDIO_NAME_LEN,
                    actual: p.len(),
                });
            }
            expect_len(p, 8 + name_len)?;
            let name = BoundedStr::from_utf8_bytes(&p[8..8 + name_len])?;
            HostToPad::SetAudioState(SetAudioState {
                input_idx: p[0],
                input_count: p[1],
                audio_flags: AudioFlags::from_bits_retain(p[2]),
                volume_db_x10: read_i16_le(p, 3),
                meter_pct: p[5],
                peak_pct: p[6],
                name,
            })
        }
        msg_type::SET_KEY_LEDS => {
            expect_len(p, KEY_COUNT * 4)?;
            let mut rgb = [Rgb::BLACK; KEY_COUNT];
            let mut effect = [LedEffect::Solid; KEY_COUNT];
            for (i, slot) in rgb.iter_mut().enumerate() {
                *slot = Rgb::from_bytes([p[i * 3], p[i * 3 + 1], p[i * 3 + 2]]);
            }
            for (i, slot) in effect.iter_mut().enumerate() {
                *slot = LedEffect::from_u8(p[KEY_COUNT * 3 + i])?;
            }
            HostToPad::SetKeyLeds(SetKeyLeds { rgb, effect })
        }
        msg_type::SET_EDGE_LEDS => {
            expect_len(p, 9 + EDGE_LED_COUNT * 3)?;
            let mode = EdgeLedMode::from_u8(p[0])?;
            let primary = Rgb::from_bytes([p[1], p[2], p[3]]);
            let secondary = Rgb::from_bytes([p[4], p[5], p[6]]);
            let period_ms = read_u16_le(p, 7);
            let mut per_led = [Rgb::BLACK; EDGE_LED_COUNT];
            for (i, slot) in per_led.iter_mut().enumerate() {
                let base = 9 + i * 3;
                *slot = Rgb::from_bytes([p[base], p[base + 1], p[base + 2]]);
            }
            HostToPad::SetEdgeLeds(SetEdgeLeds {
                mode,
                primary,
                secondary,
                period_ms,
                per_led,
            })
        }
        msg_type::SET_MENU_HEADER => {
            if p.len() < 5 {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 5,
                    actual: p.len(),
                });
            }
            let active = decode_bool(p[0], "active")?;
            if usize::from(p[2]) > MAX_MENU_ITEMS {
                return Err(CodecError::InvalidFieldValue {
                    field: "item_count",
                    value: p[2],
                });
            }
            let title_len = usize::from(p[4]);
            if title_len > MAX_MENU_TITLE_LEN {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 5 + MAX_MENU_TITLE_LEN,
                    actual: p.len(),
                });
            }
            expect_len(p, 5 + title_len)?;
            let title = BoundedStr::from_utf8_bytes(&p[5..5 + title_len])?;
            HostToPad::SetMenuHeader(SetMenuHeader {
                active,
                selected_idx: p[1],
                item_count: p[2],
                scroll_offset: p[3],
                title,
            })
        }
        msg_type::SET_MENU_ITEM => {
            if p.len() < 4 {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 4,
                    actual: p.len(),
                });
            }
            if usize::from(p[0]) >= MAX_MENU_ITEMS {
                return Err(CodecError::InvalidFieldValue {
                    field: "item_idx",
                    value: p[0],
                });
            }
            let label_len = usize::from(p[2]);
            let value_len = usize::from(p[3]);
            if label_len > MAX_MENU_LABEL_LEN || value_len > MAX_MENU_VALUE_LEN {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 4 + MAX_MENU_LABEL_LEN + MAX_MENU_VALUE_LEN,
                    actual: p.len(),
                });
            }
            expect_len(p, 4 + label_len + value_len)?;
            let label = BoundedStr::from_utf8_bytes(&p[4..4 + label_len])?;
            let value = BoundedStr::from_utf8_bytes(&p[4 + label_len..4 + label_len + value_len])?;
            HostToPad::SetMenuItem(SetMenuItem {
                item_idx: p[0],
                item_flags: MenuItemFlags::from_bits_retain(p[1]),
                label,
                value,
            })
        }
        msg_type::SET_CONFIRM_OVERLAY => {
            if p.len() < 7 {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 7,
                    actual: p.len(),
                });
            }
            let active = decode_bool(p[0], "active")?;
            let style = ConfirmStyle::from_u8(p[5])?;
            let label_len = usize::from(p[6]);
            if label_len > MAX_CONFIRM_LABEL_LEN {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 7 + MAX_CONFIRM_LABEL_LEN,
                    actual: p.len(),
                });
            }
            expect_len(p, 7 + label_len)?;
            let label = BoundedStr::from_utf8_bytes(&p[7..7 + label_len])?;
            HostToPad::SetConfirmOverlay(SetConfirmOverlay {
                active,
                duration_ms: read_u16_le(p, 1),
                elapsed_ms: read_u16_le(p, 3),
                style,
                label,
            })
        }
        msg_type::SET_TOAST => {
            if p.len() < 4 {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 4,
                    actual: p.len(),
                });
            }
            let level = ToastLevel::from_u8(p[0])?;
            let text_len = usize::from(p[3]);
            if text_len > MAX_TOAST_TEXT_LEN {
                return Err(CodecError::InvalidPayloadLength {
                    expected: 4 + MAX_TOAST_TEXT_LEN,
                    actual: p.len(),
                });
            }
            expect_len(p, 4 + text_len)?;
            let text = BoundedStr::from_utf8_bytes(&p[4..4 + text_len])?;
            HostToPad::SetToast(SetToast {
                level,
                duration_ms: read_u16_le(p, 1),
                text,
            })
        }
        msg_type::ENTER_BOOTLOADER => {
            expect_len(p, 4)?;
            let guard = [p[0], p[1], p[2], p[3]];
            if guard != BOOTLOADER_GUARD {
                return Err(CodecError::InvalidBootloaderGuard);
            }
            HostToPad::EnterBootloader(EnterBootloader { guard })
        }
        other => return Err(CodecError::UnknownMessageType(other)),
    };

    Ok(HostFrame {
        flags: hdr.flags,
        seq: hdr.seq,
        msg,
    })
}

// ============================================================================
// Pad -> Host codec
// ============================================================================

/// Encode a `PadToHost` message into a freshly zero-padded 64-byte frame.
pub fn encode_pad_frame(seq: u8, flags: FrameFlags, msg: &PadToHost) -> RawFrame {
    let mut frame = [0u8; REPORT_SIZE];
    encode_pad_frame_into(seq, flags, msg, &mut frame);
    frame
}

/// Encode a `PadToHost` message into `out`, zeroing all trailing pad bytes.
/// Returns `HEADER_SIZE + payload_len`.
pub fn encode_pad_frame_into(
    seq: u8,
    flags: FrameFlags,
    msg: &PadToHost,
    out: &mut RawFrame,
) -> usize {
    out.fill(0);
    let p = &mut out[HEADER_SIZE..];
    let payload_len = match msg {
        PadToHost::PadHello(m) => {
            p[0] = m.proto_ver;
            p[1..4].copy_from_slice(&m.fw_semver);
            p[4] = m.key_count;
            p[5] = m.edge_led_count;
            p[6] = m.caps.bits();
            p[7] = clamp_brightness(m.max_brightness_cap);
            p[8] = clamp_brightness(m.curr_brightness);
            p[9] = m.pulses_per_detent;
            write_u32_le(p, 10, m.uptime_ms);
            write_u16_le(p, 14, m.boot_nonce);
            16
        }
        PadToHost::KeyEvent(m) => {
            p[0] = m.key_idx;
            p[1] = u8::from(m.pressed);
            write_u16_le(p, 2, m.held_ms);
            p[4] = m.modifiers.bits();
            5
        }
        PadToHost::EncoderDelta(m) => {
            p[0] = m.delta as u8;
            1
        }
        PadToHost::EncoderButton(m) => {
            p[0] = u8::from(m.pressed);
            write_u16_le(p, 1, m.held_ms);
            3
        }
        PadToHost::SettingChanged(m) => {
            p[0] = m.setting_id.to_u8();
            p[1] = match m.setting_id {
                SettingId::Brightness => clamp_brightness(m.value),
                SettingId::PulsesPerDetent => m.value,
            };
            2
        }
        PadToHost::Ack(m) => {
            p[0] = m.acked_seq;
            p[1] = m.acked_msg_type;
            p[2] = m.status.to_u8();
            3
        }
    };

    write_header(out, msg.msg_type(), flags, seq, payload_len);
    HEADER_SIZE + payload_len
}

/// Decode and strictly validate a 64-byte Pad -> Host frame.
pub fn decode_pad_frame(frame: &RawFrame) -> Result<PadFrame, CodecError> {
    let hdr = peek_header(frame)?;
    let p = &frame[HEADER_SIZE..HEADER_SIZE + usize::from(hdr.payload_len)];

    let msg = match hdr.msg_type {
        msg_type::PAD_HELLO => {
            expect_len(p, 16)?;
            if p[9] == 0 || p[9] > 8 {
                return Err(CodecError::InvalidFieldValue {
                    field: "pulses_per_detent",
                    value: p[9],
                });
            }
            PadToHost::PadHello(PadHello {
                proto_ver: p[0],
                fw_semver: [p[1], p[2], p[3]],
                key_count: p[4],
                edge_led_count: p[5],
                caps: PadCapabilities::from_bits_retain(p[6]),
                max_brightness_cap: clamp_brightness(p[7]),
                curr_brightness: clamp_brightness(p[8]),
                pulses_per_detent: p[9],
                uptime_ms: read_u32_le(p, 10),
                boot_nonce: read_u16_le(p, 14),
            })
        }
        msg_type::KEY_EVENT => {
            expect_len(p, 5)?;
            if usize::from(p[0]) >= KEY_COUNT {
                return Err(CodecError::InvalidFieldValue {
                    field: "key_idx",
                    value: p[0],
                });
            }
            let pressed = decode_bool(p[1], "pressed")?;
            PadToHost::KeyEvent(KeyEvent {
                key_idx: p[0],
                pressed,
                held_ms: read_u16_le(p, 2),
                modifiers: KeyModifiers::from_bits_retain(p[4]),
            })
        }
        msg_type::ENCODER_DELTA => {
            expect_len(p, 1)?;
            PadToHost::EncoderDelta(EncoderDelta { delta: p[0] as i8 })
        }
        msg_type::ENCODER_BUTTON => {
            expect_len(p, 3)?;
            let pressed = decode_bool(p[0], "pressed")?;
            PadToHost::EncoderButton(EncoderButton {
                pressed,
                held_ms: read_u16_le(p, 1),
            })
        }
        msg_type::SETTING_CHANGED => {
            expect_len(p, 2)?;
            let setting_id = SettingId::from_u8(p[0])?;
            let value = match setting_id {
                SettingId::Brightness => clamp_brightness(p[1]),
                SettingId::PulsesPerDetent => {
                    if p[1] == 0 || p[1] > 8 {
                        return Err(CodecError::InvalidFieldValue {
                            field: "pulses_per_detent",
                            value: p[1],
                        });
                    }
                    p[1]
                }
            };
            PadToHost::SettingChanged(SettingChanged { setting_id, value })
        }
        msg_type::ACK => {
            expect_len(p, 3)?;
            let status = AckStatus::from_u8(p[2])?;
            PadToHost::Ack(Ack {
                acked_seq: p[0],
                acked_msg_type: p[1],
                status,
            })
        }
        other => return Err(CodecError::UnknownMessageType(other)),
    };

    Ok(PadFrame {
        flags: hdr.flags,
        seq: hdr.seq,
        msg,
    })
}
