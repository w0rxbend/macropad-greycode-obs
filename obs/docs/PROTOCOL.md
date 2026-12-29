# Vendor Raw HID Wire Protocol (`greycode-obs-protocol` v1)

Specification for the 64-byte Vendor Raw HID protocol between the host daemon (`greycode-obsd`) and
the RP2040 firmware (`greycode-obs-fw`).

Implementation and test vectors:
- Codec & types (`#![no_std]`, `#![forbid(unsafe_code)]`, zero allocation):
  [`../protocol/src/messages.rs`](../protocol/src/messages.rs),
  [`../protocol/src/types.rs`](../protocol/src/types.rs),
  [`../protocol/src/text.rs`](../protocol/src/text.rs)
- Golden 64-byte wire vectors:
  [`../protocol/tests/vectors.txt`](../protocol/tests/vectors.txt)
- Round-trip, UTF-8 boundary, and negative decode tests:
  [`../protocol/tests/codec_tests.rs`](../protocol/tests/codec_tests.rs)

---

## 1. USB Transport & Zero-Keyboard Descriptor

The firmware exposes **one** USB interface (`bNumInterfaces = 1`): a Vendor Raw HID interface with
**no** keyboard, mouse, consumer-control, or CDC-ACM interfaces.

| Property | Value |
|---|---|
| USB VID / PID | `0x1209` / `0x0002` |
| Manufacturer / Product | `"worxbend"` / `"greycode-obs"` |
| Serial String | 16-char uppercase hex UID read from `W25Q128JVSIQ` |
| Interface Class / SubClass / Protocol | `0x03` (HID) / `0x00` (None — no boot keyboard) / `0x00` |
| `bMaxPower` | `250` (`500 mA`) |
| Endpoints | `EP1 IN (0x81)` and `EP1 OUT (0x01)`, Interrupt, `wMaxPacketSize = 64`, `bInterval = 1 ms` |
| HID Usage Page / Usage | `0xFF60` / `0x0061` (Input `0x62` 64 B, Output `0x63` 64 B) |
| Report IDs | **None** on the wire (64-byte flat reports) |

### Host framing note (`hidapi`)

Because the HID Report Descriptor declares no Report IDs, `hidapi` on Linux/macOS/Windows requires
passing a 65-byte buffer whose leading byte is `0x00` (`[0x00, frame[0..64]]`). The OS HID driver
strips that leading `0x00`, delivering the exact 64-byte frame over `EP1 OUT`. Reads return the
exact 64-byte frame from `EP1 IN`.

On Linux, only `/dev/hidrawX` is created; `/dev/input/by-id/*greycode*` must remain empty.

---

## 2. Common 64-Byte Frame Layout

USB Full-Speed Interrupt transfers already provide hardware CRC16 and NAK-based retransmission, so
frames carry no redundant software checksum. All multi-byte integers are **little-endian**.

```text
Byte:   0        1         2          3        4       5             6 .. 6+len .. 63
      +--------+---------+----------+--------+-------+-------------+--------------------+
      | MAGIC  | VERSION | MSG_TYPE | FLAGS  |  SEQ  | PAYLOAD_LEN | PAYLOAD | 0x00 pad |
      +--------+---------+----------+--------+-------+-------------+--------------------+
       0xD7      0x01      u8         u8       u8      0..=58        <= 58 B   zero-fill
```

| Offset | Field | Type | Constraints / Semantics |
|---|---|---|---|
| `0` | `MAGIC` | `u8` | Must be `0xD7` (`PROTOCOL_MAGIC`). Distinct from stock `greycode` (`0xC7`) and Vial (`0x01..0x15`/`0xFE`). |
| `1` | `VERSION` | `u8` | Must be `0x01` (`PROTOCOL_VERSION`). |
| `2` | `MSG_TYPE` | `u8` | `0x01..=0x0D` for Host -> Pad; `0x81..=0x8F` for Pad -> Host. |
| `3` | `FLAGS` | `u8` | `FrameFlags` bitfield (see below). |
| `4` | `SEQ` | `u8` | Wrapping per-direction sequence number (`0..=255`). |
| `5` | `PAYLOAD_LEN` | `u8` | Valid payload length in bytes (`0..=58`, `MAX_PAYLOAD_LEN = 58`). |
| `6..6+len` | `PAYLOAD` | `[u8]` | Message-specific payload (`p[0]` corresponds to `frame[6]`). |
| `6+len..64` | `PADDING` | `[u8]` | **Must be `0x00`** on encode. Decoders ignore bytes past `6 + payload_len`. |

### `FrameFlags` (`frame[3]`)

| Bit | Mask | Constant | Semantics |
|---:|---|---|---|
| 0 | `0x01` | `ACK_REQ` | Request an `Ack` (`0x8F`) reply echoing `seq` and `msg_type`. |
| 1 | `0x02` | `SNAPSHOT_BEGIN` | Marks the first frame of an atomic full-state snapshot burst. Firmware defers OLED I2C flushes while a snapshot is in progress. |
| 2 | `0x04` | `SNAPSHOT_END` | Marks the last frame of a snapshot burst. Firmware commits a single tear-free OLED repaint. |
| 3 | `0x08` | `IS_RETRY` | Indicates a retransmission of a previously sent frame. |
| 4–7 | `0xF0` | Reserved | Set to `0` by senders; retained by decoders. |

---

## 3. Host -> Pad Messages (`0x01..=0x0D`)

In the tables below, `p[i]` denotes `frame[6 + i]`.

### `0x01` `HostHello` (`len = 4`)

Initiates or refreshes a host session and configures the firmware heartbeat watchdog.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `proto_ver` | `u8` | Host protocol version (`1`). |
| `p[1]` | `flags` | `u8` | `HostHelloFlags`: bit 0 (`0x01`) = `REQ_PAD_HELLO` (pad replies immediately with `PadHello`). |
| `p[2..4]` | `heartbeat_timeout_ms` | `u16` LE | Disconnect watchdog timeout in ms (default `5000`). |

### `0x02` `Heartbeat` (`len = 5`)

Sent every `1000 ms` to keep the link alive. If no valid host frame arrives within
`heartbeat_timeout_ms`, firmware clears all live/scene tallies, switches front-edge LEDs to offline
slow blue pulse, and shows `NO DAEMON LINK`.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0..4]` | `host_uptime_ms` | `u32` LE | Daemon uptime in milliseconds. |
| `p[4]` | `snapshot_epoch` | `u8` | Monotonic epoch incremented on full resyncs. |

### `0x03` `SetDeviceConfig` (`len = 8`)

Configures hardware parameters, LED brightness cap, and IDLE-only OLED burn-in protection timers.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `brightness` | `u8` | Global LED brightness (`0..=160`). Hard-clamped to `<= 160` (`MAX_BRIGHTNESS_CAP`) on **both** encode and decode to protect the 500 mA `nSMD050` polyfuse. |
| `p[1]` | `pulses_per_detent` | `u8` | EC11 quadrature pulses per physical click (`1..=8`, default `2`; `0` or `> 8` rejected). |
| `p[2]` | `oled_contrast` | `u8` | SH1106 contrast register (`0..=255`, default `207`). |
| `p[3..5]` | `oled_idle_dim_s` | `u16` LE | Seconds in `ObsState::Idle` before dimming OLED (default `300` = 5 min; `0` disables). |
| `p[5..7]` | `oled_idle_sleep_s` | `u16` LE | Seconds in `ObsState::Idle` before turning OLED panel off (default `900` = 15 min; `0` disables). |
| `p[7]` | `flags` | `u8` | `DeviceConfigFlags`: bit 0 (`0x01`) = `ENCODER_INVERT`, bit 1 (`0x02`) = `OLED_FLIP_180`. |

**Burn-in protection rule:** `oled_idle_dim_s` and `oled_idle_sleep_s` apply **only** while
`SetTopBar.obs_state == ObsState::Idle`. Firmware never dims or sleeps the panel when
`obs_state.is_on_air()` (`Live`, `Recording`, or `LiveAndRecording`) and wakes immediately on any
key/encoder input or OBS state transition.

### `0x04` `SetTopBar` (`len = 16`)

Updates the persistent 9 px OLED top bar and global OBS state.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `obs_state` | `u8` | `ObsState`: `0=Offline`, `1=Connecting`, `2=Idle`, `3=Live`, `4=Recording`, `5=LiveAndRecording`. |
| `p[1]` | `status_flags` | `u8` | `TopBarFlags` bitfield (see below). |
| `p[2..4]` | `fps_x10` | `u16` LE | Current OBS FPS multiplied by 10 (e.g., `600` = `60.0 fps`). |
| `p[4..6]` | `dropped_pct_x10` | `u16` LE | Dropped-frame percentage multiplied by 10 (e.g., `15` = `1.5%`). |
| `p[6..10]` | `stream_secs` | `u32` LE | Elapsed live stream duration in seconds. |
| `p[10..14]` | `record_secs` | `u32` LE | Elapsed recording duration in seconds. |
| `p[14]` | `cpu_pct` | `u8` | OBS CPU usage percentage (`0..=100`). |
| `p[15]` | `scene_scroll_offset` | `u8` | Top visible scene index (`0..=3`, showing 6 rows from `0..=8`; `> 3` rejected). |

`TopBarFlags` (`p[1]`):
- `0x01` `STREAMING`
- `0x02` `RECONNECTING`
- `0x04` `RECORDING`
- `0x08` `RECORD_PAUSED`
- `0x10` `REPLAY_ACTIVE`
- `0x20` `STUDIO_MODE`
- `0x40` `DROPPED_ALERT`
- `0x80` `FN_HELD` (set when FN is held or FN-locked; renders `[FN]` badge)

### `0x05` `SetSceneSlot` (`len = 4 + name_len`, `name_len <= 40`)

Sets the display state and UTF-8 label for one of the 9 key slots.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `slot_idx` | `u8` | Physical key slot index (`0..=8`; `>= 9` rejected). |
| `p[1]` | `slot_flags` | `u8` | `SceneSlotFlags`: `0x01 PRESENT`, `0x02 IS_PROGRAM`, `0x04 IS_PREVIEW`, `0x08 UNAVAILABLE`, `0x10 IS_ACTION`, `0x20 ACTION_ACTIVE`. |
| `p[2]` | `display_num` | `u8` | Printed key number (`1..=9`; `0` or `> 9` rejected). |
| `p[3]` | `name_len` | `u8` | Byte length of `name_utf8` (`0..=40`, `MAX_SCENE_NAME_LEN`). |
| `p[4..4+N]` | `name_utf8` | `[u8; N]` | Valid UTF-8 `BoundedStr<40>` (up to 20 two-byte Cyrillic characters). |

### `0x06` `SetAudioState` (`len = 8 + name_len`, `name_len <= 36`)

Updates the right-hand OLED vertical volume pane, live peak meter tick, volume OSD banner, and
`FN + Knob` audio switcher overlay.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `input_idx` | `u8` | Zero-based index of the active audio input. |
| `p[1]` | `input_count` | `u8` | Total number of discovered/configured audio inputs. |
| `p[2]` | `audio_flags` | `u8` | `AudioFlags` bitfield (see below). |
| `p[3..5]` | `volume_db_x10` | `i16` LE | Volume in tenths of a dB (e.g., `-60` = `-6.0 dB`). `-1000` (`VOLUME_NEG_INF_DB_X10`) represents `-inf` dB. |
| `p[5]` | `meter_pct` | `u8` | Perceptual cubic OBS fader fill height (`0..=100`; `> 100` rejected). |
| `p[6]` | `peak_pct` | `u8` | Live OBS `InputVolumeMeters` peak tick position inside the vertical bar (`0..=100`; `> 100` rejected). |
| `p[7]` | `name_len` | `u8` | Byte length of `name_utf8` (`0..=36`, `MAX_AUDIO_NAME_LEN`). |
| `p[8..8+N]` | `name_utf8` | `[u8; N]` | Valid UTF-8 `BoundedStr<36>` (short alias shown above the volume bar, full name in OSD/switcher). |

`AudioFlags` (`p[2]`):
- `0x01` `MUTED` — Active audio input is muted (renders checkerboard gauge + inverted `MUTE` badge).
- `0x02` `SWITCHER_OVERLAY` — Display the `FN + Knob` audio input switcher overlay.
- `0x04` `HAS_AUDIO` — At least one OBS audio input is available.
- `0x08` `SHOW_OSD` — Trigger/refresh the 2-second volume/mute OSD banner on the OLED.
- `0x10` `HAS_PEAK` — `peak_pct` holds a live peak meter reading (set when `audio.peak_meter: true` and `InputVolumeMeters` is active, throttled ~15 Hz).

### `0x07` `SetKeyLeds` (`len = 36`)

Atomically sets color and animation effect for all 9 per-key `SK6812MINI-E` LEDs (`0..=8`,
row-major top-left to bottom-right).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0..27]` | `rgb` | `[[u8; 3]; 9]` | Nine 24-bit RGB triples `[R, G, B]` (firmware converts to GRB for SK6812). |
| `p[27..36]` | `effect` | `[u8; 9]` | Per-key `LedEffect`: `0=Solid`, `1=PulseSlow`, `2=PulseFast`, `3=Blink`. |

### `0x08` `SetEdgeLeds` (`len = 27`)

Atomically sets animation mode and colors for all 6 front-edge `SK6812 SIDE-A` tally LEDs
(`9..=14`, left-to-right).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `mode` | `u8` | `EdgeLedMode`: `0=Solid`, `1=Breathe`, `2=Split`, `3=SplitBreathe`, `4=FlashAlert`, `5=SlowPulse`, `6=Custom`. |
| `p[1..4]` | `primary` | `[u8; 3]` | Primary `[R, G, B]` color (used by solid/breathe/flash/left split). |
| `p[4..7]` | `secondary` | `[u8; 3]` | Secondary `[R, G, B]` color (used by right split, e.g. REC amber). |
| `p[7..9]` | `period_ms` | `u16` LE | Animation cycle period in milliseconds (`0` for static modes). |
| `p[9..27]` | `per_led` | `[[u8; 3]; 6]` | Explicit per-LED `[R, G, B]` colors (used by `Custom` and `Split` fallback). |

### `0x09` `SetMenuHeader` (`len = 5 + title_len`, `title_len <= 24`)

Opens, updates, or closes the structured OLED menu overlay.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `active` | `u8` | `0` = close menu, `1` = open/active (any other value rejected). |
| `p[1]` | `selected_idx` | `u8` | Zero-based highlighted item index. |
| `p[2]` | `item_count` | `u8` | Total items in current menu (`0..=16`, `MAX_MENU_ITEMS = 16`). |
| `p[3]` | `scroll_offset` | `u8` | First visible item index. |
| `p[4]` | `title_len` | `u8` | Byte length of `title_utf8` (`0..=24`, `MAX_MENU_TITLE_LEN`). |
| `p[5..5+N]` | `title_utf8` | `[u8; N]` | Valid UTF-8 `BoundedStr<24>`. |

### `0x0A` `SetMenuItem` (`len = 4 + label_len + value_len`)

Populates one row of the structured OLED menu (`label_len <= 32`, `value_len <= 16`; max payload
`4 + 32 + 16 = 52 <= 58`).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `item_idx` | `u8` | Row index (`0..=15`; `>= 16` rejected). |
| `p[1]` | `item_flags` | `u8` | `MenuItemFlags`: `0x01 ENABLED`, `0x02 CHECKED`, `0x04 SUBMENU`, `0x08 DANGER`, `0x10 TOGGLE`. |
| `p[2]` | `label_len` | `u8` | Byte length of `label_utf8` (`0..=32`, `MAX_MENU_LABEL_LEN`). |
| `p[3]` | `value_len` | `u8` | Byte length of `value_utf8` (`0..=16`, `MAX_MENU_VALUE_LEN`). |
| `p[4..4+L]` | `label_utf8` | `[u8; L]` | Left-aligned item label (`BoundedStr<32>`). |
| `p[4+L..4+L+V]` | `value_utf8` | `[u8; V]` | Right-aligned state/value text (`BoundedStr<16>`, e.g. `LIVE`, `ON`, `70%`). |

### `0x0B` `SetConfirmOverlay` (`len = 7 + label_len`, `label_len <= 40`)

Starts, updates, or dismisses the Hold-to-Confirm progress modal. Once `active = 1` is received,
firmware interpolates the progress bar locally at 30 Hz from `elapsed_ms` toward `duration_ms` and
cancels visually the instant the trigger key is released.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `active` | `u8` | `0` = dismiss, `1` = show modal (`> 1` rejected). |
| `p[1..3]` | `duration_ms` | `u16` LE | Total hold duration required (e.g., `1200` Stream, `800` Record, `1500` Bootloader). |
| `p[3..5]` | `elapsed_ms` | `u16` LE | Elapsed milliseconds at time of frame creation. |
| `p[5]` | `style` | `u8` | `ConfirmStyle`: `0=Normal`, `1=Danger`, `2=Bootloader`. |
| `p[6]` | `label_len` | `u8` | Byte length of `label_utf8` (`0..=40`, `MAX_CONFIRM_LABEL_LEN`). |
| `p[7..7+N]` | `label_utf8` | `[u8; N]` | Valid UTF-8 `BoundedStr<40>` (e.g. `END STREAM`). |

### `0x0C` `SetToast` (`len = 4 + text_len`, `text_len <= 48`)

Displays or clears a transient non-blocking 13 px toast banner at the bottom of the OLED.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `level` | `u8` | `ToastLevel`: `0=Clear`, `1=Info`, `2=Ok`, `3=Warn`, `4=Error`. |
| `p[1..3]` | `duration_ms` | `u16` LE | Auto-dismiss duration in ms (`0` = persist until cleared). |
| `p[3]` | `text_len` | `u8` | Byte length of `text_utf8` (`0..=48`, `MAX_TOAST_TEXT_LEN`). |
| `p[4..4+N]` | `text_utf8` | `[u8; N]` | Valid UTF-8 `BoundedStr<48>` (e.g. `! YAML ERR: L42`). |

### `0x0D` `EnterBootloader` (`len = 4`)

Reboots the RP2040 into the ROM USB mass-storage UF2 bootloader (`RPI-RP2`).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0..4]` | `guard` | `[u8; 4]` | Must equal `[0xB0, 0x07, 0x10, 0xAD]` (`BOOTLOADER_GUARD`). Any other bytes return `CodecError::InvalidBootloaderGuard` and are ignored. |

On valid guard receipt, firmware blanks all 15 LEDs, draws `"BOOTLOADER..."` on the OLED, sends an
optional `Ack(Ok)` if `ACK_REQ` was set, and invokes `reset_to_usb_boot(0, 0)`.

---

## 4. Pad -> Host Messages (`0x81..=0x8F`)

### `0x81` `PadHello` (`len = 16`)

Sent on USB configuration and in reply to `HostHello` (`REQ_PAD_HELLO`).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `proto_ver` | `u8` | Firmware protocol version (`1`). |
| `p[1..4]` | `fw_semver` | `[u8; 3]` | `[major, minor, patch]`. |
| `p[4]` | `key_count` | `u8` | `9`. |
| `p[5]` | `edge_led_count` | `u8` | `6`. |
| `p[6]` | `caps` | `u8` | `PadCapabilities`: `0x01 CYRILLIC_FONT`, `0x02 LOCAL_CONFIRM_ANIM`, `0x04 OFFLINE_BOOT_MENU`, `0x08 CURRENT_CLAMP_320MA`. |
| `p[7]` | `max_brightness_cap` | `u8` | Enforced hardware cap (`160`). |
| `p[8]` | `curr_brightness` | `u8` | Current brightness (`0..=160`). |
| `p[9]` | `pulses_per_detent` | `u8` | Active EC11 pulses per detent (`1..=8`). |
| `p[10..14]` | `uptime_ms` | `u32` LE | Pad uptime since boot in ms. |
| `p[14..16]` | `boot_nonce` | `u16` LE | Random/hardware-derived nonce regenerated on every MCU reset. A changed `boot_nonce` triggers an immediate full snapshot resync from the daemon. |

### `0x82` `KeyEvent` (`len = 5`)

Emitted on debounced key press and release transitions (`6 ms` eager-press debounce).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `key_idx` | `u8` | Key index `0..=8` (row-major; `8` = Key 9 / default `FN`). |
| `p[1]` | `pressed` | `u8` | `1` = pressed, `0` = released (`> 1` rejected). |
| `p[2..4]` | `held_ms` | `u16` LE | `0` on press; elapsed hold duration in ms on release (clamped to `u16::MAX`). |
| `p[4]` | `modifiers` | `u8` | `KeyModifiers`: bit 0 (`0x01`) = `KNOB_HELD`. |

### `0x83` `EncoderDelta` (`len = 1`)

Emitted on EC11 quadrature detent steps (2 kHz Gray-code decoder).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `delta` | `i8` | Signed detent delta (`+N` clockwise, `-N` counter-clockwise; after `ENCODER_INVERT` if enabled). |

### `0x84` `EncoderButton` (`len = 3`)

Emitted on EC11 push-switch press and release transitions.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `pressed` | `u8` | `1` = pressed, `0` = released. |
| `p[1..3]` | `held_ms` | `u16` LE | `0` on press; elapsed hold duration in ms on release. |

### `0x85` `SettingChanged` (`len = 2`)

Emitted when a setting is adjusted locally via the offline OLED menu so the host daemon stays in
sync upon reconnect.

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `setting_id` | `u8` | `SettingId`: `1=Brightness`, `2=PulsesPerDetent`. |
| `p[1]` | `value` | `u8` | New value (`Brightness` clamped `<= 160`; `PulsesPerDetent` `1..=8`). |

### `0x8F` `Ack` (`len = 3`)

Sent in response to any Host -> Pad frame carrying `FrameFlags::ACK_REQ` (or on decode failure).

| Offset | Field | Type | Notes |
|---|---|---|---|
| `p[0]` | `acked_seq` | `u8` | Sequence number (`frame[4]`) of the acknowledged host frame. |
| `p[1]` | `acked_msg_type` | `u8` | Message type (`frame[2]`) of the acknowledged host frame. |
| `p[2]` | `status` | `u8` | `AckStatus`: `0=Ok`, `1=Unknown`, `2=BadVersion`, `3=BadPayload`, `4=Rejected`. |

---

## 5. `BoundedStr<N>` Text Normalization & UTF-8 Rules

All text fields on the wire use `BoundedStr<const N: usize>` — a fixed-capacity, allocation-free
UTF-8 buffer (`[u8; N]` + `len`) with zeroed tail bytes.

- **Natively preserved glyphs (`FONT_5X8`):**
  - Printable ASCII: `U+0020..=U+007E`
  - Cyrillic: `U+0400..=U+045F` (`А–Я`, `а–я`, `Ё/ё`, `Є/є`, `І/і`, `Ї/ї`)
  - Ukrainian `Ґ`/`ґ`: `U+0490`, `U+0491`
- **Lossy normalization (`BoundedStr::from_str_lossy`):**
  - Whitespace (`\t`, `\n`, `\r`, NBSP `U+00A0`, en/em spaces) -> ASCII space `' '`
  - Typographic dashes & minus (`U+2010..=U+2015`, `U+2212`) -> `'-'`
  - Typographic single quotes & Ukrainian modifier apostrophe (`ʼ` `U+02BC`) -> `'\''`
  - Typographic double quotes & guillemets (`«`, `»`) -> `'"'`
  - Horizontal ellipsis (`…` `U+2026`) -> `"..."` (only appended atomically if all 3 bytes fit)
  - `×` -> `'x'`, `•`/`·` -> `'*'`, `№` -> `'#'`
  - Any other unsupported codepoint (emoji, CJK, control chars) -> `'?'`
- **UTF-8 boundary safety:** Truncation never splits a multi-byte UTF-8 sequence. For example,
  `BoundedStr<5>::from_str_lossy("Камера")` stores `"Ка"` (`4` bytes), not a truncated third
  character. `from_utf8_bytes` rejects any invalid UTF-8 on decode with `CodecError::InvalidUtf8`.

| Field | Max UTF-8 Bytes (`N`) |
|---|---:|
| `SetSceneSlot.name` | `40` |
| `SetAudioState.name` | `36` |
| `SetMenuHeader.title` | `24` |
| `SetMenuItem.label` | `32` |
| `SetMenuItem.value` | `16` |
| `SetConfirmOverlay.label` | `40` |
| `SetToast.text` | `48` |

---

## 6. Idempotent Snapshot Resync (`SNAPSHOT_BEGIN` / `SNAPSHOT_END`)

Every Host -> Pad state message carries complete absolute state rather than deltas. On initial USB
connect, daemon restart, or whenever `PadHello.boot_nonce` changes (indicating an MCU reset), the
daemon transmits a full idempotent snapshot burst:

```text
Host                                              Pad (RP2040)
 |--- HostHello (ACK_REQ | REQ_PAD_HELLO) ----------->|
 |<-- PadHello (fw_semver, caps, boot_nonce) ---------|
 |                                                    |
 |--- SetDeviceConfig   [SNAPSHOT_BEGIN] ------------>|  (defer OLED I2C flush)
 |--- SetTopBar         [0x00] ---------------------->|
 |--- SetSceneSlot(0..8)[0x00] ---------------------->|
 |--- SetAudioState     [0x00] ---------------------->|
 |--- SetMenuHeader     [0x00] ---------------------->|
 |--- SetConfirmOverlay [0x00] ---------------------->|
 |--- SetKeyLeds        [0x00] ---------------------->|
 |--- SetEdgeLeds       [SNAPSHOT_END] -------------->|  (single tear-free OLED repaint)
```

- **Duration:** ~15 frames at 1 ms USB Interrupt polling (~15 ms end-to-end).
- **Safety timeout:** If `SNAPSHOT_END` is delayed or lost, firmware releases the OLED flush lock
  automatically after `100 ms`.
- **Steady-state updates:** After the initial snapshot, the daemon's `PadStateDiffer` compares each
  desired frame against the last transmitted state and emits **only** the frames whose contents
  actually changed, plus a 1 Hz `Heartbeat` (`0x02`).

---

## 7. Golden Wire Examples

Verified byte-for-byte in [`../protocol/tests/vectors.txt`](../protocol/tests/vectors.txt) and
[`../protocol/tests/codec_tests.rs`](../protocol/tests/codec_tests.rs):

- **`SetDeviceConfig` (`0x03`, `SNAPSHOT_BEGIN`, `seq = 3`, `brightness = 112`, `ppd = 2`,
  `contrast = 207`, `dim = 300 s`, `sleep = 900 s`, `OLED_FLIP_180`):**
  ```text
  d7 01 03 02 03 08  70 02 cf 2c 01 84 03 02  00 ... (50 zero pad bytes)
  ```
- **`SetAudioState` (`0x06`, `seq = 6`, `idx = 0/3`, `HAS_AUDIO | SHOW_OSD | HAS_PEAK`,
  `-6.0 dB`, `meter = 78%`, `peak = 64%`, `"Мік"`):**
  ```text
  d7 01 06 00 06 0e  00 03 1c c4 ff 4e 40 06 d0 9c d1 96 d0 ba  00 ... (44 zero pad bytes)
  ```
- **`EnterBootloader` (`0x0D`, `ACK_REQ`, `seq = 13`, guard `B0 07 10 AD`):**
  ```text
  d7 01 0d 01 0d 04  b0 07 10 ad  00 ... (54 zero pad bytes)
  ```
