//! Hardware input scanner: Key-1 bootmagic, 1 kHz debounced keys, 2 kHz Gray-code EC11,
//! and local offline Maintenance Menu navigation.

use embassy_rp::gpio::{Input, Pull};
use embassy_time::{Duration, Ticker, Timer};
use greycode_obs_protocol::{
    clamp_brightness, DeviceConfigFlags, EncoderButton, EncoderDelta, KeyEvent, KeyModifiers,
    PadToHost, SettingId, KEY_COUNT, MAX_BRIGHTNESS_CAP,
};
use portable_atomic::Ordering;

use crate::board::OFFLINE_BOOTLOADER_HOLD_MS;
use crate::state::{
    enqueue_pad_msg, enqueue_setting_changed, mark_oled_dirty, now_ms, request_bootloader,
    OfflineMenuState, APP_STATE, USB_CONFIGURED,
};

/// Eager debounce lockout window in milliseconds.
const DEBOUNCE_MS: u8 = 6;

/// Key index of Key 8 (Menu / Back).
const KEY_MENU_IDX: usize = 7;
/// Key index of Key 9 (default FN).
const KEY_FN_IDX: usize = 8;

/// 16-entry Gray-code quadrature transition table indexed by `(prev_ab << 2) | curr_ab`.
const QUAD_LUT: [i8; 16] = [0, -1, 1, 0, 1, 0, 0, -1, -1, 0, 0, 1, 0, 1, -1, 0];

/// Startup bootmagic check on Key 1 (`GP2`, active-low).
///
/// If Key 1 is held low continuously for 50 ms at boot, immediately enters RP2040 ROM
/// USB mass-storage bootloader (`RPI-RP2`) for brick-proof case-closed UF2 recovery.
pub async fn check_bootmagic_key1(
    key1_pin: embassy_rp::Peri<'static, embassy_rp::peripherals::PIN_2>,
) -> Input<'static> {
    let key1 = Input::new(key1_pin, Pull::Up);
    // Allow internal pull-up to settle before sampling.
    Timer::after_millis(2).await;

    if key1.is_low() {
        let mut held_low = true;
        for _ in 0..50 {
            Timer::after_millis(1).await;
            if key1.is_high() {
                held_low = false;
                break;
            }
        }
        if held_low {
            embassy_rp::rom_data::reset_to_usb_boot(0, 0);
        }
    }

    key1
}

/// Bundled input pins matching `board.rs` / `board.toml`.
pub struct InputPins {
    pub keys: [Input<'static>; KEY_COUNT],
    pub enc_push: Input<'static>,
    pub enc_a: Input<'static>,
    pub enc_b: Input<'static>,
}

#[derive(Copy, Clone)]
struct DebouncedButton {
    pressed: bool,
    cooldown_ms: u8,
    pressed_since_ms: u64,
}

impl DebouncedButton {
    const fn new() -> Self {
        Self {
            pressed: false,
            cooldown_ms: 0,
            pressed_since_ms: 0,
        }
    }

    /// Update state at 1 kHz with eager transition + `DEBOUNCE_MS` lockout.
    /// Returns `Some((pressed, held_ms))` on a clean edge transition.
    fn poll(&mut self, raw_pressed: bool, now: u64) -> Option<(bool, u16)> {
        if self.cooldown_ms > 0 {
            self.cooldown_ms -= 1;
            return None;
        }
        if raw_pressed != self.pressed {
            self.pressed = raw_pressed;
            self.cooldown_ms = DEBOUNCE_MS;
            if raw_pressed {
                self.pressed_since_ms = now;
                Some((true, 0))
            } else {
                let held = now
                    .saturating_sub(self.pressed_since_ms)
                    .min(u64::from(u16::MAX)) as u16;
                Some((false, held))
            }
        } else {
            None
        }
    }
}

#[inline]
fn sample_ab(a: &Input<'static>, b: &Input<'static>) -> u8 {
    let bit_a = u8::from(a.is_low());
    let bit_b = u8::from(b.is_low());
    (bit_a << 1) | bit_b
}

/// Handle a debounced key edge in online or offline mode.
fn handle_key_edge(
    key_idx: usize,
    pressed: bool,
    held_ms: u16,
    fn_currently_held: bool,
    knob_held: bool,
    now: u64,
) {
    let mut forward_to_host = false;

    APP_STATE.lock(|cell| {
        let mut s = cell.borrow_mut();
        s.record_activity(now);

        if s.entering_bootloader {
            return;
        }

        if s.is_link_alive(now) {
            if !pressed {
                s.on_local_key_up(now);
            }
            forward_to_host = true;
            return;
        }

        // Offline / No Daemon Link mode:
        // FN (Key 9) + Key 8 toggles the local Maintenance Menu.
        if pressed && key_idx == KEY_MENU_IDX && fn_currently_held {
            s.offline_menu.active = !s.offline_menu.active;
            s.offline_menu.editing = false;
            s.offline_menu.boot_hold_active = false;
            s.offline_menu.boot_hold_elapsed_ms = 0;
            return;
        }

        if s.offline_menu.active {
            if key_idx == KEY_MENU_IDX && pressed {
                if s.offline_menu.boot_hold_active {
                    s.offline_menu.boot_hold_active = false;
                    s.offline_menu.boot_hold_elapsed_ms = 0;
                } else if s.offline_menu.editing {
                    s.offline_menu.editing = false;
                } else {
                    s.offline_menu.active = false;
                }
            } else if key_idx == 0
                && s.offline_menu.selected_idx == OfflineMenuState::ITEM_BOOTLOADER
            {
                // Allow Key 1 as an alternate hold trigger when Bootloader item is selected
                // (useful on boards where EC11 encoder is not soldered yet).
                if pressed {
                    s.offline_menu.boot_hold_active = true;
                    s.offline_menu.boot_hold_started_ms = now;
                    s.offline_menu.boot_hold_elapsed_ms = 0;
                } else {
                    s.offline_menu.boot_hold_active = false;
                    s.offline_menu.boot_hold_elapsed_ms = 0;
                }
            }
            return;
        }

        // If USB is configured and offline menu is closed, still forward key events
        // so host daemon sees presses immediately on connect/wake.
        if USB_CONFIGURED.load(Ordering::Acquire) {
            forward_to_host = true;
        }
    });

    mark_oled_dirty();

    if forward_to_host {
        let modifiers = if knob_held {
            KeyModifiers::KNOB_HELD
        } else {
            KeyModifiers::EMPTY
        };
        enqueue_pad_msg(PadToHost::KeyEvent(KeyEvent {
            key_idx: key_idx as u8,
            pressed,
            held_ms,
            modifiers,
        }));
    }
}

/// Handle a debounced encoder push button edge in online or offline mode.
fn handle_enc_button_edge(pressed: bool, held_ms: u16, now: u64) {
    let mut forward_to_host = false;

    APP_STATE.lock(|cell| {
        let mut s = cell.borrow_mut();
        s.record_activity(now);

        if s.entering_bootloader {
            return;
        }

        if s.is_link_alive(now) {
            forward_to_host = true;
            return;
        }

        if s.offline_menu.active {
            match s.offline_menu.selected_idx {
                OfflineMenuState::ITEM_BRIGHTNESS | OfflineMenuState::ITEM_DETENTS => {
                    if pressed {
                        s.offline_menu.editing = !s.offline_menu.editing;
                    }
                }
                OfflineMenuState::ITEM_BOOTLOADER => {
                    if pressed {
                        s.offline_menu.boot_hold_active = true;
                        s.offline_menu.boot_hold_started_ms = now;
                        s.offline_menu.boot_hold_elapsed_ms = 0;
                    } else {
                        s.offline_menu.boot_hold_active = false;
                        s.offline_menu.boot_hold_elapsed_ms = 0;
                    }
                }
                _ => {}
            }
            return;
        }

        if USB_CONFIGURED.load(Ordering::Acquire) {
            forward_to_host = true;
        }
    });

    mark_oled_dirty();

    if forward_to_host {
        enqueue_pad_msg(PadToHost::EncoderButton(EncoderButton { pressed, held_ms }));
    }
}

/// Handle encoder detent delta in online or offline mode.
fn handle_enc_delta(delta: i8, now: u64) {
    if delta == 0 {
        return;
    }

    let mut forward_to_host = false;
    let mut changed_setting: Option<(SettingId, u8)> = None;

    APP_STATE.lock(|cell| {
        let mut s = cell.borrow_mut();
        s.record_activity(now);

        if s.entering_bootloader {
            return;
        }

        if s.is_link_alive(now) {
            forward_to_host = true;
            return;
        }

        if s.offline_menu.active {
            if s.offline_menu.boot_hold_active {
                return;
            }
            if s.offline_menu.editing {
                match s.offline_menu.selected_idx {
                    OfflineMenuState::ITEM_BRIGHTNESS => {
                        let next = (i16::from(s.brightness) + i16::from(delta) * 8)
                            .clamp(0, i16::from(MAX_BRIGHTNESS_CAP))
                            as u8;
                        let clamped = clamp_brightness(next);
                        if clamped != s.brightness {
                            s.brightness = clamped;
                            s.offline_menu.pending_brightness_sync = true;
                            changed_setting = Some((SettingId::Brightness, clamped));
                        }
                    }
                    OfflineMenuState::ITEM_DETENTS => {
                        let next =
                            (i16::from(s.pulses_per_detent) + i16::from(delta)).clamp(1, 8) as u8;
                        if next != s.pulses_per_detent {
                            s.pulses_per_detent = next;
                            s.offline_menu.pending_detents_sync = true;
                            changed_setting = Some((SettingId::PulsesPerDetent, next));
                        }
                    }
                    _ => {}
                }
            } else {
                let count = i16::from(OfflineMenuState::ITEM_COUNT);
                let next = (i16::from(s.offline_menu.selected_idx) + i16::from(delta))
                    .rem_euclid(count) as u8;
                s.offline_menu.selected_idx = next;
            }
            return;
        }

        if USB_CONFIGURED.load(Ordering::Acquire) {
            forward_to_host = true;
        }
    });

    mark_oled_dirty();

    if let Some((id, val)) = changed_setting {
        if USB_CONFIGURED.load(Ordering::Acquire) {
            enqueue_setting_changed(id, val);
        }
    }

    if forward_to_host {
        enqueue_pad_msg(PadToHost::EncoderDelta(EncoderDelta { delta }));
    }
}

/// 2 kHz EC11 quadrature + 1 kHz direct key & push-button scanner task.
#[embassy_executor::task]
pub async fn input_scan_task(pins: InputPins) -> ! {
    let mut keys = [DebouncedButton::new(); KEY_COUNT];
    let mut enc_btn = DebouncedButton::new();

    let mut prev_ab = sample_ab(&pins.enc_a, &pins.enc_b);
    let mut edge_accum: i16 = 0;
    let mut half_ms_toggle = false;

    let mut ticker = Ticker::every(Duration::from_micros(500));

    loop {
        ticker.next().await;

        let now = now_ms();

        // --- 2 kHz Gray-code quadrature sampling on GP12 / GP13 ---
        let curr_ab = sample_ab(&pins.enc_a, &pins.enc_b);
        if curr_ab != prev_ab {
            let step = QUAD_LUT[usize::from((prev_ab << 2) | curr_ab)];
            prev_ab = curr_ab;
            if step != 0 {
                edge_accum = edge_accum.saturating_add(i16::from(step));

                let (ppd, invert) = APP_STATE.lock(|cell| {
                    let s = cell.borrow();
                    (
                        i16::from(s.pulses_per_detent.clamp(1, 8)),
                        s.config_flags.contains(DeviceConfigFlags::ENCODER_INVERT),
                    )
                });

                let mut detents: i8 = 0;
                while edge_accum >= ppd {
                    edge_accum -= ppd;
                    detents = detents.saturating_add(1);
                }
                while edge_accum <= -ppd {
                    edge_accum += ppd;
                    detents = detents.saturating_sub(1);
                }

                if detents != 0 {
                    let signed = if invert {
                        detents.saturating_neg()
                    } else {
                        detents
                    };
                    handle_enc_delta(signed, now);
                }
            }
        }

        // --- 1 kHz direct key & encoder push scan ---
        half_ms_toggle = !half_ms_toggle;
        if !half_ms_toggle {
            continue;
        }

        // Sample encoder push first so key events see fresh `KNOB_HELD` modifier.
        if let Some((pressed, held_ms)) = enc_btn.poll(pins.enc_push.is_low(), now) {
            handle_enc_button_edge(pressed, held_ms, now);
        }

        // Sample all 9 direct active-low keys (GP2..=GP10).
        // Update FN state first if Key 9 transitions on the same tick.
        let mut transitions = [None; KEY_COUNT];
        for (i, pin) in pins.keys.iter().enumerate() {
            transitions[i] = keys[i].poll(pin.is_low(), now);
        }

        let fn_held = keys[KEY_FN_IDX].pressed;
        let knob_held = enc_btn.pressed;

        for (i, edge) in transitions.iter().enumerate() {
            if let Some((pressed, held_ms)) = *edge {
                handle_key_edge(i, pressed, held_ms, fn_held, knob_held, now);
            }
        }

        // Advance offline bootloader 1500 ms Hold-to-Confirm timer when active.
        let mut boot_commit = false;
        APP_STATE.lock(|cell| {
            let mut s = cell.borrow_mut();
            if s.offline_menu.active && s.offline_menu.boot_hold_active && !s.entering_bootloader {
                let elapsed =
                    now.saturating_sub(s.offline_menu.boot_hold_started_ms)
                        .min(u64::from(OFFLINE_BOOTLOADER_HOLD_MS)) as u16;
                s.offline_menu.boot_hold_elapsed_ms = elapsed;
                if elapsed >= OFFLINE_BOOTLOADER_HOLD_MS {
                    boot_commit = true;
                }
            }
        });

        if boot_commit {
            request_bootloader();
        }
    }
}
