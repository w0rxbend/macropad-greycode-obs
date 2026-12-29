//! Host simulator that executes the exact RP2040 firmware OLED renderer
//! (`obs/firmware/src/oled/{font,render,menu}.rs`) and writes 128x64 raw 1-bit
//! framebuffer snapshots (`*.bin`, 1024 bytes SH1106 page format) to an output directory.

#![allow(dead_code, unused_imports)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use greycode_obs_protocol::{
    AudioFlags, BoundedStr, ConfirmStyle, DeviceConfigFlags, EdgeLedMode, LedEffect, MenuItemFlags,
    ObsState, Rgb, SceneSlotFlags, SetAudioState, SetConfirmOverlay, SetEdgeLeds, SetKeyLeds,
    SetMenuHeader, SetMenuItem, SetSceneSlot, SetToast, SetTopBar, ToastLevel, TopBarFlags,
    DEFAULT_HEARTBEAT_TIMEOUT_MS, DEFAULT_OLED_IDLE_DIM_S, DEFAULT_OLED_IDLE_SLEEP_S,
    DEFAULT_PULSES_PER_DETENT, EDGE_LED_COUNT, KEY_COUNT, MAX_MENU_ITEMS,
};

mod portable_atomic {
    pub use std::sync::atomic::Ordering;
}

#[path = "../../firmware/src/board.rs"]
mod board;

mod state {
    use std::sync::atomic::{AtomicBool, Ordering};

    use greycode_obs_protocol::{
        AudioFlags, BoundedStr, ConfirmStyle, DeviceConfigFlags, EdgeLedMode, LedEffect, ObsState,
        Rgb, SceneSlotFlags, SetAudioState, SetConfirmOverlay, SetEdgeLeds, SetKeyLeds,
        SetMenuHeader, SetMenuItem, SetSceneSlot, SetToast, SetTopBar, ToastLevel, TopBarFlags,
        DEFAULT_HEARTBEAT_TIMEOUT_MS, DEFAULT_OLED_IDLE_DIM_S, DEFAULT_OLED_IDLE_SLEEP_S,
        DEFAULT_PULSES_PER_DETENT, EDGE_LED_COUNT, KEY_COUNT, MAX_MENU_ITEMS,
    };

    use crate::board::{DEFAULT_BRIGHTNESS, DEFAULT_OLED_CONTRAST, OFFLINE_BOOTLOADER_HOLD_MS};

    pub static USB_CONFIGURED: AtomicBool = AtomicBool::new(true);

    pub struct OfflineMenuState {
        pub active: bool,
        pub selected_idx: u8,
        pub editing: bool,
        pub boot_hold_active: bool,
        pub boot_hold_started_ms: u64,
        pub boot_hold_elapsed_ms: u16,
    }

    impl OfflineMenuState {
        pub const ITEM_BRIGHTNESS: u8 = 0;
        pub const ITEM_DETENTS: u8 = 1;
        pub const ITEM_BOOTLOADER: u8 = 2;

        pub const fn new() -> Self {
            Self {
                active: false,
                selected_idx: 0,
                editing: false,
                boot_hold_active: false,
                boot_hold_started_ms: 0,
                boot_hold_elapsed_ms: 0,
            }
        }
    }

    pub struct AppState {
        pub host_connected: bool,
        pub last_host_rx_ms: u64,
        pub heartbeat_timeout_ms: u16,
        pub brightness: u8,
        pub pulses_per_detent: u8,
        pub oled_contrast: u8,
        pub oled_idle_dim_s: u16,
        pub oled_idle_sleep_s: u16,
        pub config_flags: DeviceConfigFlags,
        pub entering_bootloader: bool,
        pub top_bar: SetTopBar,
        pub scenes: [SetSceneSlot; KEY_COUNT],
        pub audio: SetAudioState,
        pub audio_osd_until_ms: u64,
        pub key_leds: SetKeyLeds,
        pub edge_leds: SetEdgeLeds,
        pub menu_header: SetMenuHeader,
        pub menu_items: [SetMenuItem; MAX_MENU_ITEMS],
        pub confirm: SetConfirmOverlay,
        pub confirm_received_ms: u64,
        pub toast: SetToast,
        pub toast_until_ms: u64,
        pub offline_menu: OfflineMenuState,
    }

    impl AppState {
        pub fn new() -> Self {
            Self {
                host_connected: true,
                last_host_rx_ms: 1_000,
                heartbeat_timeout_ms: DEFAULT_HEARTBEAT_TIMEOUT_MS,
                brightness: DEFAULT_BRIGHTNESS,
                pulses_per_detent: DEFAULT_PULSES_PER_DETENT,
                oled_contrast: DEFAULT_OLED_CONTRAST,
                oled_idle_dim_s: DEFAULT_OLED_IDLE_DIM_S,
                oled_idle_sleep_s: DEFAULT_OLED_IDLE_SLEEP_S,
                config_flags: DeviceConfigFlags::EMPTY,
                entering_bootloader: false,
                top_bar: SetTopBar {
                    obs_state: ObsState::Idle,
                    status_flags: TopBarFlags::EMPTY,
                    fps_x10: 600,
                    dropped_pct_x10: 0,
                    stream_secs: 0,
                    record_secs: 0,
                    cpu_pct: 12,
                    scene_scroll_offset: 0,
                },
                scenes: core::array::from_fn(|i| SetSceneSlot {
                    slot_idx: i as u8,
                    slot_flags: SceneSlotFlags::EMPTY,
                    display_num: (i + 1) as u8,
                    name: BoundedStr::new(),
                }),
                audio: SetAudioState {
                    input_idx: 0,
                    input_count: 0,
                    audio_flags: AudioFlags::EMPTY,
                    volume_db_x10: 0,
                    meter_pct: 0,
                    peak_pct: 0,
                    name: BoundedStr::new(),
                },
                audio_osd_until_ms: 0,
                key_leds: SetKeyLeds {
                    rgb: [Rgb::BLACK; KEY_COUNT],
                    effect: [LedEffect::Solid; KEY_COUNT],
                },
                edge_leds: SetEdgeLeds {
                    mode: EdgeLedMode::Solid,
                    primary: Rgb::BLACK,
                    secondary: Rgb::BLACK,
                    period_ms: 0,
                    per_led: [Rgb::BLACK; EDGE_LED_COUNT],
                },
                menu_header: SetMenuHeader {
                    active: false,
                    selected_idx: 0,
                    item_count: 0,
                    scroll_offset: 0,
                    title: BoundedStr::new(),
                },
                menu_items: core::array::from_fn(|i| SetMenuItem {
                    item_idx: i as u8,
                    item_flags: greycode_obs_protocol::MenuItemFlags::EMPTY,
                    label: BoundedStr::new(),
                    value: BoundedStr::new(),
                }),
                confirm: SetConfirmOverlay {
                    active: false,
                    duration_ms: 0,
                    elapsed_ms: 0,
                    style: ConfirmStyle::Normal,
                    label: BoundedStr::new(),
                },
                confirm_received_ms: 0,
                toast: SetToast {
                    level: ToastLevel::Clear,
                    duration_ms: 0,
                    text: BoundedStr::new(),
                },
                toast_until_ms: 0,
                offline_menu: OfflineMenuState::new(),
            }
        }

        pub fn is_link_alive(&self, now_ms: u64) -> bool {
            if !self.host_connected || !USB_CONFIGURED.load(Ordering::Acquire) {
                return false;
            }
            now_ms.saturating_sub(self.last_host_rx_ms) <= u64::from(self.heartbeat_timeout_ms)
        }

        pub fn active_confirm_progress(&self, now_ms: u64) -> Option<(u16, u16)> {
            if self.offline_menu.boot_hold_active {
                return Some((
                    self.offline_menu.boot_hold_elapsed_ms,
                    OFFLINE_BOOTLOADER_HOLD_MS,
                ));
            }
            if !self.confirm.active || self.confirm.duration_ms == 0 {
                return None;
            }
            let extra = now_ms.saturating_sub(self.confirm_received_ms);
            let total = (u64::from(self.confirm.elapsed_ms) + extra)
                .min(u64::from(self.confirm.duration_ms)) as u16;
            Some((total, self.confirm.duration_ms))
        }
    }
}

#[path = "../../firmware/src/oled/font.rs"]
pub mod oled_font;
#[path = "../../firmware/src/oled/menu.rs"]
pub mod oled_menu;
#[path = "../../firmware/src/oled/render.rs"]
pub mod oled_render;

mod oled {
    pub use crate::oled_font as font;
    pub use crate::oled_menu as menu;
    pub use crate::oled_render as render;
}

use oled::render::{render_ui, Framebuffer};
use state::{AppState, USB_CONFIGURED};

fn populate_live_scenes(st: &mut AppState) {
    let entries: [(&str, SceneSlotFlags); 7] = [
        (
            "Camera",
            SceneSlotFlags::PRESENT | SceneSlotFlags::IS_PROGRAM,
        ),
        ("Screen+Cam", SceneSlotFlags::PRESENT),
        (
            "Code / IDE",
            SceneSlotFlags::PRESENT | SceneSlotFlags::IS_PREVIEW,
        ),
        ("Slides", SceneSlotFlags::PRESENT),
        ("BRB", SceneSlotFlags::PRESENT),
        ("Ending", SceneSlotFlags::PRESENT),
        ("Chat", SceneSlotFlags::PRESENT),
    ];
    for (i, (name, flags)) in entries.iter().enumerate() {
        st.scenes[i] = SetSceneSlot {
            slot_idx: i as u8,
            slot_flags: *flags,
            display_num: (i + 1) as u8,
            name: BoundedStr::from_str_lossy(name),
        };
    }
}

fn live_base_state() -> AppState {
    let mut st = AppState::new();
    st.top_bar = SetTopBar {
        obs_state: ObsState::Live,
        status_flags: TopBarFlags::STREAMING | TopBarFlags::STUDIO_MODE,
        fps_x10: 600,
        dropped_pct_x10: 0,
        stream_secs: 1_845,
        record_secs: 0,
        cpu_pct: 18,
        scene_scroll_offset: 0,
    };
    populate_live_scenes(&mut st);
    st.audio = SetAudioState {
        input_idx: 0,
        input_count: 4,
        audio_flags: AudioFlags::HAS_AUDIO | AudioFlags::HAS_PEAK,
        volume_db_x10: -60,
        meter_pct: 79,
        peak_pct: 64,
        name: BoundedStr::from_str_lossy("Mic/Aux"),
    };
    st
}

fn write_snapshot(out_dir: &Path, name: &str, st: &AppState, now_ms: u64) {
    let mut fb = Framebuffer::new();
    render_ui(&mut fb, st, now_ms);
    let path = out_dir.join(format!("{name}.bin"));
    fs::write(&path, fb.pages).expect("write snapshot bin");
}

fn main() {
    let out_dir = env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("docs/images/raw"));
    fs::create_dir_all(&out_dir).expect("create output dir");

    let now_ms = 2_000;
    USB_CONFIGURED.store(true, std::sync::atomic::Ordering::Release);

    // 1. Live Broadcast + Studio Mode (Program + Preview + Vertical Volume + Live Peak Tick)
    let st_live = live_base_state();
    write_snapshot(&out_dir, "oled-live-normal", &st_live, now_ms);

    // 2. Knob Volume OSD Banner (2s transient overlay on knob turn)
    let mut st_osd = live_base_state();
    st_osd.audio.volume_db_x10 = -45;
    st_osd.audio.meter_pct = 84;
    st_osd.audio.peak_pct = 72;
    st_osd.audio_osd_until_ms = now_ms + 1_500;
    write_snapshot(&out_dir, "oled-volume-osd", &st_osd, now_ms);

    // 3. FN + Knob Audio Input Switcher
    let mut st_audio = live_base_state();
    st_audio.top_bar.status_flags |= TopBarFlags::FN_HELD;
    st_audio.audio = SetAudioState {
        input_idx: 1,
        input_count: 4,
        audio_flags: AudioFlags::HAS_AUDIO | AudioFlags::HAS_PEAK | AudioFlags::SWITCHER_OVERLAY,
        volume_db_x10: -95,
        meter_pct: 69,
        peak_pct: 52,
        name: BoundedStr::from_str_lossy("Desktop Audio"),
    };
    write_snapshot(&out_dir, "oled-audio-switcher", &st_audio, now_ms);

    // 4. Hold-to-Confirm Safety Modal (FN + Key 7 Stream Stop, 58% progress)
    let mut st_confirm = live_base_state();
    st_confirm.top_bar.status_flags |= TopBarFlags::FN_HELD;
    st_confirm.confirm = SetConfirmOverlay {
        active: true,
        duration_ms: 1_200,
        elapsed_ms: 700,
        style: ConfirmStyle::Danger,
        label: BoundedStr::from_str_lossy("END LIVE STREAM"),
    };
    st_confirm.confirm_received_ms = now_ms;
    write_snapshot(&out_dir, "oled-hold-confirm", &st_confirm, now_ms);

    // 5. Structured OLED Menu (FN + Key 8)
    let mut st_menu = live_base_state();
    st_menu.menu_header = SetMenuHeader {
        active: true,
        selected_idx: 1,
        item_count: 6,
        scroll_offset: 0,
        title: BoundedStr::from_str_lossy("MENU"),
    };
    let items: [(&str, &str, MenuItemFlags); 6] = [
        (
            "Audio Inputs",
            "",
            MenuItemFlags::ENABLED | MenuItemFlags::SUBMENU,
        ),
        (
            "Stream",
            "LIVE",
            MenuItemFlags::ENABLED | MenuItemFlags::DANGER,
        ),
        ("Recording", "OFF", MenuItemFlags::ENABLED),
        (
            "Studio Mode",
            "ON",
            MenuItemFlags::ENABLED | MenuItemFlags::CHECKED,
        ),
        ("LED Bright", "70%", MenuItemFlags::ENABLED),
        (
            "Bootloader",
            "HOLD",
            MenuItemFlags::ENABLED | MenuItemFlags::DANGER,
        ),
    ];
    for (i, (label, val, flags)) in items.iter().enumerate() {
        st_menu.menu_items[i] = SetMenuItem {
            item_idx: i as u8,
            item_flags: *flags,
            label: BoundedStr::from_str_lossy(label),
            value: BoundedStr::from_str_lossy(val),
        };
    }
    write_snapshot(&out_dir, "oled-menu", &st_menu, now_ms);

    // 6. Offline / Waiting for Daemon
    let mut st_offline = AppState::new();
    st_offline.host_connected = false;
    write_snapshot(&out_dir, "oled-offline", &st_offline, now_ms);
}
