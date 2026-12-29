# ADR-0002: Expose Vendor Raw HID Only (Zero Keyboard Descriptors)

## Status
Accepted

## Date
2026-12-29

## Context
During a live stream or recording, the operator frequently focuses terminals, editors, browser
windows, or chat apps while switching OBS scenes, toggling sources, muting microphones, or
adjusting volume. Traditional macropads rely on USB HID Keyboard interfaces (often firing F13–F24
or complex modifier chords) bound to OBS global hotkeys, which creates severe operational hazards:

- **Accidental keystroke injection:** Unbound or mistimed keys leak into the focused application
  (or fail entirely under Wayland compositors that block global keyboard grabs for security).
- **Focus & OS fragmentation:** Global hotkey behavior differs across Wayland (sway/Hyprland/GNOME),
  X11, macOS Accessibility permissions, and Windows UAC-elevated windows.
- **No bidirectional state:** Keyboard-only pads cannot display live OBS Program/Preview state,
  dropped-frame alerts, audio volume/peak meters, or hold-to-confirm progress.

## Decision
Configure the RP2040 USB descriptor with **exclusively one** Vendor Raw HID interface
(`bNumInterfaces = 1`, class `0x03`, subclass `0x00`, protocol `0x00`, Usage Page `0xFF60`,
Usage `0x0061`, 64-byte Interrupt IN/OUT endpoints at `1 ms` polling, no Report IDs). Expose **zero**
keyboard, mouse, consumer-control, or CDC-ACM serial interfaces.

All OBS control flows over OBS WebSocket v5 via `greycode-obsd`, never via synthesized OS
keystrokes.

## Alternatives Considered

### Composite Keyboard + Raw HID (like stock `greycode`)
- **Pros:** Can fall back to OS hotkeys if the host daemon is stopped.
- **Cons:** Creates a `/dev/input/event*` keyboard device on Linux, reintroducing the risk of
  stray keystrokes into focused apps during live broadcasts and requiring keyboard-layout-aware
  OBS hotkey configuration on every machine.
- **Rejected:** Violates the core broadcast-safety invariant of zero unintended OS input.

### USB CDC-ACM Virtual Serial Port
- **Pros:** Simple stream I/O with standard serial libraries.
- **Cons:** Requires stream framing/escaping, triggers Linux ModemManager probing delays on plug-in,
  requires `dialout` group membership instead of clean `uaccess` ACLs, and assigns unstable COM port
  numbers on Windows.
- **Rejected:** Vendor Raw HID provides fixed 64-byte packet boundaries, 1 ms Interrupt latency,
  zero ModemManager interference, and cross-platform `hidapi` enumeration by VID/PID/serial.

## Consequences
- **Zero accidental keystrokes:** `ls /dev/input/by-id/*greycode*` is guaranteed empty; the OS never
  treats the pad as an input typing device.
- **Identical cross-platform UX:** Works identically on Wayland, X11, macOS, and Windows regardless
  of window focus, keyboard layout, or compositor hotkey restrictions.
- **Clean Linux permissions:** A single one-line udev rule (`71-greycode-obs.rules` with
  `TAG+="uaccess"`) grants unprivileged user access to `/dev/hidraw*`.
- **Daemon dependency:** Controlling OBS requires `greycode-obsd` to be running; when the daemon is
  absent, the pad fails safely into an offline state (clearing stale `LIVE`/`REC` tallies while
  retaining its local hardware brightness and bootloader menu).
- **Revisit trigger:** Only if a daemon-less hotkey fallback mode were explicitly mandated for
  locked-down hosts where installing `greycode-obsd` is prohibited.
