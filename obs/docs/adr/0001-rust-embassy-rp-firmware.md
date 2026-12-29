# ADR-0001: Use Rust `embassy-rp` Firmware Instead of QMK/C

## Status
Accepted

## Date
2026-12-29

## Context
The upstream Greycode Rev 1 firmware is built on QMK and Vial in C, compiled inside a ~1 GB Docker
container (`vial-qmk`). For the dedicated OBS Studio broadcast controller (`greycode-obs`), our
requirements differ sharply from a general-purpose keyboard:

- Zero keyboard/mouse USB descriptors (Vendor Raw HID only).
- A rich 64-byte framed wire protocol (`greycode-obs-protocol`) with Ukrainian/Cyrillic UTF-8 text,
  audio peak meters, hold-to-confirm overlays, and structured menus shared directly with the Rust
  host daemon (`greycode-obsd`).
- Concurrent deterministic timing across four subsystems on the RP2040: 2 kHz Gray-code EC11
  quadrature scanning + 1 kHz key debouncing, 60 Hz PIO+DMA SK6812 LED rendering with a dynamic
  `320 mA` current clamp, 30 Hz dirty-page I2C1 SH1106 OLED updates with fault isolation when no
  OLED is populated, and 1 ms USB Full-Speed Interrupt HID transfers.
- Fast local edit-compile-flash iteration producing `.uf2` images without requiring Docker or a QMK
  checkout.

## Decision
Implement the RP2040 firmware (`obs/firmware`, crate `greycode-obs-fw`) in Rust on the
`embassy-rp` async embedded stack (`embassy-rp`, `embassy-usb`, `embassy-executor`,
`embassy-time`), sharing the `#![no_std]` `obs/protocol` crate directly with `obs/daemon`, and
converting release ELF binaries to `obs/firmware/dist/greycode-obs.uf2` via `elf2uf2-rs`.

## Alternatives Considered

### Extend upstream QMK/Vial C firmware
- **Pros:** Reuses existing `firmware/greycode/` pin definitions and `vial-qmk` build container.
- **Cons:** QMK's core architecture assumes a keyboard HID interface and keycode matrix; stripping
  keyboard descriptors and Vial out of `vial-qmk` fights the framework at every layer. Maintaining
  two independent implementations of a 19-message protocol in C and Rust invites codec drift, and
  every firmware build requires Docker and a ~1 GB QMK tree.
- **Rejected:** High maintenance cost and poor fit for a non-keyboard, protocol-driven controller.

### RP2040 Pico SDK in C/C++
- **Pros:** Full control over USB (TinyUSB), PIO, and I2C without QMK's keyboard assumptions.
- **Cons:** Still duplicates the wire protocol in C instead of sharing `obs/protocol` with
  `greycode-obsd`, requires a separate CMake + ARM GCC toolchain alongside Rust, and lacks Rust's
  compile-time memory safety and `no_std` unit testing ergonomics.
- **Rejected:** Splits the codebase across two toolchains with no runtime advantage over `embassy-rp`.

## Consequences
- **Single source of truth for the wire protocol:** `obs/protocol` (`#![no_std]`,
  `#![forbid(unsafe_code)]`) compiles directly into both `greycode-obs-fw` and `greycode-obsd`,
  eliminating host/firmware framing drift.
- **Fast native builds:** Incremental firmware builds take a few seconds with standard `rustup` +
  `thumbv6m-none-eabi` + `elf2uf2-rs` — zero Docker dependency.
- **Clean async concurrency:** Embassy tasks separate USB RX/TX, input scanning, 30 Hz I2C1 OLED
  flushing (with 20 ms timeouts so a missing OLED never stalls keys or LEDs), and 60 Hz PIO0 SK6812
  DMA output.
- **Pin parity enforced by CI:** `obs/tools/check_obs_pins.py` verifies `obs/firmware/src/board.rs`
  against `../board.toml` on every test run.
- **Revisit trigger:** Only if simultaneous Vial live keyboard remapping were ever required on the
  same firmware image.
