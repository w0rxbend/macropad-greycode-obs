# ADR-0003: Firmware-Rendered Structured OLED UI vs. Host Bitmap Streaming

## Status
Accepted

## Date
2026-12-29

## Context
The Greycode Rev 1 board mounts a 1.3" 128 x 64 monochrome SH1106 OLED over `I2C1` at 400 kHz
(1,024-byte framebuffer arranged as 8 pages of 128 bytes). The display must show:

- A persistent 9 px top bar (FPS, dropped-frame %, Studio Mode / FN badges, `LIVE`/`REC`/`IDLE`
  status pill).
- A 6-row auto-scrolling scene list supporting both ASCII and Ukrainian/Cyrillic scene names
  (`Є І Ї Ґ`).
- A right-hand vertical perceptual volume bar with short audio alias, mute badge, and ~15 Hz live
  peak-meter tick.
- Smooth 30 Hz Hold-to-Confirm progress bars (`1200 ms` Stream, `800 ms` Record, `1500 ms`
  Bootloader), an Audio Input Switcher overlay, a structured OLED Menu, and transient error toasts.
- Local offline screens (`NO DAEMON LINK`, `OBS OFFLINE`, and the offline Hardware/Bootloader Menu)
  even when the host daemon is not running.

There are two ways to drive the OLED: stream pre-rendered 1,024-byte bitmaps from the host daemon,
or send compact semantic state frames and render the UI on the RP2040.

## Decision
Render the 128 x 64 SH1106 UI **locally in firmware** from compact semantic protocol frames
(`SetTopBar`, `SetSceneSlot`, `SetAudioState`, `SetMenuHeader`, `SetMenuItem`,
`SetConfirmOverlay`, `SetToast`), using flash-resident column-major bitmap fonts (`FONT_5X8` with
ASCII + Cyrillic/Ukrainian + UI icons and `FONT_4X6` micro digits; ~1.24 KB total in 16 MB flash)
and a 30 Hz dirty-page I2C1 flusher.

## Alternatives Considered

### Host-side bitmap streaming over Raw HID
- **Pros:** Arbitrary TrueType fonts, custom icons, and layout changes without reflashing firmware.
- **Cons:** Each full frame is 1,024 bytes = 17+ 64-byte HID packets (30–50 KB/s at 30 Hz), risking
  USB contention and stutter during heavy OBS CPU/GPU encoding spikes. Hold-to-Confirm progress bars
  would hitch under host scheduling jitter, and the firmware would still need a local renderer anyway
  for offline screens, disconnect watchdogs, and the offline bootloader menu.
- **Rejected:** Higher bandwidth, host-load coupling, and duplicated rendering code.

## Consequences
- **Minimal USB bandwidth:** Typical steady-state updates are a single 64-byte frame; an entire
  initial state resync (`SNAPSHOT_BEGIN` .. `SNAPSHOT_END`) takes ~15 frames (~15 ms).
- **Smooth local animations:** Hold-to-Confirm progress bars animate deterministically at 30 Hz on
  the RP2040 and dismiss on physical `KeyUp` with zero host round-trip latency.
- **Resilient offline & burn-in behavior:** Firmware autonomously renders `NO DAEMON LINK`, keeps
  the offline Maintenance Menu (LED brightness + `1500 ms` Bootloader) usable without a host, and
  enforces IDLE-only OLED auto-dim/sleep timers locally.
- **Trade-off:** Adding new scripts outside ASCII + Cyrillic/Ukrainian (such as CJK) or custom
  pixel art requires updating the firmware font table. Unsupported characters normalize cleanly to
  ASCII equivalents or `?` via `BoundedStr::from_str_lossy`.
- **Revisit trigger:** If custom arbitrary PNG icons or CJK Unicode rendering become hard
  requirements.
