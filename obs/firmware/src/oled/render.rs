//! Pixel-exact 128x64 SH1106 framebuffer and broadcast UI views (§3).

use core::fmt::{self, Write};

use core::sync::atomic::Ordering;
use greycode_obs_protocol::{
    AudioFlags, ConfirmStyle, ObsState, SceneSlotFlags, ToastLevel, TopBarFlags, KEY_COUNT,
    VOLUME_NEG_INF_DB_X10,
};

use crate::board::{OLED_HEIGHT, OLED_PAGES, OLED_WIDTH};
use crate::oled::font::{glyph_4x6, glyph_5x8, icon_5x8, Icon};
use crate::oled::menu::{draw_offline_menu, draw_online_menu};
use crate::state::{AppState, USB_CONFIGURED};

/// Allocation-free stack string builder for formatting OLED labels & numbers.
pub struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<const N: usize> Default for StackStr<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            let need = ch.len_utf8();
            if self.len + need > N {
                break;
            }
            let mut tmp = [0u8; 4];
            let bytes = ch.encode_utf8(&mut tmp).as_bytes();
            self.buf[self.len..self.len + need].copy_from_slice(bytes);
            self.len += need;
        }
        Ok(())
    }
}

/// 1,024-byte 1-bit page-oriented framebuffer matching SH1106 GDDRAM layout (`8 pages x 128 cols`).
pub struct Framebuffer {
    pub pages: [u8; OLED_WIDTH * OLED_PAGES],
}

impl Framebuffer {
    pub const fn new() -> Self {
        Self {
            pages: [0u8; OLED_WIDTH * OLED_PAGES],
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.pages.fill(0);
    }

    #[inline]
    pub fn page_slice(&self, page: usize) -> &[u8] {
        let start = page * OLED_WIDTH;
        &self.pages[start..start + OLED_WIDTH]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: i32, y: i32, on: bool) {
        if x < 0 || y < 0 || x >= OLED_WIDTH as i32 || y >= OLED_HEIGHT as i32 {
            return;
        }
        let ux = x as usize;
        let uy = y as usize;
        let idx = (uy >> 3) * OLED_WIDTH + ux;
        let mask = 1u8 << (uy & 7);
        if on {
            self.pages[idx] |= mask;
        } else {
            self.pages[idx] &= !mask;
        }
    }

    #[inline]
    pub fn invert_pixel(&mut self, x: i32, y: i32) {
        if x < 0 || y < 0 || x >= OLED_WIDTH as i32 || y >= OLED_HEIGHT as i32 {
            return;
        }
        let ux = x as usize;
        let uy = y as usize;
        let idx = (uy >> 3) * OLED_WIDTH + ux;
        let mask = 1u8 << (uy & 7);
        self.pages[idx] ^= mask;
    }

    pub fn hline(&mut self, x: i32, y: i32, w: i32, on: bool) {
        for dx in 0..w {
            self.set_pixel(x + dx, y, on);
        }
    }

    pub fn vline(&mut self, x: i32, y: i32, h: i32, on: bool) {
        for dy in 0..h {
            self.set_pixel(x, y + dy, on);
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, on: bool) {
        for dy in 0..h {
            for dx in 0..w {
                self.set_pixel(x + dx, y + dy, on);
            }
        }
    }

    pub fn fill_checker_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        for dy in 0..h {
            for dx in 0..w {
                let px = x + dx;
                let py = y + dy;
                if ((px + py) & 1) == 0 {
                    self.set_pixel(px, py, true);
                }
            }
        }
    }

    pub fn draw_rect(&mut self, x: i32, y: i32, w: i32, h: i32, on: bool) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.hline(x, y, w, on);
        self.hline(x, y + h - 1, w, on);
        self.vline(x, y, h, on);
        self.vline(x + w - 1, y, h, on);
    }

    pub fn draw_glyph_5x8(&mut self, x: i32, y: i32, glyph: [u8; 5], on: bool) {
        for (col, bits) in glyph.iter().enumerate() {
            let mut b = *bits;
            for row in 0..8 {
                if (b & 1) != 0 {
                    self.set_pixel(x + col as i32, y + row, on);
                }
                b >>= 1;
            }
        }
    }

    pub fn draw_icon_5x8(&mut self, x: i32, y: i32, icon: Icon, on: bool) {
        self.draw_glyph_5x8(x, y, icon_5x8(icon), on);
    }

    pub fn measure_str_5x8(&self, s: &str) -> i32 {
        let count = s.chars().count() as i32;
        if count == 0 {
            0
        } else {
            count * 6 - 1
        }
    }

    /// Draw UTF-8 string using `FONT_5X8` up to `max_x`, appending `…` if truncated.
    pub fn draw_str_5x8(&mut self, mut x: i32, y: i32, s: &str, max_x: i32, on: bool) {
        let mut iter = s.chars().peekable();
        while let Some(ch) = iter.next() {
            let has_more = iter.peek().is_some();
            if x + 5 > max_x {
                break;
            }
            if has_more && x + 11 > max_x {
                self.draw_icon_5x8(x, y, Icon::Ellipsis, on);
                break;
            }
            self.draw_glyph_5x8(x, y, glyph_5x8(ch), on);
            x += 6;
        }
    }

    pub fn draw_str_5x8_centered(&mut self, x0: i32, width: i32, y: i32, s: &str, on: bool) {
        let w = self.measure_str_5x8(s);
        let x = x0 + ((width - w).max(0)) / 2;
        self.draw_str_5x8(x, y, s, x0 + width, on);
    }

    pub fn draw_glyph_4x6(&mut self, x: i32, y: i32, glyph: [u8; 4], on: bool) {
        for (col, bits) in glyph.iter().enumerate() {
            let mut b = *bits;
            for row in 0..6 {
                if (b & 1) != 0 {
                    self.set_pixel(x + col as i32, y + row, on);
                }
                b >>= 1;
            }
        }
    }

    pub fn measure_str_4x6(&self, s: &str) -> i32 {
        let count = s.chars().count() as i32;
        if count == 0 {
            0
        } else {
            count * 5 - 1
        }
    }

    pub fn draw_str_4x6(&mut self, mut x: i32, y: i32, s: &str, max_x: i32, on: bool) {
        for ch in s.chars() {
            if x + 4 > max_x {
                break;
            }
            self.draw_glyph_4x6(x, y, glyph_4x6(ch), on);
            x += 5;
        }
    }

    pub fn draw_str_4x6_centered(&mut self, x0: i32, width: i32, y: i32, s: &str, on: bool) {
        let w = self.measure_str_4x6(s);
        let x = x0 + ((width - w).max(0)) / 2;
        self.draw_str_4x6(x, y, s, x0 + width, on);
    }
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self::new()
    }
}

/// Format signed `volume_db_x10` into compact dB string (`"-inf"`, `"0.0dB"`, `"-6.5dB"`).
fn format_db(db_x10: i16) -> StackStr<12> {
    let mut s = StackStr::<12>::new();
    if db_x10 <= VOLUME_NEG_INF_DB_X10 {
        let _ = s.write_str("-inf");
        return s;
    }
    let neg = db_x10 < 0;
    let abs = db_x10.unsigned_abs();
    let whole = abs / 10;
    let frac = abs % 10;
    if neg {
        let _ = write!(s, "-{}.{}dB", whole, frac);
    } else {
        let _ = write!(s, "{}.{}dB", whole, frac);
    }
    s
}

/// Render the complete 128x64 UI into `fb` for the current `AppState` and timestamp `now_ms`.
pub fn render_ui(fb: &mut Framebuffer, state: &AppState, now_ms: u64) {
    fb.clear();

    // Highest priority: Bootloader entry splash.
    if state.entering_bootloader {
        draw_bootloader_splash(fb);
        return;
    }

    let link_alive = state.is_link_alive(now_ms);

    // Global Top-Bar Invariant (y = 0..8) + H-Divider (y = 9).
    draw_top_bar(fb, state, link_alive);
    fb.hline(0, 9, 128, true);

    // Body view selection by priority.
    if !link_alive {
        if state.offline_menu.active {
            draw_offline_menu(fb, state);
            if let Some((elapsed, duration)) = state.active_confirm_progress(now_ms) {
                draw_confirm_modal(
                    fb,
                    "ENTER BOOTLOADER",
                    "RPI-RP2 UF2",
                    ConfirmStyle::Bootloader,
                    elapsed,
                    duration,
                );
            }
        } else {
            draw_offline_screen(fb);
        }
        return;
    }

    // Online body view.
    if state.menu_header.active {
        draw_online_menu(fb, state);
    } else if state
        .audio
        .audio_flags
        .contains(AudioFlags::SWITCHER_OVERLAY)
    {
        draw_audio_switcher(fb, state);
    } else {
        draw_normal_live(fb, state, now_ms);
    }

    // Toast overlay (non-blocking bottom banner when active and no Hold-to-Confirm).
    let confirm_active = state.active_confirm_progress(now_ms);
    if confirm_active.is_none()
        && state.toast.level != ToastLevel::Clear
        && now_ms < state.toast_until_ms
    {
        draw_toast(fb, state.toast.level, state.toast.text.as_str());
    }

    // Hold-to-Confirm modal overlays everything below top bar.
    if let Some((elapsed, duration)) = confirm_active {
        let title = match state.confirm.style {
            ConfirmStyle::Bootloader => "ENTER BOOTLOADER",
            ConfirmStyle::Danger => "HOLD TO CONFIRM",
            ConfirmStyle::Normal => "HOLD ACTION",
        };
        draw_confirm_modal(
            fb,
            title,
            state.confirm.label.as_str(),
            state.confirm.style,
            elapsed,
            duration,
        );
    }
}

/// Global Top Bar: `(0, 0, 128, 9)`.
fn draw_top_bar(fb: &mut Framebuffer, state: &AppState, link_alive: bool) {
    let flags = state.top_bar.status_flags;

    // 1. Left telemetry (x = 1..65)
    if link_alive && state.top_bar.obs_state != ObsState::Offline {
        let fps = (state.top_bar.fps_x10 + 5) / 10;
        let drop_whole = state.top_bar.dropped_pct_x10 / 10;
        let drop_tenths = state.top_bar.dropped_pct_x10 % 10;

        let mut fps_str = StackStr::<10>::new();
        let _ = write!(fps_str, "{}f ", fps);
        fb.draw_str_4x6(1, 2, fps_str.as_str(), 28, true);

        let mut drop_str = StackStr::<12>::new();
        let _ = write!(drop_str, "{}.{}%", drop_whole, drop_tenths);
        let drop_x = 1 + fb.measure_str_4x6(fps_str.as_str()) + 2;
        if flags.contains(TopBarFlags::DROPPED_ALERT) {
            let dw = fb.measure_str_4x6(drop_str.as_str()) + 4;
            fb.fill_rect(drop_x - 1, 0, dw, 9, true);
            fb.draw_str_4x6(drop_x + 1, 2, drop_str.as_str(), 65, false);
        } else {
            fb.draw_str_4x6(drop_x, 2, drop_str.as_str(), 65, true);
        }
    } else if !link_alive {
        fb.draw_str_4x6(1, 2, "NO LINK", 64, true);
    } else {
        fb.draw_str_4x6(1, 2, "OBS OFFLINE", 64, true);
    }

    // 2. Mode badges: ST (66..78) & FN (80..94)
    if link_alive && flags.contains(TopBarFlags::STUDIO_MODE) {
        fb.draw_rect(66, 0, 13, 9, true);
        fb.draw_str_4x6(68, 2, "ST", 78, true);
    }
    if link_alive && flags.contains(TopBarFlags::FN_HELD) {
        fb.fill_rect(81, 0, 13, 9, true);
        fb.draw_str_4x6(83, 2, "FN", 93, false);
    }

    // 3. Status pill (96..127, y = 0..8)
    let (pill_text, solid) = if !link_alive {
        ("OFFL", false)
    } else {
        match state.top_bar.obs_state {
            ObsState::Live => ("LIVE", true),
            ObsState::Recording => ("REC", true),
            ObsState::LiveAndRecording => ("L+R", true),
            ObsState::Idle => ("IDLE", false),
            ObsState::Connecting => ("CONN", false),
            ObsState::Offline => ("OFFL", false),
        }
    };

    if solid {
        fb.fill_rect(96, 0, 32, 9, true);
        fb.draw_str_4x6_centered(96, 32, 2, pill_text, false);
    } else {
        fb.draw_rect(96, 0, 32, 9, true);
        fb.draw_str_4x6_centered(96, 32, 2, pill_text, true);
    }
}

/// View A: Normal Live Broadcast (6-row scene list + vertical volume gauge w/ live peak tick + Q2 OSD).
fn draw_normal_live(fb: &mut Framebuffer, state: &AppState, now_ms: u64) {
    // --- Left Scene Pane: (0, 10, 105, 54) -> 6 rows x 9 px ---
    let scroll = usize::from(state.top_bar.scene_scroll_offset.min(3));
    let mut has_more_below = false;
    for slot in &state.scenes[(scroll + 6).min(KEY_COUNT)..KEY_COUNT] {
        if slot.slot_flags.contains(SceneSlotFlags::PRESENT) {
            has_more_below = true;
            break;
        }
    }

    for row in 0..6 {
        let idx = scroll + row;
        if idx >= KEY_COUNT {
            break;
        }
        let slot = &state.scenes[idx];
        if !slot.slot_flags.contains(SceneSlotFlags::PRESENT) {
            continue;
        }

        let y = 10 + (row as i32) * 9;
        let is_prog = slot.slot_flags.contains(SceneSlotFlags::IS_PROGRAM);
        let is_prev = slot.slot_flags.contains(SceneSlotFlags::IS_PREVIEW);
        let is_unavail = slot.slot_flags.contains(SceneSlotFlags::UNAVAILABLE);
        let is_action_active = slot.slot_flags.contains(SceneSlotFlags::ACTION_ACTIVE);

        let right_margin = if (row == 0 && scroll > 0) || (row == 5 && has_more_below) {
            97
        } else {
            103
        };

        let mut text = StackStr::<44>::new();
        let _ = write!(text, "{}.{}", slot.display_num, slot.name.as_str());

        if is_prog {
            fb.fill_rect(0, y, 104, 9, true);
            fb.draw_str_5x8(2, y + 1, text.as_str(), right_margin, false);
        } else if is_prev {
            fb.draw_rect(0, y, 104, 9, true);
            fb.draw_icon_5x8(2, y + 1, Icon::RightArrow, true);
            fb.draw_str_5x8(8, y + 1, text.as_str(), right_margin, true);
        } else {
            fb.draw_str_5x8(2, y + 1, text.as_str(), right_margin, true);
            if is_unavail {
                fb.draw_str_4x6(right_margin - 4, y + 2, "!", right_margin, true);
            } else if is_action_active {
                fb.draw_icon_5x8(right_margin - 5, y + 1, Icon::Bullet, true);
            }
        }
    }

    if scroll > 0 {
        let top_is_prog = state.scenes[scroll]
            .slot_flags
            .contains(SceneSlotFlags::IS_PROGRAM);
        fb.draw_icon_5x8(98, 11, Icon::UpChevron, !top_is_prog);
    }
    if has_more_below {
        let bot_idx = scroll + 5;
        let bot_is_prog = bot_idx < KEY_COUNT
            && state.scenes[bot_idx]
                .slot_flags
                .contains(SceneSlotFlags::IS_PROGRAM);
        fb.draw_icon_5x8(98, 56, Icon::DownChevron, !bot_is_prog);
    }

    // --- Vertical Divider: (105, 10, 1, 54) ---
    fb.vline(105, 10, 54, true);

    // --- Right Volume Pane: (106, 10, 22, 54) ---
    let audio = &state.audio;
    let muted = audio.audio_flags.contains(AudioFlags::MUTED);
    let has_audio = audio.audio_flags.contains(AudioFlags::HAS_AUDIO);
    let has_peak = audio.audio_flags.contains(AudioFlags::HAS_PEAK);

    // Q2: Short audio alias above vertical bar (up to 3 chars, centered at x=107..127, y=11)
    let mut alias = StackStr::<16>::new();
    for ch in audio.name.as_str().chars().take(3) {
        let _ = alias.write_char(ch);
    }
    if !alias.is_empty() {
        fb.draw_str_5x8_centered(107, 20, 11, alias.as_str(), true);
    } else if has_audio {
        fb.draw_str_4x6_centered(107, 20, 12, "VOL", true);
    } else {
        fb.draw_str_4x6_centered(107, 20, 12, "---", true);
    }

    // Framed vertical gauge: outer (111, 19, 12, 33), inner (113, 21, 8, 29)
    fb.draw_rect(111, 19, 12, 33, true);
    if has_audio {
        let pct = i32::from(audio.meter_pct.min(100));
        let fill_h = (pct * 29 + 50) / 100;
        if fill_h > 0 {
            let fill_y = 21 + (29 - fill_h);
            if muted {
                fb.fill_checker_rect(113, fill_y, 8, fill_h);
            } else {
                fb.fill_rect(113, fill_y, 8, fill_h, true);
            }
        }

        // Q2: Live OBS peak meter tick inside vertical volume bar
        if has_peak && !muted && audio.peak_pct > 0 {
            let peak_px = (i32::from(audio.peak_pct.min(100)) * 28 + 50) / 100;
            let peak_y = 21 + (28 - peak_px).clamp(0, 28);
            for dx in 0..8 {
                fb.invert_pixel(113 + dx, peak_y);
            }
        }
    }

    // Bottom mute badge / speaker icon: (107, 53, 20, 10)
    if has_audio {
        if muted {
            fb.fill_rect(107, 54, 20, 9, true);
            fb.draw_str_4x6_centered(107, 20, 56, "MUTE", false);
        } else {
            fb.draw_icon_5x8(114, 55, Icon::SpeakerOn, true);
        }
    } else {
        fb.draw_str_4x6_centered(107, 20, 56, "--", true);
    }

    // Q2: 2-second transient OSD banner on knob turn/mute (when no toast is active)
    if has_audio && now_ms < state.audio_osd_until_ms {
        let mut osd = StackStr::<48>::new();
        if muted {
            let _ = write!(osd, "{} MUTE", audio.name.as_str());
        } else {
            let db = format_db(audio.volume_db_x10);
            let _ = write!(osd, "{} {}", audio.name.as_str(), db.as_str());
        }
        draw_audio_osd_banner(fb, osd.as_str(), muted);
    }
}

/// Q2: 2-second bottom OSD banner shown on knob turn or mute toggle.
fn draw_audio_osd_banner(fb: &mut Framebuffer, text: &str, muted: bool) {
    fb.hline(0, 51, 128, false);
    if muted {
        fb.fill_rect(0, 52, 128, 12, true);
        fb.draw_str_5x8_centered(2, 124, 54, text, false);
    } else {
        fb.fill_rect(0, 52, 128, 12, false);
        fb.draw_rect(0, 52, 128, 12, true);
        fb.draw_str_5x8_centered(2, 124, 54, text, true);
    }
}

/// View B: FN + Knob Audio Input Switcher overlay.
fn draw_audio_switcher(fb: &mut Framebuffer, state: &AppState) {
    let audio = &state.audio;
    let muted = audio.audio_flags.contains(AudioFlags::MUTED);
    let has_peak = audio.audio_flags.contains(AudioFlags::HAS_PEAK);

    // Header (0, 10, 128, 9)
    fb.draw_str_5x8(2, 11, "AUDIO INPUT", 96, true);
    let mut counter = StackStr::<10>::new();
    let count = audio.input_count.max(1);
    let idx_disp = audio.input_idx.saturating_add(1).min(count);
    let _ = write!(counter, "{}/{}", idx_disp, count);
    let cw = fb.measure_str_5x8(counter.as_str());
    fb.draw_str_5x8(126 - cw, 11, counter.as_str(), 127, true);
    fb.hline(0, 19, 128, true);

    // Selected input inverted bar (0, 22, 128, 12)
    fb.fill_rect(0, 22, 128, 12, true);
    let mut name_line = StackStr::<42>::new();
    let _ = write!(name_line, "{}.{}", idx_disp, audio.name.as_str());
    fb.draw_str_5x8(3, 24, name_line.as_str(), 114, false);
    fb.draw_icon_5x8(
        118,
        24,
        if muted {
            Icon::SpeakerMute
        } else {
            Icon::SpeakerOn
        },
        false,
    );

    // Horizontal volume bar (2, 38, 84, 10) + dB / MUTE label
    fb.draw_rect(2, 38, 84, 10, true);
    let fill_w = (i32::from(audio.meter_pct.min(100)) * 80 + 50) / 100;
    if fill_w > 0 {
        if muted {
            fb.fill_checker_rect(4, 40, fill_w, 6);
        } else {
            fb.fill_rect(4, 40, fill_w, 6, true);
        }
    }
    if has_peak && !muted && audio.peak_pct > 0 {
        let px = 4 + ((i32::from(audio.peak_pct.min(100)) * 79 + 50) / 100).clamp(0, 79);
        for dy in 0..6 {
            fb.invert_pixel(px, 40 + dy);
        }
    }

    if muted {
        fb.fill_rect(90, 38, 36, 10, true);
        fb.draw_str_4x6_centered(90, 36, 40, "MUTE", false);
    } else {
        let db = format_db(audio.volume_db_x10);
        fb.draw_str_4x6(90, 40, db.as_str(), 127, true);
    }

    fb.draw_str_4x6_centered(0, 128, 55, "TURN:SEL  PUSH:MUTE", true);
}

/// View C: Hold-to-Confirm 30 Hz animated progress modal.
fn draw_confirm_modal(
    fb: &mut Framebuffer,
    title: &str,
    label: &str,
    style: ConfirmStyle,
    elapsed_ms: u16,
    duration_ms: u16,
) {
    // Halo + Frame
    fb.fill_rect(5, 13, 118, 44, false);
    fb.draw_rect(6, 14, 116, 42, true);
    if matches!(style, ConfirmStyle::Danger | ConfirmStyle::Bootloader) {
        fb.hline(7, 15, 114, true);
    }

    // Line 1: title
    fb.draw_str_4x6_centered(8, 112, 18, title, true);
    // Line 2: action label
    fb.draw_str_5x8_centered(8, 112, 27, label, true);

    // Progress bar: outer (14, 38, 100, 9), inner (16, 40, 96, 5)
    fb.draw_rect(14, 38, 100, 9, true);
    let dur = u32::from(duration_ms.max(1));
    let el = u32::from(elapsed_ms).min(dur);
    let fill_w = ((el * 96) / dur) as i32;
    if fill_w > 0 {
        fb.fill_rect(16, 40, fill_w, 5, true);
    }

    // Remaining countdown in FONT_4X6
    let rem_ms = dur.saturating_sub(el);
    let rem_tenths = rem_ms.div_ceil(100);
    let mut cd = StackStr::<28>::new();
    let _ = write!(
        cd,
        "{}.{}S RELEASE: CANCEL",
        rem_tenths / 10,
        rem_tenths % 10
    );
    fb.draw_str_4x6_centered(8, 112, 49, cd.as_str(), true);
}

/// Transient bottom toast overlay `(0, 51, 128, 13)`.
fn draw_toast(fb: &mut Framebuffer, level: ToastLevel, text: &str) {
    fb.hline(0, 51, 128, false);
    match level {
        ToastLevel::Error | ToastLevel::Warn => {
            fb.fill_rect(0, 52, 128, 12, true);
            fb.draw_str_5x8(3, 54, text, 125, false);
        }
        ToastLevel::Info | ToastLevel::Ok => {
            fb.fill_rect(0, 52, 128, 12, false);
            fb.draw_rect(0, 52, 128, 12, true);
            fb.draw_str_5x8(3, 54, text, 125, true);
        }
        ToastLevel::Clear => {}
    }
}

/// Standalone Offline / Waiting for Host screen.
fn draw_offline_screen(fb: &mut Framebuffer) {
    fb.draw_str_5x8_centered(0, 128, 18, "GREYCODE OBS", true);
    let status = if USB_CONFIGURED.load(Ordering::Acquire) {
        "NO DAEMON LINK"
    } else {
        "WAITING FOR USB"
    };
    fb.draw_str_4x6_centered(0, 128, 32, status, true);
    fb.hline(20, 44, 88, true);
    fb.draw_str_4x6_centered(0, 128, 50, "FN+K8: LOCAL MENU", true);
}

/// Full-screen Bootloader entry splash before invoking RP2040 ROM `reset_to_usb_boot`.
fn draw_bootloader_splash(fb: &mut Framebuffer) {
    fb.draw_rect(4, 8, 120, 48, true);
    fb.draw_rect(6, 10, 116, 44, true);
    fb.draw_str_5x8_centered(8, 112, 22, "BOOTLOADER...", true);
    fb.draw_str_4x6_centered(8, 112, 37, "MOUNTING RPI-RP2", true);
}
