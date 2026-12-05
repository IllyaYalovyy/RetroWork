#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
fixture=$(mktemp -d "${TMPDIR:-/tmp}/retrowork-licenses.XXXXXXXX")
trap 'rm -rf -- "$fixture"' EXIT
mkdir -p -- "$fixture/src" "$fixture/vendor/src"
printf 'fn main() {}\n' > "$fixture/src/main.rs"
touch -- "$fixture/vendor/src/lib.rs"
cat > "$fixture/Cargo.toml" <<'EOF'
[package]
name = "license-fixture"
version = "0.1.0"
edition = "2024"
license = "Apache-2.0"
publish = false

[dependencies]
vendored = { path = "vendor" }
EOF
cat > "$fixture/vendor/Cargo.toml" <<'EOF'
[package]
name = "vendored"
version = "0.1.0"
edition = "2024"
publish = false
EOF
cargo generate-lockfile --offline --manifest-path "$fixture/Cargo.toml"

inventory() {
    cargo about generate --offline --locked --fail --manifest-path "$fixture/Cargo.toml" \
        --config scripts/about.toml --output-file "$fixture/licenses.html" scripts/licenses.hbs
}

reject() {
    local reason=$1 diagnostics
    if diagnostics=$(inventory 2>&1) ||
        [[ $diagnostics != *"$reason"* ]] ||
        [[ -e $fixture/licenses.html ]]; then
        printf '%s\n' "$diagnostics" >&2
        return 1
    fi
    printf 'Private dependency rejected: %s\n' "$reason"
}

reject "no license files were found"
printf 'license = "GPL-3.0-only"\n' >> "$fixture/vendor/Cargo.toml"
reject "failed to satisfy license requirements"
sed -i 's/GPL-3.0-only/MIT/' "$fixture/vendor/Cargo.toml"
inventory
[[ $(< "$fixture/licenses.html") == *'<li>vendored 0.1.0</li>'* ]]
printf 'Private dependency with an allowed license appears in the inventory.\n'
