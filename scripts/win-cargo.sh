#!/usr/bin/env bash
# Runs Windows cargo on a mirror of the repo on D:, because cargo can't build from a \\wsl.localhost path.
# Usage: scripts/win-cargo.sh build --release -p murmurio-engine
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
mirror=/mnt/d/murmurio-build/repo
mkdir -p "$mirror"
# Keep private data and model caches out of the mirror and protect any already there from --delete.
rsync -a --delete --exclude target --exclude .git --exclude node_modules --exclude data \
    --exclude '.env*' --exclude '*.wav' --exclude '*.flac' --exclude '*.opus' --exclude '*.ogg' \
    --exclude '*.db*' --exclude '*.sqlite*' --exclude '*.bin' --exclude '*.gguf' --exclude '*.der' \
    --exclude '*.pfx' --exclude '*.partial' --exclude __pycache__ "$repo/" "$mirror/"
cd "$mirror"
exec cmd.exe /c scripts\\win-cargo.cmd "$@"
