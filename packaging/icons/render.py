#!/usr/bin/env python3
"""Renders the PNGs and kvm.ico (into kvm-common/assets) from the SVGs. Needs resvg
(cargo install resvg). Run from this directory after changing an SVG."""
import os
import struct
import subprocess

def png(svg, size, out, keep=True):
    subprocess.run(["resvg", "-w", str(size), svg, out], check=True)
    data = open(out, "rb").read()
    if not keep:
        os.remove(out)
    return data

# Committed PNGs the programs embed: the window icon and the tray icon.
png("kvm.svg", 256, "../../kvm-common/assets/kvm-256.png")
png("kvm-small.svg", 32, "../../kvm-common/assets/kvm-32.png")

# kvm.ico: the simplified drawing up to 32 px, the full one above. Each
# entry is a PNG, which Windows reads since Vista.
entries = []
for size in [16, 24, 32, 48, 64, 128, 256]:
    svg = "kvm-small.svg" if size <= 32 else "kvm.svg"
    entries.append((size, png(svg, size, f".ico-{size}.png", keep=False)))
header = struct.pack("<HHH", 0, 1, len(entries))
offset, data = 6 + 16 * len(entries), b""
for size, image in entries:
    header += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(image), offset + len(data))
    data += image
open("../../kvm-common/assets/kvm.ico", "wb").write(header + data)
