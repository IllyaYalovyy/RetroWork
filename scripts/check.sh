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
xvfb_pid=
trap 'check_status=$?; [[ -z $xvfb_pid ]] || kill "$xvfb_pid"; exec 1>&- 2>&-; wait "$check_log_pid"; exit "$check_status"' EXIT

# Each heading says when its step started, so step durations can be read
# from the log.
step() {
    printf '\n==> %s (at %d s)\n' "$*" "$SECONDS"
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

# Succeeds when the install script, the application crate or a Cargo manifest
# differs from where this branch left main, in commits, uncommitted edits or
# new files. Lines that only set a version do not count, so raising the
# version does not package; a changed dependency still shows in other lines.
# Fixture projects are not packaged. When the base is unknown, it succeeds.
packaging_changed() {
    local -a paths=(scripts/install.sh apps/demo ':(glob)**/Cargo.toml'
        ':(glob)**/Cargo.lock' ':(exclude)fixtures')
    local base diff
    base=$(git merge-base HEAD main) || return 0
    [[ -z $(git ls-files --others --exclude-standard -- "${paths[@]}") ]] || return 0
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

step "API documentation (rustdoc, warnings are errors)"
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --quiet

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

step "Line coverage (at least 90% across platform, editor, projects, file-finder, cargo, ninja, language-server, rust, logs and log-stats, and at least 90% across platform, projects, cargo, logs and log-stats)"
bash scripts/test-coverage.sh
bash scripts/coverage.sh

step "Headless GPUI UI tests"
cargo test --locked -p retrowork-testkit --test headless

if [[ -z ${RETROWORK_E2E_DISPLAY:-} ]]; then
    step "Headless X server for UI tests"
    if ! command -v Xvfb >/dev/null; then
        echo "Xvfb is missing. Fedora: dnf install xorg-x11-server-Xvfb | Debian: apt install xvfb" >&2
        exit 1
    fi
    # Xvfb picks a free display and prints its number once it accepts clients.
    exec {xvfb_out}< <(exec Xvfb -displayfd 1 -screen 0 1280x860x24 -nolisten tcp 2>/dev/null {check_lock}>&-)
    xvfb_pid=$!
    if ! read -r -t 30 xvfb_number <&"$xvfb_out"; then
        echo "Xvfb did not start" >&2
        exit 1
    fi
    export RETROWORK_E2E_DISPLAY=":$xvfb_number"
    echo "UI tests use Xvfb display $RETROWORK_E2E_DISPLAY with software rendering."
fi

step "UI test prerequisites"
bash scripts/prereqs.sh ui

step "Native end-to-end tests: real executable, real window, XTEST input"
cargo build --locked -p retrowork-demo -p retrowork-plugin-sample -p retrowork-testkit
cargo run --locked -p retrowork-testkit --bin retrowork-e2e -- --artifacts "$PWD/target/e2e"

step "Packaging: install the release build and run it, when the install script, application crate or Cargo manifests changed"
if packaging_changed; then
    focused_native installed-application installed-application plugin-output
else
    echo "Packaging inputs are unchanged since main; the installed application is not checked."
fi

step "Evidence: required files present; those under review copied to \$KTASK_ARTIFACT_DIR when set, within budget"
cargo run --locked -q -p retrowork-testkit --bin retrowork-evidence -- \
    --e2e target/e2e --coverage target/coverage/summary.txt \
    ${KTASK_ARTIFACT_DIR:+--into "$KTASK_ARTIFACT_DIR"}

printf '\nPerformance tests disabled until exclusive host access is available.\n'
bash scripts/prune-target.sh --sweep
printf 'check: passed in %d s. Evidence: target/e2e/report.json, target/coverage/summary.txt\n' "$SECONDS"
