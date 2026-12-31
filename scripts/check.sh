#!/usr/bin/env bash
# The RetroWork quality gate. `bash scripts/check.sh` runs this.
#
#   scripts/check.sh          full gate
#   scripts/check.sh --fast   static checks, and the tests that the change can break
#
# Every step must pass. If a tool or a display is missing, the step fails and
# says what to install. What the quick check leaves out is in its log.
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

# Runs the given native scenarios on the displays and adds their results to
# target/e2e. Later rounds keep the results of earlier ones.
native_round() {
    local directory="$PWD/target/e2e" begun=$SECONDS
    local count=${#xvfb_displays[@]} index worker started name
    local -a chosen=() pids=() reports=() earlier=()
    for name; do
        chosen+=(--only "$name")
    done
    (( count <= $# )) || count=$#
    mkdir -p "$directory"
    shopt -s nullglob
    earlier=("$directory"/worker-*.list)
    shopt -u nullglob
    started=$(date +%s%3N)
    for ((index = 0; index < count; index++)); do
        worker="$directory/worker-$((${#earlier[@]} + index + 1))"
        echo "Native ${worker##*/} on display ${xvfb_displays[index]}:"
        "$runner" --list "${chosen[@]}" --shard "$((index + 1))/$count" | tee "$worker.list"
        RETROWORK_E2E_DISPLAY="${xvfb_displays[index]}" "$runner" --input xtest "${chosen[@]}" \
            --shard "$((index + 1))/$count" --artifacts "$worker" &
        pids+=("$!")
        reports+=("$worker.status")
    done
    # Wait for every worker, even if one fails, so its peers leave their reports.
    for ((index = 0; index < count; index++)); do
        local status=0
        wait "${pids[index]}" || status=$?
        echo "$status" >"${reports[index]}"
    done
    local merge_status=0
    python3 scripts/merge-e2e.py "$runner" "$directory" "$started" || merge_status=$?
    printf 'Native stage duration: %d s\n' "$((SECONDS - begun))"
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

# Succeeds when the given manifest or lock file differs from the commit only in
# lines that set a version. Every task raises the version, which breaks nothing.
only_version_changed() {
    local diff
    git cat-file -e "$1:$2" 2>/dev/null && [[ -f $2 ]] || return
    diff=$(git diff --unified=0 --text "$1" -- "$2") || return
    awk '/^(\+\+\+|---) / { next }
        /^[-+]/ && !/^[-+]version = "[^"]*"$/ { changed = 1 }
        END { exit changed }' <<<"$diff"
}

# Lists the files that differ from main, also those that Git does not track yet
# and both names of a moved file; fails when the base is unknown.
changed_since_main() {
    local base files file
    base=$(main_base) || return
    files=$(git -c core.quotepath=off diff --name-only --no-renames "$base" &&
        git -c core.quotepath=off ls-files --others --exclude-standard) || return
    while read -r file; do
        case "$file" in
            '') ;;
            Cargo.toml | Cargo.lock | */Cargo.toml | */Cargo.lock)
                only_version_changed "$base" "$file" || printf '%s\n' "$file"
                ;;
            *) printf '%s\n' "$file" ;;
        esac
    done <<<"$files"
}

# Finds out what changed since main and which tests that can break:
# `changed_packages`, `dependent_packages`, `headless_filter`, `native_chosen` and
# `package_installed`, which is empty when the installed application is not checked.
choose_tests() {
    local listing choice kind value
    changed_files=()
    if listing=$(changed_since_main); then
        [[ -z $listing ]] || mapfile -t changed_files <<<"$listing"
        choice=$("$tools/retrowork-choose" "${changed_files[@]}") || return
    else
        choice=$("$tools/retrowork-choose" --unknown) || return
    fi
    changed_packages=() dependent_packages=() native_chosen=() package_installed=
    while read -r kind value; do
        case "$kind" in
            changed) changed_packages+=("$value") ;;
            dependent) dependent_packages+=("$value") ;;
            headless) headless_filter=$value ;;
            native)
                if [[ $value = installed-application ]]; then
                    package_installed=yes
                else
                    native_chosen+=("$value")
                fi
                ;;
        esac
    done <<<"$choice"
}

# Runs the tests of the given packages that a filter of cargo-nextest leaves.
# The test kit is always among what is built: with other choices of packages Cargo
# would build many libraries again with other features.
package_tests() {
    local filter=$1 name
    local -a selected=(-p retrowork-testkit)
    shift
    for name; do
        selected+=(-p "$name")
    done
    cargo nextest run --locked "${selected[@]}" -E "$filter"
    cargo test --doc --locked --quiet "${selected[@]}"
}

# Runs the tests of the headless GPUI suite that a filter leaves. The window
# reaches its projects as if they were on another computer.
headless_tests() {
    RETROWORK_TEST_HELPER=0 cargo nextest run --locked -p retrowork-testkit --test headless \
        --no-tests=pass -E "$1"
}

start_displays() {
    if ! command -v Xvfb >/dev/null; then
        echo "Xvfb is missing. Fedora: dnf install xorg-x11-server-Xvfb | Debian: apt install xvfb" >&2
        exit 1
    fi
    for ((worker = 0; worker < 4; worker++)); do
        start_xvfb
    done
    export RETROWORK_E2E_DISPLAY="${xvfb_displays[0]}"
    bash scripts/prereqs.sh ui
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

# On its own, the helper has only the works of the modules, as it is installed. Together
# with the application, they are built with what only a window needs.
step "The helper as it is installed (Clippy for 64-bit ARM; nothing here can run it)"
cargo clippy --locked -p retrowork-helper --target aarch64-unknown-linux-musl -- -D warnings

step "API documentation (rustdoc, warnings are errors)"
RUSTDOC="$PWD/scripts/rustdoc-check.sh" RUSTDOCFLAGS="-D warnings" \
    cargo doc --workspace --no-deps --locked --quiet

step "Choice of the tests that the change can break"
runner=$(build_native_runner)
echo "Native runner: $runner"
tools=${runner%/*}
choose_tests
# Pictures of an earlier run must not pass for those of this one.
rm -rf -- target/e2e

if [ "$mode" = fast ]; then
    step "Source rules and the tests of the changed packages"
    bash scripts/test-install-licenses.sh
    package_tests 'not binary_id(retrowork-testkit::headless)' "${changed_packages[@]}"
fi

step "Headless GPUI UI tests that the change can break"
headless_tests "$headless_filter"

if [ "$mode" = full ] || (( ${#native_chosen[@]} )) || [[ -n $package_installed ]]; then
    step "Headless X servers and prerequisites for native UI tests"
    start_displays
fi

step "Native end-to-end tests that the change can break: real executable, real window, XTEST input"
if (( ${#native_chosen[@]} )); then
    native_round "${native_chosen[@]}"
else
    echo "None."
fi

if [ "$mode" = fast ]; then
    step "Tests of the packages that depend on the changed ones"
    if (( ${#dependent_packages[@]} )); then
        package_tests 'not package(retrowork-testkit)' "${dependent_packages[@]}"
    else
        echo "None."
    fi
else
    step "Unit, integration and source-rule tests that coverage does not run"
    # llvm-cov exercises the covered packages below. Stable rustdoc runs their doctests here.
    exclude=()
    covered=()
    package_names=$(bash scripts/coverage.sh --list-packages)
    for name in $package_names; do
        exclude+=(--exclude "$name")
        covered+=(-p "$name")
    done
    cargo test --workspace --locked "${exclude[@]}" --exclude retrowork-testkit
    cargo test --locked -p retrowork-testkit --lib --bins --test source_rules
    cargo test --doc --locked "${covered[@]}" -p retrowork-testkit

    step "License policy for private path dependencies"
    bash scripts/test-install-licenses.sh

    step "Line coverage (at least 90% across host, helper, platform, editor, projects, git, assistant, suggestions, test-writer, line-tests, comments, local-history, file-finder, remote, cargo, ninja, language-server, rust, terminal, logs and log-stats, and at least 90% across host, platform, projects, git, cargo, logs and log-stats)"
    bash scripts/test-coverage.sh
    bash scripts/coverage.sh

    step "All other headless GPUI UI tests"
    headless_tests "not ($headless_filter)"

    step "All other native end-to-end tests"
    native_rest=()
    while read -r name _; do
        [[ $name = installed-application || " ${native_chosen[*]} " = *" $name "* ]] ||
            native_rest+=("$name")
    done < <("$runner" --list)
    if (( ${#native_rest[@]} )); then
        native_round "${native_rest[@]}"
    else
        echo "None."
    fi
fi

step "Packaging: install the release build and run it, when the install script, application crate or Cargo manifests changed"
if [[ -n $package_installed ]]; then
    focused_native installed-application installed-application plugin-output
else
    echo "Packaging inputs are unchanged since main; the installed application is not checked."
fi

if [ "$mode" = fast ]; then
    if (( SECONDS >= 300 )); then
        printf '\nThis took more than five minutes. The changed packages have %d others that depend on them: %s\n' \
            "${#dependent_packages[@]}" "${dependent_packages[*]:-none}"
    fi
    pictures="No native scenario was chosen, so there are no pictures"
    if (( ${#native_chosen[@]} )); then
        pictures="Pictures and reports of the ${#native_chosen[@]} chosen native scenarios: target/e2e"
    fi
    if [[ -n $package_installed ]]; then
        pictures+="; of installed-application: target/e2e-installed-application"
    fi
    printf '\ncheck (fast): passed in %d s. Coverage and the tests that the change cannot break were NOT run; `bash scripts/check.sh` runs them. %s\n' \
        "$SECONDS" "$pictures"
    exit 0
fi

step "Evidence: required files present; those of changed scenario modules copied to \$KTASK_ARTIFACT_DIR when set, within budget"
# A native scenario is under review when its module changed since main.
evidence_args=(--e2e target/e2e --coverage target/coverage/summary.txt)
for file in "${changed_files[@]}"; do
    evidence_args+=(--changed "$file")
done
"$tools/retrowork-evidence" "${evidence_args[@]}" \
    ${KTASK_ARTIFACT_DIR:+--into "$KTASK_ARTIFACT_DIR"}

printf '\nPerformance tests disabled until exclusive host access is available.\n'
bash scripts/prune-target.sh --sweep
printf 'check: passed in %d s. Evidence: target/e2e/report.json, target/coverage/summary.txt\n' "$SECONDS"
