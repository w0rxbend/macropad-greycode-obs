#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "std")]
extern crate std;

pub mod messages;
pub mod text;
pub mod types;

pub use messages::{
    decode_host_frame, decode_pad_frame, encode_host_frame, encode_pad_frame, msg_type,
    peek_header, Ack, EncoderButton, EncoderDelta, EnterBootloader, Heartbeat, HostFrame,
    HostHello, HostToPad, KeyEvent, PadFrame, PadHello, PadToHost, SetAudioState,
    SetConfirmOverlay, SetDeviceConfig, SetEdgeLeds, SetKeyLeds, SetMenuHeader, SetMenuItem,
    SetSceneSlot, SetToast, SetTopBar, SettingChanged,
};
pub use text::{is_supported_char, BoundedStr};
pub use types::{
    clamp_brightness, AckStatus, AudioFlags, CodecError, ConfirmStyle, DeviceConfigFlags,
    EdgeLedMode, FrameFlags, FrameHeader, HostHelloFlags, KeyModifiers, LedEffect, MenuItemFlags,
    ObsState, PadCapabilities, RawFrame, Rgb, SceneSlotFlags, SettingId, ToastLevel, TopBarFlags,
    BOOTLOADER_GUARD, DEFAULT_HEARTBEAT_TIMEOUT_MS, DEFAULT_OLED_IDLE_DIM_S,
    DEFAULT_OLED_IDLE_SLEEP_S, DEFAULT_PULSES_PER_DETENT, EDGE_LED_COUNT, HEADER_SIZE, HID_USAGE,
    HID_USAGE_PAGE, KEY_COUNT, MAX_AUDIO_NAME_LEN, MAX_BRIGHTNESS_CAP, MAX_CONFIRM_LABEL_LEN,
    MAX_MENU_ITEMS, MAX_MENU_LABEL_LEN, MAX_MENU_TITLE_LEN, MAX_MENU_VALUE_LEN, MAX_PAYLOAD_LEN,
    MAX_SCENE_NAME_LEN, MAX_TOAST_TEXT_LEN, PROTOCOL_MAGIC, PROTOCOL_VERSION, REPORT_SIZE,
    TOTAL_LED_COUNT, USB_PID, USB_VID, VOLUME_NEG_INF_DB_X10,
};
