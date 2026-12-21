"""Offline Windows smoke test. Pass the built worker, pinned GGUF and public JFK WAV."""

import hashlib
import os
from pathlib import Path
from struct import pack, unpack_from
import subprocess
import sys


def frame(kind, payload=b""):
    return pack("<IB", 1 + len(payload), kind) + payload


def decode(request, pcm, final=False, slot=0, generation=1, turn=1, language=b"en"):
    identity = pack(
        "<BQQQQB3s", slot, generation, request, turn, 2**32, final, b"\x02" + language
    )
    return frame(3, identity + b"\0\0" + pcm)


def group(*terms):
    return pack("<H", len(terms)) + b"".join(pack("<H", len(s)) + s for s in terms)


def transcript(command, result):
    assert result[:38] == b"\x83" + command[5:42]
    guard, size = unpack_from("<fH", result, 38)
    assert guard == 0 and result[44 + size :] == b"\0\0"
    return result[44 : 44 + size].decode("utf-8")


def main(exe, model, wav):
    data = Path(wav).read_bytes()
    assert (
        hashlib.sha256(data).hexdigest()
        == "59dfb9a4acb36fe2a2affc14bacbee2920ff435cb13cc314a08c13f66ba7860e"
    )
    pcm = data[78:]
    header = pack("<BQB3sBB", 2, 17, 12, b"\x02en", 3, 1)
    load = frame(1, header)
    reset = frame(4, pack("<BQ", 8, 1))
    ping = frame(6)

    def run(commands, expected=0):
        result = subprocess.run(
            [exe, model],
            input=b"".join(commands),
            capture_output=True,
            timeout=40,
            env={k: os.environ[k] for k in ("SystemRoot", "TEMP", "TMP", "windir")},
        )
        assert result.returncode == expected and not result.stderr
        replies = []
        offset = 0
        while offset < len(result.stdout):
            (length,) = unpack_from("<I", result.stdout, offset)
            offset += 4
            assert 1 <= length <= 2**20 and offset + length <= len(result.stdout)
            replies.append(result.stdout[offset : offset + length])
            offset += length
        return replies

    commands = [
        load,
        decode(1, pcm[:6400]),
        decode(2, bytes(6400), slot=8, language=b"pt"),
        decode(3, pcm[:192000]),
        frame(5, pack("<Q", 3)),
        reset,
        decode(4, pcm),
        decode(5, pcm, True),
        decode(6, bytes(6400), True, slot=8, generation=2),
        decode(7, pcm, True, turn=2),
        ping,
    ]
    replies = run(commands)
    fields = (
        b"nemo-speech-asr 0.3.1",
        b"abb0523d8c9cd47737ebf0f6cbe389e5537ff0f8",
        b"CUDA0",
        b"3fc991d3badad7277c11030a7519832cddaf2057aafed6d4b25147e953a070b1",
        b"",
        hashlib.sha256(Path(exe).read_bytes()).hexdigest().encode(),
    )
    ready = pack("<BBQBI", 0x81, 2, 17, 9, 13)
    assert replies[0] == ready + b"".join(bytes([len(s)]) + s for s in fields)
    assert replies[-1] == b"\x86"
    requests = [c for c in commands if c[4] == 3]
    texts = [transcript(c, r) for c, r in zip(requests, replies[1:-1], strict=True)]
    assert not texts[0] and not texts[1] and not texts[5]
    assert texts[2] and texts[3] and texts[4] == texts[6] and texts[4]

    extension = header + b"\x01"
    empty = frame(1, extension + group() + group())
    assert run([empty, commands[1]]) == replies[:2]
    english = group(b"fellow citizens", b"country")
    portuguese = group("São Luís".encode(), b"Fortaleza")
    configured = frame(1, extension + english + portuguese)
    requests = [
        decode(1, pcm[:6400]),
        decode(2, bytes(6400), True, slot=8, language=b"pt"),
        decode(3, pcm, True),
    ]
    ready, *results = run([configured, *requests])
    assert ready == replies[0]
    first, silent, final = [
        transcript(c, r) for c, r in zip(requests, results, strict=True)
    ]
    assert not first and not silent and final

    boundary = ("🚀" * 40 + "a" * 40).encode()  # 80 scalars, 200 bytes.
    full = [boundary] * 40 + [boundary[:192]]
    assert run([frame(1, extension + group() + group(*full))]) == [replies[0]]
    for malformed in [
        b"\x02" + group() + group(),
        b"\x01" + english,
        b"\x01" + english + portuguese[:-1],
        b"\x01" + english + portuguese + b"\0",
        b"\x01" + group(*([b"x"] * 101)) + group(),
        b"\x01" + group() + group(*full, b"x"),
    ]:
        assert not run([frame(1, header + malformed)], 5)
    for term in (
        b"",
        b"abc\0",
        b"a\n",
        b"\xc2\x80",
        "a\u202eb".encode(),
        b"\xff",
        b"x" * 81,
        "界".encode() * 67,
    ):
        assert not run([frame(1, extension + group(term) + group())], 5)

    assert not run([load[:-2] + b"\x01\x01"], 5)
    assert not run([ping[:3]], 5)
    assert not run([pack("<I", 2**20 + 1)], 5)
    for invalid in [
        decode(2, bytes(6400), True),  # Changed prefix.
        decode(2, pcm[:6000], True),  # Shortened prefix.
        decode(1, pcm[:6400], True),  # Duplicate request.
        decode(
            2, bytes(2 * 16 * 16000 + 2), slot=1
        ),  # Longer than the 16 s turn limit.
        frame(4, pack("<BQ", 0, 1))
        + decode(2, pcm[:6400], True),  # Retired generation.
    ]:
        assert len(run([load, decode(1, pcm[:6400]), invalid], 5)) == 2
    print("Nemotron worker protocol checks passed")


if __name__ == "__main__":
    main(*sys.argv[1:])
