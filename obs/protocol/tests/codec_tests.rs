use std::collections::BTreeMap;

use greycode_obs_protocol::{
    clamp_brightness, decode_host_frame, decode_pad_frame, encode_host_frame, encode_pad_frame,
    msg_type, peek_header, Ack, AckStatus, AudioFlags, BoundedStr, CodecError, ConfirmStyle,
    DeviceConfigFlags, EdgeLedMode, EncoderButton, EncoderDelta, EnterBootloader, FrameFlags,
    Heartbeat, HostFrame, HostHello, HostHelloFlags, HostToPad, KeyEvent, KeyModifiers, LedEffect,
    MenuItemFlags, ObsState, PadCapabilities, PadFrame, PadHello, PadToHost, RawFrame, Rgb,
    SceneSlotFlags, SetAudioState, SetConfirmOverlay, SetDeviceConfig, SetEdgeLeds, SetKeyLeds,
    SetMenuHeader, SetMenuItem, SetSceneSlot, SetToast, SetTopBar, SettingChanged, SettingId,
    ToastLevel, TopBarFlags, BOOTLOADER_GUARD, DEFAULT_HEARTBEAT_TIMEOUT_MS,
    DEFAULT_OLED_IDLE_DIM_S, DEFAULT_OLED_IDLE_SLEEP_S, EDGE_LED_COUNT, HEADER_SIZE, HID_USAGE,
    HID_USAGE_PAGE, KEY_COUNT, MAX_BRIGHTNESS_CAP, MAX_PAYLOAD_LEN, PROTOCOL_MAGIC,
    PROTOCOL_VERSION, REPORT_SIZE, USB_PID, USB_VID, VOLUME_NEG_INF_DB_X10,
};

fn parse_hex_frame(hex: &str) -> RawFrame {
    assert_eq!(
        hex.len(),
        REPORT_SIZE * 2,
        "golden vector must be exactly 128 hex chars (64 bytes)"
    );
    let mut out = [0u8; REPORT_SIZE];
    for (i, chunk) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let s = std::str::from_utf8(chunk).expect("ascii hex");
        out[i] = u8::from_str_radix(s, 16).expect("valid hex byte");
    }
    out
}

fn to_hex(frame: &RawFrame) -> String {
    let mut s = String::with_capacity(REPORT_SIZE * 2);
    for b in frame {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn assert_zero_padded(frame: &RawFrame) {
    let hdr = peek_header(frame).expect("valid header");
    let end = HEADER_SIZE + usize::from(hdr.payload_len);
    assert!(
        frame[end..].iter().all(|&b| b == 0),
        "trailing padding bytes frame[{end}..64] must be 0x00: {:02x?}",
        &frame[end..]
    );
}

fn canonical_host_frames() -> Vec<(&'static str, HostFrame)> {
    let mut key_rgb = [Rgb::BLACK; KEY_COUNT];
    key_rgb[0] = Rgb::new(0x00, 0xE5, 0xFF);
    key_rgb[1] = Rgb::new(0xFF, 0x9E, 0x00);
    key_rgb[8] = Rgb::new(0xFF, 0xD0, 0x00);
    let mut key_eff = [LedEffect::Solid; KEY_COUNT];
    key_eff[1] = LedEffect::PulseSlow;
    key_eff[7] = LedEffect::PulseFast;
    key_eff[8] = LedEffect::Blink;

    let red = Rgb::new(0xFF, 0x18, 0x18);
    let amber = Rgb::new(0xFF, 0x95, 0x00);

    vec![
        (
            "host_hello",
            HostFrame::new(
                1,
                FrameFlags::ACK_REQ,
                HostToPad::HostHello(HostHello {
                    proto_ver: PROTOCOL_VERSION,
                    flags: HostHelloFlags::REQ_PAD_HELLO,
                    heartbeat_timeout_ms: DEFAULT_HEARTBEAT_TIMEOUT_MS,
                }),
            ),
        ),
        (
            "heartbeat",
            HostFrame::new(
                2,
                FrameFlags::EMPTY,
                HostToPad::Heartbeat(Heartbeat {
                    host_uptime_ms: 100_000,
                    snapshot_epoch: 7,
                }),
            ),
        ),
        (
            "set_device_config",
            HostFrame::new(
                3,
                FrameFlags::SNAPSHOT_BEGIN,
                HostToPad::SetDeviceConfig(SetDeviceConfig {
                    brightness: 112,
                    pulses_per_detent: 2,
                    oled_contrast: 207,
                    oled_idle_dim_s: DEFAULT_OLED_IDLE_DIM_S,
                    oled_idle_sleep_s: DEFAULT_OLED_IDLE_SLEEP_S,
                    flags: DeviceConfigFlags::OLED_FLIP_180,
                }),
            ),
        ),
        (
            "set_top_bar",
            HostFrame::new(
                4,
                FrameFlags::EMPTY,
                HostToPad::SetTopBar(SetTopBar {
                    obs_state: ObsState::Live,
                    status_flags: TopBarFlags::STREAMING | TopBarFlags::STUDIO_MODE,
                    fps_x10: 600,
                    dropped_pct_x10: 15,
                    stream_secs: 3661,
                    record_secs: 0,
                    cpu_pct: 24,
                    scene_scroll_offset: 1,
                }),
            ),
        ),
        (
            "set_scene_slot",
            HostFrame::new(
                5,
                FrameFlags::EMPTY,
                HostToPad::SetSceneSlot(SetSceneSlot {
                    slot_idx: 0,
                    slot_flags: SceneSlotFlags::PRESENT | SceneSlotFlags::IS_PROGRAM,
                    display_num: 1,
                    name: BoundedStr::from_str_lossy("Камера"),
                }),
            ),
        ),
        (
            "set_audio_state",
            HostFrame::new(
                6,
                FrameFlags::EMPTY,
                HostToPad::SetAudioState(SetAudioState {
                    input_idx: 0,
                    input_count: 3,
                    audio_flags: AudioFlags::HAS_AUDIO
                        | AudioFlags::SHOW_OSD
                        | AudioFlags::HAS_PEAK,
                    volume_db_x10: -60,
                    meter_pct: 78,
                    peak_pct: 64,
                    name: BoundedStr::from_str_lossy("Мік"),
                }),
            ),
        ),
        (
            "set_key_leds",
            HostFrame::new(
                7,
                FrameFlags::EMPTY,
                HostToPad::SetKeyLeds(SetKeyLeds {
                    rgb: key_rgb,
                    effect: key_eff,
                }),
            ),
        ),
        (
            "set_edge_leds",
            HostFrame::new(
                8,
                FrameFlags::SNAPSHOT_END,
                HostToPad::SetEdgeLeds(SetEdgeLeds {
                    mode: EdgeLedMode::Split,
                    primary: red,
                    secondary: amber,
                    period_ms: 2400,
                    per_led: [red, red, red, amber, amber, amber],
                }),
            ),
        ),
        (
            "set_menu_header",
            HostFrame::new(
                9,
                FrameFlags::EMPTY,
                HostToPad::SetMenuHeader(SetMenuHeader {
                    active: true,
                    selected_idx: 1,
                    item_count: 6,
                    scroll_offset: 0,
                    title: BoundedStr::from_str_lossy("MENU"),
                }),
            ),
        ),
        (
            "set_menu_item",
            HostFrame::new(
                10,
                FrameFlags::EMPTY,
                HostToPad::SetMenuItem(SetMenuItem {
                    item_idx: 1,
                    item_flags: MenuItemFlags::ENABLED | MenuItemFlags::DANGER,
                    label: BoundedStr::from_str_lossy("Stream"),
                    value: BoundedStr::from_str_lossy("LIVE"),
                }),
            ),
        ),
        (
            "set_confirm_overlay",
            HostFrame::new(
                11,
                FrameFlags::EMPTY,
                HostToPad::SetConfirmOverlay(SetConfirmOverlay {
                    active: true,
                    duration_ms: 1200,
                    elapsed_ms: 250,
                    style: ConfirmStyle::Danger,
                    label: BoundedStr::from_str_lossy("END STREAM"),
                }),
            ),
        ),
        (
            "set_toast",
            HostFrame::new(
                12,
                FrameFlags::EMPTY,
                HostToPad::SetToast(SetToast {
                    level: ToastLevel::Error,
                    duration_ms: 5000,
                    text: BoundedStr::from_str_lossy("! YAML ERR: L4"),
                }),
            ),
        ),
        (
            "enter_bootloader",
            HostFrame::new(
                13,
                FrameFlags::ACK_REQ,
                HostToPad::EnterBootloader(EnterBootloader::armed()),
            ),
        ),
    ]
}

fn canonical_pad_frames() -> Vec<(&'static str, PadFrame)> {
    vec![
        (
            "pad_hello",
            PadFrame::new(
                1,
                FrameFlags::EMPTY,
                PadToHost::PadHello(PadHello {
                    proto_ver: PROTOCOL_VERSION,
                    fw_semver: [0, 1, 0],
                    key_count: KEY_COUNT as u8,
                    edge_led_count: EDGE_LED_COUNT as u8,
                    caps: PadCapabilities::ALL,
                    max_brightness_cap: MAX_BRIGHTNESS_CAP,
                    curr_brightness: 112,
                    pulses_per_detent: 2,
                    uptime_ms: 42_000,
                    boot_nonce: 0xBEEF,
                }),
            ),
        ),
        (
            "key_event",
            PadFrame::new(
                2,
                FrameFlags::EMPTY,
                PadToHost::KeyEvent(KeyEvent {
                    key_idx: 6,
                    pressed: true,
                    held_ms: 1200,
                    modifiers: KeyModifiers::KNOB_HELD,
                }),
            ),
        ),
        (
            "encoder_delta",
            PadFrame::new(
                3,
                FrameFlags::EMPTY,
                PadToHost::EncoderDelta(EncoderDelta { delta: -2 }),
            ),
        ),
        (
            "encoder_button",
            PadFrame::new(
                4,
                FrameFlags::EMPTY,
                PadToHost::EncoderButton(EncoderButton {
                    pressed: false,
                    held_ms: 650,
                }),
            ),
        ),
        (
            "setting_changed",
            PadFrame::new(
                5,
                FrameFlags::EMPTY,
                PadToHost::SettingChanged(SettingChanged {
                    setting_id: SettingId::Brightness,
                    value: 128,
                }),
            ),
        ),
        (
            "ack",
            PadFrame::new(
                6,
                FrameFlags::EMPTY,
                PadToHost::Ack(Ack {
                    acked_seq: 13,
                    acked_msg_type: msg_type::ENTER_BOOTLOADER,
                    status: AckStatus::Ok,
                }),
            ),
        ),
    ]
}

#[test]
fn protocol_constants_match_contract() {
    assert_eq!(PROTOCOL_MAGIC, 0xD7);
    assert_eq!(PROTOCOL_VERSION, 0x01);
    assert_eq!(REPORT_SIZE, 64);
    assert_eq!(HEADER_SIZE, 6);
    assert_eq!(MAX_PAYLOAD_LEN, 58);
    assert_eq!(USB_VID, 0x1209);
    assert_eq!(USB_PID, 0x0002);
    assert_eq!(HID_USAGE_PAGE, 0xFF60);
    assert_eq!(HID_USAGE, 0x0061);
    assert_eq!(MAX_BRIGHTNESS_CAP, 160);
    assert_eq!(KEY_COUNT, 9);
    assert_eq!(EDGE_LED_COUNT, 6);
    assert_eq!(BOOTLOADER_GUARD, [0xB0, 0x07, 0x10, 0xAD]);
    assert_eq!(DEFAULT_OLED_IDLE_DIM_S, 300);
    assert_eq!(DEFAULT_OLED_IDLE_SLEEP_S, 900);
    assert_eq!(VOLUME_NEG_INF_DB_X10, -1000);
    assert_eq!(clamp_brightness(255), 160);
    assert_eq!(clamp_brightness(160), 160);
    assert_eq!(clamp_brightness(112), 112);
}

#[test]
fn round_trip_all_host_and_pad_variants_with_zero_padding() {
    for (name, frame_struct) in canonical_host_frames() {
        let mut dirty_buf = [0xAA; REPORT_SIZE];
        let written = frame_struct.encode_into(&mut dirty_buf);
        assert!((HEADER_SIZE..=REPORT_SIZE).contains(&written), "{name}");
        assert_zero_padded(&dirty_buf);

        let fresh = frame_struct.encode();
        assert_eq!(dirty_buf, fresh, "{name}: encode_into must match encode");

        let decoded = HostFrame::decode(&fresh).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(decoded, frame_struct, "{name}: round-trip mismatch");
    }

    for (name, frame_struct) in canonical_pad_frames() {
        let mut dirty_buf = [0x55; REPORT_SIZE];
        let written = frame_struct.encode_into(&mut dirty_buf);
        assert!((HEADER_SIZE..=REPORT_SIZE).contains(&written), "{name}");
        assert_zero_padded(&dirty_buf);

        let fresh = frame_struct.encode();
        assert_eq!(dirty_buf, fresh, "{name}: encode_into must match encode");

        let decoded = PadFrame::decode(&fresh).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(decoded, frame_struct, "{name}: round-trip mismatch");
    }
}

#[test]
fn golden_vectors_match_byte_for_byte() {
    let raw = include_str!("vectors.txt");
    let mut vectors: BTreeMap<(&str, &str), RawFrame> = BTreeMap::new();
    for (line_no, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        assert_eq!(
            parts.len(),
            3,
            "vectors.txt line {} malformed: {line:?}",
            line_no + 1
        );
        let frame = parse_hex_frame(parts[2]);
        assert!(
            vectors.insert((parts[0], parts[1]), frame).is_none(),
            "duplicate vector ({}, {})",
            parts[0],
            parts[1]
        );
    }

    let host_cases = canonical_host_frames();
    let pad_cases = canonical_pad_frames();
    assert_eq!(
        vectors.len(),
        host_cases.len() + pad_cases.len(),
        "vectors.txt must cover every canonical HostToPad and PadToHost variant"
    );

    for (name, expected_msg) in host_cases {
        let golden = vectors
            .get(&("host", name))
            .unwrap_or_else(|| panic!("missing golden vector for host/{name}"));
        assert_zero_padded(golden);
        let encoded = expected_msg.encode();
        assert_eq!(
            to_hex(&encoded),
            to_hex(golden),
            "host/{name} encoded bytes diverged from golden vector"
        );
        let decoded = decode_host_frame(golden).expect("golden host vector must decode");
        assert_eq!(decoded, expected_msg, "host/{name} decoded struct mismatch");
    }

    for (name, expected_msg) in pad_cases {
        let golden = vectors
            .get(&("pad", name))
            .unwrap_or_else(|| panic!("missing golden vector for pad/{name}"));
        assert_zero_padded(golden);
        let encoded = expected_msg.encode();
        assert_eq!(
            to_hex(&encoded),
            to_hex(golden),
            "pad/{name} encoded bytes diverged from golden vector"
        );
        let decoded = decode_pad_frame(golden).expect("golden pad vector must decode");
        assert_eq!(decoded, expected_msg, "pad/{name} decoded struct mismatch");
    }
}

#[test]
fn bounded_str_ukrainian_cyrillic_normalization_and_utf8_boundaries() {
    // All Ukrainian + Cyrillic special letters preserved verbatim.
    let ua: BoundedStr<40> = BoundedStr::from_str_lossy("ЄІЇҐєіїґЁё Камера");
    assert_eq!(ua.as_str(), "ЄІЇҐєіїґЁё Камера");

    // Odd capacity (5 bytes) with 2-byte Cyrillic chars ("Камера" = 12 bytes):
    // must keep 2 whole chars ("Ка", 4 bytes) and NEVER split the 3rd char.
    let truncated: BoundedStr<5> = BoundedStr::from_str_lossy("Камера");
    assert_eq!(truncated.as_str(), "Ка");
    assert_eq!(truncated.len(), 4);

    // Exact 40-byte cap fits 20 two-byte Cyrillic characters cleanly.
    let twenty_cyrillic = "АБВГҐДЕЄЖЗИІЇЙКЛМНОП";
    assert_eq!(twenty_cyrillic.len(), 40);
    let exact: BoundedStr<40> = BoundedStr::from_str_lossy(&format!("{twenty_cyrillic}РСТ"));
    assert_eq!(exact.as_str(), twenty_cyrillic);
    assert_eq!(exact.len(), 40);

    // Mixed ASCII + Cyrillic boundary: 1 ASCII (1B) + 2 Cyrillic (4B) = 5B fits in 5, 3rd Cyrillic (2B) stops.
    let mixed: BoundedStr<5> = BoundedStr::from_str_lossy("1Камера");
    assert_eq!(mixed.as_str(), "1Ка");
    assert_eq!(mixed.len(), 5);

    // Typographic normalization (dashes, quotes, Ukrainian apostrophe ʼ, ellipsis, nbsp, ×, №).
    let norm: BoundedStr<48> = BoundedStr::from_str_lossy("Інтерв\u{02BC}ю — «Код»\u{00A0}2×4 №1…");
    assert_eq!(norm.as_str(), "Інтерв'ю - \"Код\" 2x4 #1...");

    // Unsupported codepoints (emoji, CJK, control chars) become `?`.
    let replaced: BoundedStr<24> = BoundedStr::from_str_lossy("Cam 🎥 漢字 \x07");
    assert_eq!(replaced.as_str(), "Cam ? ?? ?");

    // Ellipsis at tight boundary does not emit partial dots.
    let tight: BoundedStr<4> = BoundedStr::from_str_lossy("AB…");
    assert_eq!(tight.as_str(), "AB");
}

#[test]
fn set_device_config_enforces_brightness_cap_and_idle_timers() {
    let over = SetDeviceConfig {
        brightness: 250,
        pulses_per_detent: 2,
        oled_contrast: 180,
        oled_idle_dim_s: 300,
        oled_idle_sleep_s: 900,
        flags: DeviceConfigFlags::ENCODER_INVERT | DeviceConfigFlags::OLED_FLIP_180,
    };
    let wire = encode_host_frame(1, FrameFlags::EMPTY, &HostToPad::SetDeviceConfig(over));
    assert_eq!(wire[5], 8, "SetDeviceConfig payload_len must be 8");
    assert_eq!(
        wire[6], MAX_BRIGHTNESS_CAP,
        "brightness must clamp on encode"
    );

    // Even if a buggy host puts 255 directly on the wire, decode clamps to 160.
    let mut raw = wire;
    raw[6] = 255;
    let decoded = decode_host_frame(&raw).expect("clamped decode succeeds");
    match decoded.msg {
        HostToPad::SetDeviceConfig(cfg) => {
            assert_eq!(cfg.brightness, MAX_BRIGHTNESS_CAP);
            assert_eq!(cfg.oled_idle_dim_s, 300);
            assert_eq!(cfg.oled_idle_sleep_s, 900);
            assert!(cfg.flags.contains(DeviceConfigFlags::ENCODER_INVERT));
            assert!(cfg.flags.contains(DeviceConfigFlags::OLED_FLIP_180));
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}

#[test]
fn set_audio_state_carries_peak_pct_and_osd_flags() {
    let audio = SetAudioState {
        input_idx: 2,
        input_count: 5,
        audio_flags: AudioFlags::MUTED
            | AudioFlags::HAS_AUDIO
            | AudioFlags::SHOW_OSD
            | AudioFlags::HAS_PEAK,
        volume_db_x10: VOLUME_NEG_INF_DB_X10,
        meter_pct: 0,
        peak_pct: 92,
        name: BoundedStr::from_str_lossy("Desk"),
    };
    let wire = encode_host_frame(9, FrameFlags::EMPTY, &HostToPad::SetAudioState(audio));
    assert_eq!(wire[5], 8 + 4);
    let decoded = decode_host_frame(&wire).expect("valid SetAudioState");
    assert_eq!(decoded.msg, HostToPad::SetAudioState(audio));
}

#[test]
fn rejects_invalid_magic_version_length_guard_and_fields() {
    let valid_host = encode_host_frame(
        1,
        FrameFlags::EMPTY,
        &HostToPad::EnterBootloader(EnterBootloader::armed()),
    );

    // 1. Invalid magic
    let mut bad_magic = valid_host;
    bad_magic[0] = 0xC7; // stock greycode magic
    assert_eq!(
        decode_host_frame(&bad_magic),
        Err(CodecError::InvalidMagic(0xC7))
    );
    assert_eq!(
        decode_pad_frame(&bad_magic),
        Err(CodecError::InvalidMagic(0xC7))
    );

    // 2. Unsupported protocol version
    let mut bad_ver = valid_host;
    bad_ver[1] = 0x02;
    assert_eq!(
        decode_host_frame(&bad_ver),
        Err(CodecError::UnsupportedVersion(0x02))
    );

    // 3. Payload length > MAX_PAYLOAD_LEN (58)
    let mut too_big = valid_host;
    too_big[5] = 59;
    assert_eq!(
        decode_host_frame(&too_big),
        Err(CodecError::PayloadTooLarge(59))
    );

    // 4. Wrong payload length for fixed message
    let mut bad_len = valid_host;
    bad_len[5] = 3;
    assert_eq!(
        decode_host_frame(&bad_len),
        Err(CodecError::InvalidPayloadLength {
            expected: 4,
            actual: 3
        })
    );

    // 5. Invalid EnterBootloader guard
    let mut bad_guard = valid_host;
    bad_guard[9] = 0xAE;
    assert_eq!(
        decode_host_frame(&bad_guard),
        Err(CodecError::InvalidBootloaderGuard)
    );

    // 6. Unknown message type in both directions
    let mut unknown = valid_host;
    unknown[2] = 0x77;
    assert_eq!(
        decode_host_frame(&unknown),
        Err(CodecError::UnknownMessageType(0x77))
    );
    assert_eq!(
        decode_pad_frame(&unknown),
        Err(CodecError::UnknownMessageType(0x77))
    );

    // 7. Invalid UTF-8 in string payload
    let mut bad_utf8 = encode_host_frame(
        5,
        FrameFlags::EMPTY,
        &HostToPad::SetSceneSlot(SetSceneSlot {
            slot_idx: 0,
            slot_flags: SceneSlotFlags::PRESENT,
            display_num: 1,
            name: BoundedStr::from_str_lossy("ABCD"),
        }),
    );
    bad_utf8[HEADER_SIZE + 4] = 0xFF;
    assert_eq!(decode_host_frame(&bad_utf8), Err(CodecError::InvalidUtf8));

    // 8. String length mismatch vs header payload_len
    let mut len_mismatch = encode_host_frame(
        5,
        FrameFlags::EMPTY,
        &HostToPad::SetToast(SetToast {
            level: ToastLevel::Info,
            duration_ms: 1000,
            text: BoundedStr::from_str_lossy("OK"),
        }),
    );
    len_mismatch[5] = 7; // header says 7, text_len says 2 -> expected 6
    assert_eq!(
        decode_host_frame(&len_mismatch),
        Err(CodecError::InvalidPayloadLength {
            expected: 6,
            actual: 7
        })
    );

    // 9. Out-of-range fields
    let mut bad_key = encode_pad_frame(
        1,
        FrameFlags::EMPTY,
        &PadToHost::KeyEvent(KeyEvent {
            key_idx: 0,
            pressed: true,
            held_ms: 0,
            modifiers: KeyModifiers::EMPTY,
        }),
    );
    bad_key[HEADER_SIZE] = 9; // key_idx must be 0..=8
    assert_eq!(
        decode_pad_frame(&bad_key),
        Err(CodecError::InvalidFieldValue {
            field: "key_idx",
            value: 9
        })
    );

    let mut bad_ppd = encode_host_frame(
        1,
        FrameFlags::EMPTY,
        &HostToPad::SetDeviceConfig(SetDeviceConfig {
            brightness: 100,
            pulses_per_detent: 2,
            oled_contrast: 200,
            oled_idle_dim_s: 300,
            oled_idle_sleep_s: 900,
            flags: DeviceConfigFlags::EMPTY,
        }),
    );
    bad_ppd[HEADER_SIZE + 1] = 0;
    assert_eq!(
        decode_host_frame(&bad_ppd),
        Err(CodecError::InvalidFieldValue {
            field: "pulses_per_detent",
            value: 0
        })
    );

    let mut bad_peak = encode_host_frame(
        1,
        FrameFlags::EMPTY,
        &HostToPad::SetAudioState(SetAudioState {
            input_idx: 0,
            input_count: 1,
            audio_flags: AudioFlags::HAS_AUDIO | AudioFlags::HAS_PEAK,
            volume_db_x10: 0,
            meter_pct: 50,
            peak_pct: 50,
            name: BoundedStr::from_str_lossy("Mic"),
        }),
    );
    bad_peak[HEADER_SIZE + 6] = 101;
    assert_eq!(
        decode_host_frame(&bad_peak),
        Err(CodecError::InvalidFieldValue {
            field: "peak_pct",
            value: 101
        })
    );
}

#[test]
fn obs_state_on_air_matches_burn_in_policy() {
    assert!(!ObsState::Offline.is_on_air());
    assert!(!ObsState::Connecting.is_on_air());
    assert!(!ObsState::Idle.is_on_air());
    assert!(ObsState::Live.is_on_air());
    assert!(ObsState::Recording.is_on_air());
    assert!(ObsState::LiveAndRecording.is_on_air());
}
