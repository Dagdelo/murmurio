#!/usr/bin/env python3
"""Calibrate glossary off/on with one positive and one control per FLEURS locale."""

import argparse
import hashlib
import json
import runpy
import subprocess
from collections import Counter
from pathlib import Path

REPLAY = Path(__file__).with_name("qualify-replay.py")
replay = runpy.run_path(str(REPLAY))
words, sha256 = replay["words"], replay["sha256"]
GLOSSARY = {"enabled": True, "en": ["Javanese"], "pt": ["Lakkha Singh"]}
# One-based positive clip and expected mentions. Clip 1 is the control.
CASES = {"pt-BR": (3, 1), "en-US": (2, 3)}


def mentions(tokens, term):
    """
    >>> mentions(words("A B, a b! A X B"), ["a", "b"])
    2
    >>> mentions(words("Java Javanese"), ["java"])
    1
    """
    return sum(tokens[i : i + len(term)] == term for i in range(len(tokens)))


def score(events, reference, term):
    """
    >>> final = dict(type="final", key=dict(slot=0, generation=1, utterance=1),
    ...              text="a b", start_ms=0, end_ms=1, first_text_ms=None, first_final_ms=None)
    >>> result = score([final, final, dict(type="gap")], ["c"], ["a", "b"])
    >>> result["errors"], result["false_mentions"], result["duplicate_finals"], result["gaps"]
    (4, 2, 1, 1)
    >>> result = score([], ["a", "b"], ["a", "b"])
    >>> result["errors"], result["target_errors"], result["empty_clips"]
    (2, 1, 1)
    """
    counts = replay["Score"]()
    counts.add(events, reference)
    hypothesis = words(" ".join(e["text"] for e in events if e["type"] == "final"))
    expected, found = mentions(reference, term), mentions(hypothesis, term)
    return dict(
        clips=1,
        reference_words=len(reference),
        errors=counts.wrong,
        target_references=expected,
        target_errors=max(0, expected - found),
        false_mentions=max(0, found - expected),
        control_false_mentions=found if not expected else 0,
        finals=len(counts.timings),
        duplicate_finals=counts.duplicates,
        gaps=counts.gaps,
        discards=counts.discards,
        empty_clips=counts.empty,
    )


def decode(command, decoder, mode):
    args = list(command)
    if decoder == "nemotron":
        args.append("--nemotron")
    if mode == "on":
        args.append("--glossary-stdin")
    raw = subprocess.check_output(
        args,
        input=json.dumps(GLOSSARY).encode() if mode == "on" else b"",
        stderr=subprocess.DEVNULL,
        timeout=120,
    )
    ready, *events = map(json.loads, raw.splitlines())
    if ready["type"] != "ready" or ready["backend"] != "cuda":
        raise SystemExit("Expected CUDA ready")
    if ("nemo" in ready["adapter"].lower()) != (decoder == "nemotron"):
        raise SystemExit("Unexpected replay adapter")
    if any(
        e["type"] not in {"stream", "preview", "final", "timing", "discard", "gap"}
        for e in events
    ):
        raise SystemExit("Unexpected replay event")
    return events


def measure(kit, folder, language):
    positive, expected = CASES[language]
    term = words(GLOSSARY[language[:2]][0])
    command = [kit / "murmurio-engine.exe", "replay", replay["windows"](kit)]
    inputs = hashlib.sha256()
    scores = {
        name: dict(off=Counter(), on=Counter()) for name in ("whisper", "nemotron")
    }
    for index, (wav, reference) in enumerate(
        replay["clips"](folder, language, positive), 1
    ):
        if index not in (1, positive):
            continue
        if mentions(reference, term) != (expected if index == positive else 0):
            raise SystemExit(f"{language} clip {index} target count changed")
        digest = sha256(wav)
        inputs.update(bytes.fromhex(digest))
        clip = [*command, replay["windows"](wav)]
        if language == "pt-BR":
            clip.append("--pt")
        for decoder, modes in scores.items():
            for mode, totals in modes.items():
                try:
                    events = decode(clip, decoder, mode)
                except subprocess.SubprocessError as error:
                    raise SystemExit(
                        f"{language} clip {index} {decoder} glossary {mode} failed ({type(error).__name__})"
                    ) from None
                if sha256(wav) != digest:
                    raise SystemExit("Replay WAV changed")
                totals.update(score(events, reference, term))
    for modes in scores.values():
        for totals in modes.values():
            totals["wer_percent"] = 100 * totals["errors"] / totals["reference_words"]
    return dict(wav_set_sha256=inputs.hexdigest(), **scores)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kit", type=Path)
    parser.add_argument("--pt-br", required=True, type=Path)
    parser.add_argument("--en-us", required=True, type=Path)
    args = parser.parse_args()
    runtime = replay["fingerprints"](args.kit)
    report = {
        "profile": "fleurs-dev-opus24-glossary-calibration",
        "runner_sha256": sha256(Path(__file__)),
        "replay_sha256": sha256(REPLAY),
        **runtime,
        "pt-BR": measure(args.kit, args.pt_br, "pt-BR"),
        "en-US": measure(args.kit, args.en_us, "en-US"),
    }
    if runtime != replay["fingerprints"](args.kit):
        raise SystemExit("Runtime changed during replay")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
