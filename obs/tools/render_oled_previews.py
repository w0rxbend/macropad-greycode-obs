#!/usr/bin/env python3
"""Render pixel-exact SH1106 OLED preview PNGs from the real RP2040 firmware renderer."""

from __future__ import annotations

import pathlib
import struct
import subprocess
import tempfile
import zlib

OBS_DIR = pathlib.Path(__file__).resolve().parents[1]
OUT_DIR = OBS_DIR / "docs" / "images"

OLED_W = 128
OLED_H = 64

# Realistic crisp SH1106 white/ice-blue OLED palette
BG_OUTER = (13, 17, 23)       # GitHub dark card surround
BEZEL_OUT = (38, 46, 58)      # Subtle OLED module rim
BEZEL_IN = (8, 10, 14)        # Deep OLED glass cavity
PX_OFF = (15, 20, 28)         # Unlit OLED cell
PX_ON = (232, 246, 255)       # Crisp cool-white OLED pixel
PX_GLOW = (54, 88, 112)       # Subtle neighbor pixel bloom

SCREENS = [
    ("oled-live-normal", "Live + Studio Mode"),
    ("oled-volume-osd", "Knob Volume OSD"),
    ("oled-audio-switcher", "FN Audio Switcher"),
    ("oled-hold-confirm", "Hold-to-Confirm"),
    ("oled-menu", "OLED Menu"),
    ("oled-offline", "Offline / Standby"),
]


def write_png(path: pathlib.Path, width: int, height: int, rgb: bytearray) -> None:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    raw = bytearray()
    stride = width * 3
    for y in range(height):
        raw.append(0)  # filter type 0 (None)
        raw.extend(rgb[y * stride : (y + 1) * stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    png = bytearray(b"\x89PNG\r\n\x1a\n")
    png.extend(chunk(b"IHDR", ihdr))
    png.extend(chunk(b"IDAT", zlib.compress(bytes(raw), level=9)))
    png.extend(chunk(b"IEND", b""))
    path.write_bytes(png)


def decode_sh1106(pages: bytes) -> list[list[bool]]:
    grid = [[False] * OLED_W for _ in range(OLED_H)]
    for page in range(8):
        base = page * OLED_W
        for x in range(OLED_W):
            byte = pages[base + x]
            for bit in range(8):
                if (byte >> bit) & 1:
                    grid[page * 8 + bit][x] = True
    return grid


def render_oled_card(pages: bytes, scale: int = 4, pad: int = 14) -> tuple[int, int, bytearray]:
    grid = decode_sh1106(pages)
    w = OLED_W * scale + pad * 2
    h = OLED_H * scale + pad * 2
    buf = bytearray(w * h * 3)

    def set_px(x: int, y: int, color: tuple[int, int, int]) -> None:
        i = (y * w + x) * 3
        buf[i] = color[0]
        buf[i + 1] = color[1]
        buf[i + 2] = color[2]

    # Fill dark surround & crisp OLED glass frame
    for y in range(h):
        for x in range(w):
            in_bezel = (pad - 5) <= x < (w - pad + 5) and (pad - 5) <= y < (h - pad + 5)
            in_glass = (pad - 3) <= x < (w - pad + 3) and (pad - 3) <= y < (h - pad + 3)
            if in_glass:
                set_px(x, y, BEZEL_IN)
            elif in_bezel:
                set_px(x, y, BEZEL_OUT)
            else:
                set_px(x, y, BG_OUTER)

    # Render pixels with crisp 1-px micro-gap (scale=4 -> 3x3 lit core + subtle glow edge)
    for oy in range(OLED_H):
        for ox in range(OLED_W):
            lit = grid[oy][ox]
            x0 = pad + ox * scale
            y0 = pad + oy * scale
            for dy in range(scale):
                for dx in range(scale):
                    is_core = dx < scale - 1 and dy < scale - 1
                    if lit:
                        color = PX_ON if is_core else PX_GLOW
                    else:
                        color = PX_OFF if is_core else BEZEL_IN
                    set_px(x0 + dx, y0 + dy, color)

    return w, h, buf


def composite_grid(cards: list[tuple[int, int, bytearray]], cols: int = 2, gap: int = 16) -> tuple[int, int, bytearray]:
    cw, ch, _ = cards[0]
    rows = (len(cards) + cols - 1) // cols
    tw = cols * cw + (cols + 1) * gap
    th = rows * ch + (rows + 1) * gap
    out = bytearray(tw * th * 3)
    for i in range(0, len(out), 3):
        out[i : i + 3] = bytes(BG_OUTER)

    for idx, (w, h, buf) in enumerate(cards):
        r, c = divmod(idx, cols)
        ox = gap + c * (cw + gap)
        oy = gap + r * (ch + gap)
        for y in range(h):
            src_start = y * w * 3
            dst_start = ((oy + y) * tw + ox) * 3
            out[dst_start : dst_start + w * 3] = buf[src_start : src_start + w * 3]
    return tw, th, out


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(
            [
                "cargo",
                "run",
                "--manifest-path",
                str(OBS_DIR / "Cargo.toml"),
                "-p",
                "greycode-obsd",
                "--example",
                "oled_sim",
                "--",
                tmp,
            ],
            check=True,
        )
        cards = []
        for stem, _title in SCREENS:
            pages = (pathlib.Path(tmp) / f"{stem}.bin").read_bytes()
            assert len(pages) == 1024, f"expected 1024 bytes, got {len(pages)}"
            w, h, buf = render_oled_card(pages, scale=4, pad=14)
            write_png(OUT_DIR / f"{stem}.png", w, h, buf)
            cards.append((w, h, buf))

        ow, oh, obuf = composite_grid(cards, cols=2, gap=16)
        write_png(OUT_DIR / "oled-overview.png", ow, oh, obuf)
        print(f"Rendered {len(SCREENS)} OLED previews + oled-overview.png into {OUT_DIR}")


if __name__ == "__main__":
    main()
