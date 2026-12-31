#!/usr/bin/env bash
set -euo pipefail
case "$#:$*" in
    0:|1:--headless|1:--offscreen) ;;
    *) printf 'Usage: %s [--headless|--offscreen]\n' "$0" >&2; exit 2 ;;
esac
cd "$(dirname "$0")/../.."
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
sources=()
for source in src/macos/*.swift; do
    [[ $source == src/macos/main.swift ]] || sources+=("$source")
done
/usr/bin/swiftc -O -warnings-as-errors -target arm64-apple-macos13.0 \
    "${sources[@]}" tests/macos/*.swift -o "$scratch/cito-core-tests"
# Time both Layer 1 foundations and StoreTests, including startup and corpus loading.
core_status=0
if [[ ${1:-} == --offscreen ]]; then
    LC_ALL=C /usr/bin/time -p "$scratch/cito-core-tests" tests/macos/MarkdownCorpus.json --headless || core_status=$?
else
    LC_ALL=C /usr/bin/time -p "$scratch/cito-core-tests" tests/macos/MarkdownCorpus.json "$@"
fi
if [[ ${1:-} == --headless ]]; then
    exit 0
fi
# Pixel comparisons mount native windows in an isolated process. Their WindowServer
# startup and drawing time are not charged to the existing Layer 1 compute gate.
LC_ALL=C /usr/bin/time -p "$scratch/cito-core-tests" --rendered-settings
if [[ ${1:-} == --offscreen ]]; then
    exit "$core_status"
fi
# Drive the real application event loop before any hidden rendering hosts exist.
LC_ALL=C /usr/bin/time -p "$scratch/cito-core-tests" --window-server
