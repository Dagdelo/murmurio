#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# WSL entry point. Keep native builds and weights outside the disposable Cargo mirror.
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
root=/mnt/d/murmurio-build/native
mkdir -p "$root"
cd "$root"
profile=${1:-v2}
case "$profile" in
	v1)     src=v1 build=oracle gpu=1 ;;
	v1-cpu) src=v1 build=oracle-cpu gpu=0 ;;
	v2)     src=src build=build gpu=1 ;;
	cpu)    src=v2 build=v2-cpu gpu=0 ;;
	*) echo "usage: scripts/whisper.sh [v1|v1-cpu|v2|cpu]" >&2; exit 2 ;;
esac
if [[ $gpu == 1 ]]; then model=large-v3-turbo; else model=small; fi
(cd ../models && grep -E "ggml-($model|silero)-" "$repo/reference/whisper/models.sha256" | sha256sum --strict -c -)
if [[ $src == v1 ]]; then
	archive=v1.tar.gz
	hash=a61fa5a1cb69e43ffb7369e6b0d6d5e92b2317102875f7e6de7c2a2bd70bd488
	if [[ ! -f $archive ]]; then
		curl -fsSL --retry 3 https://pkgs.tetatet.app.br/source/v1.5.4/tetatet-source-v1.5.4.tar.gz -o "$archive.part"
		echo "$hash  $archive.part" | sha256sum -c -
		mv "$archive.part" "$archive"
	fi
	echo "$hash  $archive" | sha256sum -c -
	mkdir -p v1
	tar -xzf "$archive" --strip-components=4 -C v1 tetatet-source-v1.5.4/fluxer_desktop/native/tetatet-stt-sidecar
	(cd v1 && sha256sum -c "$repo/reference/whisper/upstream.sha256" && test "$(find . -type f | wc -l)" -eq 20)
else
	rsync -rc --exclude build "$repo/native/whisper/" "$src/"
fi
sed 's/\r\?$/\r/' "$repo/scripts/whisper.cmd" >whisper.cmd
cmd.exe /c whisper.cmd "$src" "$build" "$gpu"
if [[ $gpu == 1 ]]; then
	(cd "$build/bin" && sha256sum -c "$repo/reference/whisper/runtime.sha256")
fi
if [[ $src != v1 ]]; then
	(cd "$build/dist" && sha256sum -c murmurio-stt.sha256)
fi
