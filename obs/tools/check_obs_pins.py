#!/usr/bin/env python3
"""Verify obs/firmware/src/board.rs and obs/protocol constants match ../board.toml.

Ground truth hardware contract: ../board.toml (read-only upstream file).
Hardware power budget contract: MAX_BRIGHTNESS_CAP == 160 (500 mA nSMD050 PTC safety).
"""

from __future__ import annotations

import argparse
import re
import sys
import tomllib
from pathlib import Path

OBS_DIR = Path(__file__).resolve().parent.parent
REPO_ROOT = OBS_DIR.parent
BOARD_TOML = REPO_ROOT / "board.toml"
BOARD_RS = OBS_DIR / "firmware" / "src" / "board.rs"
PROTOCOL_TYPES_RS = OBS_DIR / "protocol" / "src" / "types.rs"

EXPECTED_MAX_BRIGHTNESS_CAP = 160


def strip_rust_comments(src: str) -> str:
    """Remove // line comments and /* */ block comments for reliable regex parsing."""
    src = re.sub(r"/\*.*?\*/", "", src, flags=re.DOTALL)
    src = re.sub(r"//[^\n]*", "", src)
    return src


def parse_rust_int(src: str, name: str, protocol_vals: dict[str, int] | None = None) -> int | None:
    """Extract an integer constant definition or protocol re-export from Rust source."""
    # Match: [pub] const NAME: <type> = <expr>;
    m = re.search(rf"\bconst\s+{re.escape(name)}\s*:[^=]+=\s*([^;]+);", src)
    if m:
        expr = m.group(1).strip()
        num_expr = expr.replace("_", "")
        if re.fullmatch(r"0x[0-9a-fA-F]+|\d+", num_expr):
            return int(num_expr, 0)
        if protocol_vals:
            # Handle `greycode_obs_protocol::NAME` or `protocol::NAME`
            ref = expr.split("::")[-1].strip()
            if ref in protocol_vals:
                return protocol_vals[ref]
        return None

    # Match: pub use greycode_obs_protocol::{..., NAME, ...}; or pub use greycode_obs_protocol::NAME;
    if protocol_vals and name in protocol_vals:
        if re.search(
            rf"\bpub\s+use\s+[a-zA-Z0-9_:]*greycode_obs_protocol[a-zA-Z0-9_:]*::"
            rf"(?:\{{[^}}]*\b{re.escape(name)}\b[^}}]*\}}|{re.escape(name)}\b)",
            src,
        ):
            return protocol_vals[name]

    return None


def parse_rust_int_array(src: str, name: str) -> list[int] | None:
    """Extract a Rust integer array constant, e.g. `pub const KEY_PINS: [u8; 9] = [2, 3, ...];`."""
    m = re.search(
        rf"\bconst\s+{re.escape(name)}\s*:[^=]+=\s*\[([^\]]*)\]\s*;",
        src,
        flags=re.DOTALL,
    )
    if not m:
        return None
    body = m.group(1)
    items = [tok.strip().replace("_", "") for tok in body.split(",") if tok.strip()]
    out: list[int] = []
    for tok in items:
        if not re.fullmatch(r"0x[0-9a-fA-F]+|\d+", tok):
            return None
        out.append(int(tok, 0))
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Fail if obs/firmware/src/board.rs does not exist yet.",
    )
    args = parser.parse_args()

    if not BOARD_TOML.is_file():
        print(f"check_obs_pins: ERROR: missing {BOARD_TOML}", file=sys.stderr)
        return 1

    board = tomllib.loads(BOARD_TOML.read_text(encoding="utf-8"))
    keys = board["keys"]
    knob = board["knob"]
    disp = board["display"]
    leds = board["leds"]

    expected_key_pins = [int(p) for p in keys["gpio"]]
    expected_key_count = int(leds["per_key"])
    expected_edge_count = int(leds["edge"])

    failures: list[str] = []
    if len(expected_key_pins) != expected_key_count:
        failures.append(
            f"board.toml internal mismatch: len(keys.gpio)={len(expected_key_pins)} != leds.per_key={expected_key_count}"
        )

    # 1. Verify obs/protocol constants first (also used if board.rs re-exports them).
    protocol_vals: dict[str, int] = {}
    if PROTOCOL_TYPES_RS.is_file():
        proto_src = strip_rust_comments(PROTOCOL_TYPES_RS.read_text(encoding="utf-8"))
        proto_expect = {
            "KEY_COUNT": expected_key_count,
            "EDGE_LED_COUNT": expected_edge_count,
            "MAX_BRIGHTNESS_CAP": EXPECTED_MAX_BRIGHTNESS_CAP,
        }
        for cname, want in proto_expect.items():
            got = parse_rust_int(proto_src, cname)
            if got is not None:
                protocol_vals[cname] = got
            if got != want:
                failures.append(f"obs/protocol {cname}: expected {want!r}, got {got!r}")
    else:
        failures.append(f"missing {PROTOCOL_TYPES_RS}")

    # 2. Verify obs/firmware/src/board.rs once present (Phase 2+).
    if not BOARD_RS.is_file():
        if failures:
            print("\n".join(failures), file=sys.stderr)
            return 1
        msg = (
            f"check_obs_pins: board.toml + obs/protocol verified; "
            f"{BOARD_RS.relative_to(REPO_ROOT)} not found yet (pending Phase 2)"
        )
        if args.strict:
            print(f"ERROR: {msg}", file=sys.stderr)
            return 1
        print(msg)
        return 0

    board_src = strip_rust_comments(BOARD_RS.read_text(encoding="utf-8"))

    checks: dict[str, tuple[object, object]] = {
        "KEY_PINS": (expected_key_pins, parse_rust_int_array(board_src, "KEY_PINS")),
        "ENC_A_PIN": (int(knob["gpio_a"]), parse_rust_int(board_src, "ENC_A_PIN", protocol_vals)),
        "ENC_B_PIN": (int(knob["gpio_b"]), parse_rust_int(board_src, "ENC_B_PIN", protocol_vals)),
        "ENC_PUSH_PIN": (int(knob["gpio_push"]), parse_rust_int(board_src, "ENC_PUSH_PIN", protocol_vals)),
        "OLED_SDA_PIN": (int(disp["gpio_sda"]), parse_rust_int(board_src, "OLED_SDA_PIN", protocol_vals)),
        "OLED_SCL_PIN": (int(disp["gpio_scl"]), parse_rust_int(board_src, "OLED_SCL_PIN", protocol_vals)),
        "LED_DATA_PIN": (int(leds["gpio_data"]), parse_rust_int(board_src, "LED_DATA_PIN", protocol_vals)),
        "KEY_COUNT": (expected_key_count, parse_rust_int(board_src, "KEY_COUNT", protocol_vals)),
        "EDGE_LED_COUNT": (expected_edge_count, parse_rust_int(board_src, "EDGE_LED_COUNT", protocol_vals)),
        "MAX_BRIGHTNESS_CAP": (
            EXPECTED_MAX_BRIGHTNESS_CAP,
            parse_rust_int(board_src, "MAX_BRIGHTNESS_CAP", protocol_vals),
        ),
    }

    for name, (want, got) in checks.items():
        if got != want:
            failures.append(f"board.rs {name}: board.toml/contract {want!r}, firmware {got!r}")

    if failures:
        print("\n".join(failures), file=sys.stderr)
        return 1

    print(
        f"check_obs_pins: {len(checks)} firmware checks + {len(protocol_vals)} protocol checks match board.toml"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
