#!/usr/bin/env bash
# Builds helpers that RetroWork copies to other computers and into containers. Each is
# one file that needs nothing there, not even a C library.
#
# Usage: bash scripts/build-helpers.sh FOLDER [x86_64] [aarch64]
#
# Without a type of processor it is that of this computer.
set -euo pipefail

mkdir -p -- "${1:?Usage: bash scripts/build-helpers.sh FOLDER [x86_64] [aarch64]}"
folder=$(realpath -- "$1")
shift
(( $# )) || set -- "$(uname -m)"
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
libraries=$(rustc --print sysroot)/lib/rustlib
targets=()
for machine; do
    target=$machine-unknown-linux-musl
    rm -f -- "$folder/retrowork-helper-$machine"
    if [[ -d $libraries/$target/lib ]]; then
        targets+=("$target")
    else
        printf 'There is no helper for %s: the Rust toolchain cannot build for %s. Add that with "rustup target add %s".\n' \
            "$machine" "$target" "$target" >&2
    fi
done
(( ${#targets[@]} )) || exit 0
# These would replace the flags for the linker in `.cargo/config.toml`.
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS
cargo build --locked --profile helper "${targets[@]/#/--target=}" --target-dir target \
    -p retrowork-helper
for target in "${targets[@]}"; do
    install -m 755 -- "target/$target/helper/retrowork-helper" \
        "$folder/retrowork-helper-${target%%-*}"
done
