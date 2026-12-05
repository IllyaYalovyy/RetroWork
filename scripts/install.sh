#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: bash scripts/install.sh install|uninstall [--prefix /absolute/path] [--purge]
       PREFIX/bin/retrowork-uninstall [--purge]

The default prefix is $HOME/.local. Uninstall removes only installed files.
Use uninstall --purge to also delete this user's default settings and state.
EOF
}

fail() {
    printf 'install.sh: %s\n' "$*" >&2
    exit 1
}

script=${BASH_SOURCE[0]}
if [[ ${script##*/} == retrowork-uninstall ]]; then
    action=uninstall
    prefix=$(cd -- "$(dirname -- "$script")/.." && pwd -P)
else
    action=${1:-}
    case "$action" in
        -h|--help) usage; exit 0 ;;
        install|uninstall) shift ;;
        *) usage >&2; exit 2 ;;
    esac
    prefix=${HOME:+$HOME/.local}
fi
purge=false
while (( $# )); do
    case "$1" in
        -h|--help) usage; exit 0 ;;
        --prefix)
            (( $# >= 2 )) || fail "--prefix requires a path"
            prefix=$2
            shift
            ;;
        --purge) purge=true ;;
        *) fail "unknown argument: $1" ;;
    esac
    shift
done
[[ $(uname -s) == Linux ]] || fail "local installation requires Linux"
[[ $prefix == /* && $prefix != *[[:cntrl:]]* ]] || fail "use an absolute prefix without control characters"
prefix=$(realpath -m -- "$prefix")
[[ $prefix != / && $prefix != *[[:cntrl:]]* ]] || fail "choose an installation directory below /"
if "$purge"; then
    [[ $action == uninstall ]] || fail "--purge requires uninstall"
    config=${XDG_CONFIG_HOME:-${HOME:+$HOME/.config}}
    state=${XDG_STATE_HOME:-${HOME:+$HOME/.local/state}}
    [[ $config == /* && $state == /* ]] || fail "--purge requires absolute XDG config and state paths"
fi

root=$(cd -- "$(dirname -- "$script")/.." && pwd -P)
share=share/retrowork
packages=$share/packages
app_id=io.github.yalovyy.RetroWork
icon=share/icons/hicolor/scalable/apps/$app_id.svg
desktop=share/applications/$app_id.desktop
records=$prefix/.retrowork-install-v1
build=$root/target/release
stage=

if [[ $action == install ]]; then
    stage=$(mktemp -d "${TMPDIR:-/tmp}/retrowork-install.XXXXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    mkdir -p -- "$prefix"
fi

# Keep preflight, publication and removal under the same prefix lock.
if [[ -d $prefix ]]; then
    exec {lock}<"$prefix"
    flock -x "$lock"
fi

exists() {
    [[ -e $1 || -L $1 ]]
}

[[ ! -L $records && ( ! -e $records || -d $records ) ]] ||
    fail "ownership path is not a directory: $records"

paths=() sources=() modes=()
add_file() {
    modes+=("$1")
    sources+=("$2")
    paths+=("$3")
}

# Publish the uninstaller first and the launchers last. Remove in reverse order.
add_file 755 "$root/scripts/install.sh" bin/retrowork-uninstall
add_file 644 "$stage/demo-licenses.html" "$share/third-party-licenses.html"
add_file 644 "$stage/external-sample-licenses.html" "$share/sample-plugin-licenses.html"
add_file 644 "$root/LICENSE" "$share/LICENSE"
add_file 644 "$root/scripts/retrowork.svg" "$icon"
for name in api auth kernel; do
    path=sample-workspace/data/$name.log
    add_file 644 "$root/packages/$path" "$packages/$path"
done
for name in sample-workspace sample-top-components; do
    path=$name/package.toml
    add_file 644 "$root/packages/$path" "$packages/$path"
done
add_file 755 "$build/retrowork-plugin-sample" "$packages/sample-top-components/retrowork-plugin-sample"
add_file 755 "$build/retrowork-demo" bin/retrowork
add_file 644 "$stage/retrowork.desktop" "$desktop"

check_parent() {
    local parent=${1%/*}
    while [[ $parent != "$prefix" ]]; do
        [[ ! -L $parent && ( ! -e $parent || -d $parent ) ]] ||
            fail "installation directory is obstructed: $parent"
        parent=${parent%/*}
    done
}

record_for() {
    printf '%s/%s' "$records" "${1//\//:}"
}

check_record() {
    local path=$1
    [[ ! -L $path && ( ! -e $path || -f $path ) ]] ||
        fail "invalid ownership record: $path"
}

owned() {
    [[ ! -L $1 && ( $1 -ef $2 || $1 -ef $2.next ) ]]
}

install_file() {
    local index=$1 destination=$prefix/${paths[$1]} record
    record=$(record_for "${paths[index]}")
    # If publication completed before interruption, keep that inode as current.
    if [[ $destination -ef $record.next ]]; then
        mv -fT -- "$record.next" "$record"
    fi
    install -T -m "${modes[index]}" -- "${sources[index]}" "$record.next"
    mkdir -p -- "${destination%/*}"
    if exists "$destination"; then
        owned "$destination" "$record" || fail "destination is not owned by RetroWork: $destination"
        ln -fT -- "$record.next" "$destination"
    else
        ln -T -- "$record.next" "$destination"
    fi
    mv -fT -- "$record.next" "$record"
}

remove_file() {
    local destination=$prefix/$1 record
    record=$(record_for "$1")
    if ! exists "$record" && ! exists "$record.next"; then
        return
    fi
    check_record "$record"
    check_record "$record.next"
    check_parent "$destination"
    if owned "$destination" "$record"; then
        rm -- "$destination"
    elif exists "$destination"; then
        printf 'Preserving file no longer owned by RetroWork: %s\n' "$destination" >&2
    fi
    rm -f -- "$record" "$record.next"
}

if [[ $action == install ]]; then
    for path in "${paths[@]}"; do
        destination=$prefix/$path
        record=$(record_for "$path")
        check_record "$record"
        check_record "$record.next"
        check_parent "$destination"
        if exists "$destination" && ! owned "$destination" "$record"; then
            fail "destination is not owned by RetroWork: $destination"
        fi
    done

    cd -- "$root"
    host=$(rustc -vV | sed -n 's/^host: //p')
    [[ $host == *-linux-* ]] || fail "the Rust compiler must target a native Linux host"
    for manifest in apps/demo plugins/external-sample; do
        output=$stage/${manifest##*/}-licenses.html
        cargo about generate --locked --fail --target "$host" --manifest-path "$manifest/Cargo.toml" \
            --config scripts/about.toml --output-file "$output" scripts/licenses.hbs
        [[ -s $output ]] || fail "cargo-about produced no inventory for $manifest"
    done
    # Build the native default target regardless of CARGO_BUILD_TARGET.
    unset CARGO_BUILD_TARGET
    cargo build --locked --release --config 'build.target=[]' --target-dir "$root/target" \
        -p retrowork-demo -p retrowork-plugin-sample
    [[ $("$build/retrowork-demo" --version) == *$'\n'"Target: $host"$'\n'* ]] ||
        fail "the release executable does not report the expected target $host"

    # Escape the quoted Exec argument, then apply desktop string escaping.
    exec_path=$(printf '%s' "$prefix/bin/retrowork" | sed 's/["`$\\]/\\&/g; s/%/%%/g; s/\\/\\\\/g')
    icon_path=$(printf '%s' "$prefix/$icon" | sed 's/\\/\\\\/g')
    cat > "$stage/retrowork.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=RetroWork
Comment=Develop Rust projects
Exec="$exec_path"
Icon=$icon_path
Terminal=false
Categories=Development;IDE;
StartupWMClass=$app_id
EOF
    if [[ ! -d $records ]]; then
        mkdir -m 700 -- "$records"
    fi
    for index in "${!paths[@]}"; do
        install_file "$index"
    done
else
    if [[ -d $records ]]; then
        for ((index=${#paths[@]}-1; index>0; index--)); do
            remove_file "${paths[index]}"
        done
        rmdir -- "$prefix/$packages/sample-workspace/data" "$prefix/$packages/sample-workspace" \
            "$prefix/$packages/sample-top-components" "$prefix/$packages" "$prefix/$share" 2>/dev/null || :
    fi
    if "$purge"; then
        rm -rf -- "${config%/}/retrowork-demo" "${state%/}/retrowork-demo"
    fi
    if [[ -d $records ]]; then
        remove_file "${paths[0]}"
        rmdir -- "$records"
    fi
fi
printf 'RetroWork %s at %s\n' "${action}ed" "$prefix"
