//! Shared firmware state, link watchdog, burn-in power policy, and IPC channels.

use core::cell::RefCell;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::Instant;
use greycode_obs_protocol::{
    clamp_brightness, Ack, AckStatus, AudioFlags, DeviceConfigFlags, FrameFlags, HostFrame,
    HostHelloFlags, HostToPad, ObsState, PadCapabilities, PadFrame, PadHello, PadToHost,
    SetAudioState, SetConfirmOverlay, SetEdgeLeds, SetKeyLeds, SetMenuHeader, SetMenuItem,
    SetSceneSlot, SetToast, SetTopBar, SettingChanged, SettingId, ToastLevel,
    DEFAULT_HEARTBEAT_TIMEOUT_MS, DEFAULT_OLED_IDLE_DIM_S, DEFAULT_OLED_IDLE_SLEEP_S,
    DEFAULT_PULSES_PER_DETENT, EDGE_LED_COUNT, KEY_COUNT, MAX_BRIGHTNESS_CAP, MAX_MENU_ITEMS,
    PROTOCOL_VERSION,
};
use portable_atomic::{AtomicBool, AtomicU8, Ordering};

use crate::board::{
    AUDIO_OSD_DURATION_MS, DEFAULT_BRIGHTNESS, DEFAULT_OLED_CONTRAST, FW_SEMVER,
    OFFLINE_BOOTLOADER_HOLD_MS, SNAPSHOT_FLUSH_TIMEOUT_MS,
};

/// USB suspend flag written by `embassy_usb::Handler::suspended`.
pub static USB_SUSPENDED: AtomicBool = AtomicBool::new(false);

/// USB configured flag written by `embassy_usb::Handler::configured`.
pub static USB_CONFIGURED: AtomicBool = AtomicBool::new(false);

/// Monotonic outbound frame sequence counter for Pad -> Host frames.
static TX_SEQ: AtomicU8 = AtomicU8::new(0);

/// Outbound queue of Pad -> Host HID frames.
pub static TX_CHANNEL: Channel<CriticalSectionRawMutex, PadFrame, 32> = Channel::new();

/// Wakes the OLED renderer immediately when visual state changes.
pub static OLED_DIRTY: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Triggers clean shutdown (blank LEDs + `"BOOTLOADER..."` OLED) -> ROM USB boot.
pub static BOOTLOADER_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Shared mutable application state protected by a critical-section mutex.
pub static APP_STATE: Mutex<CriticalSectionRawMutex, RefCell<AppState>> =
    Mutex::new(RefCell::new(AppState::new()));

/// OLED power management mode (Q5 burn-in protection).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OledPowerMode {
    Active,
    Dimmed,
    Sleeping,
}

/// Offline local maintenance menu state (accessible via FN + Key 8 when host is disconnected).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OfflineMenuState {
    pub active: bool,
    pub selected_idx: u8,
    pub editing: bool,
    pub boot_hold_active: bool,
    pub boot_hold_started_ms: u64,
    pub boot_hold_elapsed_ms: u16,
    pub pending_brightness_sync: bool,
    pub pending_detents_sync: bool,
}

impl OfflineMenuState {
    pub const ITEM_COUNT: u8 = 3;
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
            pending_brightness_sync: false,
            pending_detents_sync: false,
        }
    }
}

/// Complete firmware runtime state shared across USB, Input, LED, and OLED tasks.
pub struct AppState {
    pub host_connected: bool,
    pub last_host_rx_ms: u64,
    pub heartbeat_timeout_ms: u16,
    pub boot_nonce: u16,
    pub snapshot_in_progress: bool,
    pub snapshot_started_ms: u64,

    pub brightness: u8,
    pub pulses_per_detent: u8,
    pub oled_contrast: u8,
    pub oled_idle_dim_s: u16,
    pub oled_idle_sleep_s: u16,
    pub config_flags: DeviceConfigFlags,

    pub last_activity_ms: u64,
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
    pub const fn new() -> Self {
        Self {
            host_connected: false,
            last_host_rx_ms: 0,
            heartbeat_timeout_ms: DEFAULT_HEARTBEAT_TIMEOUT_MS,
            boot_nonce: 0x0001,
            snapshot_in_progress: false,
            snapshot_started_ms: 0,

            brightness: DEFAULT_BRIGHTNESS,
            pulses_per_detent: DEFAULT_PULSES_PER_DETENT,
            oled_contrast: DEFAULT_OLED_CONTRAST,
            oled_idle_dim_s: DEFAULT_OLED_IDLE_DIM_S,
            oled_idle_sleep_s: DEFAULT_OLED_IDLE_SLEEP_S,
            config_flags: DeviceConfigFlags::EMPTY,

            last_activity_ms: 0,
            entering_bootloader: false,

            top_bar: SetTopBar {
                obs_state: ObsState::Offline,
                status_flags: greycode_obs_protocol::TopBarFlags::EMPTY,
                fps_x10: 0,
                dropped_pct_x10: 0,
                stream_secs: 0,
                record_secs: 0,
                cpu_pct: 0,
                scene_scroll_offset: 0,
            },
            scenes: [const {
                SetSceneSlot {
                    slot_idx: 0,
                    slot_flags: greycode_obs_protocol::SceneSlotFlags::EMPTY,
                    display_num: 1,
                    name: greycode_obs_protocol::BoundedStr::new(),
                }
            }; KEY_COUNT],
            audio: SetAudioState {
                input_idx: 0,
                input_count: 0,
                audio_flags: AudioFlags::EMPTY,
                volume_db_x10: 0,
                meter_pct: 0,
                peak_pct: 0,
                name: greycode_obs_protocol::BoundedStr::new(),
            },
            audio_osd_until_ms: 0,
            key_leds: SetKeyLeds {
                rgb: [greycode_obs_protocol::Rgb::BLACK; KEY_COUNT],
                effect: [greycode_obs_protocol::LedEffect::Solid; KEY_COUNT],
            },
            edge_leds: SetEdgeLeds {
                mode: greycode_obs_protocol::EdgeLedMode::SlowPulse,
                primary: greycode_obs_protocol::Rgb::new(0x18, 0x48, 0xFF),
                secondary: greycode_obs_protocol::Rgb::BLACK,
                period_ms: 3_200,
                per_led: [greycode_obs_protocol::Rgb::BLACK; EDGE_LED_COUNT],
            },
            menu_header: SetMenuHeader {
                active: false,
                selected_idx: 0,
                item_count: 0,
                scroll_offset: 0,
                title: greycode_obs_protocol::BoundedStr::new(),
            },
            menu_items: [const {
                SetMenuItem {
                    item_idx: 0,
                    item_flags: greycode_obs_protocol::MenuItemFlags::EMPTY,
                    label: greycode_obs_protocol::BoundedStr::new(),
                    value: greycode_obs_protocol::BoundedStr::new(),
                }
            }; MAX_MENU_ITEMS],
            confirm: SetConfirmOverlay {
                active: false,
                duration_ms: 0,
                elapsed_ms: 0,
                style: greycode_obs_protocol::ConfirmStyle::Normal,
                label: greycode_obs_protocol::BoundedStr::new(),
            },
            confirm_received_ms: 0,
            toast: SetToast {
                level: ToastLevel::Clear,
                duration_ms: 0,
                text: greycode_obs_protocol::BoundedStr::new(),
            },
            toast_until_ms: 0,

            offline_menu: OfflineMenuState::new(),
        }
    }

    /// Returns `true` if a host daemon has communicated within `heartbeat_timeout_ms`.
    #[inline]
    pub fn is_link_alive(&self, now_ms: u64) -> bool {
        if !self.host_connected || !USB_CONFIGURED.load(Ordering::Acquire) {
            return false;
        }
        let timeout = u64::from(self.heartbeat_timeout_ms.max(1_000));
        now_ms.saturating_sub(self.last_host_rx_ms) <= timeout
    }

    /// Returns `true` while OLED flushing should be deferred for an atomic snapshot burst.
    #[inline]
    pub fn is_snapshot_deferring(&self, now_ms: u64) -> bool {
        self.snapshot_in_progress
            && now_ms.saturating_sub(self.snapshot_started_ms) < SNAPSHOT_FLUSH_TIMEOUT_MS
    }

    /// Record local or host user activity to wake the OLED from idle dim/sleep.
    #[inline]
    pub fn record_activity(&mut self, now_ms: u64) {
        self.last_activity_ms = now_ms;
    }

    /// Compute current OLED power state enforcing Q5 burn-in protection:
    /// - USB suspended -> Sleeping (`0xAE`).
    /// - Bootloader transition -> Active.
    /// - LIVE / REC / LIVE+REC -> NEVER dim or sleep (always Active).
    /// - IDLE / Offline -> dim after `oled_idle_dim_s`, sleep after `oled_idle_sleep_s` (`0` disables).
    pub fn oled_power_mode(&self, now_ms: u64) -> OledPowerMode {
        if USB_SUSPENDED.load(Ordering::Acquire) {
            return OledPowerMode::Sleeping;
        }
        if self.entering_bootloader {
            return OledPowerMode::Active;
        }
        if self.is_link_alive(now_ms) && self.top_bar.obs_state.is_on_air() {
            return OledPowerMode::Active;
        }

        let idle_s = now_ms.saturating_sub(self.last_activity_ms) / 1_000;
        if self.oled_idle_sleep_s > 0 && idle_s >= u64::from(self.oled_idle_sleep_s) {
            OledPowerMode::Sleeping
        } else if self.oled_idle_dim_s > 0 && idle_s >= u64::from(self.oled_idle_dim_s) {
            OledPowerMode::Dimmed
        } else {
            OledPowerMode::Active
        }
    }

    /// Build a fresh `PadHello` status packet for the host daemon.
    pub fn build_pad_hello(&self, now_ms: u64) -> PadHello {
        PadHello {
            proto_ver: PROTOCOL_VERSION,
            fw_semver: FW_SEMVER,
            key_count: KEY_COUNT as u8,
            edge_led_count: EDGE_LED_COUNT as u8,
            caps: PadCapabilities::CYRILLIC_FONT
                | PadCapabilities::LOCAL_CONFIRM_ANIM
                | PadCapabilities::OFFLINE_BOOT_MENU
                | PadCapabilities::CURRENT_CLAMP_320MA,
            max_brightness_cap: MAX_BRIGHTNESS_CAP,
            curr_brightness: clamp_brightness(self.brightness),
            pulses_per_detent: self.pulses_per_detent,
            uptime_ms: now_ms as u32,
            boot_nonce: self.boot_nonce,
        }
    }

    /// Apply an incoming validated `HostFrame` to firmware state.
    ///
    /// Returns `(send_hello, send_ack, enter_bootloader, pending_settings)`.
    pub fn apply_host_frame(&mut self, frame: &HostFrame, now_ms: u64) -> HostApplyResult {
        let mut res = HostApplyResult::default();

        self.host_connected = true;
        self.last_host_rx_ms = now_ms;
        self.offline_menu.active = false;
        self.offline_menu.editing = false;
        self.offline_menu.boot_hold_active = false;

        if frame.flags.contains(FrameFlags::SNAPSHOT_BEGIN) {
            self.snapshot_in_progress = true;
            self.snapshot_started_ms = now_ms;
        }

        let mut wake_oled = false;
        let mut visual_changed = false;

        match &frame.msg {
            HostToPad::HostHello(m) => {
                if m.heartbeat_timeout_ms >= 1_000 {
                    self.heartbeat_timeout_ms = m.heartbeat_timeout_ms;
                }
                if m.flags.contains(HostHelloFlags::REQ_PAD_HELLO) {
                    res.send_pad_hello = Some(self.build_pad_hello(now_ms));
                }
                if self.offline_menu.pending_brightness_sync {
                    self.offline_menu.pending_brightness_sync = false;
                    res.sync_brightness = Some(clamp_brightness(self.brightness));
                }
                if self.offline_menu.pending_detents_sync {
                    self.offline_menu.pending_detents_sync = false;
                    res.sync_detents = Some(self.pulses_per_detent);
                }
                wake_oled = true;
                visual_changed = true;
            }
            HostToPad::Heartbeat(_) => {
                // Heartbeat refreshes watchdog only; does NOT reset OLED idle burn-in timer!
            }
            HostToPad::SetDeviceConfig(cfg) => {
                self.brightness = clamp_brightness(cfg.brightness);
                self.pulses_per_detent = cfg.pulses_per_detent.clamp(1, 8);
                self.oled_contrast = cfg.oled_contrast;
                self.oled_idle_dim_s = cfg.oled_idle_dim_s;
                self.oled_idle_sleep_s = cfg.oled_idle_sleep_s;
                self.config_flags = cfg.flags;
                visual_changed = true;
            }
            HostToPad::SetTopBar(bar) => {
                let state_changed = self.top_bar.obs_state != bar.obs_state
                    || self.top_bar.status_flags != bar.status_flags;
                if self.top_bar != *bar {
                    self.top_bar = *bar;
                    visual_changed = true;
                }
                if state_changed || bar.obs_state.is_on_air() {
                    wake_oled = true;
                }
            }
            HostToPad::SetSceneSlot(slot) => {
                let idx = usize::from(slot.slot_idx);
                if idx < KEY_COUNT && self.scenes[idx] != *slot {
                    self.scenes[idx] = *slot;
                    visual_changed = true;
                    wake_oled = true;
                }
            }
            HostToPad::SetAudioState(audio) => {
                let show_osd = audio.audio_flags.contains(AudioFlags::SHOW_OSD);
                let major_change = self.audio.input_idx != audio.input_idx
                    || self.audio.volume_db_x10 != audio.volume_db_x10
                    || (self.audio.audio_flags.bits() & !AudioFlags::HAS_PEAK.bits())
                        != (audio.audio_flags.bits() & !AudioFlags::HAS_PEAK.bits());
                if self.audio != *audio {
                    self.audio = *audio;
                    visual_changed = true;
                }
                if show_osd {
                    self.audio_osd_until_ms = now_ms.saturating_add(AUDIO_OSD_DURATION_MS);
                    wake_oled = true;
                    visual_changed = true;
                } else if major_change {
                    wake_oled = true;
                }
            }
            HostToPad::SetKeyLeds(leds) => {
                self.key_leds = *leds;
            }
            HostToPad::SetEdgeLeds(leds) => {
                self.edge_leds = *leds;
            }
            HostToPad::SetMenuHeader(hdr) => {
                if self.menu_header != *hdr {
                    self.menu_header = *hdr;
                    visual_changed = true;
                    wake_oled = true;
                }
            }
            HostToPad::SetMenuItem(item) => {
                let idx = usize::from(item.item_idx);
                if idx < MAX_MENU_ITEMS && self.menu_items[idx] != *item {
                    self.menu_items[idx] = *item;
                    visual_changed = true;
                }
            }
            HostToPad::SetConfirmOverlay(confirm) => {
                self.confirm = *confirm;
                self.confirm_received_ms = now_ms;
                visual_changed = true;
                wake_oled = true;
            }
            HostToPad::SetToast(toast) => {
                self.toast = *toast;
                if toast.level == ToastLevel::Clear || toast.duration_ms == 0 {
                    self.toast_until_ms = 0;
                } else {
                    self.toast_until_ms = now_ms.saturating_add(u64::from(toast.duration_ms));
                }
                visual_changed = true;
                wake_oled = true;
            }
            HostToPad::EnterBootloader(cmd) => {
                if cmd.is_valid_guard() {
                    self.entering_bootloader = true;
                    res.enter_bootloader = true;
                    visual_changed = true;
                    wake_oled = true;
                } else {
                    res.ack_status = AckStatus::Rejected;
                }
            }
        }

        if frame.flags.contains(FrameFlags::SNAPSHOT_END) {
            self.snapshot_in_progress = false;
            visual_changed = true;
        }

        if wake_oled {
            self.record_activity(now_ms);
        }

        if frame.flags.contains(FrameFlags::ACK_REQ) {
            res.send_ack = Some(Ack {
                acked_seq: frame.seq,
                acked_msg_type: frame.msg.msg_type(),
                status: res.ack_status,
            });
        }

        res.signal_oled = visual_changed && !self.is_snapshot_deferring(now_ms);
        res
    }

    /// Notify state when a physical key is released so an active Hold-to-Confirm
    /// progress visual cancels immediately without waiting for host round-trip.
    pub fn on_local_key_up(&mut self, now_ms: u64) {
        self.record_activity(now_ms);
        if self.confirm.active {
            self.confirm.active = false;
        }
    }

    /// Request bootloader entry from offline maintenance menu or USB command.
    pub fn trigger_bootloader(&mut self) {
        self.entering_bootloader = true;
        self.offline_menu.boot_hold_active = false;
    }

    /// Return current interpolated Hold-to-Confirm overlay state if active (online or offline).
    pub fn active_confirm_progress(&self, now_ms: u64) -> Option<(u16, u16)> {
        if self.offline_menu.active && self.offline_menu.boot_hold_active {
            let elapsed = now_ms
                .saturating_sub(self.offline_menu.boot_hold_started_ms)
                .min(u64::from(OFFLINE_BOOTLOADER_HOLD_MS)) as u16;
            return Some((elapsed, OFFLINE_BOOTLOADER_HOLD_MS));
        }
        if self.confirm.active && self.confirm.duration_ms > 0 {
            let delta = now_ms.saturating_sub(self.confirm_received_ms);
            let elapsed = u64::from(self.confirm.elapsed_ms)
                .saturating_add(delta)
                .min(u64::from(self.confirm.duration_ms)) as u16;
            return Some((elapsed, self.confirm.duration_ms));
        }
        None
    }
}

/// Actions to execute outside the critical section after applying a `HostFrame`.
#[derive(Default)]
pub struct HostApplyResult {
    pub send_pad_hello: Option<PadHello>,
    pub send_ack: Option<Ack>,
    pub sync_brightness: Option<u8>,
    pub sync_detents: Option<u8>,
    pub enter_bootloader: bool,
    pub signal_oled: bool,
    pub ack_status: AckStatus,
}

/// Current monotonic uptime in milliseconds.
#[inline]
pub fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// Allocate the next Pad -> Host sequence number.
#[inline]
pub fn next_tx_seq() -> u8 {
    TX_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Non-blocking enqueue of a Pad -> Host message (drops oldest/ignored if host not reading).
#[inline]
pub fn enqueue_pad_msg(msg: PadToHost) {
    let frame = PadFrame::new(next_tx_seq(), FrameFlags::EMPTY, msg);
    let _ = TX_CHANNEL.try_send(frame);
}

/// Enqueue a `SettingChanged` notification if edited locally.
#[inline]
pub fn enqueue_setting_changed(setting_id: SettingId, value: u8) {
    enqueue_pad_msg(PadToHost::SettingChanged(SettingChanged {
        setting_id,
        value,
    }));
}

/// Signal the OLED task that a redraw is needed.
#[inline]
pub fn mark_oled_dirty() {
    OLED_DIRTY.signal(());
}

/// Request coordinated bootloader transition.
#[inline]
pub fn request_bootloader() {
    APP_STATE.lock(|cell| {
        cell.borrow_mut().trigger_bootloader();
    });
    mark_oled_dirty();
    BOOTLOADER_SIGNAL.signal(());
}
