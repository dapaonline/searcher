"""生成应用图标（只用 Python 标准库）：蓝色圆角方块 + 白色放大镜。

用法：python3 generate.py   （在 macOS 上会顺带用 iconutil 生成 icon.icns）
"""

import math
import os
import struct
import subprocess
import sys
import tempfile
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
SS = 4  # 超采样倍数，用于抗锯齿


def render(size):
    n = size * SS
    top, bottom = (59, 130, 246), (29, 78, 216)
    radius = 0.22 * n
    margin = 0.04 * n
    cx, cy, ring_r, ring_w = 0.44 * n, 0.44 * n, 0.2 * n, 0.075 * n
    h0 = (cx + (ring_r + ring_w * 0.3) * math.cos(math.pi / 4), cy + (ring_r + ring_w * 0.3) * math.sin(math.pi / 4))
    h1 = (0.75 * n, 0.75 * n)
    handle_w = 0.06 * n

    def in_rounded_rect(x, y):
        lo, hi = margin, n - margin
        if x < lo or x > hi or y < lo or y > hi:
            return False
        qx = min(max(x, lo + radius), hi - radius)
        qy = min(max(y, lo + radius), hi - radius)
        return (x - qx) ** 2 + (y - qy) ** 2 <= radius ** 2

    def seg_dist(px, py):
        (ax, ay), (bx, by) = h0, h1
        dx, dy = bx - ax, by - ay
        t = max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)))
        return math.hypot(px - (ax + t * dx), py - (ay + t * dy))

    rows = []
    for y in range(size):
        row = bytearray()
        for x in range(size):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(SS):
                for sx in range(SS):
                    px, py = x * SS + sx + 0.5, y * SS + sy + 0.5
                    if not in_rounded_rect(px, py):
                        continue
                    t = py / n
                    col = [top[i] * (1 - t) + bottom[i] * t for i in range(3)]
                    d = math.hypot(px - cx, py - cy)
                    if abs(d - ring_r) <= ring_w / 2 or seg_dist(px, py) <= handle_w:
                        col = [255, 255, 255]
                    for i in range(3):
                        acc[i] += col[i]
                    acc[3] += 255
            k = SS * SS
            a = acc[3] / k
            if a > 0:
                row += bytes(int(acc[i] / (acc[3] / 255)) for i in range(3)) + bytes([int(a)])
            else:
                row += b"\0\0\0\0"
        rows.append(bytes(row))
    return rows


def render_tray(size):
    """菜单栏 / 通知区域图标：只有放大镜，黑色加透明度（macOS 按"模板图像"自动适配深浅色）。"""
    n = size * SS
    cx, cy, ring_r, ring_w = 0.42 * n, 0.42 * n, 0.27 * n, 0.11 * n
    h0 = (cx + ring_r * math.cos(math.pi / 4), cy + ring_r * math.sin(math.pi / 4))
    h1 = (0.88 * n, 0.88 * n)
    handle_w = 0.07 * n

    def seg_dist(px, py):
        (ax, ay), (bx, by) = h0, h1
        dx, dy = bx - ax, by - ay
        t = max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)))
        return math.hypot(px - (ax + t * dx), py - (ay + t * dy))

    rows = []
    for y in range(size):
        row = bytearray()
        for x in range(size):
            hits = 0
            for sy in range(SS):
                for sx in range(SS):
                    px, py = x * SS + sx + 0.5, y * SS + sy + 0.5
                    if abs(math.hypot(px - cx, py - cy) - ring_r) <= ring_w / 2 or seg_dist(px, py) <= handle_w:
                        hits += 1
            row += bytes([0, 0, 0, round(255 * hits / (SS * SS))])
        rows.append(bytes(row))
    return rows


def png_bytes(size, renderer=None):
    raw = b"".join(b"\0" + r for r in (renderer or render)(size))

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def write(name, data):
    with open(os.path.join(HERE, name), "wb") as f:
        f.write(data)


def main():
    cache = {}

    def png(size):
        if size not in cache:
            cache[size] = png_bytes(size)
        return cache[size]

    write("32x32.png", png(32))
    write("128x128.png", png(128))
    write("128x128@2x.png", png(256))
    write("icon.png", png(512))
    write("tray.png", png_bytes(36, render_tray))  # 18 pt @2x

    # ICO：内嵌 PNG（Windows Vista 起支持）。
    sizes = [16, 32, 48, 256]
    header = struct.pack("<HHH", 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    entries, blobs = b"", b""
    for s in sizes:
        data = png(s)
        entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset + len(blobs))
        blobs += data
    write("icon.ico", header + entries + blobs)

    if sys.platform == "darwin":
        with tempfile.TemporaryDirectory() as tmp:
            iconset = os.path.join(tmp, "icon.iconset")
            os.mkdir(iconset)
            for s in [16, 32, 128, 256, 512]:
                for scale in (1, 2):
                    with open(os.path.join(iconset, f"icon_{s}x{s}{'@2x' if scale == 2 else ''}.png"), "wb") as f:
                        f.write(png(s * scale))
            subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(HERE, "icon.icns")], check=True)


if __name__ == "__main__":
    main()
