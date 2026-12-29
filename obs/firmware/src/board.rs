#![allow(dead_code, unused_imports)]
//! Hardware pinout and power-budget constants for Greycode Rev 1 PCB.
//!
//! Ground truth: `../../board.toml` (verified in CI by `obs/tools/check_obs_pins.py`).

pub use greycode_obs_protocol::{
    EDGE_LED_COUNT, KEY_COUNT, MAX_BRIGHTNESS_CAP, TOTAL_LED_COUNT, USB_PID, USB_VID,
};

/// Direct active-low MX key GPIOs in row-major order (Keys 1..=9).
/// Row 0 (back): GP2, GP3, GP4
/// Row 1 (mid):  GP5, GP6, GP7
/// Row 2 (front): GP8, GP9, GP10 (Key 9 = default FN)
pub const KEY_PINS: [u8; 9] = [2, 3, 4, 5, 6, 7, 8, 9, 10];

/// Rotary encoder EC11E18244AU push switch GPIO (active-low).
pub const ENC_PUSH_PIN: u8 = 11;
/// Rotary encoder EC11E18244AU channel A GPIO.
pub const ENC_A_PIN: u8 = 12;
/// Rotary encoder EC11E18244AU channel B GPIO.
pub const ENC_B_PIN: u8 = 13;

/// 1.3" SH1106 128x64 OLED I2C1 SDA GPIO (external 4.7k pull-up on PCB).
pub const OLED_SDA_PIN: u8 = 14;
/// 1.3" SH1106 128x64 OLED I2C1 SCL GPIO (external 4.7k pull-up on PCB).
pub const OLED_SCL_PIN: u8 = 15;

/// Single-wire SK6812 RGB LED chain GPIO (via 74LVC1T45 3.3V->5V level shifter).
/// LEDs 0..=8: SK6812MINI-E (keys, row-major); LEDs 9..=14: SK6812 SIDE-A (front edge, L->R).
pub const LED_DATA_PIN: u8 = 16;

/// USB descriptor metadata.
pub const USB_MANUFACTURER: &str = "worxbend";
pub const USB_PRODUCT: &str = "greycode-obs";

/// Firmware semantic version reported in `PadHello`.
pub const FW_SEMVER: [u8; 3] = [0, 1, 0];

/// On-board QSPI flash capacity (`W25Q128JVSIQ` = 16 MiB).
pub const FLASH_SIZE: usize = 16 * 1024 * 1024;

/// SH1106 OLED bus parameters.
pub const OLED_I2C_ADDR: u8 = 0x3C;
pub const OLED_I2C_FREQ_HZ: u32 = 400_000;
pub const OLED_COL_OFFSET: u8 = 2;
pub const OLED_WIDTH: usize = 128;
pub const OLED_HEIGHT: usize = 64;
pub const OLED_PAGES: usize = 8;

/// Dynamic per-frame current cap for the 500 mA `nSMD050` PTC polyfuse.
///
/// Non-LED load <= 100 mA; LED budget = 320 mA (15 mA quiescent + 305 mA active).
/// At conservative 15 mA per channel @ 255: `(305 * 255) / 15 = 5185`.
pub const MAX_LED_CHANNEL_SUM: u32 = 5_185;

/// Default startup brightness (hard-clamped <= `MAX_BRIGHTNESS_CAP`).
pub const DEFAULT_BRIGHTNESS: u8 = 112;
/// Default SH1106 contrast register value.
pub const DEFAULT_OLED_CONTRAST: u8 = 207;
/// Offline maintenance menu bootloader hold duration (ms).
pub const OFFLINE_BOOTLOADER_HOLD_MS: u16 = 1_500;
/// Q2: Duration (ms) of transient volume/mute OSD banner on knob turn/mute.
pub const AUDIO_OSD_DURATION_MS: u64 = 2_000;
/// Maximum time (ms) to hold OLED flush while waiting for `SNAPSHOT_END`.
pub const SNAPSHOT_FLUSH_TIMEOUT_MS: u64 = 100;
