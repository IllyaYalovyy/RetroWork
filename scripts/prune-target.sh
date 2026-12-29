#!/usr/bin/env bash
# Keeps the build folder on the gate host small.
#
#   scripts/prune-target.sh          remove stale build output, then check free space
#   scripts/prune-target.sh --arm    start recording which units a gate run uses
#   scripts/prune-target.sh --sweep  after a passing full gate, enforce the size limit
#   scripts/prune-target.sh --report print the size of target/
#
# Cargo never removes the output of old configurations: every version bump,
# toolchain change or profile adds new unit folders next to the old ones. A
# unit folder, incremental cache or artifact run (evidence, fixtures,
# performance reports) that was neither read nor written during the last two
# days belongs to something the gate no longer builds or runs, so it is
# deleted. Cargo reads a unit's fingerprint on every build that reuses it, so
# the units of the current configurations stay and a later incremental build
# does not recompile them. The disk is mounted with relatime, which refreshes
# an access time at most once a day: that is why the limit is two days.
#
# Days are too coarse when several versions are built in one day, so a passing
# full gate also keeps target/ below a size limit. `--arm` makes the disk
# record this run's reads, and `--sweep` deletes the units the run did not
# read, then the least recently written incremental caches. Only a full gate
# uses every configuration, so nothing else may sweep.
set -euo pipefail

shopt -s nullglob
cd "$(dirname "$0")/.."

# The gate fails to start with less free space than this: a full build in
# every configuration needs about this much room beyond what is retained.
min_free_gib=100
# Days a unit or incremental cache may stay unused.
keep_days=2
# A passing full gate leaves target/ at most this large.
max_gib=100
stamp=target/.gate-stamp

report() {
    printf 'target/ retains %s; %s GiB free on this disk.\n' \
        "$(du -sh target | cut -f1)" "$(df --output=avail -BG . | tail -1 | tr -dc 0-9)"
}

if [[ ${1:-} = --report ]]; then
    report
    exit 0
fi

# Unit folders are <profile>/build/<package>/<hash> and incremental caches are
# <profile>/incremental/<cache>, also below the folder of a target. There are
# thousands of them, so each list comes from one walk.
build_folders=(target/*/build target/*/*/build)
incremental_folders=(target/*/incremental target/*/*/incremental)

# Each unit has one dep-* fingerprint file that Cargo reads whenever it reuses
# the unit.
unit_marks() {
    find target -path '*/build/*/*/fingerprint/dep-*' -type f "$@"
}

# Prints the folders at a depth of a folder that hold nothing which meets the
# conditions.
entries_without() {
    local folder=$1 depth=$2
    shift 2
    comm -23 <(find "$folder" -mindepth "$depth" -maxdepth "$depth" -type d -printf '%P\n' | sort) \
        <(find "$folder" -mindepth "$depth" "$@" -printf '%P\n' | cut -d/ -f "1-$depth" | sort -u) |
        sed "s|^|$folder/|"
}

if [[ ${1:-} = --arm ]]; then
    # relatime records a read only when the access time is not later than the
    # change time, and setting the permissions changes that, also to the same ones.
    touch "$stamp"
    unit_marks -exec chmod u+r {} +
    exit 0
fi

if [[ ${1:-} = --sweep ]]; then
    limit_kib=$((max_gib * 1024 * 1024))
    total_kib=$(du -sk target | cut -f1)
    remove() {
        total_kib=$((total_kib - $(du -sk "$1" | cut -f1)))
        rm -rf -- "$1"
    }
    if (( total_kib > limit_kib )); then
        # Units whose mark was not read since the run started were not used.
        while read -r mark; do
            remove "$(dirname "$(dirname "$mark")")"
        done < <(unit_marks ! -anewer "$stamp")
        # A removed cache only slows the next compile of that one crate.
        while (( total_kib > limit_kib )) && read -r _ cache; do
            remove "$cache"
        done < <(for folder in "${incremental_folders[@]}"; do
            find "$folder" -mindepth 2 -type f -printf '%T@ %P\n' | cut -d/ -f1 |
                awk -v folder="$folder" '$1 > last[$2] { last[$2] = $1 }
                    END { for (cache in last) printf "%s %s/%s\n", last[cache], folder, cache }'
        done | sort -n)
    fi
    report
    echo "target/ limit: $max_gib GiB after a passing full gate."
    exit 0
fi

for folder in "${build_folders[@]}"; do
    while read -r unit; do
        [[ ! -d $unit/fingerprint ]] || rm -rf -- "$unit"
    done < <(entries_without "$folder" 2 -path '*/fingerprint/*' -type f \
        \( -atime "-$keep_days" -o -mtime "-$keep_days" \))
done
for folder in "${incremental_folders[@]}"; do
    while read -r cache; do
        rm -rf -- "$cache"
    done < <(entries_without "$folder" 1 -mtime "-$keep_days")
done
for run in target/e2e target/e2e-* target/perf target/perf-* target/mvp-fixture target/tmp target/check-native-*; do
    if [[ -d $run && -z $(find "$run" -mtime "-$keep_days" -print -quit) ]]; then
        rm -rf -- "$run"
    fi
done
# Packages left without any unit folder.
find target -mindepth 3 -maxdepth 4 -type d -path '*/build/*' -empty -delete 2>/dev/null || true

report
free=$(df --output=avail -BG . | tail -1 | tr -dc 0-9)
if (( free < min_free_gib )); then
    echo "check: only $free GiB are free on the disk of target/; the gate needs at least $min_free_gib GiB." >&2
    echo "       Free disk space, or delete target/ and run the gate again." >&2
    exit 1
fi
