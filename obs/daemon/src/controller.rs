use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use greycode_obs_protocol::{
    clamp_brightness, AudioFlags, BoundedStr, ConfirmStyle, DeviceConfigFlags, EdgeLedMode,
    KeyEvent, LedEffect, MenuItemFlags, ObsState, PadToHost, Rgb, SceneSlotFlags, SetAudioState,
    SetConfirmOverlay, SetDeviceConfig, SetEdgeLeds, SetKeyLeds, SetMenuHeader, SetMenuItem,
    SetSceneSlot, SetToast, SetTopBar, SettingId, ToastLevel, TopBarFlags, EDGE_LED_COUNT,
    KEY_COUNT, MAX_MENU_ITEMS,
};

use crate::config::{
    AudioMode, Config, EdgeStateStyle, FnMode, KeyAction, KnobFnPush, KnobFnTurn, KnobPushAction,
    StudioModeBehavior,
};
use crate::domain::{
    db_to_obs_meter_pct, db_to_wire_x10, step_volume_db, Action, AudioInputState, Event,
    ObsCommand, ObsConnectionState, ObsEvent, ObsSnapshot, ObsStatsSample, PadView,
};

const FAST_SPIN_THRESHOLD_MS: u64 = 45;
const VOLUME_COALESCE_INTERVAL_MS: u64 = 50; // ~20 Hz outbound gate
const VOLUME_ECHO_GUARD_MS: u64 = 250;
const STUDIO_PENDING_PREVIEW_TTL_MS: u64 = 500;
const STUDIO_IN_FLIGHT_TTL_MS: u64 = 1500;
const DROPPED_WINDOW_MS: u64 = 3000;
const BOOTLOADER_CONFIRM_MS: u64 = 1500;
const MENU_VISIBLE_ROWS: usize = 5;
const SCENE_VISIBLE_ROWS: usize = 6;
const BRIGHTNESS_STEP: u8 = 8;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ConfirmTrigger {
    Key(u8),
    EncoderButton,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ConfirmedAction {
    ToggleStream,
    ToggleRecord,
    EnterBootloader,
}

#[derive(Clone, Debug)]
struct ConfirmState {
    trigger: ConfirmTrigger,
    action: ConfirmedAction,
    started_at_ms: u64,
    duration_ms: u16,
    style: ConfirmStyle,
    label: String,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum MenuScreen {
    Root,
    AudioInputs,
}

#[derive(Clone, Debug)]
struct MenuState {
    screen: MenuScreen,
    selected_idx: usize,
    scroll_offset: usize,
    editing_brightness: bool,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            screen: MenuScreen::Root,
            selected_idx: 0,
            scroll_offset: 0,
            editing_brightness: false,
        }
    }
}

/// Pure, zero-I/O broadcast controller state machine.
pub struct Controller {
    config: Arc<Config>,
    obs_conn: ObsConnectionState,
    pad_connected: bool,
    last_boot_nonce: Option<u16>,

    // Live adjustable hardware overrides (initialized from config)
    live_brightness: u8,
    live_pulses_per_detent: u8,

    // OBS state
    scene_collection: Option<String>,
    scenes: Vec<String>,
    program_scene: Option<String>,
    preview_scene: Option<String>,
    studio_mode: bool,
    streaming: bool,
    stream_reconnecting: bool,
    stream_secs: u32,
    recording: bool,
    record_paused: bool,
    record_secs: u32,
    replay_buffer_available: bool,
    replay_buffer_active: bool,
    virtual_cam_active: bool,
    source_visibility: HashMap<(String, String), bool>,

    // Stats + rolling 3s drop tracker
    fps_x10: u16,
    dropped_pct_x10: u16,
    cpu_pct: u8,
    drop_samples: VecDeque<(u64, u32)>,
    dropped_alert_active: bool,

    // Audio state + coalescing + echo suppression + OSD
    audio_inputs: Vec<AudioInputState>,
    active_audio_name: Option<String>,
    last_knob_turn_ms: Option<u64>,
    last_volume_send_ms: Option<u64>,
    pending_volume_send: Option<(String, f32)>,
    volume_echo_guard: HashMap<String, u64>,
    audio_osd_until_ms: Option<u64>,
    switcher_overlay_until_ms: Option<u64>,

    // Studio Mode race guards
    pending_preview: Option<(String, u64)>,
    in_flight_transition_until: Option<u64>,

    // Q1 dual-role FN state
    fn_phys_down: bool,
    fn_down_at_ms: u64,
    fn_promoted_to_hold: bool,
    fn_chord_used: bool,
    fn_locked: bool,
    fn_last_tap_up_ms: Option<u64>,

    // Knob push-hold tracking
    knob_down_at_ms: Option<u64>,
    knob_hold_fired: bool,

    // Hold-to-Confirm state + post-commit lockout
    confirm: Option<ConfirmState>,
    confirm_lockout: Option<ConfirmTrigger>,

    // Structured OLED Menu
    menu: Option<MenuState>,

    // Last observed timestamp for rendering elapsed timers
    last_now_ms: u64,
}

impl Controller {
    pub fn new(config: Arc<Config>) -> Self {
        let live_brightness = config.effective_brightness();
        let live_pulses_per_detent = config.hardware.pulses_per_detent;
        Self {
            config,
            obs_conn: ObsConnectionState::Disconnected,
            pad_connected: false,
            last_boot_nonce: None,
            live_brightness,
            live_pulses_per_detent,
            scene_collection: None,
            scenes: Vec::new(),
            program_scene: None,
            preview_scene: None,
            studio_mode: false,
            streaming: false,
            stream_reconnecting: false,
            stream_secs: 0,
            recording: false,
            record_paused: false,
            record_secs: 0,
            replay_buffer_available: false,
            replay_buffer_active: false,
            virtual_cam_active: false,
            source_visibility: HashMap::new(),
            fps_x10: 0,
            dropped_pct_x10: 0,
            cpu_pct: 0,
            drop_samples: VecDeque::new(),
            dropped_alert_active: false,
            audio_inputs: Vec::new(),
            active_audio_name: None,
            last_knob_turn_ms: None,
            last_volume_send_ms: None,
            pending_volume_send: None,
            volume_echo_guard: HashMap::new(),
            audio_osd_until_ms: None,
            switcher_overlay_until_ms: None,
            pending_preview: None,
            in_flight_transition_until: None,
            fn_phys_down: false,
            fn_down_at_ms: 0,
            fn_promoted_to_hold: false,
            fn_chord_used: false,
            fn_locked: false,
            fn_last_tap_up_ms: None,
            knob_down_at_ms: None,
            knob_hold_fired: false,
            confirm: None,
            confirm_lockout: None,
            menu: None,
            last_now_ms: 0,
        }
    }

    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    pub fn active_audio_name(&self) -> Option<&str> {
        self.active_audio_name.as_deref()
    }

    pub fn is_fn_active(&self) -> bool {
        self.fn_locked
            || self.fn_promoted_to_hold
            || (self.fn_phys_down && self.config.fn_config.mode == FnMode::HoldOnly)
    }

    pub fn is_fn_locked(&self) -> bool {
        self.fn_locked
    }

    pub fn is_menu_open(&self) -> bool {
        self.menu.is_some()
    }

    pub fn is_dropped_alert_active(&self) -> bool {
        self.dropped_alert_active
    }

    pub fn is_confirm_active(&self) -> bool {
        self.confirm.is_some()
    }

    /// Process a single event at monotonic timestamp `now_ms` and return outbound actions.
    pub fn handle(&mut self, event: Event, now_ms: u64) -> Vec<Action> {
        self.last_now_ms = now_ms;
        let mut actions = Vec::new();

        match event {
            Event::Tick => self.handle_tick(now_ms, &mut actions),
            Event::ConfigReloaded(new_cfg) => self.handle_config_reloaded(new_cfg, &mut actions),
            Event::ConfigReloadFailed(toast_text) => {
                actions.push(Action::PadToast(SetToast {
                    level: ToastLevel::Error,
                    duration_ms: 5000,
                    text: BoundedStr::from_str_lossy(&toast_text),
                }));
            }
            Event::PadConnected => {
                self.pad_connected = true;
                actions.push(Action::ForceFullPadSnapshot);
            }
            Event::PadDisconnected => {
                self.pad_connected = false;
                self.reset_transient_inputs();
            }
            Event::Pad(msg) => self.handle_pad_msg(msg, now_ms, &mut actions),
            Event::Obs(obs_ev) => self.handle_obs_event(obs_ev, now_ms, &mut actions),
        }

        actions
    }

    fn reset_transient_inputs(&mut self) {
        self.fn_phys_down = false;
        self.fn_promoted_to_hold = false;
        self.fn_chord_used = false;
        self.knob_down_at_ms = None;
        self.knob_hold_fired = false;
        self.confirm = None;
        self.confirm_lockout = None;
    }

    fn handle_config_reloaded(&mut self, new_cfg: Arc<Config>, actions: &mut Vec<Action>) {
        let max_b = new_cfg.effective_max_brightness();
        self.live_brightness = clamp_brightness(new_cfg.effective_brightness().min(max_b));
        self.live_pulses_per_detent = new_cfg.hardware.pulses_per_detent;
        if new_cfg.fn_config.mode == FnMode::HoldOnly {
            self.fn_locked = false;
        }
        self.config = new_cfg;
        self.reconcile_active_audio();
        actions.push(Action::PadToast(SetToast {
            level: ToastLevel::Ok,
            duration_ms: 2000,
            text: BoundedStr::from_str_lossy("CONFIG RELOADED"),
        }));
    }

    fn handle_tick(&mut self, now_ms: u64, actions: &mut Vec<Action>) {
        // 1. FN hold threshold promotion (Q1 tap_hold)
        if self.fn_phys_down
            && !self.fn_promoted_to_hold
            && self.config.fn_config.mode == FnMode::TapHold
            && now_ms.saturating_sub(self.fn_down_at_ms) >= self.config.fn_config.hold_threshold_ms
        {
            self.fn_promoted_to_hold = true;
        }

        // 2. Hold-to-Confirm completion
        if let Some(ref confirm) = self.confirm {
            let elapsed = now_ms.saturating_sub(confirm.started_at_ms);
            if elapsed >= u64::from(confirm.duration_ms) {
                let done = self.confirm.take().unwrap();
                self.confirm_lockout = Some(done.trigger);
                self.commit_confirmed_action(done.action, actions);
            }
        }

        // 3. Knob push-hold (normal mode)
        if self.menu.is_none() && self.confirm.is_none() {
            if let Some(down_at) = self.knob_down_at_ms {
                let hold_cfg = &self.config.controls.knob.push_hold;
                if !self.knob_hold_fired
                    && hold_cfg.hold_ms > 0
                    && now_ms.saturating_sub(down_at) >= hold_cfg.hold_ms
                {
                    self.knob_hold_fired = true;
                    self.execute_knob_push_action(hold_cfg.action, now_ms, actions);
                }
            }
        }

        // 4. Flush coalesced outbound volume if 50 ms gate elapsed
        if let Some((ref input, db)) = self.pending_volume_send {
            let can_send = match self.last_volume_send_ms {
                None => true,
                Some(last) => now_ms.saturating_sub(last) >= VOLUME_COALESCE_INTERVAL_MS,
            };
            if can_send {
                let input = input.clone();
                self.pending_volume_send = None;
                self.last_volume_send_ms = Some(now_ms);
                self.volume_echo_guard
                    .insert(input.clone(), now_ms + VOLUME_ECHO_GUARD_MS);
                actions.push(Action::Obs(ObsCommand::SetInputVolumeDb { input, db }));
            }
        }

        // 5. Expire OSD / switcher / Studio Mode guards / echo guards
        if let Some(until) = self.audio_osd_until_ms {
            if now_ms >= until {
                self.audio_osd_until_ms = None;
            }
        }
        if let Some(until) = self.switcher_overlay_until_ms {
            if now_ms >= until {
                self.switcher_overlay_until_ms = None;
            }
        }
        if let Some((_, until)) = self.pending_preview {
            if now_ms >= until {
                self.pending_preview = None;
            }
        }
        if let Some(until) = self.in_flight_transition_until {
            if now_ms >= until {
                self.in_flight_transition_until = None;
            }
        }
        self.volume_echo_guard.retain(|_, until| *until > now_ms);

        // 6. Expire rolling 3s dropped-frame window
        self.prune_drop_samples(now_ms);
    }

    fn handle_pad_msg(&mut self, msg: PadToHost, now_ms: u64, actions: &mut Vec<Action>) {
        match msg {
            PadToHost::PadHello(hello) => {
                self.pad_connected = true;
                let nonce_changed = self.last_boot_nonce != Some(hello.boot_nonce);
                self.last_boot_nonce = Some(hello.boot_nonce);
                if nonce_changed {
                    actions.push(Action::ForceFullPadSnapshot);
                }
            }
            PadToHost::KeyEvent(ev) => self.handle_key_event(ev, now_ms, actions),
            PadToHost::EncoderDelta(ev) => {
                let delta = if self.config.hardware.encoder_invert {
                    ev.delta.saturating_neg()
                } else {
                    ev.delta
                };
                if delta != 0 {
                    self.handle_encoder_delta(delta, now_ms, actions);
                }
            }
            PadToHost::EncoderButton(ev) => {
                self.handle_encoder_button(ev.pressed, now_ms, actions);
            }
            PadToHost::SettingChanged(ev) => match ev.setting_id {
                SettingId::Brightness => {
                    let max_b = self.config.effective_max_brightness();
                    self.live_brightness = clamp_brightness(ev.value.min(max_b));
                }
                SettingId::PulsesPerDetent => {
                    if (1..=8).contains(&ev.value) {
                        self.live_pulses_per_detent = ev.value;
                    }
                }
            },
            PadToHost::Ack(_) => {}
        }
    }

    fn handle_key_event(&mut self, ev: KeyEvent, now_ms: u64, actions: &mut Vec<Action>) {
        let key_num = ev.key_idx + 1;
        if !(1..=(KEY_COUNT as u8)).contains(&key_num) {
            return;
        }

        // Clear post-commit confirm lockout on release
        if !ev.pressed && self.confirm_lockout == Some(ConfirmTrigger::Key(key_num)) {
            self.confirm_lockout = None;
            return;
        }

        // Abort Hold-to-Confirm if trigger key released early
        if !ev.pressed {
            if let Some(ref confirm) = self.confirm {
                if confirm.trigger == ConfirmTrigger::Key(key_num) {
                    self.confirm = None;
                    return;
                }
            }
        }

        // Ignore press on locked-out key
        if ev.pressed && self.confirm_lockout == Some(ConfirmTrigger::Key(key_num)) {
            return;
        }

        // Q1: Dual-role FN key handling
        if key_num == self.config.fn_config.key {
            self.handle_fn_key(ev.pressed, now_ms, actions);
            return;
        }

        // While a Hold-to-Confirm modal is active, ignore other keys
        if self.confirm.is_some() {
            return;
        }

        // While OLED Menu is open: Key 8 acts as Back/Exit; Keys 1..7 are safely suppressed
        if self.menu.is_some() {
            if ev.pressed && key_num == 8 {
                self.handle_menu_back();
            }
            return;
        }

        if !ev.pressed {
            return;
        }

        // Instant chord promotion: pressing any other key while FN is physically down
        let chord_fn = if self.fn_phys_down {
            self.fn_promoted_to_hold = true;
            self.fn_chord_used = true;
            true
        } else {
            self.is_fn_active()
        };

        let action = self.resolve_key_action(key_num, chord_fn);
        self.execute_key_action(key_num, &action, now_ms, actions);
    }

    fn handle_fn_key(&mut self, pressed: bool, now_ms: u64, actions: &mut Vec<Action>) {
        let fn_cfg = self.config.fn_config.clone();
        if pressed {
            self.fn_phys_down = true;
            self.fn_down_at_ms = now_ms;
            self.fn_chord_used = false;

            if self.fn_locked {
                // Single tap unlocks FN-lock without re-triggering tap_action
                self.fn_locked = false;
                self.fn_promoted_to_hold = false;
                self.fn_chord_used = true;
                self.fn_last_tap_up_ms = None;
                return;
            }

            self.fn_promoted_to_hold = fn_cfg.mode == FnMode::HoldOnly;
        } else {
            let was_quick_tap =
                self.fn_phys_down && !self.fn_promoted_to_hold && !self.fn_chord_used;
            self.fn_phys_down = false;
            self.fn_promoted_to_hold = false;
            self.fn_chord_used = false;

            // Dismiss audio switcher overlay when releasing FN (unless FN-locked)
            if !self.fn_locked {
                self.switcher_overlay_until_ms = None;
            }

            if fn_cfg.mode == FnMode::TapHold && was_quick_tap {
                let is_double_tap = fn_cfg.double_tap_lock_ms > 0
                    && self.fn_last_tap_up_ms.is_some_and(|prev| {
                        now_ms.saturating_sub(prev) <= fn_cfg.double_tap_lock_ms
                    });

                if is_double_tap {
                    self.fn_locked = true;
                    self.fn_last_tap_up_ms = None;
                } else {
                    self.fn_last_tap_up_ms = Some(now_ms);
                    if !matches!(fn_cfg.tap_action, KeyAction::None) {
                        self.execute_key_action(fn_cfg.key, &fn_cfg.tap_action, now_ms, actions);
                    }
                }
            }
        }
    }

    fn handle_encoder_delta(&mut self, delta: i8, now_ms: u64, actions: &mut Vec<Action>) {
        // Confirm active -> ignore knob rotation
        if self.confirm.is_some() {
            return;
        }

        // Menu open -> navigate or adjust brightness
        if self.menu.is_some() {
            self.handle_menu_rotate(delta);
            return;
        }

        // Instant chord promotion if FN is physically down
        let fn_active = if self.fn_phys_down {
            self.fn_promoted_to_hold = true;
            self.fn_chord_used = true;
            true
        } else {
            self.is_fn_active()
        };

        if fn_active && self.config.controls.knob.fn_turn == KnobFnTurn::CycleAudioInput {
            self.cycle_audio_input(delta, now_ms, true, actions);
            return;
        }

        self.adjust_active_volume(delta, now_ms, actions);
    }

    fn handle_encoder_button(&mut self, pressed: bool, now_ms: u64, actions: &mut Vec<Action>) {
        if !pressed && self.confirm_lockout == Some(ConfirmTrigger::EncoderButton) {
            self.confirm_lockout = None;
            return;
        }
        if !pressed {
            if let Some(ref confirm) = self.confirm {
                if confirm.trigger == ConfirmTrigger::EncoderButton {
                    self.confirm = None;
                    return;
                }
            }
        }
        if pressed && self.confirm_lockout == Some(ConfirmTrigger::EncoderButton) {
            return;
        }

        // Menu open -> press activates item / starts hold-to-confirm
        if self.menu.is_some() {
            if pressed {
                self.handle_menu_activate(now_ms, actions);
            }
            return;
        }

        // Instant chord promotion if FN physically down
        let fn_active = if self.fn_phys_down {
            self.fn_promoted_to_hold = true;
            self.fn_chord_used = true;
            true
        } else {
            self.is_fn_active()
        };

        if fn_active {
            if pressed {
                let act = match self.config.controls.knob.fn_push {
                    KnobFnPush::ToggleMute => KnobPushAction::ToggleMute,
                    KnobFnPush::NextAudioInput => KnobPushAction::NextAudioInput,
                    KnobFnPush::None => KnobPushAction::None,
                };
                self.execute_knob_push_action(act, now_ms, actions);
            }
            return;
        }

        if pressed {
            self.knob_down_at_ms = Some(now_ms);
            self.knob_hold_fired = false;
        } else {
            let was_tap = self.knob_down_at_ms.is_some() && !self.knob_hold_fired;
            self.knob_down_at_ms = None;
            self.knob_hold_fired = false;
            if was_tap {
                let tap_act = self.config.controls.knob.push_tap;
                self.execute_knob_push_action(tap_act, now_ms, actions);
            }
        }
    }

    fn execute_knob_push_action(
        &mut self,
        action: KnobPushAction,
        now_ms: u64,
        actions: &mut Vec<Action>,
    ) {
        match action {
            KnobPushAction::None => {}
            KnobPushAction::ToggleMute => {
                if let Some(idx) = self.active_audio_index() {
                    let input_name = self.audio_inputs[idx].name.clone();
                    self.audio_inputs[idx].muted = !self.audio_inputs[idx].muted;
                    self.audio_osd_until_ms = Some(now_ms + self.config.audio.osd_ms);
                    actions.push(Action::Obs(ObsCommand::ToggleInputMute {
                        input: input_name,
                    }));
                }
            }
            KnobPushAction::NextAudioInput => {
                self.cycle_audio_input(1, now_ms, false, actions);
            }
            KnobPushAction::PrevAudioInput => {
                self.cycle_audio_input(-1, now_ms, false, actions);
            }
        }
    }

    fn cycle_audio_input(
        &mut self,
        delta: i8,
        now_ms: u64,
        show_switcher_overlay: bool,
        actions: &mut Vec<Action>,
    ) {
        if self.audio_inputs.is_empty() {
            return;
        }
        // Flush any pending volume send for the previous input before switching
        self.flush_pending_volume_now(now_ms, actions);

        let len = self.audio_inputs.len() as isize;
        let curr = self.active_audio_index().unwrap_or(0) as isize;
        let next = (curr + isize::from(delta)).rem_euclid(len) as usize;
        self.active_audio_name = Some(self.audio_inputs[next].name.clone());

        self.audio_osd_until_ms = Some(now_ms + self.config.audio.osd_ms);
        if show_switcher_overlay {
            self.switcher_overlay_until_ms = Some(now_ms + self.config.audio.switcher_osd_ms);
        }
    }

    fn adjust_active_volume(&mut self, delta: i8, now_ms: u64, actions: &mut Vec<Action>) {
        if self.obs_conn != ObsConnectionState::Connected {
            return;
        }
        let Some(idx) = self.active_audio_index() else {
            return;
        };

        let fast = self
            .last_knob_turn_ms
            .is_some_and(|prev| now_ms.saturating_sub(prev) <= FAST_SPIN_THRESHOLD_MS);
        self.last_knob_turn_ms = Some(now_ms);

        let k = &self.config.controls.knob;
        let new_db = step_volume_db(
            self.audio_inputs[idx].volume_db,
            delta,
            k.step_db,
            k.min_db,
            k.max_db,
            fast,
        );
        self.audio_inputs[idx].volume_db = new_db;
        let input_name = self.audio_inputs[idx].name.clone();

        // Trigger 2 s OSD banner (Q2)
        self.audio_osd_until_ms = Some(now_ms + self.config.audio.osd_ms);

        // Coalesced ~20 Hz outbound send with 0 ms latency on first click after idle
        let can_send_now = match self.last_volume_send_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= VOLUME_COALESCE_INTERVAL_MS,
        };
        if can_send_now {
            self.pending_volume_send = None;
            self.last_volume_send_ms = Some(now_ms);
            self.volume_echo_guard
                .insert(input_name.clone(), now_ms + VOLUME_ECHO_GUARD_MS);
            actions.push(Action::Obs(ObsCommand::SetInputVolumeDb {
                input: input_name,
                db: new_db,
            }));
        } else {
            self.pending_volume_send = Some((input_name, new_db));
        }
    }

    fn flush_pending_volume_now(&mut self, now_ms: u64, actions: &mut Vec<Action>) {
        if let Some((input, db)) = self.pending_volume_send.take() {
            self.last_volume_send_ms = Some(now_ms);
            self.volume_echo_guard
                .insert(input.clone(), now_ms + VOLUME_ECHO_GUARD_MS);
            actions.push(Action::Obs(ObsCommand::SetInputVolumeDb { input, db }));
        }
    }

    /// Resolve effective action for key `1..=9` on tap or FN layer, applying
    /// Q3 per-Scene-Collection overrides and zero-config `auto_assign_scenes`.
    pub fn resolve_key_action(&self, key_num: u8, fn_layer: bool) -> KeyAction {
        let binding = self
            .config
            .effective_key_binding(self.scene_collection.as_deref(), key_num);

        if fn_layer {
            binding.fn_action.unwrap_or(KeyAction::None)
        } else if let Some(tap) = binding.tap {
            tap
        } else if key_num != self.config.fn_config.key
            && key_num <= 8
            && self.config.studio_mode.auto_assign_scenes
        {
            KeyAction::SceneSlot {
                index: key_num,
                label: None,
                color: None,
            }
        } else {
            KeyAction::None
        }
    }

    fn execute_key_action(
        &mut self,
        key_num: u8,
        action: &KeyAction,
        now_ms: u64,
        actions: &mut Vec<Action>,
    ) {
        match action {
            KeyAction::None => {}
            KeyAction::OpenMenu => {
                self.menu = Some(MenuState::default());
                self.switcher_overlay_until_ms = None;
            }
            _ if self.obs_conn != ObsConnectionState::Connected => {
                // Offline: suppress OBS commands while keeping OpenMenu functional
            }
            KeyAction::Scene { scene, .. } => {
                self.trigger_scene(scene, now_ms, actions);
            }
            KeyAction::SceneSlot { index, .. } => {
                if let Some(scene_name) = self.scenes.get(usize::from(*index - 1)).cloned() {
                    self.trigger_scene(&scene_name, now_ms, actions);
                }
            }
            KeyAction::ToggleStream { confirm_hold_ms } => {
                if *confirm_hold_ms == 0 {
                    actions.push(Action::Obs(ObsCommand::ToggleStream));
                } else {
                    let label = if self.streaming {
                        "HOLD TO END STREAM"
                    } else {
                        "HOLD TO GO LIVE"
                    };
                    self.start_confirm(
                        ConfirmTrigger::Key(key_num),
                        ConfirmedAction::ToggleStream,
                        *confirm_hold_ms,
                        ConfirmStyle::Danger,
                        label,
                        now_ms,
                    );
                }
            }
            KeyAction::ToggleRecord { confirm_hold_ms } => {
                if *confirm_hold_ms == 0 {
                    actions.push(Action::Obs(ObsCommand::ToggleRecord));
                } else {
                    let label = if self.recording {
                        "HOLD TO STOP REC"
                    } else {
                        "HOLD TO START REC"
                    };
                    self.start_confirm(
                        ConfirmTrigger::Key(key_num),
                        ConfirmedAction::ToggleRecord,
                        *confirm_hold_ms,
                        ConfirmStyle::Normal,
                        label,
                        now_ms,
                    );
                }
            }
            KeyAction::PauseRecord => {
                actions.push(Action::Obs(ObsCommand::ToggleRecordPause));
            }
            KeyAction::SaveReplayBuffer => {
                actions.push(Action::Obs(ObsCommand::SaveReplayBuffer));
            }
            KeyAction::ToggleReplayBuffer => {
                actions.push(Action::Obs(ObsCommand::ToggleReplayBuffer));
            }
            KeyAction::ToggleMute { input } => {
                let target = input.clone().or_else(|| self.active_audio_name.clone());
                if let Some(target_name) = target {
                    if let Some(a) = self.audio_inputs.iter_mut().find(|a| a.name == target_name) {
                        a.muted = !a.muted;
                    }
                    if self.active_audio_name.as_deref() == Some(target_name.as_str()) {
                        self.audio_osd_until_ms = Some(now_ms + self.config.audio.osd_ms);
                    }
                    actions.push(Action::Obs(ObsCommand::ToggleInputMute {
                        input: target_name,
                    }));
                }
            }
            KeyAction::ToggleSource { scene, source, .. } => {
                actions.push(Action::Obs(ObsCommand::ToggleSource {
                    scene: scene.clone(),
                    source: source.clone(),
                }));
            }
            KeyAction::ToggleStudioMode => {
                actions.push(Action::Obs(ObsCommand::SetStudioMode(!self.studio_mode)));
            }
            KeyAction::StudioCut => {
                if self.studio_mode {
                    self.trigger_studio_cut(now_ms, actions);
                }
            }
            KeyAction::ToggleVirtualCam => {
                actions.push(Action::Obs(ObsCommand::ToggleVirtualCam));
            }
        }
    }

    fn trigger_scene(&mut self, scene: &str, now_ms: u64, actions: &mut Vec<Action>) {
        // Ignore scenes not present in OBS
        if !self.scenes.is_empty() && !self.scenes.iter().any(|s| s == scene) {
            actions.push(Action::PadToast(SetToast {
                level: ToastLevel::Warn,
                duration_ms: 2500,
                text: BoundedStr::from_str_lossy(&format!("MISSING: {scene}")),
            }));
            return;
        }

        if !self.studio_mode
            || self.config.studio_mode.behavior == StudioModeBehavior::DirectProgram
        {
            if self.program_scene.as_deref() == Some(scene) {
                return;
            }
            actions.push(Action::Obs(ObsCommand::SetProgramScene(scene.to_string())));
            return;
        }

        // Studio Mode: preview_then_cut with race guards
        if self
            .in_flight_transition_until
            .is_some_and(|until| now_ms < until)
        {
            return;
        }

        let already_previewed = self.preview_scene.as_deref() == Some(scene)
            || self
                .pending_preview
                .as_ref()
                .is_some_and(|(s, until)| s == scene && now_ms < *until);

        if already_previewed {
            self.trigger_studio_cut(now_ms, actions);
        } else if self.program_scene.as_deref() == Some(scene) {
            // Tapping already-live scene in Studio Mode is a safe no-op
        } else {
            self.pending_preview =
                Some((scene.to_string(), now_ms + STUDIO_PENDING_PREVIEW_TTL_MS));
            actions.push(Action::Obs(ObsCommand::SetPreviewScene(scene.to_string())));
        }
    }

    fn trigger_studio_cut(&mut self, now_ms: u64, actions: &mut Vec<Action>) {
        if self
            .in_flight_transition_until
            .is_some_and(|until| now_ms < until)
        {
            return;
        }
        self.pending_preview = None;
        self.in_flight_transition_until = Some(now_ms + STUDIO_IN_FLIGHT_TTL_MS);
        actions.push(Action::Obs(ObsCommand::TriggerStudioTransition {
            transition: self.config.studio_mode.cut_transition.clone(),
        }));
    }

    fn start_confirm(
        &mut self,
        trigger: ConfirmTrigger,
        action: ConfirmedAction,
        duration_ms: u64,
        style: ConfirmStyle,
        label: &str,
        now_ms: u64,
    ) {
        self.confirm = Some(ConfirmState {
            trigger,
            action,
            started_at_ms: now_ms,
            duration_ms: duration_ms.min(u64::from(u16::MAX)) as u16,
            style,
            label: label.to_string(),
        });
    }

    fn commit_confirmed_action(&mut self, action: ConfirmedAction, actions: &mut Vec<Action>) {
        match action {
            ConfirmedAction::ToggleStream => {
                actions.push(Action::Obs(ObsCommand::ToggleStream));
            }
            ConfirmedAction::ToggleRecord => {
                actions.push(Action::Obs(ObsCommand::ToggleRecord));
            }
            ConfirmedAction::EnterBootloader => {
                self.menu = None;
                actions.push(Action::PadEnterBootloader);
            }
        }
    }

    // ========================================================================
    // Structured OLED Menu
    // ========================================================================

    fn root_menu_count(&self) -> usize {
        7
    }

    fn handle_menu_rotate(&mut self, delta: i8) {
        let max_brightness = self.config.effective_max_brightness();
        let audio_len = self.audio_inputs.len();
        let root_len = self.root_menu_count();

        let Some(ref mut menu) = self.menu else {
            return;
        };

        if menu.editing_brightness {
            let next = if delta > 0 {
                self.live_brightness
                    .saturating_add(BRIGHTNESS_STEP.saturating_mul(delta as u8))
                    .min(max_brightness)
            } else {
                self.live_brightness
                    .saturating_sub(BRIGHTNESS_STEP.saturating_mul(delta.unsigned_abs()))
            };
            self.live_brightness = clamp_brightness(next.min(max_brightness));
            return;
        }

        let count = match menu.screen {
            MenuScreen::Root => root_len,
            MenuScreen::AudioInputs => audio_len.max(1),
        };
        if count == 0 {
            return;
        }

        let next = (menu.selected_idx as isize + isize::from(delta)).clamp(0, (count - 1) as isize)
            as usize;
        menu.selected_idx = next;

        if menu.selected_idx < menu.scroll_offset {
            menu.scroll_offset = menu.selected_idx;
        } else if menu.selected_idx >= menu.scroll_offset + MENU_VISIBLE_ROWS {
            menu.scroll_offset = menu.selected_idx + 1 - MENU_VISIBLE_ROWS;
        }
    }

    fn handle_menu_back(&mut self) {
        let Some(ref mut menu) = self.menu else {
            return;
        };
        if menu.editing_brightness {
            menu.editing_brightness = false;
            return;
        }
        match menu.screen {
            MenuScreen::AudioInputs => {
                menu.screen = MenuScreen::Root;
                menu.selected_idx = 0;
                menu.scroll_offset = 0;
            }
            MenuScreen::Root => {
                self.menu = None;
            }
        }
    }

    fn handle_menu_activate(&mut self, now_ms: u64, actions: &mut Vec<Action>) {
        let Some(menu) = self.menu.clone() else {
            return;
        };
        if menu.editing_brightness {
            if let Some(ref mut m) = self.menu {
                m.editing_brightness = false;
            }
            return;
        }

        match menu.screen {
            MenuScreen::Root => match menu.selected_idx {
                // 0: Audio Inputs submenu
                0 => {
                    let active_idx = self.active_audio_index().unwrap_or(0);
                    if let Some(ref mut m) = self.menu {
                        m.screen = MenuScreen::AudioInputs;
                        m.selected_idx = active_idx;
                        m.scroll_offset = m.selected_idx.saturating_sub(MENU_VISIBLE_ROWS - 1);
                    }
                }
                // 1: Stream (1200 ms hold-to-confirm)
                1 => {
                    if self.obs_conn == ObsConnectionState::Connected {
                        let label = if self.streaming {
                            "HOLD TO END STREAM"
                        } else {
                            "HOLD TO GO LIVE"
                        };
                        self.start_confirm(
                            ConfirmTrigger::EncoderButton,
                            ConfirmedAction::ToggleStream,
                            1200,
                            ConfirmStyle::Danger,
                            label,
                            now_ms,
                        );
                    }
                }
                // 2: Recording (800 ms hold-to-confirm)
                2 => {
                    if self.obs_conn == ObsConnectionState::Connected {
                        let label = if self.recording {
                            "HOLD TO STOP REC"
                        } else {
                            "HOLD TO START REC"
                        };
                        self.start_confirm(
                            ConfirmTrigger::EncoderButton,
                            ConfirmedAction::ToggleRecord,
                            800,
                            ConfirmStyle::Normal,
                            label,
                            now_ms,
                        );
                    }
                }
                // 3: Replay Buffer
                3 => {
                    if self.obs_conn == ObsConnectionState::Connected
                        && self.replay_buffer_available
                    {
                        actions.push(Action::Obs(ObsCommand::ToggleReplayBuffer));
                    }
                }
                // 4: Studio Mode
                4 => {
                    if self.obs_conn == ObsConnectionState::Connected {
                        actions.push(Action::Obs(ObsCommand::SetStudioMode(!self.studio_mode)));
                    }
                }
                // 5: LED Brightness (toggle live editing with knob)
                5 => {
                    if let Some(ref mut m) = self.menu {
                        m.editing_brightness = true;
                    }
                }
                // 6: Enter Bootloader (1500 ms hold-to-confirm, works offline too)
                6 => {
                    self.start_confirm(
                        ConfirmTrigger::EncoderButton,
                        ConfirmedAction::EnterBootloader,
                        BOOTLOADER_CONFIRM_MS,
                        ConfirmStyle::Bootloader,
                        "HOLD FOR BOOTLOADER",
                        now_ms,
                    );
                }
                _ => {}
            },
            MenuScreen::AudioInputs => {
                if let Some(name) = self
                    .audio_inputs
                    .get(menu.selected_idx)
                    .map(|i| i.name.clone())
                {
                    self.flush_pending_volume_now(now_ms, actions);
                    self.active_audio_name = Some(name);
                    self.menu = None;
                }
            }
        }
    }

    // ========================================================================
    // OBS Event Handling
    // ========================================================================

    fn handle_obs_event(&mut self, obs_ev: ObsEvent, now_ms: u64, actions: &mut Vec<Action>) {
        match obs_ev {
            ObsEvent::ConnectionState(state) => {
                self.obs_conn = state;
                if state != ObsConnectionState::Connected {
                    // Broadcast safety invariant: clear all stale LIVE/REC/scene tallies!
                    self.clear_obs_live_state();
                }
                if state == ObsConnectionState::AuthFailed {
                    actions.push(Action::PadToast(SetToast {
                        level: ToastLevel::Error,
                        duration_ms: 5000,
                        text: BoundedStr::from_str_lossy("OBS AUTH FAIL"),
                    }));
                }
            }
            ObsEvent::Bootstrap(snap) => {
                self.obs_conn = ObsConnectionState::Connected;
                self.apply_obs_snapshot(snap);
            }
            ObsEvent::SceneCollectionChanged(name) => {
                self.scene_collection = Some(name);
                self.pending_preview = None;
                self.in_flight_transition_until = None;
                actions.push(Action::Obs(ObsCommand::RefreshSnapshot));
            }
            ObsEvent::SceneListChanged(scenes) => {
                self.scenes = scenes;
            }
            ObsEvent::ProgramSceneChanged(name) => {
                self.program_scene = Some(name);
                self.in_flight_transition_until = None;
            }
            ObsEvent::PreviewSceneChanged(name) => {
                self.preview_scene = name;
                self.pending_preview = None;
            }
            ObsEvent::StudioModeChanged(enabled) => {
                self.studio_mode = enabled;
                if !enabled {
                    self.preview_scene = None;
                    self.pending_preview = None;
                    self.in_flight_transition_until = None;
                }
            }
            ObsEvent::StreamStateChanged {
                active,
                reconnecting,
            } => {
                self.streaming = active;
                self.stream_reconnecting = reconnecting;
                if !active {
                    self.stream_secs = 0;
                    self.drop_samples.clear();
                    self.dropped_alert_active = false;
                }
            }
            ObsEvent::RecordStateChanged { active, paused } => {
                self.recording = active;
                self.record_paused = paused;
                if !active {
                    self.record_secs = 0;
                    self.record_paused = false;
                }
            }
            ObsEvent::ReplayBufferStateChanged { active } => {
                self.replay_buffer_available = true;
                self.replay_buffer_active = active;
            }
            ObsEvent::VirtualCamStateChanged { active } => {
                self.virtual_cam_active = active;
            }
            ObsEvent::SourceVisibilityChanged {
                scene,
                source,
                enabled,
            } => {
                self.source_visibility.insert((scene, source), enabled);
            }
            ObsEvent::AudioInputsUpdated(inputs) => {
                self.audio_inputs = self.filter_audio_inputs(inputs);
                self.reconcile_active_audio();
            }
            ObsEvent::InputVolumeChanged { name, db } => {
                // Suppress echo while local knob spin guard is active
                if self
                    .volume_echo_guard
                    .get(&name)
                    .is_some_and(|until| now_ms < *until)
                {
                    return;
                }
                if let Some(a) = self.audio_inputs.iter_mut().find(|a| a.name == name) {
                    a.volume_db = db;
                }
            }
            ObsEvent::InputMuteChanged { name, muted } => {
                if let Some(a) = self.audio_inputs.iter_mut().find(|a| a.name == name) {
                    a.muted = muted;
                }
            }
            ObsEvent::InputPeakChanged { name, peak_pct } => {
                if let Some(a) = self.audio_inputs.iter_mut().find(|a| a.name == name) {
                    a.peak_pct = peak_pct.min(100);
                }
            }
            ObsEvent::Stats(sample) => {
                self.apply_stats_sample(sample, now_ms);
            }
            ObsEvent::Toast(toast) => {
                actions.push(Action::PadToast(toast));
            }
        }
    }

    fn clear_obs_live_state(&mut self) {
        self.scenes.clear();
        self.program_scene = None;
        self.preview_scene = None;
        self.studio_mode = false;
        self.streaming = false;
        self.stream_reconnecting = false;
        self.stream_secs = 0;
        self.recording = false;
        self.record_paused = false;
        self.record_secs = 0;
        self.replay_buffer_available = false;
        self.replay_buffer_active = false;
        self.virtual_cam_active = false;
        self.source_visibility.clear();
        self.fps_x10 = 0;
        self.dropped_pct_x10 = 0;
        self.cpu_pct = 0;
        self.drop_samples.clear();
        self.dropped_alert_active = false;
        self.audio_inputs.clear();
        self.pending_volume_send = None;
        self.pending_preview = None;
        self.in_flight_transition_until = None;
    }

    fn apply_obs_snapshot(&mut self, snap: ObsSnapshot) {
        self.scene_collection = Some(snap.scene_collection);
        self.scenes = snap.scenes;
        self.program_scene = snap.program_scene;
        self.preview_scene = snap.preview_scene;
        self.studio_mode = snap.studio_mode;
        self.streaming = snap.streaming;
        self.stream_reconnecting = snap.stream_reconnecting;
        self.stream_secs = snap.stream_secs;
        self.recording = snap.recording;
        self.record_paused = snap.record_paused;
        self.record_secs = snap.record_secs;
        self.replay_buffer_available = snap.replay_buffer_available;
        self.replay_buffer_active = snap.replay_buffer_active;
        self.virtual_cam_active = snap.virtual_cam_active;
        self.source_visibility = snap.source_visibility;
        self.audio_inputs = self.filter_audio_inputs(snap.audio_inputs);
        self.reconcile_active_audio();
    }

    fn filter_audio_inputs(&self, discovered: Vec<AudioInputState>) -> Vec<AudioInputState> {
        let excluded = &self.config.audio.exclude_names;
        match self.config.audio.mode {
            AudioMode::AutoDiscover => {
                let mut filtered: Vec<AudioInputState> = discovered
                    .into_iter()
                    .filter(|i| !excluded.iter().any(|e| e == &i.name))
                    .collect();
                // Prefer configured input order first, then remaining discovered inputs
                filtered.sort_by_key(|item| {
                    self.config
                        .audio
                        .inputs
                        .iter()
                        .position(|c| c.name == item.name)
                        .unwrap_or(usize::MAX)
                });
                filtered
            }
            AudioMode::Whitelist => {
                let mut out = Vec::new();
                for cfg_in in &self.config.audio.inputs {
                    if excluded.iter().any(|e| e == &cfg_in.name) {
                        continue;
                    }
                    if let Some(found) = discovered.iter().find(|d| d.name == cfg_in.name) {
                        out.push(found.clone());
                    }
                }
                out
            }
        }
    }

    fn reconcile_active_audio(&mut self) {
        if let Some(ref curr) = self.active_audio_name {
            if self.audio_inputs.iter().any(|a| &a.name == curr) {
                return;
            }
        }
        if let Some(ref def) = self.config.audio.default_input {
            if self.audio_inputs.iter().any(|a| &a.name == def) {
                self.active_audio_name = Some(def.clone());
                return;
            }
        }
        self.active_audio_name = self.audio_inputs.first().map(|a| a.name.clone());
    }

    fn active_audio_index(&self) -> Option<usize> {
        let name = self.active_audio_name.as_deref()?;
        self.audio_inputs.iter().position(|a| a.name == name)
    }

    fn apply_stats_sample(&mut self, sample: ObsStatsSample, now_ms: u64) {
        self.fps_x10 = (sample.active_fps.clamp(0.0, 999.9) * 10.0).round() as u16;
        self.cpu_pct = sample.cpu_pct.clamp(0.0, 100.0).round() as u8;

        if let Some(secs) = sample.stream_secs {
            self.stream_secs = secs;
        }
        if let Some(secs) = sample.record_secs {
            self.record_secs = secs;
        }

        // Compute total dropped % prioritizing network stream skips while live
        let (skipped, total) = match (sample.stream_skipped_frames, sample.stream_total_frames) {
            (Some(s), Some(t)) if t > 0 => (s, t),
            _ => (
                sample
                    .render_skipped_frames
                    .saturating_add(sample.output_skipped_frames),
                sample.render_total_frames.max(sample.output_total_frames),
            ),
        };
        let pct = if total > 0 {
            (f64::from(skipped) / f64::from(total)) * 100.0
        } else {
            0.0
        };
        self.dropped_pct_x10 = (pct.clamp(0.0, 100.0) * 10.0).round() as u16;

        // Rolling 3-second dropped-frame delta tracker
        let cumulative_drops = sample
            .stream_skipped_frames
            .unwrap_or(0)
            .saturating_add(sample.render_skipped_frames)
            .saturating_add(sample.output_skipped_frames);

        // Reset rolling history if counter reset (new stream/OBS restart)
        if let Some(&(_, prev_drops)) = self.drop_samples.back() {
            if cumulative_drops < prev_drops {
                self.drop_samples.clear();
            }
        }
        self.drop_samples.push_back((now_ms, cumulative_drops));
        self.prune_drop_samples(now_ms);
    }

    fn prune_drop_samples(&mut self, now_ms: u64) {
        while let Some(&(ts, _)) = self.drop_samples.front() {
            if now_ms.saturating_sub(ts) > DROPPED_WINDOW_MS {
                self.drop_samples.pop_front();
            } else {
                break;
            }
        }
        let delta = match (self.drop_samples.front(), self.drop_samples.back()) {
            (Some(&(_, first)), Some(&(_, last))) => last.saturating_sub(first),
            _ => 0,
        };
        let threshold = self.config.obs.dropped_frames_alert_delta;
        self.dropped_alert_active = threshold > 0 && delta >= threshold;
    }

    // ========================================================================
    // Declarative PadView Projection (OLED + LED Priority Matrix §2.3)
    // ========================================================================

    pub fn build_pad_view(&self, now_ms: u64) -> PadView {
        let obs_state = self.compute_obs_state();
        let scene_slots = self.build_scene_slots();
        let scene_scroll_offset = self.compute_scene_scroll_offset(&scene_slots);

        let mut top_flags = TopBarFlags::EMPTY;
        if self.streaming {
            top_flags |= TopBarFlags::STREAMING;
        }
        if self.stream_reconnecting {
            top_flags |= TopBarFlags::RECONNECTING;
        }
        if self.recording {
            top_flags |= TopBarFlags::RECORDING;
        }
        if self.record_paused {
            top_flags |= TopBarFlags::RECORD_PAUSED;
        }
        if self.replay_buffer_active {
            top_flags |= TopBarFlags::REPLAY_ACTIVE;
        }
        if self.studio_mode {
            top_flags |= TopBarFlags::STUDIO_MODE;
        }
        if self.dropped_alert_active
            || (f32::from(self.dropped_pct_x10) / 10.0 >= self.config.obs.dropped_frames_warn_pct
                && self.dropped_pct_x10 > 0)
        {
            top_flags |= TopBarFlags::DROPPED_ALERT;
        }
        if self.is_fn_active() {
            top_flags |= TopBarFlags::FN_HELD;
        }

        let mut dev_flags = DeviceConfigFlags::EMPTY;
        if self.config.hardware.encoder_invert {
            dev_flags |= DeviceConfigFlags::ENCODER_INVERT;
        }
        if self.config.hardware.oled_flip_180 {
            dev_flags |= DeviceConfigFlags::OLED_FLIP_180;
        }

        let device_config = SetDeviceConfig {
            brightness: clamp_brightness(
                self.live_brightness
                    .min(self.config.effective_max_brightness()),
            ),
            pulses_per_detent: self.live_pulses_per_detent.clamp(1, 8),
            oled_contrast: self.config.hardware.oled_contrast,
            oled_idle_dim_s: self.config.hardware.oled_idle_dim_secs,
            oled_idle_sleep_s: self.config.hardware.oled_idle_sleep_secs,
            flags: dev_flags,
        };

        let top_bar = SetTopBar {
            obs_state,
            status_flags: top_flags,
            fps_x10: self.fps_x10,
            dropped_pct_x10: self.dropped_pct_x10,
            stream_secs: self.stream_secs,
            record_secs: self.record_secs,
            cpu_pct: self.cpu_pct,
            scene_scroll_offset,
        };

        let audio = self.build_audio_state(now_ms);
        let (menu_header, menu_items) = self.build_menu_view();
        let confirm_overlay = self.build_confirm_overlay(now_ms);
        let edge_leds = self.resolve_edge_leds(obs_state);
        let key_leds = self.resolve_key_leds(obs_state, &scene_slots);

        PadView {
            device_config,
            top_bar,
            scene_slots,
            audio,
            key_leds,
            edge_leds,
            menu_header,
            menu_items,
            confirm_overlay,
        }
    }

    fn compute_obs_state(&self) -> ObsState {
        match self.obs_conn {
            ObsConnectionState::Disconnected | ObsConnectionState::AuthFailed => ObsState::Offline,
            ObsConnectionState::Connecting => ObsState::Connecting,
            ObsConnectionState::Connected => match (self.streaming, self.recording) {
                (true, true) => ObsState::LiveAndRecording,
                (true, false) => ObsState::Live,
                (false, true) => ObsState::Recording,
                (false, false) => ObsState::Idle,
            },
        }
    }

    fn build_scene_slots(&self) -> [SetSceneSlot; KEY_COUNT] {
        let mut slots = [SetSceneSlot::default(); KEY_COUNT];
        let fn_layer = self.is_fn_active();

        for (idx, slot) in slots.iter_mut().enumerate() {
            let key_num = (idx + 1) as u8;
            slot.slot_idx = idx as u8;
            slot.display_num = key_num;

            if self.obs_conn != ObsConnectionState::Connected {
                slot.slot_flags = SceneSlotFlags::EMPTY;
                slot.name = BoundedStr::new();
                continue;
            }

            if key_num == self.config.fn_config.key {
                slot.slot_flags = SceneSlotFlags::EMPTY;
                slot.name = BoundedStr::new();
                continue;
            }

            let action = self.resolve_key_action(key_num, fn_layer);
            match action {
                KeyAction::None => {
                    slot.slot_flags = SceneSlotFlags::EMPTY;
                    slot.name = BoundedStr::new();
                }
                KeyAction::Scene { scene, label, .. } => {
                    let display = label.as_deref().unwrap_or(&scene);
                    let mut flags = SceneSlotFlags::PRESENT;
                    if !self.scenes.is_empty() && !self.scenes.iter().any(|s| s == &scene) {
                        flags |= SceneSlotFlags::UNAVAILABLE;
                    }
                    if self.program_scene.as_deref() == Some(scene.as_str()) {
                        flags |= SceneSlotFlags::IS_PROGRAM;
                    }
                    if self.studio_mode && self.preview_scene.as_deref() == Some(scene.as_str()) {
                        flags |= SceneSlotFlags::IS_PREVIEW;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy(display);
                }
                KeyAction::SceneSlot { index, label, .. } => {
                    if let Some(scene) = self.scenes.get(usize::from(index - 1)) {
                        let display = label.as_deref().unwrap_or(scene.as_str());
                        let mut flags = SceneSlotFlags::PRESENT;
                        if self.program_scene.as_deref() == Some(scene.as_str()) {
                            flags |= SceneSlotFlags::IS_PROGRAM;
                        }
                        if self.studio_mode && self.preview_scene.as_deref() == Some(scene.as_str())
                        {
                            flags |= SceneSlotFlags::IS_PREVIEW;
                        }
                        slot.slot_flags = flags;
                        slot.name = BoundedStr::from_str_lossy(display);
                    } else {
                        slot.slot_flags = SceneSlotFlags::EMPTY;
                        slot.name = BoundedStr::new();
                    }
                }
                KeyAction::ToggleStream { .. } => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if self.streaming {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy(if self.streaming {
                        "Stop Stream"
                    } else {
                        "Start Stream"
                    });
                }
                KeyAction::ToggleRecord { .. } => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if self.recording {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy(if self.recording {
                        "Stop Rec"
                    } else {
                        "Record"
                    });
                }
                KeyAction::PauseRecord => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if self.record_paused {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy(if self.record_paused {
                        "Resume Rec"
                    } else {
                        "Pause Rec"
                    });
                }
                KeyAction::SaveReplayBuffer => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if !self.replay_buffer_available {
                        flags |= SceneSlotFlags::UNAVAILABLE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy("Save Replay");
                }
                KeyAction::ToggleReplayBuffer => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if !self.replay_buffer_available {
                        flags |= SceneSlotFlags::UNAVAILABLE;
                    }
                    if self.replay_buffer_active {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy("Replay Buf");
                }
                KeyAction::ToggleMute { input } => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    let target = input
                        .as_deref()
                        .or(self.active_audio_name.as_deref())
                        .unwrap_or("Mute");
                    let muted = self
                        .audio_inputs
                        .iter()
                        .find(|a| a.name == target)
                        .is_some_and(|a| a.muted);
                    if muted {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy(self.config.audio_alias(target));
                }
                KeyAction::ToggleSource {
                    scene,
                    source,
                    label,
                } => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if self
                        .source_visibility
                        .get(&(scene.clone(), source.clone()))
                        .copied()
                        .unwrap_or(false)
                    {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy(label.as_deref().unwrap_or(&source));
                }
                KeyAction::ToggleStudioMode => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if self.studio_mode {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy("Studio Mode");
                }
                KeyAction::StudioCut => {
                    slot.slot_flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    slot.name = BoundedStr::from_str_lossy("Studio Cut");
                }
                KeyAction::ToggleVirtualCam => {
                    let mut flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    if self.virtual_cam_active {
                        flags |= SceneSlotFlags::ACTION_ACTIVE;
                    }
                    slot.slot_flags = flags;
                    slot.name = BoundedStr::from_str_lossy("Virtual Cam");
                }
                KeyAction::OpenMenu => {
                    slot.slot_flags = SceneSlotFlags::PRESENT | SceneSlotFlags::IS_ACTION;
                    slot.name = BoundedStr::from_str_lossy("Menu");
                }
            }
        }

        slots
    }

    fn compute_scene_scroll_offset(&self, slots: &[SetSceneSlot; KEY_COUNT]) -> u8 {
        let focus = slots
            .iter()
            .position(|s| s.slot_flags.contains(SceneSlotFlags::IS_PROGRAM))
            .or_else(|| {
                slots
                    .iter()
                    .position(|s| s.slot_flags.contains(SceneSlotFlags::IS_PREVIEW))
            })
            .unwrap_or(0);

        if focus >= SCENE_VISIBLE_ROWS {
            ((focus + 1 - SCENE_VISIBLE_ROWS) as u8).min(3)
        } else {
            0
        }
    }

    fn build_audio_state(&self, now_ms: u64) -> SetAudioState {
        let Some(idx) = self.active_audio_index() else {
            return SetAudioState::default();
        };
        let input = &self.audio_inputs[idx];
        let mut flags = AudioFlags::HAS_AUDIO;
        if input.muted {
            flags |= AudioFlags::MUTED;
        }
        if self
            .switcher_overlay_until_ms
            .is_some_and(|until| now_ms < until)
        {
            flags |= AudioFlags::SWITCHER_OVERLAY;
        }
        if self.audio_osd_until_ms.is_some_and(|until| now_ms < until) {
            flags |= AudioFlags::SHOW_OSD;
        }
        if self.config.audio.peak_meter {
            flags |= AudioFlags::HAS_PEAK;
        }

        let alias = self.config.audio_alias(&input.name);
        SetAudioState {
            input_idx: idx.min(u8::MAX as usize) as u8,
            input_count: self.audio_inputs.len().min(u8::MAX as usize) as u8,
            audio_flags: flags,
            volume_db_x10: db_to_wire_x10(input.volume_db),
            meter_pct: db_to_obs_meter_pct(input.volume_db),
            peak_pct: if self.config.audio.peak_meter {
                input.peak_pct.min(100)
            } else {
                0
            },
            name: BoundedStr::from_str_lossy(alias),
        }
    }

    fn build_menu_view(&self) -> (SetMenuHeader, Vec<SetMenuItem>) {
        let Some(ref menu) = self.menu else {
            return (SetMenuHeader::default(), Vec::new());
        };

        let online = self.obs_conn == ObsConnectionState::Connected;
        let max_b = self.config.effective_max_brightness().max(1);
        let pct = ((u16::from(self.live_brightness) * 100) / u16::from(max_b)).min(100);

        match menu.screen {
            MenuScreen::Root => {
                let items = vec![
                    SetMenuItem {
                        item_idx: 0,
                        item_flags: if online && !self.audio_inputs.is_empty() {
                            MenuItemFlags::ENABLED | MenuItemFlags::SUBMENU
                        } else {
                            MenuItemFlags::SUBMENU
                        },
                        label: BoundedStr::from_str_lossy("Audio Inputs"),
                        value: BoundedStr::from_str_lossy(">"),
                    },
                    SetMenuItem {
                        item_idx: 1,
                        item_flags: if online {
                            MenuItemFlags::ENABLED | MenuItemFlags::DANGER
                        } else {
                            MenuItemFlags::DANGER
                        },
                        label: BoundedStr::from_str_lossy("Stream"),
                        value: BoundedStr::from_str_lossy(if self.streaming {
                            "LIVE"
                        } else {
                            "OFF"
                        }),
                    },
                    SetMenuItem {
                        item_idx: 2,
                        item_flags: if online {
                            MenuItemFlags::ENABLED | MenuItemFlags::TOGGLE
                        } else {
                            MenuItemFlags::TOGGLE
                        },
                        label: BoundedStr::from_str_lossy("Recording"),
                        value: BoundedStr::from_str_lossy(if self.recording {
                            if self.record_paused {
                                "PAUSE"
                            } else {
                                "REC"
                            }
                        } else {
                            "OFF"
                        }),
                    },
                    SetMenuItem {
                        item_idx: 3,
                        item_flags: if online && self.replay_buffer_available {
                            MenuItemFlags::ENABLED | MenuItemFlags::TOGGLE
                        } else {
                            MenuItemFlags::TOGGLE
                        },
                        label: BoundedStr::from_str_lossy("Replay Buffer"),
                        value: BoundedStr::from_str_lossy(if !self.replay_buffer_available {
                            "N/A"
                        } else if self.replay_buffer_active {
                            "ON"
                        } else {
                            "OFF"
                        }),
                    },
                    SetMenuItem {
                        item_idx: 4,
                        item_flags: if online {
                            MenuItemFlags::ENABLED | MenuItemFlags::TOGGLE
                        } else {
                            MenuItemFlags::TOGGLE
                        },
                        label: BoundedStr::from_str_lossy("Studio Mode"),
                        value: BoundedStr::from_str_lossy(if self.studio_mode {
                            "ON"
                        } else {
                            "OFF"
                        }),
                    },
                    SetMenuItem {
                        item_idx: 5,
                        item_flags: if menu.editing_brightness {
                            MenuItemFlags::ENABLED | MenuItemFlags::CHECKED
                        } else {
                            MenuItemFlags::ENABLED
                        },
                        label: BoundedStr::from_str_lossy("LED Brightness"),
                        value: BoundedStr::from_str_lossy(&if menu.editing_brightness {
                            format!("<{pct}%>")
                        } else {
                            format!("{pct}%")
                        }),
                    },
                    SetMenuItem {
                        item_idx: 6,
                        item_flags: MenuItemFlags::ENABLED | MenuItemFlags::DANGER,
                        label: BoundedStr::from_str_lossy("Enter Bootloader"),
                        value: BoundedStr::from_str_lossy("HOLD"),
                    },
                ];

                let header = SetMenuHeader {
                    active: true,
                    selected_idx: menu.selected_idx as u8,
                    item_count: items.len() as u8,
                    scroll_offset: menu.scroll_offset as u8,
                    title: BoundedStr::from_str_lossy("MENU"),
                };
                (header, items)
            }
            MenuScreen::AudioInputs => {
                let mut items = Vec::new();
                for (i, input) in self.audio_inputs.iter().take(MAX_MENU_ITEMS).enumerate() {
                    let is_active = self.active_audio_name.as_deref() == Some(input.name.as_str());
                    let mut flags = MenuItemFlags::ENABLED;
                    if is_active {
                        flags |= MenuItemFlags::CHECKED;
                    }
                    let val = if input.muted {
                        "MUTE"
                    } else if is_active {
                        "ACT"
                    } else {
                        ""
                    };
                    items.push(SetMenuItem {
                        item_idx: i as u8,
                        item_flags: flags,
                        label: BoundedStr::from_str_lossy(self.config.audio_alias(&input.name)),
                        value: BoundedStr::from_str_lossy(val),
                    });
                }
                if items.is_empty() {
                    items.push(SetMenuItem {
                        item_idx: 0,
                        item_flags: MenuItemFlags::EMPTY,
                        label: BoundedStr::from_str_lossy("No Audio Inputs"),
                        value: BoundedStr::new(),
                    });
                }
                let header = SetMenuHeader {
                    active: true,
                    selected_idx: menu.selected_idx.min(items.len().saturating_sub(1)) as u8,
                    item_count: items.len() as u8,
                    scroll_offset: menu.scroll_offset as u8,
                    title: BoundedStr::from_str_lossy("AUDIO INPUTS"),
                };
                (header, items)
            }
        }
    }

    fn build_confirm_overlay(&self, now_ms: u64) -> SetConfirmOverlay {
        let Some(ref c) = self.confirm else {
            return SetConfirmOverlay::default();
        };
        let elapsed = now_ms
            .saturating_sub(c.started_at_ms)
            .min(u64::from(c.duration_ms)) as u16;
        SetConfirmOverlay {
            active: true,
            duration_ms: c.duration_ms,
            elapsed_ms: elapsed,
            style: c.style,
            label: BoundedStr::from_str_lossy(&c.label),
        }
    }

    /// Front-edge 6-LED broadcast tally priority resolver (§2.3).
    fn resolve_edge_leds(&self, obs_state: ObsState) -> SetEdgeLeds {
        let edge_cfg = &self.config.leds.edge;
        let style: &EdgeStateStyle = match obs_state {
            // Priority 2: Offline / Connecting
            ObsState::Offline | ObsState::Connecting => &edge_cfg.offline,
            // Priority 3: Dropped Frames Alert
            _ if self.dropped_alert_active => &edge_cfg.dropped_frames,
            // Priority 4: Live + Recording
            ObsState::LiveAndRecording => &edge_cfg.live_and_recording,
            // Priority 5: Live Only
            ObsState::Live => &edge_cfg.live,
            // Priority 6: Recording Only
            ObsState::Recording => &edge_cfg.recording,
            // Priority 7: Idle (OBS Connected)
            ObsState::Idle => &edge_cfg.idle,
        };

        let mode = style.pattern.to_wire();
        let primary = style.primary_rgb();
        let secondary = style.secondary_rgb();
        let mut per_led = [primary; EDGE_LED_COUNT];
        if matches!(mode, EdgeLedMode::Split | EdgeLedMode::SplitBreathe) {
            per_led[3] = secondary;
            per_led[4] = secondary;
            per_led[5] = secondary;
        }

        SetEdgeLeds {
            mode,
            primary,
            secondary,
            period_ms: style.speed_ms,
            per_led,
        }
    }

    /// Per-key 9-LED backlight priority resolver (§2.3).
    fn resolve_key_leds(
        &self,
        obs_state: ObsState,
        slots: &[SetSceneSlot; KEY_COUNT],
    ) -> SetKeyLeds {
        let palette = &self.config.leds.keys;
        let mut rgb = [palette.unmapped.rgb(); KEY_COUNT];
        let mut effect = [LedEffect::Solid; KEY_COUNT];

        // Priority 1: Offline (only Key 8 soft white when Menu is open)
        if matches!(obs_state, ObsState::Offline | ObsState::Connecting) {
            if self.menu.is_some() {
                rgb[7] = Rgb::new(0x80, 0x80, 0x80);
            }
            if let Some(ref c) = self.confirm {
                if let ConfirmTrigger::Key(k) = c.trigger {
                    let idx = usize::from(k - 1);
                    rgb[idx] = palette.confirm_fill.rgb();
                    effect[idx] = LedEffect::PulseFast;
                }
            }
            return SetKeyLeds { rgb, effect };
        }

        // Priority 3: Menu Open -> Key 8 Back/Exit soft white, Keys 1..7 off
        if self.menu.is_some() {
            rgb[7] = Rgb::new(0x80, 0x80, 0x80);
            if let Some(ref c) = self.confirm {
                if let ConfirmTrigger::Key(k) = c.trigger {
                    let idx = usize::from(k - 1);
                    rgb[idx] = palette.confirm_fill.rgb();
                    effect[idx] = LedEffect::PulseFast;
                }
            }
            return SetKeyLeds { rgb, effect };
        }

        let fn_active = self.is_fn_active();
        let fn_key_idx = usize::from(self.config.fn_config.key - 1);

        for i in 0..KEY_COUNT {
            let key_num = (i + 1) as u8;

            // Priority 4: FN Held layer
            if fn_active {
                if i == fn_key_idx {
                    rgb[i] = palette.fn_held.rgb();
                    effect[i] = if self.fn_locked {
                        LedEffect::PulseSlow
                    } else {
                        LedEffect::Solid
                    };
                    continue;
                }
                let action = self.resolve_key_action(key_num, true);
                match action {
                    KeyAction::None => {
                        rgb[i] = palette.unmapped.rgb();
                    }
                    KeyAction::ToggleStream { .. } => {
                        rgb[i] = palette.confirm_fill.rgb();
                        if self.streaming {
                            effect[i] = LedEffect::PulseSlow;
                        }
                    }
                    KeyAction::OpenMenu => {
                        rgb[i] = Rgb::new(0xC0, 0xC0, 0xC0);
                    }
                    _ => {
                        if slots[i].slot_flags.contains(SceneSlotFlags::ACTION_ACTIVE) {
                            rgb[i] = palette.action_active.rgb();
                        } else {
                            rgb[i] = palette.action_inactive.rgb();
                        }
                    }
                }
                continue;
            }

            // Normal layer (Priorities 5..8)
            if i == fn_key_idx {
                rgb[i] = palette.action_inactive.rgb();
                continue;
            }

            let slot = &slots[i];
            if !slot.slot_flags.contains(SceneSlotFlags::PRESENT)
                || slot.slot_flags.contains(SceneSlotFlags::UNAVAILABLE)
            {
                rgb[i] = palette.unmapped.rgb();
                continue;
            }

            let action = self.resolve_key_action(key_num, false);
            let custom_color = match action {
                KeyAction::Scene { color, .. } | KeyAction::SceneSlot { color, .. } => {
                    color.map(|c| c.rgb())
                }
                _ => None,
            };

            if slot.slot_flags.contains(SceneSlotFlags::IS_PROGRAM) {
                rgb[i] = custom_color.unwrap_or_else(|| palette.active_scene.rgb());
            } else if slot.slot_flags.contains(SceneSlotFlags::IS_PREVIEW) {
                rgb[i] = palette.preview_scene.rgb();
            } else if slot.slot_flags.contains(SceneSlotFlags::IS_ACTION) {
                if slot.slot_flags.contains(SceneSlotFlags::ACTION_ACTIVE) {
                    rgb[i] = palette.action_active.rgb();
                } else {
                    rgb[i] = palette.action_inactive.rgb();
                }
            } else {
                rgb[i] = palette.mapped_inactive.rgb();
            }
        }

        // Priority 2: Hold-to-Confirm active overrides target key LED
        if let Some(ref c) = self.confirm {
            if let ConfirmTrigger::Key(k) = c.trigger {
                let idx = usize::from(k - 1);
                rgb[idx] = palette.confirm_fill.rgb();
                effect[idx] = LedEffect::PulseFast;
            }
        }

        SetKeyLeds { rgb, effect }
    }
}
