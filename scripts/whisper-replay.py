#!/usr/bin/env python3
"""WSL differential replay against the published v1 and the staged v2 executables."""

import argparse
import hashlib
import signal
import struct
import subprocess
import wave
from time import monotonic
from pathlib import Path

ROOT = Path("/mnt/d/murmurio-build")
VAD = ROOT / "models/ggml-silero-v6.2.0.bin"


def windows(path):
    return subprocess.check_output(["wslpath", "-w", path], text=True).strip()


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest().encode()


def exchange(proc, kind, payload, reply):
    signal.alarm(90)
    proc.stdin.write(struct.pack("<IB", len(payload) + 1, kind) + payload)
    proc.stdin.flush()
    length, actual = struct.unpack("<IB", proc.stdout.read(5))
    assert 1 <= length <= 1 << 20
    result = proc.stdout.read(length - 1)
    assert actual == reply and len(result) == length - 1, (
        actual,
        result[:32] if actual == 0x85 else length,
    )
    signal.alarm(0)
    return result


def replay(exe, version, backend, model, pcm):
    started = monotonic()
    with subprocess.Popen(
        [exe, windows(model), windows(VAD)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as proc:
        try:
            v2 = version == 2
            device = 1 if backend == "cpu" else 3 if backend == "cuda" and v2 else 2
            load = (
                (struct.pack("<BQ", 2, 42) if v2 else b"")
                + bytes([12, 2])
                + b"en"
                + bytes([device, 1])
            )
            ready = exchange(proc, 1, load, 0x81)
            load_ms = (monotonic() - started) * 1000
            assert ready[0] == version
            flags = struct.unpack_from("<I", ready, 10 if v2 else 1)[0]
            assert flags == {"cpu": 1, "cuda": 13, "vulkan": 21}[backend], flags
            if v2:
                assert ready[1:10] == struct.pack("<QB", 42, 9)
            else:
                # Both processes start the measured decode after the v2 silent warm-up.
                warm = struct.pack("<BIBH", 0, 42, 0, 0)
                exchange(proc, 3, warm + bytes(32000), 0x83)
            start = 1 << 34 if v2 else 0
            stream = struct.pack("<BQ", 8, 1) if v2 else b"\0"
            if v2:
                assert (
                    exchange(proc, 7, stream + struct.pack("<Q", start), 0x87) == stream
                )
            spans = []
            for seq, at in enumerate(range(0, len(pcm), 3200)):
                header = stream + struct.pack("<Q" if v2 else "<I", seq)
                extra = struct.pack("<QB", start + at // 2, 0) if v2 else b""
                result = exchange(proc, 2, header + extra + pcm[at : at + 3200], 0x82)
                if v2:
                    header += struct.pack(
                        "<Q", start + min(at + 3200, len(pcm)) // 1024 * 512
                    )
                assert result.startswith(header)
                (count,) = struct.unpack_from("<H", result, len(header))
                chunk = list(
                    struct.iter_unpack(
                        "<QQ" if v2 else "<II", result[len(header) + 2 :]
                    )
                )
                assert count == len(chunk)
                spans.extend((a - start, b - start) for a, b in chunk)
            if v2:
                header = stream + struct.pack("<Q", seq + 1)
                end = struct.pack("<Q", start + len(pcm) // 2)
                assert exchange(proc, 2, header + end + b"\1", 0x82).startswith(
                    header + end
                )
            identity = (
                stream + struct.pack("<QQQB", 1, 7, start, 1) + b"\2en"
                if v2
                else struct.pack("<I", 1)
            )
            payload = identity if v2 else stream + identity + b"\1"
            started = monotonic()
            result = exchange(proc, 3, payload + b"\0\0" + pcm, 0x83)
            print(
                f"v{version} {backend} load {load_ms:.0f} ms, JFK decode {(monotonic() - started) * 1000:.0f} ms"
            )
            assert result.startswith(identity) and b"country" in result and spans
            if v2:
                assert ready.endswith(
                    b"".join(b"@" + digest(path) for path in [model, VAD, exe])
                )
                assert exchange(proc, 4, stream, 0x88) == stream
                err = exchange(proc, 7, stream + struct.pack("<Q", start), 0x85)
                assert b"stale_stream" in err
            return spans, result[len(identity) :]
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise
            assert proc.returncode == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("oracle", type=Path)
    parser.add_argument("worker", type=Path)
    parser.add_argument("backend", choices=["cpu", "cuda", "vulkan"])
    parser.add_argument(
        "--exact",
        action="store_true",
        help="include the legacy no-speech score in the byte comparison",
    )
    args = parser.parse_args()
    model = "small-q5_1" if args.backend == "cpu" else "large-v3-turbo-q5_0"
    assets = ROOT / "models" / f"ggml-{model}.bin"
    jfk = args.worker.parent.parent / "_deps/whisper-src/samples/jfk.wav"
    with wave.open(str(jfk), "rb") as file:
        assert (file.getnchannels(), file.getsampwidth(), file.getframerate()) == (
            1,
            2,
            16000,
        )
        pcm = file.readframes(file.getnframes())
    baseline = replay(args.oracle, 1, args.backend, assets, pcm)
    candidate = replay(args.worker, 2, args.backend, assets, pcm)
    assert baseline[0] == candidate[0], "VAD spans differ"
    for version, (_, result) in enumerate([baseline, candidate], 1):
        (score,) = struct.unpack_from("<f", result)
        assert 0 <= score <= 1
        print(f"v{version} no-speech {score:.8g}")
    offset = 0 if args.exact else 4
    assert baseline[1][offset:] == candidate[1][offset:], "result bytes differ"
    print(
        f"{args.backend} JFK matched {len(baseline[0])} VAD spans and {len(baseline[1]) - offset} result bytes"
    )


if __name__ == "__main__":
    main()
