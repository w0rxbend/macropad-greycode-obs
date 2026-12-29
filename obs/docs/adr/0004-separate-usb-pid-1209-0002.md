# ADR-0004: Separate USB Identity `1209:0002` (`worxbend` / `greycode-obs`)

## Status
Accepted

## Date
2026-12-29

## Context
Stock Greycode Rev 1 firmware enumerates with USB `VID = 0x1209`, `PID = 0x0001`, Manufacturer
`"worxbend"`, Product `"greycode"`, and speaks the 32-byte `0xC7` host-link protocol alongside
Vial (`greyd` + `70-greycode.rules`).

Because multiple Greycode Rev 1 boards exist on the same workstation (e.g., one general-purpose
keyboard/CAD macropad running stock QMK/Vial + `greyd` and a second board dedicated to OBS Studio
running `greycode-obs` + `greycode-obsd`), both devices must coexist simultaneously without
daemons stealing each other's `/dev/hidraw*` node or sending incompatible protocol frames.

## Decision
Assign `greycode-obs` a distinct USB identity:

- **`VID = 0x1209`**, **`PID = 0x0002`**
- **Manufacturer:** `"worxbend"`
- **Product:** `"greycode-obs"`
- **Serial:** 16-character uppercase hex UID read from the onboard `W25Q128JVSIQ` flash
- **Linux udev rule:** `obs/linux/udev/71-greycode-obs.rules` (coexists alongside upstream
  `70-greycode.rules`)

Pair this with a distinct wire magic byte (`0xD7` vs. stock `0xC7`) as defense in depth.

## Alternatives Considered

### Reuse stock `1209:0001` and distinguish by Product string or protocol probe
- **Pros:** Uses only one PID during private development.
- **Cons:** `greyd` opens `1209:0001` by VID/PID on Linux and immediately sends 32-byte `0xC7`
  `HELLO` frames; sharing a PID would cause `greyd` and `greycode-obsd` to race for the same device
  unless upstream `host/` were modified (violating ADR-0005).
- **Rejected:** Breaks side-by-side coexistence and upstream isolation.

## Consequences
- **Zero-contention coexistence:** A stock `greycode` (`1209:0001` + `greyd`) and a `greycode-obs`
  (`1209:0002` + `greycode-obsd`) run concurrently on the same host with independent udev rules and
  systemd user services.
- **Multi-pad support:** Using the `W25Q128JVSIQ` flash UID as the USB serial string allows
  pinning `hardware.serial` in `config.yaml` when multiple `greycode-obs` pads are attached.
- **Private-use PID caveat:** Under `pid.codes`, `0x1209:0x0000..0x000F` are reserved for private
  testing only.
- **Revisit trigger:** Before cutting a public `v1.0.0` release or distributing pre-flashed boards
  to external users, register an official `pid.codes` PID and update `USB_PID`,
  `71-greycode-obs.rules`, and `config.example.yaml`.
