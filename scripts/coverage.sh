#!/usr/bin/env bash
# Line coverage of the toolkit-independent crates: retrowork-platform,
# retrowork-editor, retrowork-projects, retrowork-file-finder, retrowork-cargo,
# retrowork-ninja, retrowork-language-server, retrowork-rust, retrowork-logs and
# retrowork-log-stats, measured by their own tests.
#
# Scope: this does not measure the GPUI workbench, the demo executable or the
# test kit; those are covered by the headless and native UI suites instead.
# The scripted language server used by the language-server tests is a test
# program and is left out, as is the third-party rust-analyzer dependency.
#
# Fails when cargo-llvm-cov is missing or coverage is below the floor.
set -euo pipefail

cd "$(dirname "$0")/.."

# Required minimum, in percent of lines. Change it only by hand, with the
# measurement that justifies the new value.
readonly threshold=90

covered=(retrowork-{platform,editor,logs,log-stats,projects,file-finder,cargo,ninja,language-server,rust})
if [[ ${1:-} == --list-packages ]]; then
    printf '%s\n' "${covered[@]}"
    exit 0
fi

if ! cargo llvm-cov --version >/dev/null 2>&1; then
    echo "MISSING: cargo-llvm-cov, required for the line-coverage gate" >&2
    echo "         rustup component add llvm-tools-preview && cargo install cargo-llvm-cov --locked" >&2
    exit 1
fi

packages=()
for name in "${covered[@]}"; do
    packages+=(-p "$name")
done
readonly excluded='plugins/language-server/fake-server/|vendor/ra_ap_hir_def/'

mkdir -p target/coverage
cargo llvm-cov --locked "${packages[@]}" --ignore-filename-regex "$excluded" \
    --lcov --output-path target/coverage/lcov.info
cargo llvm-cov report --summary-only "${packages[@]}" --ignore-filename-regex "$excluded" \
    --fail-under-lines "$threshold" | tee target/coverage/summary.txt
echo "line coverage of platform, editor, projects, file-finder, cargo, ninja, language-server, rust, logs and log-stats: at least ${threshold}% (details: target/coverage/lcov.info)"
