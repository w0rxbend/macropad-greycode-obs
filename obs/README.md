# greycode-obs

Dedicated OBS Studio broadcast controller firmware and host daemon for the **Greycode Rev 1**
macropad.

`greycode-obs` turns the 3 x 3 + rotary encoder + 1.3" SH1106 OLED hardware into a standalone,
zero-keyboard broadcast desk over OBS WebSocket v5:

- **Zero OS keystrokes.** Enumerates exclusively as a Vendor Raw HID device (`1209:0002`,
  `0xFF60`/`0x61`) with no keyboard, mouse, or serial interfaces. Pressing a key during a live
  stream can never type into a chat window, terminal, or IDE.
- **Broadcast-safe controls.** Sub-5 ms scene cuts, Studio Mode `preview_then_cut` (amber preview,
  cyan program), hold-to-confirm gates (`1200 ms` Stream, `800 ms` Record, `1500 ms` Bootloader),
  dual-role `9/FN` tap-hold with instant chord promotion and double-tap FN-lock, and per-OBS Scene
  Collection key overrides.
- **Live telemetry & audio.** Firmware-rendered 128 x 64 SH1106 OLED with ASCII and full
  Cyrillic/Ukrainian (`Є І Ї Ґ`) glyphs, persistent top status bar, 6-row auto-scrolling scene list,
  perceptual vertical volume bar with short audio alias, live peak-meter tick, and 2-second volume
  OSD banner.
- **Hardware-enforced power & burn-in protection.** Dual-layer LED current limit (`<= 160/255` hard
  brightness cap plus a dynamic `320 mA` per-frame firmware clamp) protecting the 500 mA `nSMD050`
  polyfuse, and IDLE-only OLED auto-dim (5 min) / panel sleep (15 min) that never dims or sleeps
  while `LIVE` or `REC`.
- **Single cross-platform daemon.** `greycode-obsd` ships `run`, `inspect`, and `check` subcommands,
  hot-reloads YAML atomically without interrupting an active stream, and never executes shell
  commands.

<img src="docs/images/oled-overview.png" alt="Simulated 128x64 SH1106 OLED screens rendered directly by the RP2040 firmware: Live + Studio Mode, Knob Volume OSD, FN Audio Switcher, Hold-to-Confirm, OLED Menu, and Offline Standby" width="100%">

*Pixel-exact 128 x 64 SH1106 previews rendered directly by the firmware's own Rust OLED engine (`just -f obs/justfile oled-previews`).*

## Hardware compatibility

Built for the **Greycode Rev 1 PCB**, production-verified on **4 / 4 PCBWay-assembled boards**.
All RP2040 GPIO definitions follow [`../board.toml`](../board.toml) as the single source of truth
and are checked automatically by [`tools/check_obs_pins.py`](tools/check_obs_pins.py).

| Subsystem | Hardware (Rev 1) | RP2040 Pin(s) | Notes |
|---|---|---|---|
| MCU & Flash | RP2040 + `W25Q128JVSIQ` (16 MB QSPI) | QSPI | 125 MHz, 12 MHz crystal, `SW10` BOOTSEL, `SW11` RESET |
| Power & USB | USB-C, `nSMD050` 500 mA PTC, `AP2112K-3.3` | `USB_DP`/`DM` | `VID 0x1209`, `PID 0x0002`, serial = 16-hex flash UID |
| Keys 1–9 | 9 x MX on `CPG151101S11-2` hot-swap sockets | `GP2`–`GP10` | Direct active-low to GND (row-major; Key 9 = default `FN`) |
| Rotary encoder | `Alps EC11E18244AU` (36 detents / 18 pulses) | `GP12` (A), `GP13` (B), `GP11` (Push) | `pulses_per_detent = 2`, 2 kHz Gray-code quadrature |
| OLED display | 1.3" 128 x 64 SH1106 I2C (`0x3C`, +2 col offset) | `GP14` (SDA), `GP15` (SCL) | `I2C1` @ 400 kHz, 30 Hz dirty-page flush |
| RGB LEDs | 9 x `SK6812MINI-E` + 6 x `SK6812 SIDE-A` via `74LVC1T45` | `GP16` (`PIO0 SM0` + DMA) | `0..=8` keys (row-major), `9..=14` front edge (L -> R) |

> **Check OLED pinout before soldering:** Header `J2` on Rev 1 is routed `GND, VCC, SCL, SDA`
> left-to-right. Some generic 1.3" SH1106 boards ship with `VCC, GND, SCL, SDA` — verify the module
> silkscreen before applying power.

`greycode-obs` uses USB PID `0x0002` (`worxbend` / `greycode-obs`), so it runs side-by-side with a
stock `greycode` (`1209:0001` + `greyd`) on the same workstation with zero contention.

## Quickstart

### Prerequisites

- **Rust toolchain** with the `thumbv6m-none-eabi` target (`rustup target add thumbv6m-none-eabi`)
- **`elf2uf2-rs`** for generating `.uf2` images (`cargo install elf2uf2-rs`)
- **`just`** and **Python 3.11+** (for recipes and pin checks)
- **OBS Studio** with WebSocket Server enabled (**Tools -> WebSocket Server Settings**, port `4455`)
- **Linux:** `libudev-dev` / `libhidapi-dev` (or distro equivalent) for building `hidapi`

### 1. Build and flash the firmware

```bash
# Build release RP2040 firmware -> obs/firmware/dist/greycode-obs.uf2
just -f obs/justfile firmware

# Put the pad into UF2 bootloader mode (hold Key 1 while plugging in, or press BOOTSEL)
# and copy the image to the mounted RPI-RP2 drive:
just -f obs/justfile flash
```

Once flashed, the pad enumerates as `1209:0002` (`worxbend` / `greycode-obs`). Verify that no
keyboard input node was created:

```bash
lsusb -d 1209:0002
ls /dev/input/by-id/*greycode* 2>/dev/null || echo "OK: no keyboard device"
```

### 2. Install the udev rule (Linux)

Allows unprivileged access to `/dev/hidraw*` for `1209:0002` without interfering with upstream
`70-greycode.rules` (`1209:0001`):

```bash
sudo cp obs/linux/udev/71-greycode-obs.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
```

Unplug and replug the pad once if it was already connected.

### 3. Install `greycode-obsd` and the systemd user service

```bash
just -f obs/justfile daemon-install
```

This builds `greycode-obsd` in release mode and installs:
- `~/.local/bin/greycode-obsd`
- `~/.config/systemd/user/greycode-obsd.service`

### 4. Configure and verify against OBS

Copy the annotated example configuration:

```bash
mkdir -p ~/.config/greycode-obs
cp obs/config.example.yaml ~/.config/greycode-obs/config.yaml
```

If OBS WebSocket authentication is enabled, store the password in `~/.config/greycode-obs/env`
(loaded automatically by the systemd unit via `EnvironmentFile=-%E/greycode-obs/env`):

```bash
cat <<'EOF' > ~/.config/greycode-obs/env
OBS_WS_PASSWORD=your-obs-websocket-password
EOF
chmod 600 ~/.config/greycode-obs/env
```

Discover your exact OBS scene collections, scene names, and audio input names for copy-paste into
`config.yaml`:

```bash
greycode-obsd inspect
```

Validate your YAML configuration offline (schema, types, action bindings, and `${ENV_VAR}` syntax):

```bash
greycode-obsd check
```

Start and enable the daemon:

```bash
systemctl --user daemon-reload
systemctl --user enable --now greycode-obsd.service
journalctl --user -u greycode-obsd.service -f
```

Or run directly in the foreground (on Linux, macOS, or Windows):

```bash
greycode-obsd run --config ~/.config/greycode-obs/config.yaml
```

### Daemon CLI subcommands

| Command | Description |
|---|---|
| `greycode-obsd` / `greycode-obsd run` | Default. Bridges OBS WebSocket v5 and the Raw HID pad, watching `config.yaml` for live hot-reload. |
| `greycode-obsd inspect` | Connects to OBS WebSocket v5 and prints all scene collections, scenes (in OBS top-to-bottom order), and discovered audio inputs ready to paste into YAML. |
| `greycode-obsd check` | Validates YAML syntax, schema version, action bindings, and hardware/LED limits offline without connecting to OBS or the pad. |

Config file lookup order: `--config <path>` -> `$GREYCODE_OBS_CONFIG` ->
`~/.config/greycode-obs/config.yaml`.

## Configuration overview

A minimal zero-config setup works out of the box — unbound keys `1..8` auto-assign OBS scenes
top-to-bottom:

```yaml
schema_version: 1
obs:
  url: "ws://127.0.0.1:4455"
  password: "${OBS_WS_PASSWORD:-}"
```

See [`config.example.yaml`](config.example.yaml) for the complete annotated reference, including:

- **Per-Scene-Collection overrides (`collections:`):** Override any subset of keys per OBS Scene
  Collection. The daemon subscribes to `CurrentSceneCollectionChanged` and merges matching entries
  over top-level `controls.keys` with automatic fallback to `controls.keys` and
  `studio_mode.auto_assign_scenes`.
- **Supported OBS actions (strictly OBS-only — no shell execution):**
  `none`, `scene`, `scene_slot`, `toggle_stream`, `toggle_record`, `pause_record`,
  `save_replay_buffer`, `toggle_replay_buffer`, `toggle_mute`, `toggle_source`,
  `toggle_studio_mode`, `studio_cut`, `toggle_virtual_cam`, `open_menu`.
- **Dual-role `9/FN` (`fn.mode`):** `tap_hold` (default: tap fires `tap_action`, holding
  `>= hold_threshold_ms` or chording with another key/knob promotes instantly to FN, double-tap
  within `double_tap_lock_ms` locks FN on until a single tap unlocks) or `hold_only` (pure momentary
  FN).
- **Audio & live peak meter (`audio:`):** Auto-discovery or explicit whitelist, short 3–4 character
  aliases shown above the vertical volume bar, 2-second OSD banner on turn/mute (`osd_ms: 2000`),
  and live `InputVolumeMeters` peak tick throttled at ~15 Hz (`peak_meter: true`,
  `peak_meter_hz: 15`).
- **OLED burn-in protection (`hardware:`):** `oled_idle_dim_secs: 300` (dim after 5 min) and
  `oled_idle_sleep_secs: 900` (panel sleep after 15 min). Applies **only** while OBS is `IDLE`;
  wakes immediately on any key/knob input or OBS state change and never dims or sleeps while `LIVE`
  or `REC`. Set either value to `0` to disable.
- **Atomic hot-reload:** Saving `config.yaml` reloads immediately. Syntax errors or missing
  `${VAR}` references are rejected atomically while the last known good config remains live and the
  OLED displays a non-blocking `! YAML ERR: L<n>` toast.

## Controls reference

### Normal mode

| Control | Action |
|---|---|
| **Keys 1–8** | Switch OBS scene (or fire configured OBS action). In Studio Mode (`preview_then_cut`, default), 1st tap loads **Preview** and 2nd tap on the same scene cuts to **Program**; `direct_program` cuts immediately. |
| **Key 8 (example default)** | Toggle Recording (`800 ms` hold-to-confirm). |
| **Key 9 (`FN`)** | Dual-role `9/FN` (`tap_hold` or `hold_only`). Hold or chord for FN layer; double-tap to engage FN-lock, single tap to unlock. |
| **Knob turn** | Adjust active audio input volume by `±2.0 dB` per detent (`±4.0 dB` on fast spin), clamped `[-60.0, 0.0] dB` (`<= -60 dB` snaps to `-inf`), showing a 2 s volume OSD banner. |
| **Knob push (tap)** | Toggle mute on the active audio input. |
| **Knob push (hold 600 ms)** | Cycle to the next audio input one-handed. |

### FN layer (hold Key 9 or FN-lock)

| Control | Action |
|---|---|
| **`FN + Knob turn`** | Open the **Audio Input Switcher** overlay and scroll through OBS audio inputs (push knob to mute; release `FN` to lock selection). |
| **`FN + Key 7`** | Start/Stop Stream with **`1200 ms` Hold-to-Confirm** (releasing `FN` mid-hold does not abort; releasing Key 7 early aborts with zero OBS RPC). |
| **`FN + Key 8`** | Open the structured **OLED Menu** (`Audio Inputs`, `Broadcast`, `Studio Mode`, `LED Brightness`, `System -> Enter Bootloader`). Works offline for local brightness and `1500 ms` bootloader entry. |
| **`FN + Keys 1–6`** | Configurable OBS broadcast actions (source visibility toggles, Studio Mode toggle, Studio Cut, Pause Record, Save/Toggle Replay Buffer, Virtual Cam, Mute). |

### Case-closed bootloader recovery

Three ways to enter the RP2040 `RPI-RP2` UF2 bootloader without opening the enclosure:

1. **Offline/Online Menu:** `FN + Key 8` -> `System` -> `Enter Bootloader` (hold `1500 ms`).
2. **Power-on bootmagic:** Hold **Key 1 (`GP2`)** while plugging in USB-C.
3. **Host command:** Guarded Raw HID `EnterBootloader` (`0x0D`) frame.

## LED reference

All 15 SK6812 LEDs respect the `<= 160/255` brightness ceiling and firmware's `320 mA` per-frame
current clamp.

### Front-edge broadcast tally (`LEDs 9..=14`, highest priority wins)

| Priority | State | Pattern | Color(s) |
|---:|---|---|---|
| 1 | USB Suspended | Off | `#000000` |
| 2 | Offline / No Daemon Link (> 5 s) | Slow pulse (`3200 ms`) | `#1848FF` (Blue) |
| 3 | Dropped Frames Alert (`>= 2` drops / 3 s) | Sharp flash (`300 ms`) | `#FF0000` (Red) |
| 4 | Live + Recording | Split bar (3 left / 3 right) | `#FF1818` (Red) + `#FF9500` (Amber) |
| 5 | Live Only | Breathe (`2400 ms`) / Solid | `#FF1818` (Broadcast Red) |
| 6 | Recording Only | Solid | `#FF9500` (Amber) |
| 7 | Idle (OBS Connected) | Solid (dim) | `#006680` (Cyan) |

### Per-key backlight (`LEDs 0..=8`, highest priority wins)

| Priority | Key State | Color / Effect |
|---:|---|---|
| 1 | Suspended / Offline | Off (`#000000`; Key 8 soft white in offline Menu) |
| 2 | Hold-to-Confirm active | Target key ramps `#FF3B30`, flashes `#FFFFFF` on commit |
| 3 | Menu open | Key 8 (`Back`) soft white `#808080`; Keys 1–7 off |
| 4 | FN held / FN-locked | Key 9 `#FFD000` (Yellow); K7 red (Stream); K8 white (Menu); K1–6 `#22C55E` active / `#1E1A30` inactive |
| 5 | Active Program scene | `#00E5FF` (Cyan, or per-scene YAML color) |
| 6 | Studio Mode Preview scene | `#FF9E00` (Amber) |
| 7 | Mapped inactive scene / action | `#182834` (Slate) / `#1E1A30` (Violet) |
| 8 | Unmapped / missing in OBS | Off (`#000000`) |

## OLED views

The 128 x 64 SH1106 display keeps a 9 px global top bar (`y = 0..8`) visible across every operational
view (`FPS` + drop %, `[ST]` Studio Mode / `[FN]` badges, and `LIVE` / `REC` / `L+R` / `IDLE` /
`OFFL` pill). All previews below are generated directly from the real RP2040 firmware renderer
(`obs/firmware/src/oled/{font,render,menu}.rs`) via `just -f obs/justfile oled-previews`:

| Live + Studio Mode | Knob Volume OSD (2 s) |
|---|---|
| ![Live + Studio Mode](docs/images/oled-live-normal.png) | ![Knob Volume OSD](docs/images/oled-volume-osd.png) |
| Program scene (`1.Camera`) inverted, Studio Preview (`3.Code / IDE`) framed with `▸`, vertical perceptual volume bar with live peak tick, and speaker/mute icon. | Turning or muting the knob pops a 2-second bottom OSD banner (`Mic/Aux -4.5dB` or inverted `MUTE`) without obscuring the top tally bar. |

| FN Audio Switcher (`FN + Knob`) | Hold-to-Confirm Safety Gate (`FN + Key 7`) |
|---|---|
| ![FN Audio Switcher](docs/images/oled-audio-switcher.png) | ![Hold-to-Confirm](docs/images/oled-hold-confirm.png) |
| Cycles discovered/whitelisted OBS audio inputs with horizontal level bar, live peak tick, dB readout, and mute toggle on push. | 30 Hz firmware-interpolated progress bar (`1200 ms` Stream, `800 ms` Record, `1500 ms` Bootloader); releasing early aborts with zero OBS RPCs. |

| Structured OLED Menu (`FN + Key 8`) | Offline / Standby |
|---|---|
| ![OLED Menu](docs/images/oled-menu.png) | ![Offline / Standby](docs/images/oled-offline.png) |
| Encoder-driven menu for Audio Inputs, Stream, Recording, Studio Mode, LED Brightness, and Bootloader (`Key 8` exits). | Clear `NO LINK` / `OFFL` status when disconnected (never leaves stale `LIVE` tallies); `FN + Key 8` still opens the local Maintenance Menu. |

## Development & upstream sync

Everything belonging to `greycode-obs` is strictly isolated inside `./obs/` with zero changes to
upstream files (`board.toml`, `pcb/`, `cad/`, `firmware/`, `host/`, root `README.md`, `justfile`,
`.gitignore`).

| Recipe | Description |
|---|---|
| `just -f obs/justfile test` | Run protocol tests, `thumbv6m` `no_std` check, daemon tests, clippy (`-D warnings`), `rustfmt --check`, firmware clippy, pin verification, and subtree isolation check |
| `just -f obs/justfile firmware` | Build release RP2040 ELF and convert to `obs/firmware/dist/greycode-obs.uf2` |
| `just -f obs/justfile flash` | Build and copy UF2 to the mounted `RPI-RP2` drive |
| `just -f obs/justfile daemon-run [args]` | Run `greycode-obsd` from source (e.g. `daemon-run inspect` or `daemon-run check`) |
| `just -f obs/justfile daemon-install` | Build release `greycode-obsd` and install binary + systemd user unit |
| `just -f obs/justfile oled-previews` | Render pixel-exact 128 x 64 SH1106 PNG previews into `obs/docs/images/` using the real firmware renderer |
| `just -f obs/justfile check-pins` | Verify firmware and protocol pin/count constants against `../board.toml` |
| `just -f obs/justfile check-isolation` | Fail if any tracked or untracked change exists outside `./obs/` |
| `just -f obs/justfile sync-upstream` | Fetch and merge `upstream/main`, then run `check-pins` and `check-isolation` |

### Syncing upstream hardware updates

```bash
# One-time remote setup
git remote add upstream git@github.com:w0rxbend/macropad-greycode.git

# Conflict-free merge of upstream PCB/CAD/board.toml updates
just -f obs/justfile sync-upstream
```

## Architecture & documentation

- [`docs/PROTOCOL.md`](docs/PROTOCOL.md) — 64-byte Vendor Raw HID wire specification
- [`docs/adr/0001-rust-embassy-rp-firmware.md`](docs/adr/0001-rust-embassy-rp-firmware.md) — Rust `embassy-rp` firmware vs. QMK/C
- [`docs/adr/0002-vendor-raw-hid-no-keyboard.md`](docs/adr/0002-vendor-raw-hid-no-keyboard.md) — Vendor Raw HID only (zero keyboard descriptors)
- [`docs/adr/0003-firmware-rendered-oled-ui.md`](docs/adr/0003-firmware-rendered-oled-ui.md) — Firmware-rendered structured OLED UI vs. host bitmap streaming
- [`docs/adr/0004-separate-usb-pid-1209-0002.md`](docs/adr/0004-separate-usb-pid-1209-0002.md) — Distinct USB identity (`1209:0002`)
- [`docs/adr/0005-strict-obs-directory-isolation.md`](docs/adr/0005-strict-obs-directory-isolation.md) — Strict `./obs/` subtree isolation

## License

Released under the MIT License. See [`../LICENSE`](../LICENSE).
