#!/usr/bin/env bash
set -euo pipefail

fixture=$(mktemp -d "${TMPDIR:-/tmp}/retrowork-coverage.XXXXXXXX")
trap 'rm -rf -- "$fixture"' EXIT
mkdir -p "$fixture/scripts"
cp -- "$(dirname "$0")/coverage.sh" "$fixture/scripts/"
cd "$fixture"

# Supply controlled counts in the same format as the project's LCOV export.
cargo() {
    case "$1 $2" in
        'llvm-cov --version'|'nextest --version'|'llvm-cov clean') return 0 ;;
        'llvm-cov nextest')
            printf '{"reason":"compiler-artifact","executable":"%s"}\n' "$PWD/scripts/coverage.sh"
            return 0
            ;;
        'llvm-cov report') [[ " $* " == *' --lcov '* ]] || return 0 ;;
        *) return 2 ;;
    esac
    local package
    {
        printf 'SF:%s/crates/platform/src/lib.rs\nLF:95\nLH:%s\nend_of_record\n' "$PWD" "$(( required_hit - 5 ))"
        for package in projects git cargo logs log-stats; do
            printf 'SF:%s/plugins/%s/src/lib.rs\nLF:1\nLH:1\nend_of_record\n' "$PWD" "$package"
        done
        printf 'SF:%s/plugins/editor/src/lib.rs\nLF:100\nLH:%s\nend_of_record\n' "$PWD" "$editor_hit"
    } > "${!#}"
}
export -f cargo

check_case() {
    local label=$1 expected_status=$2 all_result=$3 required_result=$4 actual_status=0
    bash scripts/coverage.sh >/dev/null || actual_status=$?
    if [[ $actual_status != "$expected_status" ]] ||
        ! grep -Fxq "All measured packages line coverage: $all_result" target/coverage/summary.txt ||
        ! grep -Fxq "Required packages line coverage: $required_result" target/coverage/summary.txt; then
        printf '%s: expected exit %s, got %s\n' "$label" "$expected_status" "$actual_status" >&2
        cat target/coverage/summary.txt >&2
        return 1
    fi
    printf '%s: exit %s\n' "$label" "$actual_status"
    cat target/coverage/summary.txt
}

required_hit=89 editor_hit=91 check_case 'Only the required scope is below the floor' 1 \
    '90.00% (180/200 lines, minimum 90%) PASS' '89.00% (89/100 lines, minimum 90%) FAIL'
required_hit=90 editor_hit=89 check_case 'Only the all-package scope is below the floor' 1 \
    '89.50% (179/200 lines, minimum 90%) FAIL' '90.00% (90/100 lines, minimum 90%) PASS'
required_hit=90 editor_hit=90 check_case 'Both scopes are exactly at the floor' 0 \
    '90.00% (180/200 lines, minimum 90%) PASS' '90.00% (90/100 lines, minimum 90%) PASS'
