#!/usr/bin/env python3
"""
Deterministic generator for KBridge v2.0 Liquid Glass black-and-blue icon assets:
  - assets/kbridge.ico   (16, 24, 32, 48, 64px 32-bit BGRA DIB + 256px PNG)
  - assets/kbridge_256.png
  - assets/icon_64.rgba  (raw 64x64 RGBA for eframe/egui IconData)
  - assets/icon_32.rgba  (raw 32x32 RGBA for Win32 tray HICON)
Uses only Python standard library (math, struct, zlib, pathlib).
"""

import math
import struct
import zlib
from pathlib import Path


def clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if v < lo else (hi if v > hi else v)


def smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = clamp((x - edge0) / (edge1 - edge0))
    return t * t * (3.0 - 2.0 * t)


def mix(a: float, b: float, t: float) -> float:
    return a * (1.0 - t) + b * t


def blend_over(dst, src):
    """Alpha composite straight RGBA src over dst (all 0..1 floats)."""
    sr, sg, sb, sa = src
    dr, dg, db, da = dst
    out_a = sa + da * (1.0 - sa)
    if out_a < 1e-6:
        return (0.0, 0.0, 0.0, 0.0)
    r = (sr * sa + dr * da * (1.0 - sa)) / out_a
    g = (sg * sa + dg * da * (1.0 - sa)) / out_a
    b = (sb * sa + db * da * (1.0 - sa)) / out_a
    return (r, g, b, out_a)


def sd_rounded_box(px: float, py: float, bx: float, by: float, r: float) -> float:
    qx = abs(px) - bx + r
    qy = abs(py) - by + r
    dx = max(qx, 0.0)
    dy = max(qy, 0.0)
    return math.hypot(dx, dy) + min(max(qx, qy), 0.0) - r


def sd_segment(px: float, py: float, ax: float, ay: float, bx: float, by: float) -> float:
    pax, pay = px - ax, py - ay
    bax, bay = bx - ax, by - ay
    denom = bax * bax + bay * bay
    h = clamp((pax * bax + pay * bay) / denom) if denom > 1e-8 else 0.0
    return math.hypot(pax - bax * h, pay - bay * h)


def render_pixel(nx: float, ny: float) -> tuple[int, int, int, int]:
    """
    Evaluate Liquid Glass KBridge icon at normalized coordinate (nx, ny) in [-1, 1].
    Motif: Deep obsidian glass squircle + electric cyan/blue rim + stylized K/bridge
    spanning two overlapping translucent motion frames.
    """
    d_box = sd_rounded_box(nx, ny, 0.86, 0.86, 0.24)
    aa = 0.012
    mask = 1.0 - smoothstep(-aa, aa, d_box)
    if mask <= 0.001:
        return (0, 0, 0, 0)

    # Obsidian glass base gradient (#07090E -> #0D1422)
    diag = clamp(0.5 - 0.35 * nx - 0.45 * ny)
    bg_r = mix(0.027, 0.058, diag)
    bg_g = mix(0.035, 0.088, diag)
    bg_b = mix(0.055, 0.155, diag)

    # Subtle cyan radial glow behind center glyph
    center_glow = math.exp(-3.4 * (nx * nx + ny * ny))
    bg_r += 0.00 * center_glow
    bg_g += 0.16 * center_glow
    bg_b += 0.36 * center_glow

    # Upper liquid-glass specular sheen
    sheen_dist = abs(ny + 0.54 - 0.12 * nx)
    sheen = (1.0 - smoothstep(0.0, 0.42, sheen_dist)) * smoothstep(0.6, -0.3, ny) * 0.14
    col = (bg_r + sheen * 0.4, bg_g + sheen * 0.75, bg_b + sheen * 1.0, mask)

    # Crisp 1px glowing border along squircle perimeter
    rim_alpha = (1.0 - smoothstep(0.0, 0.048, abs(d_box + 0.018))) * mask
    rim_grad = clamp(0.65 - 0.45 * nx - 0.45 * ny)
    rim_col = (
        mix(0.00, 0.18, rim_grad),
        mix(0.44, 0.76, rim_grad),
        mix(0.95, 1.00, rim_grad),
        rim_alpha * 0.92,
    )
    col = blend_over(col, rim_col)

    # Back translucent glass frame card (offset slightly right/up -> interpolated frame)
    d_card_back = sd_rounded_box(nx - 0.14, ny + 0.04, 0.38, 0.42, 0.08)
    card_back_fill = (1.0 - smoothstep(-aa, aa, d_card_back)) * 0.22
    card_back_rim = (1.0 - smoothstep(0.0, 0.025, abs(d_card_back))) * 0.65
    col = blend_over(col, (0.0, 0.44, 0.95, card_back_fill * mask))
    col = blend_over(col, (0.0, 0.66, 1.00, card_back_rim * mask))

    # Stylized Bridge / K Glyph:
    # Vertical base pillar (rendered frame)
    d_pillar = sd_segment(nx, ny, -0.34, -0.44, -0.34, 0.44) - 0.085
    # Upper & lower dynamic motion bridge strokes
    d_upper = sd_segment(nx, ny, -0.26, 0.02, 0.34, -0.42) - 0.072
    d_lower = sd_segment(nx, ny, -0.18, -0.02, 0.36, 0.44) - 0.072
    # Horizontal velocity bridge bar
    d_bridge = sd_segment(nx, ny, -0.30, 0.0, 0.44, 0.0) - 0.042

    d_glyph = min(d_pillar, d_upper, d_lower, d_bridge)

    # Outer cyan bloom around glyph
    if d_glyph > -0.02 and d_glyph < 0.24:
        bloom = math.exp(-14.0 * max(d_glyph, 0.0)) * 0.42 * mask
        col = blend_over(col, (0.0, 0.66, 1.0, bloom))

    glyph_cov = (1.0 - smoothstep(-aa, aa, d_glyph)) * mask
    if glyph_cov > 0.001:
        g_t = clamp((nx + 0.45) / 0.95)
        gr = mix(0.88, 0.02, g_t)
        gg = mix(0.96, 0.68, g_t)
        gb = 1.00
        # Specular highlight on upper edge
        hi = clamp(-ny * 0.6 + 0.4) * 0.15
        col = blend_over(col, (clamp(gr + hi), clamp(gg + hi), gb, glyph_cov))

    return (
        int(clamp(col[0]) * 255.0 + 0.5),
        int(clamp(col[1]) * 255.0 + 0.5),
        int(clamp(col[2]) * 255.0 + 0.5),
        int(clamp(col[3]) * 255.0 + 0.5),
    )


def render_image(size: int, supersample: int = 2) -> bytearray:
    buf = bytearray(size * size * 4)
    for y in range(size):
        for x in range(size):
            r_acc = g_acc = b_acc = a_acc = 0.0
            n = supersample * supersample
            for sy in range(supersample):
                for sx in range(supersample):
                    fx = (x + (sx + 0.5) / supersample) / size
                    fy = (y + (sy + 0.5) / supersample) / size
                    nx = fx * 2.0 - 1.0
                    ny = fy * 2.0 - 1.0
                    r, g, b, a = render_pixel(nx, ny)
                    r_acc += r * a
                    g_acc += g * a
                    b_acc += b * a
                    a_acc += a
            idx = (y * size + x) * 4
            if a_acc > 1e-3:
                buf[idx] = int(clamp(r_acc / a_acc, 0, 255))
                buf[idx + 1] = int(clamp(g_acc / a_acc, 0, 255))
                buf[idx + 2] = int(clamp(b_acc / a_acc, 0, 255))
                buf[idx + 3] = int(clamp(a_acc / n, 0, 255))
            else:
                buf[idx:idx + 4] = b"\x00\x00\x00\x00"
    return buf


def encode_png(rgba: bytes, width: int, height: int) -> bytes:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    raw_rows = bytearray()
    stride = width * 4
    for y in range(height):
        raw_rows.append(0)  # Filter type 0 (None)
        raw_rows.extend(rgba[y * stride : (y + 1) * stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw_rows), 9))
        + chunk(b"IEND", b"")
    )


def encode_ico_dib(rgba: bytes, size: int) -> bytes:
    """Encode a 32-bit BGRA Windows DIB entry (bottom-up + 1bpp AND mask) for ICO."""
    header = struct.pack(
        "<IiiHHIIiiII",
        40,          # biSize
        size,        # biWidth
        size * 2,    # biHeight (XOR + AND)
        1,           # biPlanes
        32,          # biBitCount
        0,           # biCompression (BI_RGB)
        size * size * 4,
        0,
        0,
        0,
        0,
    )
    xor_data = bytearray()
    and_stride = ((size + 31) // 32) * 4
    and_data = bytearray(and_stride * size)

    for y in range(size - 1, -1, -1):
        row_out_y = (size - 1) - y
        for x in range(size):
            i = (y * size + x) * 4
            r, g, b, a = rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]
            xor_data.extend((b, g, r, a))
            if a < 16:
                byte_idx = row_out_y * and_stride + (x // 8)
                and_data[byte_idx] |= 0x80 >> (x % 8)

    return header + bytes(xor_data) + bytes(and_data)


def build_ico(entries: list[tuple[int, bytes]]) -> bytes:
    count = len(entries)
    header = struct.pack("<HHH", 0, 1, count)
    dir_entries = bytearray()
    payload = bytearray()
    offset = 6 + count * 16

    for size, data in entries:
        w = 0 if size >= 256 else size
        h = 0 if size >= 256 else size
        dir_entries.extend(struct.pack("<BBBBHHII", w, h, 0, 0, 1, 32, len(data), offset))
        payload.extend(data)
        offset += len(data)

    return header + bytes(dir_entries) + bytes(payload)


def main() -> None:
    out_dir = Path(__file__).resolve().parent.parent / "assets"
    out_dir.mkdir(parents=True, exist_ok=True)

    rgba_256 = render_image(256, supersample=2)
    png_256 = encode_png(bytes(rgba_256), 256, 256)
    (out_dir / "kbridge_256.png").write_bytes(png_256)

    ico_entries: list[tuple[int, bytes]] = []
    for sz in (16, 24, 32, 48, 64):
        ss = 4 if sz <= 32 else 2
        rgba = render_image(sz, supersample=ss)
        if sz == 64:
            (out_dir / "icon_64.rgba").write_bytes(rgba)
        if sz == 32:
            (out_dir / "icon_32.rgba").write_bytes(rgba)
        ico_entries.append((sz, encode_ico_dib(bytes(rgba), sz)))

    ico_entries.append((256, png_256))
    (out_dir / "kbridge.ico").write_bytes(build_ico(ico_entries))
    print(f"Generated assets in {out_dir}")


if __name__ == "__main__":
    main()
