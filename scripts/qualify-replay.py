#!/usr/bin/env python3
"""Replay pinned FLEURS dev clips on CUDA with Turbo and optionally Nemotron."""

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


def clips(folder, language, limit):
    table, audio = folder / "dev.tsv", folder / "dev.tar.gz"
    if (sha256(table), sha256(audio)) != PINS[language]:
        raise SystemExit(f"{language} FLEURS dev checksum mismatch")
    refs = {}
    with table.open(encoding="utf-8", newline="") as file:
        for row in csv.reader(file, delimiter="\t", quoting=csv.QUOTE_NONE):
            refs.setdefault(row[1], row[2])

    selected = {"dev/" + name: refs[name] for name in sorted(refs)[:limit]}
    # Read the compressed archive once, then replay in filename order.
    with tarfile.open(audio, "r|gz") as archive:
        sources = {}
        for member in archive:
            if member.name in selected:
                sources[member.name] = archive.extractfile(member).read()
                if len(sources) == limit:
                    break
    if len(sources) != limit:
        raise SystemExit(f"{language} missing FLEURS dev clips")

    ffmpeg = ["ffmpeg", "-loglevel", "error", "-y", "-i", "pipe:0"]
    with tempfile.TemporaryDirectory() as temp:
        wav = Path(temp) / "replay.wav"
        for name, reference in selected.items():
            opus = subprocess.check_output(
                [*ffmpeg, "-c:a", "libopus", "-b:a", "24k", "-f", "ogg", "pipe:1"],
                input=sources.pop(name),
            )
            subprocess.run(
                [*ffmpeg, "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", wav],
                input=opus,
                check=True,
            )
            yield wav, words(reference)


def windows(path):
    return subprocess.check_output(["wslpath", "-w", path.resolve()], text=True).strip()


def replay(command, nemotron):
    raw = subprocess.check_output(
        [*command, "--nemotron"] if nemotron else command,
        stderr=subprocess.DEVNULL,
        timeout=120,
    )
    ready, *events = map(json.loads, raw.splitlines())
    if ready["type"] != "ready" or ready["backend"] != "cuda":
        raise SystemExit("Expected CUDA ready")
    if ("nemo" in ready["adapter"].lower()) != nemotron:
        raise SystemExit("Unexpected replay adapter")
    if any(
        e["type"] not in {"stream", "preview", "final", "timing", "discard", "gap"}
        for e in events
    ):
        raise SystemExit("Unexpected replay event")
    return events


class Score:
    def __init__(self):
        self.timings = []
        self.wrong = self.empty = self.discards = self.gaps = 0
        self.missed = self.duplicates = 0

    def add(self, events, reference):
        """
        >>> score = Score()
        >>> event = dict(type="final", key=dict(slot=0, generation=1, utterance=1),
        ...              start_ms=0, end_ms=50, text="a", first_text_ms=20, first_final_ms=None)
        >>> score.add([event, event, dict(type="gap")], ["a"])
        {(0, 1, 1): (0, 50)}
        >>> score.add([dict(type="discard")], ["a", "b"])
        {}
        >>> score.wrong, score.empty, score.discards, score.gaps, score.duplicates
        (3, 1, 1, 1, 1)
        """
        hypothesis = []
        seen = set()
        spans = {}
        for event in events:
            kind = event["type"]
            self.gaps += kind == "gap"
            self.discards += kind == "discard"
            if kind != "final":
                continue
            key = event["key"]
            turn = (key["slot"], key["generation"], key["utterance"])
            self.duplicates += turn in seen
            seen.add(turn)
            tokens = words(event["text"])
            hypothesis.extend(tokens)
            if tokens:
                spans.setdefault(turn, (event["start_ms"], event["end_ms"]))
            self.timings.append(
                {field: event[field] for field in ("first_text_ms", "first_final_ms")}
            )
        self.wrong += errors(reference, hypothesis)
        self.empty += not hypothesis
        return spans

    def report(self, total, compare):
        result = dict(
            backend="cuda",
            errors=self.wrong,
            wer_percent=round(100 * self.wrong / total, 2),
            empty_clips=self.empty,
            discards=self.discards,
            finals=len(self.timings),
            vad_first_text_ms=timing(self.timings, "first_text_ms"),
            vad_first_final_ms=timing(self.timings, "first_final_ms"),
        )
        if compare:
            result.update(
                gaps=self.gaps,
                missed_turns=self.missed,
                duplicate_finals=self.duplicates,
            )
        return result


def compare_turns(whisper, nemotron):
    """
    >>> compare_turns({1: (2, 4), 2: (7, 8)}, {1: (2, 5), 3: (9, 10)})
    (1, 1, 1, 1)
    >>> compare_turns({}, {1: (2, 4)})
    (0, 0, 1, 0)
    """
    common = whisper.keys() & nemotron.keys()
    mismatches = sum(whisper[key] != nemotron[key] for key in common)
    return (
        len(common),
        mismatches,
        len(nemotron) - len(common),
        len(whisper) - len(common),
    )


def measure(kit, folder, language, limit, compare):
    command = [kit / "murmurio-engine.exe", "replay", windows(kit)]
    flags = ["--pt"] if language == "pt-BR" else []
    inputs = hashlib.sha256()
    scores = {"whisper": Score()}
    if compare:
        scores["nemotron"] = Score()
    total = common = mismatches = 0
    for index, (wav, reference) in enumerate(clips(folder, language, limit)):
        digest = sha256(wav)
        inputs.update(bytes.fromhex(digest))
        total += len(reference)
        clip = [*command, windows(wav), *flags]
        spans = {}
        for name in reversed(scores) if index % 2 else scores:
            try:
                events = replay(clip, name == "nemotron")
            except subprocess.SubprocessError as error:
                raise SystemExit(
                    f"{language} clip {index + 1}: {name} replay failed ({type(error).__name__})"
                ) from None
            if sha256(wav) != digest:
                raise SystemExit("Replay WAV changed")
            spans[name] = scores[name].add(events, reference)
        if compare:
            paired, changed, missed_whisper, missed_nemotron = compare_turns(**spans)
            common += paired
            mismatches += changed
            scores["whisper"].missed += missed_whisper
            scores["nemotron"].missed += missed_nemotron
        elif scores["whisper"].gaps:
            raise SystemExit("Unexpected replay gap")
    report = dict(clips=limit, wav_set_sha256=inputs.hexdigest(), reference_words=total)
    if compare:
        report.update(common_final_turns=common, boundary_mismatches=mismatches)
        for name, score in scores.items():
            report[name] = score.report(total, compare)
    else:
        report.update(scores["whisper"].report(total, compare))
    return report


def fingerprints(kit):
    return {
        "engine_sha256": sha256(kit / "murmurio-engine.exe"),
        **{
            folder.replace("/", "_") + "_manifest_sha256": sha256(
                kit / folder / "murmurio-stt.sha256"
            )
            for folder in ("native", "nemotron/asr", "nemotron/vad")
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kit", type=Path)
    parser.add_argument("--pt-br", required=True, type=Path)
    parser.add_argument("--en-us", required=True, type=Path)
    parser.add_argument(
        "--compare-nemotron",
        action="store_true",
        help="pair each Whisper replay with Nemotron",
    )
    parser.add_argument(
        "--clips",
        type=int,
        default=5,
        metavar="N",
        help="clips per language (1-25, default 5)",
    )
    args = parser.parse_args()
    if not 1 <= args.clips <= 25:
        parser.error("--clips must be between 1 and 25")
    compare = args.compare_nemotron
    runtime = fingerprints(args.kit) if compare else {}
    report = {
        "profile": "fleurs-dev-opus24-turbo-q5_0-vs-nemotron"
        if compare
        else "fleurs-dev-opus24-turbo-q5_0-smoke",
        "runner_sha256": sha256(Path(__file__)),
        "kit_manifest_sha256": sha256(args.kit / "manifest.sha256"),
        "ffmpeg_version": subprocess.check_output(
            ["ffmpeg", "-version"], text=True
        ).split()[2],
        "pt-BR": measure(args.kit, args.pt_br, "pt-BR", args.clips, compare),
        "en-US": measure(args.kit, args.en_us, "en-US", args.clips, compare),
    }
    if compare and runtime != fingerprints(args.kit):
        raise SystemExit("Runtime changed during replay")
    report.update(runtime)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
