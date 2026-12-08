"""Independent decoder of capture schema version 2, written from
docs/specs/02b-binary-capture.md and not from the Rust code. It decodes a
capture, checks every CRC-32C with a bit-at-a-time implementation, and requires
every value of the JSON Lines diagnostic export of the same file to be equal.

Python 3 standard library only.

usage: python3 tools/capture_crosscheck.py CAPTURE.mmcap EXPORT.jsonl
"""
import json
import struct
import sys

REASONS = {1: "connect_failed", 2: "subscribe_failed", 3: "transport_closed",
           4: "heartbeat_timeout", 5: "stale", 6: "invalid_input",
           7: "market_overflow", 8: "shutdown"}


def crc32c(data):
    r = 0xFFFFFFFF
    for b in data:
        r ^= b
        for _ in range(8):
            r = (r >> 1) ^ 0x82F63B78 if r & 1 else r >> 1
    return r ^ 0xFFFFFFFF


def decode(path):
    data = open(path, "rb").read()
    magic, container, codec, schema, version, checksum, pcrc = struct.unpack_from("<8sHHHHII", data, 0)
    assert magic == b"MMCAP\0\r\n", magic
    assert crc32c(data[:20]) == pcrc, "preamble crc"
    assert (container, codec, schema, version, checksum) == (1, 1, 1001, 2, 1)
    at, frames = 24, []
    while at < len(data):
        length, crc = struct.unpack_from("<II", data, at)
        payload = data[at + 8: at + 8 + length]
        assert len(payload) == length, "truncated"
        assert crc32c(data[at:at + 4] + payload) == crc, f"frame crc at {at}"
        frames.append(payload)
        at += 8 + length
    header = json.loads(frames[0])
    records = []
    for p in frames[1:]:
        kind, stride, block = struct.unpack_from("<BBH", p, 0)
        b = p[4:4 + block]
        if kind == 1:
            seq, gen, obs = struct.unpack_from("<QQQ", b, 0)
            assert stride == 0 and len(p) == 4 + block
            records.append({"kind": "generation_started", "record_seq": str(seq),
                            "generation": str(gen), "observed_mono_ns": str(obs)})
        elif kind == 2:
            seq, gen, obs, src, sq, inst, nb, na = struct.unpack_from("<QQQQQIHH", b, 0)
            assert stride >= 20 and len(p) == 4 + block + (nb + na) * stride
            levels = []
            for i in range(nb + na):
                px, qty, n = struct.unpack_from("<QQI", p, 4 + block + i * stride)
                levels.append({"price_atoms": str(px), "quantity_atoms": str(qty), "order_count": n})
            records.append({"kind": "snapshot", "record_seq": str(seq), "generation": str(gen),
                            "observed_mono_ns": str(obs), "instrument_id": inst,
                            "source_time_unix_ms": str(src), "sequence": str(sq),
                            "bids": levels[:nb], "asks": levels[nb:]})
        elif kind == 3:
            seq, gen, obs, reason = struct.unpack_from("<QQQB", b, 0)
            assert stride == 0 and len(p) == 4 + block
            records.append({"kind": "generation_ended", "record_seq": str(seq),
                            "generation": str(gen), "observed_mono_ns": str(obs),
                            "reason": REASONS[reason]})
        elif kind == 4:
            (last,) = struct.unpack_from("<Q", b, 0)
            assert stride == 0 and len(p) == 4 + block
            records.append({"kind": "footer", "last_record_seq": str(last)})
        else:
            raise AssertionError(f"unknown kind {kind}")
    return header, records, len(data)


def main():
    capture, export = sys.argv[1], sys.argv[2]
    header, records, size = decode(capture)
    lines = [json.loads(line) for line in open(export, encoding="utf-8")]
    assert lines[0]["kind"] == "export", lines[0]
    assert lines[1] == header, "header differs"
    assert lines[2:] == records, "records differ"
    snapshots = [r for r in records if r["kind"] == "snapshot"]
    values = sum(6 + 3 * (len(r["bids"]) + len(r["asks"])) for r in snapshots)
    depths = sorted({len(r["bids"]) for r in snapshots} | {len(r["asks"]) for r in snapshots})
    print(f"EQUAL {capture}: {size} bytes, {len(records) - 1} records, {len(snapshots)} snapshots, "
          f"{values} snapshot values compared, depths {depths}, header and all CRCs verified")


main()
