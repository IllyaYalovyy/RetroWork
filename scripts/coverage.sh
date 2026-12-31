#!/usr/bin/env bash
# Line coverage of the toolkit-independent crates: retrowork-host, retrowork-helper, retrowork-platform,
# retrowork-editor, retrowork-projects, retrowork-git, retrowork-assistant, retrowork-suggestions,
# retrowork-test-writer, retrowork-line-tests, retrowork-comments,
# retrowork-local-history, retrowork-file-finder, retrowork-remote, retrowork-cargo, retrowork-ninja,
# retrowork-language-server, retrowork-rust, retrowork-terminal, retrowork-logs
# and retrowork-log-stats, measured by their own tests.
#
# Scope: this does not measure the GPUI workbench, the demo executable or the
# test kit; those are covered by the headless and native UI suites instead.
# The scripted language server used by the language-server tests is a test
# program and is left out.
#
# Enforces the floor across all measured packages and across the required subset.
set -euo pipefail

cd "$(dirname "$0")/.."

readonly threshold=90

covered=(retrowork-{host,helper,platform,editor,logs,log-stats,projects,git,assistant,suggestions,test-writer,line-tests,comments,local-history,file-finder,remote,cargo,ninja,language-server,rust,terminal})
required=(retrowork-{host,platform,projects,git,cargo,logs,log-stats})
if [[ ${1:-} == --list-packages ]]; then
    printf '%s\n' "${covered[@]}"
    exit 0
fi

if ! cargo llvm-cov --version >/dev/null 2>&1; then
    echo "MISSING: cargo-llvm-cov, required for the line-coverage gate" >&2
    echo "         rustup component add llvm-tools-preview && cargo install cargo-llvm-cov --locked" >&2
    exit 1
fi

if ! cargo nextest --version >/dev/null 2>&1; then
    echo "MISSING: cargo-nextest, which runs the tests of the line-coverage gate" >&2
    echo "         cargo install cargo-nextest --locked" >&2
    exit 1
fi

packages=()
for name in "${covered[@]}"; do
    packages+=(-p "$name")
done
# A test can kill a program that is just writing its profile. What is left out for that
# reason can only make the coverage lower.
readonly report=(--locked "${packages[@]}" --failure-mode all
    --ignore-filename-regex 'plugins/language-server/fake-server/')

# The report reads every program that is in the build folder. The ones that Cargo did not
# name in this run are of older sources and would count as well, so they are deleted. What
# is up to date stays, so only what changed is built again.
delete_old_programs() {
    python3 -c '
import json
import os
import shutil
import sys
from pathlib import Path

current = set()
for line in open(sys.argv[1]):
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable"):
        file = os.stat(message["executable"])
        current.add((file.st_dev, file.st_ino))
if not current:
    sys.exit("Cargo named no programs, so nobody can tell which ones are old.")
folder = Path("target/llvm-cov-target/debug")
for program in [*folder.glob("retrowork-*"), *folder.glob("build/retrowork-*/*/out/*")]:
    file = program.stat()
    if program.name.startswith("build_script") or program.is_dir() or not file.st_mode & 0o111:
        continue
    if (file.st_dev, file.st_ino) in current:
        continue
    if program.parent == folder:
        program.unlink()
    else:
        shutil.rmtree(program.parent.parent)
' "$1"
}

mkdir -p target/coverage
cargo llvm-cov clean --profraw-only
# All tests share the processors, whichever program they are in. Without a report
# cargo-llvm-cov keeps what was built before.
cargo llvm-cov nextest --no-report --locked "${packages[@]}" --no-fail-fast \
    --cargo-message-format json-render-diagnostics >target/coverage/build.json
delete_old_programs target/coverage/build.json
cargo llvm-cov report "${report[@]}" --lcov --output-path target/coverage/lcov.info

(
    status=0
    # Both scopes use the source records already filtered by cargo-llvm-cov.
    LC_ALL=C awk -v root="$(pwd -P)/" -v threshold="$threshold" \
        -v covered="${covered[*]}" -v required="${required[*]}" '
        BEGIN {
            split(required, packages, " ")
            for (i in packages) {
                name = substr(packages[i], length("retrowork-") + 1)
                parent = name ~ /^(host|platform)$/ ? "crates/" : "plugins/"
                required_dirs[parent name] = 1
            }
        }
        /^SF:/ {
            path = substr($0, 4)
            if (index(path, root) == 1)
                path = substr(path, length(root) + 1)
            split(path, parts, "/")
            in_required = (parts[1] "/" parts[2]) in required_dirs
        }
        /^LF:/ {
            total += substr($0, 4)
            if (in_required) required_total += substr($0, 4)
        }
        /^LH:/ {
            hit += substr($0, 4)
            if (in_required) required_hit += substr($0, 4)
        }
        function report(scope, members, hit, total,   failed) {
            # Compare counts before rounding the displayed percentage.
            failed = total == 0 || 100 * hit < threshold * total
            if (total == 0)
                printf "%s line coverage: no measured lines (minimum %d%%) FAIL\n", scope, threshold
            else
                printf "%s line coverage: %.2f%% (%d/%d lines, minimum %d%%) %s\n", \
                    scope, 100 * hit / total, hit, total, threshold, failed ? "FAIL" : "PASS"
            printf "Packages: %s\n", members
            return failed
        }
        END {
            all_failed = report("All measured packages", covered, hit, total)
            required_failed = report("Required packages", required, required_hit, required_total)
            exit (all_failed || required_failed)
        }
    ' target/coverage/lcov.info || status=$?
    printf '\n'
    cargo llvm-cov report "${report[@]}"
    exit "$status"
) | tee target/coverage/summary.txt
