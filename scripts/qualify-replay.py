#!/usr/bin/env python3
"""Single-source CUDA Turbo smoke test on five pinned FLEURS dev clips per language."""

import argparse
import csv
import hashlib
import json
import math
import re
import subprocess
import tarfile
import tempfile
import unicodedata
from pathlib import Path

# google/fleurs 70bb2e84b976b7e960aa89f1c648e09c59f894dd, dev.tsv and audio/dev.tar.gz
PINS = {
    "pt-BR": (
        "69a60f2ef2964da22ac38c3fe223a5ff5d59b9d7fb8ccfcc7003737fc7a1f69c",
        "15f2a075859c3b6448e81c867f9c2a77694b3deab6b24ebc632de09bbf401838",
    ),
    "en-US": (
        "9d57ee7e91e9d4c92edb39f6bbea668ef8dc2a3ff96eb510d5580b2ad05d17ec",
        "2658fda72f199e12676ecac9415094667a4e14e149b146e568ea00b2a2f0954c",
    ),
}


def words(text):
    """
    >>> words("AC\u0327A\u0303O! Don't_42")
    ['ação', 'dont', '42']
    """
    return re.findall(
        r"[^\W_]+", unicodedata.normalize("NFC", text).lower().replace("'", "")
    )


def errors(reference, hypothesis):
    """
    >>> errors(words("a b c"), words("a d c e"))
    2
    >>> errors(words("a b"), [])
    2
    >>> errors([], words("a"))
    1
    """
    row = list(range(len(hypothesis) + 1))
    for i, expected in enumerate(reference, 1):
        previous, row = row, [i]
        for j, actual in enumerate(hypothesis, 1):
            row.append(
                min(
                    row[-1] + 1, previous[j] + 1, previous[j - 1] + (expected != actual)
                )
            )
    return row[-1]


def timing(finals, field):
    """
    >>> timing([{"ms": None}, {"ms": 410}, {"ms": 220}], "ms")
    {'n': 2, 'p50': 220, 'p95': 410}
    >>> timing([], "ms")
    {'n': 0, 'p50': None, 'p95': None}
    """
    samples = sorted(f[field] for f in finals if f[field] is not None)
    n = len(samples)
    return dict(
        n=n,
        p50=samples[(n - 1) // 2] if n else None,
        p95=samples[math.ceil(0.95 * n) - 1] if n else None,
    )


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def clips(folder, language):
    table, audio = folder / "dev.tsv", folder / "dev.tar.gz"
    if (sha256(table), sha256(audio)) != PINS[language]:
        raise SystemExit(f"{language} FLEURS dev checksum mismatch")
    refs = {}
    with table.open(encoding="utf-8", newline="") as file:
        for row in csv.reader(file, delimiter="\t", quoting=csv.QUOTE_NONE):
            refs.setdefault(row[1], row[2])

    ffmpeg = ["ffmpeg", "-loglevel", "error", "-y", "-i", "pipe:0"]
    with tarfile.open(audio) as archive, tempfile.TemporaryDirectory() as temp:
        wav = Path(temp) / "replay.wav"
        for name in sorted(refs)[:5]:
            source = archive.extractfile("dev/" + name).read()
            opus = subprocess.check_output(
                [*ffmpeg, "-c:a", "libopus", "-b:a", "24k", "-f", "ogg", "pipe:1"],
                input=source,
            )
            subprocess.run(
                [*ffmpeg, "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", wav],
                input=opus,
                check=True,
            )
            yield wav, words(refs[name])


def windows(path):
    return subprocess.check_output(["wslpath", "-w", path.resolve()], text=True).strip()


def measure(kit, folder, language):
    command = [kit / "murmurio-engine.exe", "replay", windows(kit)]
    flags = ["--pt"] if language == "pt-BR" else []
    finals = []
    inputs = hashlib.sha256()
    count = total = wrong = missed = discarded = 0
    for wav, reference in clips(folder, language):
        inputs.update(bytes.fromhex(sha256(wav)))
        raw = subprocess.check_output([*command, windows(wav), *flags], timeout=120)
        ready, *events = map(json.loads, raw.splitlines())
        if ready["type"] != "ready" or ready["backend"] != "cuda":
            raise SystemExit("Expected CUDA ready")
        if any(
            e["type"] not in {"stream", "preview", "final", "timing", "discard"}
            for e in events
        ):
            raise SystemExit("Unexpected replay event")
        accepted = [e for e in events if e["type"] == "final"]
        hypothesis = words(" ".join(e["text"] for e in accepted))
        finals.extend(accepted)
        count += 1
        total += len(reference)
        wrong += errors(reference, hypothesis)
        missed += not hypothesis
        discarded += sum(e["type"] == "discard" for e in events)
    return dict(
        backend=ready["backend"],
        clips=count,
        wav_set_sha256=inputs.hexdigest(),
        reference_words=total,
        errors=wrong,
        wer_percent=round(100 * wrong / total, 2),
        empty_clips=missed,
        discards=discarded,
        finals=len(finals),
        vad_first_text_ms=timing(finals, "first_text_ms"),
        vad_first_final_ms=timing(finals, "first_final_ms"),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kit", type=Path)
    parser.add_argument("--pt-br", required=True, type=Path)
    parser.add_argument("--en-us", required=True, type=Path)
    args = parser.parse_args()
    report = {
        "profile": "fleurs-dev-opus24-turbo-q5_0-smoke",
        "runner_sha256": sha256(Path(__file__)),
        "kit_manifest_sha256": sha256(args.kit / "manifest.sha256"),
        "ffmpeg_version": subprocess.check_output(
            ["ffmpeg", "-version"], text=True
        ).split()[2],
        "pt-BR": measure(args.kit, args.pt_br, "pt-BR"),
        "en-US": measure(args.kit, args.en_us, "en-US"),
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
