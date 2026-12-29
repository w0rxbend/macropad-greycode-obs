//! Structured OLED Menu view renderer (both host-driven Menu and local offline Maintenance Menu).

use core::fmt::Write;

use greycode_obs_protocol::{MenuItemFlags, MAX_BRIGHTNESS_CAP, MAX_MENU_ITEMS};

use crate::oled::font::Icon;
use crate::oled::render::{Framebuffer, StackStr};
use crate::state::{AppState, OfflineMenuState};

const MENU_VISIBLE_ROWS: usize = 5;
const MENU_ROW_Y0: i32 = 19;
const MENU_ROW_H: i32 = 9;

/// Render the host-driven structured OLED menu (`SetMenuHeader` + `SetMenuItem`).
pub fn draw_online_menu(fb: &mut Framebuffer, state: &AppState) {
    // Header bar at (0, 10, 128, 9)
    let title = if state.menu_header.title.is_empty() {
        "MENU"
    } else {
        state.menu_header.title.as_str()
    };
    fb.draw_str_5x8(2, 11, title, 82, true);
    fb.draw_str_4x6(92, 12, "BACK:K8", 127, true);
    fb.hline(0, 18, 128, true);

    let total = usize::from(state.menu_header.item_count).min(MAX_MENU_ITEMS);
    let scroll = usize::from(state.menu_header.scroll_offset);
    let selected = usize::from(state.menu_header.selected_idx);

    for row in 0..MENU_VISIBLE_ROWS {
        let idx = scroll + row;
        if idx >= total {
            break;
        }
        let item = &state.menu_items[idx];
        let y = MENU_ROW_Y0 + (row as i32) * MENU_ROW_H;
        let is_selected = idx == selected;

        if is_selected {
            fb.fill_rect(0, y, 128, MENU_ROW_H, true);
        }

        let fg = !is_selected;

        // Right-side value / chevron / checkbox
        let mut right = StackStr::<20>::new();
        if !item.value.is_empty() {
            let _ = write!(right, "{}", item.value.as_str());
        } else if item.item_flags.contains(MenuItemFlags::SUBMENU) {
            let _ = right.write_str(">");
        } else if item.item_flags.contains(MenuItemFlags::CHECKED) {
            let _ = right.write_str("[*]");
        } else if item.item_flags.contains(MenuItemFlags::TOGGLE) {
            let _ = right.write_str("[ ]");
        }

        let right_w = if right.is_empty() {
            0
        } else {
            fb.measure_str_5x8(right.as_str())
        };
        let chevron_pad = if row == 0 && scroll > 0
            || row + 1 == MENU_VISIBLE_ROWS && scroll + MENU_VISIBLE_ROWS < total
        {
            10
        } else {
            2
        };
        let value_x = 128 - chevron_pad - right_w;

        if !right.is_empty() {
            fb.draw_str_5x8(value_x, y + 1, right.as_str(), 128 - chevron_pad, fg);
        }

        let label_max_x = if right.is_empty() {
            128 - chevron_pad
        } else {
            (value_x - 3).max(20)
        };

        let mut line = StackStr::<40>::new();
        let _ = write!(line, "{}.{}", idx + 1, item.label.as_str());
        fb.draw_str_5x8(2, y + 1, line.as_str(), label_max_x, fg);

        // Scroll chevrons on right margin
        if row == 0 && scroll > 0 {
            fb.draw_icon_5x8(121, y + 1, Icon::UpChevron, fg);
        }
        if row + 1 == MENU_VISIBLE_ROWS && scroll + MENU_VISIBLE_ROWS < total {
            fb.draw_icon_5x8(121, y + 1, Icon::DownChevron, fg);
        }
    }
}

/// Render the standalone offline local Maintenance Menu (Brightness, Encoder Detents, Bootloader).
pub fn draw_offline_menu(fb: &mut Framebuffer, state: &AppState) {
    fb.draw_str_5x8(2, 11, "MAINTENANCE", 86, true);
    fb.draw_str_4x6(92, 12, "BACK:K8", 127, true);
    fb.hline(0, 18, 128, true);

    let pct = ((u16::from(state.brightness) * 100) + u16::from(MAX_BRIGHTNESS_CAP) / 2)
        / u16::from(MAX_BRIGHTNESS_CAP);

    let mut bright_val = StackStr::<12>::new();
    if state.offline_menu.editing
        && state.offline_menu.selected_idx == OfflineMenuState::ITEM_BRIGHTNESS
    {
        let _ = write!(bright_val, "<{}%>", pct);
    } else {
        let _ = write!(bright_val, "{}%", pct);
    }

    let mut ppd_val = StackStr::<12>::new();
    if state.offline_menu.editing
        && state.offline_menu.selected_idx == OfflineMenuState::ITEM_DETENTS
    {
        let _ = write!(ppd_val, "<{}>", state.pulses_per_detent);
    } else {
        let _ = write!(ppd_val, "{}", state.pulses_per_detent);
    }

    let rows: [(&str, &str); 3] = [
        ("1.LED Bright", bright_val.as_str()),
        ("2.Knob PPD", ppd_val.as_str()),
        ("3.Bootloader", "HOLD"),
    ];

    for (idx, (label, val)) in rows.iter().enumerate() {
        let y = MENU_ROW_Y0 + (idx as i32) * MENU_ROW_H;
        let is_selected = usize::from(state.offline_menu.selected_idx) == idx;
        if is_selected {
            fb.fill_rect(0, y, 128, MENU_ROW_H, true);
        }
        let fg = !is_selected;
        let vw = fb.measure_str_5x8(val);
        let vx = 126 - vw;
        fb.draw_str_5x8(2, y + 1, label, vx - 3, fg);
        fb.draw_str_5x8(vx, y + 1, val, 127, fg);
    }

    // Bottom helper hint
    let hint = if state.offline_menu.selected_idx == OfflineMenuState::ITEM_BOOTLOADER {
        "HOLD KNOB/K1 1.5S"
    } else if state.offline_menu.editing {
        "TURN:ADJ  PUSH:OK"
    } else {
        "TURN:SEL  PUSH:EDIT"
    };
    fb.draw_str_4x6(2, 56, hint, 126, true);
}
