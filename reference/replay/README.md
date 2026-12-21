# Bilingual replay smoke test

Run [qualify-replay.py](../../scripts/qualify-replay.py) from the repo root in WSL with Python 3.11+, FFmpeg with libopus, Windows interop and a verified Windows kit with CUDA. Each replay starts a fresh engine on one stream in a fixed language. It needs no microphone, speakers or running service.

Use the [Google FLEURS dev split](https://huggingface.co/datasets/google/fleurs/tree/70bb2e84b976b7e960aa89f1c648e09c59f894dd/data) ([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)). For each of `pt_br` and `en_us`, put `dev.tsv` and `audio/dev.tar.gz` side by side as `dev.tsv` and `dev.tar.gz` outside the repo. The runner checks the pinned SHA-256 of each file.

```sh
python3 -IB -m doctest scripts/qualify-replay.py
python3 -I scripts/qualify-replay.py "$KIT" --pt-br "$PT_DIR" --en-us "$EN_DIR"
```

The default command runs Whisper Turbo q5_0 on five clips per language. Use `--clips N` for 1 to 25 clips per language in either mode. The runner selects unique filenames in lexical order, takes the first raw reference for each and converts the audio through 24 kbit/s Opus to 16 kHz mono PCM16. It removes the temporary WAV after use. The JSON summary contains counts, timings and provenance. It omits audio, references, transcripts and engine diagnostics.

## Compare Nemotron with Whisper

Use a kit containing both decoders and their models. To opt in for this run, add `--compare-nemotron`.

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
