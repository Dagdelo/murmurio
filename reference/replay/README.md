# Bilingual replay smoke test

Run [qualify-replay.py](../../scripts/qualify-replay.py) from the repo root in WSL with Python 3.11+, FFmpeg with libopus, Windows interop and a verified Windows kit with CUDA. The script starts a fresh engine for each WAV. It never opens the microphone, plays audio through speakers or contacts a service.

Use the [Google FLEURS dev split](https://huggingface.co/datasets/google/fleurs/tree/70bb2e84b976b7e960aa89f1c648e09c59f894dd/data) ([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)). For each of `pt_br` and `en_us`, put `dev.tsv` and `audio/dev.tar.gz` side by side as `dev.tsv` and `dev.tar.gz` outside the repo. The runner checks the pinned SHA-256 of each file. It needs no other project's checkout, reports or recordings.

```sh
python3 -IB -m doctest scripts/qualify-replay.py
python3 -I scripts/qualify-replay.py "$KIT" --pt-br "$PT_DIR" --en-us "$EN_DIR"
```

For each language, the runner takes the first five unique filenames in lexical order and the first raw reference for each. It round-trips the audio through 24 kbit/s Opus to 16 kHz mono PCM16. It removes the temporary WAV after use. The JSON summary includes a SHA-256 over the five binary WAV digests in replay order. Compare that value before comparing results from different FFmpeg builds.

Each replay uses fixed language and Turbo q5_0. The runner checks CUDA readiness on every clip. It scores all final text in arrival order within each file, including duplicates. The scorer normalizes to NFC and lowercase, removes ASCII apostrophes and splits on nonletters and nonnumbers. Accents count. Pooled WER divides the sum of word edit distances by total reference words. An empty hypothesis costs the full reference length.

Timing uses the engine's VAD onset to first text and VAD end to first final. Each field reports the count of available samples and nearest-rank p50 and p95 in milliseconds. Compare counts to `finals` for missing timings. A small sample can put p95 at the maximum.

These are development clips with no independent timing annotations. This smoke test gives no held-out accuracy, reference parity, live capture or service latency claim. See the [qualification plan](../../docs/plan/qualification.md) for those gates.
