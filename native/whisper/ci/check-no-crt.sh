#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Windows only. Fails when the sidecar or one of its DLLs imports the Visual C++ runtime (vcruntime, msvcp, concrt,
# vcomp): a clean Windows 11 does not have the redistributable, and the build links the C runtime statically (plan 5.1).
# The Universal CRT (ucrtbase.dll, api-ms-win-crt-*) is part of Windows and is allowed. Needs dumpbin, so run it in the
# MSVC developer environment.
#
#   ci/check-no-crt.sh <folder with the staged files>
set -euo pipefail

folder="${1:?usage: check-no-crt.sh <folder>}"
bad=0
shopt -s nullglob
for file in "$folder"/*.exe "$folder"/*.dll; do
	# `//dependents` keeps Git Bash from turning the switch into a path.
	imports="$(dumpbin.exe //nologo //dependents "$file")"
	if grep -iE 'vcruntime|msvcp|concrt|vcomp' <<<"$imports" >/dev/null; then
		echo "::error::$(basename "$file") imports the Visual C++ runtime:"
		grep -iE 'vcruntime|msvcp|concrt|vcomp' <<<"$imports"
		bad=1
	fi
done
exit "$bad"
