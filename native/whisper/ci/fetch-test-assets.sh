#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Downloads the two small models the sidecar tests need into <folder> and checks their SHA-256: the multilingual
# whisper `tiny` model and the ggml Silero VAD model. They are test fixtures only; the product never fetches from here
# (models come from models.tetatet.app.br with a signed manifest, PR 4). The hashes are of the files as first
# downloaded on 2026-11-05.
#
#   ci/fetch-test-assets.sh <folder>
set -euo pipefail

dest="${1:?usage: fetch-test-assets.sh <folder>}"
mkdir -p "$dest"

fetch() {
	local url="$1" sha="$2" file="$3"
	if [[ -f "$dest/$file" ]] && echo "$sha  $dest/$file" | sha256sum -c - >/dev/null 2>&1; then
		echo "have $file"
		return 0
	fi
	curl --fail --silent --show-error --location --retry 3 --output "$dest/$file" "$url"
	echo "$sha  $dest/$file" | sha256sum -c -
}

fetch "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin" \
	be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21 ggml-tiny.bin
fetch "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v6.2.0.bin" \
	2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987 ggml-silero-v6.2.0.bin
