#!/usr/bin/env bash
# Runs Windows cargo on a mirror of the repo on D:, because cargo can't build from a \\wsl.localhost path.
# Usage: scripts/win-cargo.sh build --release -p murmurio-engine
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
mirror=/mnt/d/murmurio-build/repo
mkdir -p "$mirror"
# Excluded files are also safe from --delete, so recordings made in the mirror survive.
rsync -a --delete --exclude target --exclude .git --exclude '*.wav' "$repo/" "$mirror/"
cd "$mirror"
exec cmd.exe /c scripts\\win-cargo.cmd "$@"
