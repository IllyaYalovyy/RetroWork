#!/usr/bin/env bash
# The RetroWork quality gate. `bash scripts/check.sh` runs this.
#
#   scripts/check.sh          full gate
#   scripts/check.sh --fast   static checks and tests that need no window
#
# Every step must pass. Nothing is skipped: if a tool or a display is
# missing, the step fails and says what to install.
set -euo pipefail

cd "$(dirname "$0")/.."

mode=full
case "${1:-}" in
    "") ;;
    --fast) mode=fast ;;
    *)
        echo "usage: scripts/check.sh [--fast]" >&2
        exit 2
        ;;
esac

mkdir -p target
# Runs in one checkout share logs, fixtures and evidence, so only one may run.
# Child processes inherit the lock: it lasts until nothing from a run is left.
# The wait covers helpers of a finished run that are still shutting down.
exec {check_lock}>>target/check.lock
if ! flock -w 10 "$check_lock"; then
    echo "check: cannot lock target/check.lock; another check may be running in this checkout." >&2
    echo "       Wait for it to finish. \`fuser -v target/check.lock\` lists the processes holding it." >&2
    exit 1
fi
if [ "$mode" = fast ]; then
    exec > >(tee target/check-fast.log) 2>&1
else
    exec > >(tee target/check.log) 2>&1
fi
check_log_pid=$!
xvfb_pids=()
xvfb_displays=()

finish_check() {
    local check_status=$1 pid
    for pid in "${xvfb_pids[@]}"; do
        kill "$pid" 2>/dev/null || true
        wait "$pid" || true
    done
    exec 1>&- 2>&-
    wait "$check_log_pid"
    exit "$check_status"
}
trap 'finish_check "$?"' EXIT

# Each heading says when its step started, so step durations can be read
# from the log.
step() {
    printf '\n==> %s (at %d s)\n' "$*" "$SECONDS"
}

start_xvfb() {
    local xvfb_out xvfb_number
    # Xvfb chooses a free display and prints its number once it accepts clients.
    exec {xvfb_out}< <(exec Xvfb -displayfd 1 -screen 0 1280x860x24 -nolisten tcp 2>/dev/null {check_lock}>&-)
    xvfb_pids+=("$!")
    if ! read -r -t 30 xvfb_number <&"$xvfb_out"; then
        echo "Xvfb did not start" >&2
        return 1
    fi
    exec {xvfb_out}<&-
    xvfb_displays+=(":$xvfb_number")
    echo "UI tests use Xvfb display :$xvfb_number with software rendering."
}

build_native_runner() {
    # Cargo reports the actual executable paths, including configured target directories.
    cargo build --locked -p retrowork-demo -p retrowork-helper -p retrowork-plugin-sample \
        -p retrowork-testkit --message-format=json-render-diagnostics | python3 -c '
import json
import sys
from pathlib import Path

required = {"retrowork", "retrowork-helper", "retrowork-plugin-sample", "retrowork-e2e"}
binaries = {}
for line in sys.stdin:
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable"):
        name = message["target"]["name"]
        if name in required:
            binaries[name] = Path(message["executable"])

missing = required - binaries.keys()
if missing:
    sys.exit("Native build did not report: " + ", ".join(sorted(missing)))
runner = binaries["retrowork-e2e"]
for name, path in binaries.items():
    if path != runner.with_name(name):
        sys.exit(f"Native build did not place {name} beside {runner}")
print(runner)
'
}

native_workers() {
    local runner=$1 directory="$PWD/target/e2e"
    local count=${#xvfb_displays[@]} index pid status started shard
    local -a pids=() statuses=()
    rm -rf -- "$directory"
    mkdir -p "$directory"
    started=$(date +%s%3N)
    for ((index = 0; index < count; index++)); do
        shard="$((index + 1))/$count"
        echo "Native worker $shard on display ${xvfb_displays[index]}:"
        "$runner" --list --shard "$shard"
        RETROWORK_E2E_DISPLAY="${xvfb_displays[index]}" "$runner" --input xtest --shard "$shard" \
            --artifacts "$directory/worker-$((index + 1))" &
        pids+=("$!")
    done
    # Wait for every worker, even if one fails, so its peers leave their reports.
    for pid in "${pids[@]}"; do
        status=0
        wait "$pid" || status=$?
        statuses+=("$status")
    done
    local merge_status=0
    python3 scripts/merge-e2e.py "$runner" "$directory" "$started" "${statuses[@]}" || merge_status=$?
    printf 'Native stage duration: %d s\n' "$((SECONDS - native_started))"
    return "$merge_status"
}

focused_native() {
    local label=$1 scenario=$2 checkpoint=$3
    local directory="$PWD/target/e2e-$label"
    # Cargo can fail before the runner gets a chance to clear its output.
    if [[ -e "$directory" || -L "$directory" ]]; then
        find "$directory" -depth -delete || return
    fi
    local -a command=(cargo run --locked -p retrowork-testkit --bin retrowork-e2e --
        --input xtest --only "$scenario" --artifacts "$directory")
    printf '+'
    printf ' %q' "${command[@]}"
    printf '\n'
    local status=0
    "${command[@]}" || status=$?
    printf 'Focused native %s exit status: %s\n' "$label" "$status"

    if [[ -n ${KTASK_ARTIFACT_DIR:-} ]]; then
        local file
        for file in "$directory/report.json" "$directory/$scenario/"*-"$checkpoint".*; do
            [[ -f "$file" ]] || continue
            cp -- "$file" "$KTASK_ARTIFACT_DIR/$label-${file##*/}"
        done
        if (( status != 0 )) && [[ -f "$directory/xwayland.log" ]]; then
            cp -- "$directory/xwayland.log" "$KTASK_ARTIFACT_DIR/$label-xwayland.log"
        fi
    fi
    return "$status"
}

# Prints the commit where this branch left main; fails when there is none.
# Changes since main are commits after it, uncommitted edits and new files.
main_base() {
    git merge-base HEAD main
}

# Lists the new files under the given paths that Git does not track yet.
new_files() {
    git ls-files --others --exclude-standard -- "$@"
}

# Lists the files under the given paths that changed since main; fails when
# the base is unknown.
changed_since_main() {
    local base
    base=$(main_base) || return
    git diff --name-only "$base" -- "$@" && new_files "$@"
}

# Succeeds when the scripts for that, an application crate or a Cargo manifest
# changed since main. Lines that only set a version do not count, so raising
# the version does not package; a changed dependency still shows in other
# lines. Fixture projects are not packaged. When the base is unknown, it
# succeeds.
packaging_changed() {
    local -a paths=(scripts/install.sh scripts/build-helpers.sh apps ':(glob)**/Cargo.toml'
        ':(glob)**/Cargo.lock' ':(exclude)fixtures')
    local base diff
    base=$(main_base) || return 0
    [[ -z $(new_files "${paths[@]}") ]] || return 0
    diff=$(git diff --unified=0 --text "$base" -- "${paths[@]}") || return 0
    awk '/^(\+\+\+|---) / { next }
        /^[-+]/ && !/^[-+]version = "[^"]*"$/ { changed = 1 }
        END { exit !changed }' <<<"$diff"
}

step "Free disk space and stale build output (at least 100 GiB free after pruning)"
bash scripts/prune-target.sh
if [ "$mode" = full ]; then
    bash scripts/prune-target.sh --arm
fi

step "Build prerequisites"
bash scripts/prereqs.sh build

step "Formatting"
cargo fmt --all -- --check

step "Lints (Clippy, warnings are errors)"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "The helper for 64-bit ARM (types only; nothing here can run it)"
cargo check --locked -p retrowork-helper --target aarch64-unknown-linux-musl

step "API documentation (rustdoc, warnings are errors)"
RUSTDOC="$PWD/scripts/rustdoc-check.sh" RUSTDOCFLAGS="-D warnings" \
    cargo doc --workspace --no-deps --locked --quiet

step "Unit, integration and source-rule tests (the headless GPUI suite runs after coverage)"
if [[ "$mode" = fast ]]; then
    cargo test --workspace --locked
else
    # llvm-cov exercises the covered packages below. Stable rustdoc runs their doctests here.
    exclude=()
    covered=()
    package_names=$(bash scripts/coverage.sh --list-packages)
    for name in $package_names; do
        exclude+=(--exclude "$name")
        covered+=(-p "$name")
    done
    # The headless UI suite is slow, so it runs after coverage, with the other UI tiers.
    cargo test --workspace --locked "${exclude[@]}" --exclude retrowork-testkit
    cargo test --locked -p retrowork-testkit --lib --bins --test source_rules
    cargo test --doc --locked "${covered[@]}" -p retrowork-testkit
fi

if [ "$mode" = fast ]; then
    printf '\ncheck (fast): passed. Native UI and coverage gates were NOT run; performance is suspended; use `bash scripts/check.sh`.\n'
    exit 0
fi

step "License policy for private path dependencies"
bash scripts/test-install-licenses.sh

step "Line coverage (at least 90% across host, helper, platform, editor, projects, assistant, suggestions, test-writer, line-tests, comments, local-history, file-finder, remote, cargo, ninja, language-server, rust, terminal, logs and log-stats, and at least 90% across host, platform, projects, cargo, logs and log-stats)"
bash scripts/test-coverage.sh
bash scripts/coverage.sh

step "Headless GPUI UI tests (the window reaches its projects as if they were on another computer)"
RETROWORK_TEST_HELPER=0 cargo test --locked -p retrowork-testkit --test headless

step "Headless X servers for UI tests"
if ! command -v Xvfb >/dev/null; then
    echo "Xvfb is missing. Fedora: dnf install xorg-x11-server-Xvfb | Debian: apt install xvfb" >&2
    exit 1
fi
for ((worker = 0; worker < 4; worker++)); do
    start_xvfb
done
export RETROWORK_E2E_DISPLAY="${xvfb_displays[0]}"

step "UI test prerequisites"
bash scripts/prereqs.sh ui

step "Native end-to-end tests: real executable, real window, XTEST input"
native_started=$SECONDS
runner=$(build_native_runner)
echo "Native runner: $runner"
native_workers "$runner"

step "Packaging: install the release build and run it, when the install script, application crate or Cargo manifests changed"
if packaging_changed; then
    focused_native installed-application installed-application plugin-output
else
    echo "Packaging inputs are unchanged since main; the installed application is not checked."
fi

step "Evidence: required files present; those of changed scenario modules copied to \$KTASK_ARTIFACT_DIR when set, within budget"
# A native scenario is under review when its module changed since main.
evidence_args=(--e2e target/e2e --coverage target/coverage/summary.txt)
if scenario_listing=$(changed_since_main crates/testkit/src/scenarios); then
    mapfile -t scenario_files <<<"$scenario_listing"
    for file in "${scenario_files[@]}"; do
        [[ -z $file ]] || evidence_args+=(--changed "$file")
    done
else
    echo "Cannot find where this branch left main, so no scenario is under review."
fi
cargo run --locked -q -p retrowork-testkit --bin retrowork-evidence -- "${evidence_args[@]}" \
    ${KTASK_ARTIFACT_DIR:+--into "$KTASK_ARTIFACT_DIR"}

printf '\nPerformance tests disabled until exclusive host access is available.\n'
bash scripts/prune-target.sh --sweep
printf 'check: passed in %d s. Evidence: target/e2e/report.json, target/coverage/summary.txt\n' "$SECONDS"
