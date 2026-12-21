# Bilingual replay smoke test

Run [qualify-replay.py](../../scripts/qualify-replay.py) from the repo root in WSL with Python 3.11+, FFmpeg with libopus, Windows interop and a verified Windows kit with CUDA. Each replay starts a fresh engine on one stream in a fixed language. It needs no microphone, speakers or running service.

Use the [Google FLEURS dev split](https://huggingface.co/datasets/google/fleurs/tree/70bb2e84b976b7e960aa89f1c648e09c59f894dd/data) ([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)). For each of `pt_br` and `en_us`, put `dev.tsv` and `audio/dev.tar.gz` side by side as `dev.tsv` and `dev.tar.gz` outside the repo. The runner checks the pinned SHA-256 of each file.

```sh
python3 -IB -m doctest scripts/qualify-replay.py
python3 -I scripts/qualify-replay.py "$KIT" --pt-br "$PT_DIR" --en-us "$EN_DIR"
```

The default command runs Whisper Turbo q5_0 on five clips per language. Use `--clips N` for 1 to 25 clips per language in either mode. The runner selects unique filenames in lexical order, takes the first raw reference for each and converts the audio through 24 kbit/s Opus to 16 kHz mono PCM16. It removes the temporary WAV after use. The JSON summary contains counts, timings and provenance. It omits audio, references, transcripts and engine diagnostics.

## Compare Nemotron with Whisper

Create a separate replay directory after verifying the base development kit. Use the current `murmurio-engine.exe` from the Windows build, a copy of the base `manifest.sha256` for provenance, and the verified `native` and `models` directories. Build the [optional runtime](../nemotron/README.md#local-streaming-kit) with `-StageFor` pointing at this replay directory. Leave the base kit intact. A replay directory with extra models is unsuitable for installation.

The paired runner records the actual engine hash and the Whisper, NeMo and standalone VAD inventory hashes before replay. It rejects changes to these files during the run. Labels and transcript contents stay out of the score report.

```sh
python3 -I scripts/qualify-replay.py "$KIT" --pt-br "$PT_DIR" --en-us "$EN_DIR" --compare-nemotron
```

Both runs use the same engine executable, kit, language and temporary WAV. Whisper goes first on the first clip of each language, then the order alternates. The runner checks CUDA and the expected adapter on every replay. It checks the WAV digest after each run.

Each language reports the number of paired WAVs in `clips`, their shared `reference_words` count and `wav_set_sha256`, the hash of the binary WAV digests in replay order. Check that hash before comparing different FFmpeg builds. Each decoder has a separate score under `whisper` or `nemotron`.

- `common_final_turns` counts turns where both decoders emitted at least one normalized word. The runner matches slot, generation and utterance within a WAV. `boundary_mismatches` counts matched turns where the first usable finals disagree on VAD start or end in milliseconds.
- `missed_turns` counts turns where only the other decoder emitted a normalized word. Both decoders can miss the same speech. Check `empty_clips`, `discards` and WER too.
- `duplicate_finals` counts extra finals with the same turn key. `gaps` counts gap events. The default Whisper smoke test still stops at a gap.

## Read the scores

The runner scores all finals in arrival order within each file, including duplicates. It normalizes text to NFC and lowercase, removes ASCII apostrophes and splits on nonletters and nonnumbers. Accents count. Pooled WER divides the sum of word edit distances by total reference words. An empty hypothesis costs the full reference length.

Timing uses the engine's VAD onset to first text and VAD end to first final across all finals. Each field reports the available sample count and nearest-rank p50 and p95 in milliseconds. Compare counts to `finals` for missing timings. A small sample can put p95 at the maximum.

FLEURS dev clips have no independent timing annotations. Different boundaries or missing turns can change which timings enter each score. See the [qualification plan](../../docs/plan/qualification.md) for held-out accuracy, annotated latency and live capture tests.

## Calibrate the glossary

Run [qualify-glossary.py](../../scripts/qualify-glossary.py) with the same kit and pinned inputs. It runs each WAV through both decoders with the glossary off, then on. The enabled runs send the same bilingual list over stdin. No settings persist.

```sh
python3 -IB -m doctest scripts/qualify-glossary.py
python3 -I scripts/qualify-glossary.py "$KIT" --pt-br "$PT_DIR" --en-us "$EN_DIR"
```

Counting from 1 in filename order, pt-BR clip 3 contains "Lakkha Singh" once and en-US clip 2 contains "Javanese" three times. Clip 1 in each language is the unrelated control. Each score pools both clips for WER (`errors` divided by `reference_words`), including duplicate finals.

The runner counts exact, contiguous normalized phrases per clip. `target_errors` counts missing mentions against `target_references`. `false_mentions` counts extra mentions, including the subset in `control_false_mentions`. Counts alone can't detect a misplaced mention within a clip. This tiny development calibration falls short of the [qualification plan](../../docs/plan/qualification.md), which requires at least 100 held-out occurrences per language and matched controls.

## Workstation results

On 21 December 2026 I ran [50 paired FLEURS dev clips](results/2026-12-21-streaming.json) on Windows 11 with an RTX 4090. Both engines used the same language, Opus round trip, Silero model and silence rule. Whisper used Large v3 Turbo q5_0. Nemotron used 3.5 Streaming 0.6B Q8 at right context 1. Glossary hints were off.

| Language | Decoder | Word errors | First text p50 / p95 | Final delay p50 / p95 |
|---|---|---:|---:|---:|
| Portuguese (Brazil) | Whisper | 31 / 565 (5.49%) | 452 / 528 ms | 473 / 562 ms |
| Portuguese (Brazil) | Nemotron | 63 / 565 (11.15%) | 879 / 1,167 ms | 445 / 549 ms |
| English (US) | Whisper | 26 / 500 (5.20%) | 446 / 485 ms | 492 / 594 ms |
| English (US) | Nemotron | 45 / 500 (9.00%) | 701 / 1,057 ms | 414 / 490 ms |

All 89 shared final turns had matching VAD boundaries. Whisper returned one additional Portuguese turn. Neither engine reported a gap or duplicate final. Whisper produced earlier first text and fewer errors, so it remains the default. Nemotron finished turns faster in this sample. The workstation also ran development tasks during the comparison. These timings exclude browser rendering and use a single pass per clip.

An earlier five-clip run stopped during one Portuguese replay. All five passed individually. I added bounded retries for delayed Windows GPU counters and reran both languages successfully. The initial failure's cause remains unconfirmed.

I then ran [16 glossary replays](results/2026-12-21-glossary.json) with one positive and one unrelated clip per language. Without hints both engines missed all four exact mentions. With hints Nemotron recovered one English mention. Whisper still missed all four. Neither injected a glossary term into the control clips. Keep this feature opt-in and check important spellings.
