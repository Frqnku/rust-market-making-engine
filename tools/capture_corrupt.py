"""Writes deliberately damaged copies of a published capture into OUT_DIR, for
manual qualification: every copy must fail `mm-app --verify-capture`.

Python 3 standard library only.

usage: python3 tools/capture_corrupt.py CAPTURE.mmcap OUT_DIR
"""
import os
import struct
import sys

source, out = sys.argv[1], sys.argv[2]
data = open(source, "rb").read()
os.makedirs(out, exist_ok=True)

# Frame boundaries.
frames, at = [], 24
while at < len(data):
    (length,) = struct.unpack_from("<I", data, at)
    frames.append((at, length))
    at += 8 + length
header_at, header_len = frames[0]
snapshot_at, snapshot_len = frames[2]  # frame 1 is generation_started


def flip(offset, bit=0):
    damaged = bytearray(data)
    damaged[offset] ^= 1 << bit
    return bytes(damaged)


cases = {
    "flip-magic": flip(0),
    "flip-preamble-version": flip(14),
    "flip-header-json": flip(header_at + 8 + header_len // 2),
    "flip-frame-length": flip(snapshot_at),
    "flip-frame-crc": flip(snapshot_at + 4),
    "flip-snapshot-price": flip(snapshot_at + 8 + 52 + 2),
    "flip-snapshot-quantity-high-bit": flip(snapshot_at + 8 + 60 + 7, 7),
    "flip-last-byte": flip(len(data) - 1),
    "truncated-middle": data[: snapshot_at + 100],
    "truncated-last-byte": data[:-1],
    "snapshot-removed": data[:snapshot_at] + data[snapshot_at + 8 + snapshot_len:],
    "snapshot-duplicated": data[: snapshot_at + 8 + snapshot_len] + data[snapshot_at:],
    "trailing-byte": data + b"\0",
}
for name, damaged in cases.items():
    with open(os.path.join(out, f"{name}.mmcap"), "wb") as handle:
        handle.write(damaged)
print(" ".join(sorted(cases)))
