#!/usr/bin/env bash
set -euo pipefail
case "$#:$*" in
    0:|1:--headless|1:--offscreen) ;;
    *) printf 'Usage: %s [--headless|--offscreen]\n' "$0" >&2; exit 2 ;;
esac
cd "$(dirname "$0")/../.."
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
executable="$scratch/cito-core-tests"
mkdir -p "$scratch/home/Library/Preferences"

run_tests() {
    HOME="$scratch/home" CFFIXED_USER_HOME="$scratch/home" LC_ALL=C \
        /usr/bin/time -p "$executable" "$@"
}
sources=()
for source in src/macos/*.swift; do
    [[ $source == src/macos/main.swift ]] || sources+=("$source")
done
/usr/bin/swiftc -O -warnings-as-errors -target arm64-apple-macos13.0 \
    "${sources[@]}" tests/macos/*.swift -o "$executable"
# Time both Layer 1 foundations and StoreTests, including startup and corpus loading.
core_status=0
if [[ ${1:-} == --offscreen ]]; then
    run_tests tests/macos/MarkdownCorpus.json --headless || core_status=$?
else
    run_tests tests/macos/MarkdownCorpus.json "$@"
fi
if [[ ${1:-} == --headless ]]; then
    exit 0
fi
# Pixel comparisons mount native windows in an isolated process. Their WindowServer
# startup and drawing time are not charged to the existing Layer 1 compute gate.
run_tests --rendered-settings
if [[ ${1:-} == --offscreen ]]; then
    exit "$core_status"
fi
# Only this process exercises regular application activation. Give LaunchServices
# an agent bundle to return to when the last test window closes.
bundle="$scratch/cito-core-tests.app/Contents"
mkdir -p "$bundle/MacOS"
/usr/bin/plutil -create xml1 "$bundle/Info.plist"
/usr/bin/plutil -insert CFBundleIdentifier -string org.cito.test.core "$bundle/Info.plist"
/usr/bin/plutil -insert CFBundleExecutable -string cito-core-tests "$bundle/Info.plist"
/usr/bin/plutil -insert CFBundlePackageType -string APPL "$bundle/Info.plist"
/usr/bin/plutil -insert LSUIElement -bool YES "$bundle/Info.plist"
ln "$executable" "$bundle/MacOS/cito-core-tests"
executable="$bundle/MacOS/cito-core-tests"
run_tests --window-server
