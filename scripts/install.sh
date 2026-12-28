#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: bash scripts/install.sh install [--prefix /absolute/path] [--all-helpers]
       bash scripts/install.sh uninstall [--prefix /absolute/path] [--purge]
       PREFIX/bin/retrowork-uninstall [--purge]

The default prefix is $HOME/.local. A default install uses a user-owned PATH
directory for a launcher when the prefix's bin directory is absent from PATH.
Use install --all-helpers to work on computers with x86-64 and with 64-bit ARM
processors, and not only with the type that this one has.
Uninstall removes only installed files.
Use uninstall --purge to also delete this user's default settings and state.
EOF
}

fail() {
    printf 'install.sh: %s\n' "$*" >&2
    exit 1
}

script=${BASH_SOURCE[0]}
explicit_prefix=false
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
machines=()
while (( $# )); do
    case "$1" in
        -h|--help) usage; exit 0 ;;
        --prefix)
            (( $# >= 2 )) || fail "--prefix requires a path"
            prefix=$2
            explicit_prefix=true
            shift
            ;;
        --purge) purge=true ;;
        --all-helpers) machines=(x86_64 aarch64) ;;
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

[[ $action == install || ${#machines[@]} == 0 ]] || fail "--all-helpers requires install"

root=$(cd -- "$(dirname -- "$script")/.." && pwd -P)
share=share/retrowork
packages=$share/packages
helpers=$share/helpers
app_id=io.github.yalovyy.RetroWork
icon=share/icons/hicolor/scalable/apps/$app_id.svg
desktop=share/applications/$app_id.desktop
records=$prefix/.retrowork-install-v1
executable=$prefix/bin/retrowork
launcher_record=$records/path-launcher
build=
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

# Keep the destination recorded before creating the link so either step can be retried.
recorded_launcher=
if exists "$launcher_record"; then
    IFS= read -r -d '' recorded_launcher < <(readlink -z -- "$launcher_record") ||
        fail "invalid PATH launcher record"
    [[ $recorded_launcher == /*/retrowork && $recorded_launcher != *[[:cntrl:]]* ]] ||
        fail "invalid PATH launcher destination"
fi

owned_launcher() {
    local target
    [[ -O ${1%/*} && $(realpath -e -- "${1%/*}" 2>/dev/null) == "${1%/*}" ]] &&
        IFS= read -r -d '' target < <(readlink -z -- "$1") &&
        [[ $target == "$executable" ]]
}

remove_launcher() {
    if [[ -n $recorded_launcher ]]; then
        if owned_launcher "$recorded_launcher"; then
            rm -- "$recorded_launcher"
        fi
        rm -- "$launcher_record"
    fi
}

resolves_to_executable() {
    [[ -n $1 && $(realpath -e -- "$1" 2>/dev/null) == "$executable" ]]
}

choose_launcher() {
    local command directory candidate
    local -a directories
    command=$(type -P retrowork) || command=
    if [[ -n $command ]]; then
        resolves_to_executable "$command" || fail "retrowork already on PATH: $command"
        return
    fi
    IFS=: read -r -a directories <<< "${PATH-}"
    for directory in "${directories[@]}"; do
        [[ $directory == /* && $directory != *[[:cntrl:]]* ]] || continue
        [[ -d $directory && -x $directory ]] || continue
        directory=$(realpath -e -- "$directory") || continue
        [[ $directory != *[[:cntrl:]]* ]] || continue
        if [[ $directory == "$prefix/bin" ]]; then
            launcher=
            return
        fi
        [[ -d $directory && -O $directory && -w $directory && -x $directory ]] || continue
        candidate=${directory%/}/retrowork
        [[ -z $launcher ]] || continue
        if exists "$candidate"; then
            [[ $candidate == "$recorded_launcher" ]] && owned_launcher "$candidate" || continue
        fi
        launcher=$candidate
    done
    [[ -n $launcher ]] || fail "no writable user-owned directory on PATH for retrowork"
}

paths=() sources=() modes=()
add_file() {
    modes+=("$1")
    sources+=("$2")
    paths+=("$3")
}

if [[ $action == install ]]; then
    host=$(cd -- "$root" && rustc -vV | sed -n 's/^host: //p')
    [[ $host == *-linux-* ]] || fail "the Rust compiler must target a native Linux host"
    # An explicit Cargo target puts the artifacts under its target triple.
    build=$root/target/$host/release
fi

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
add_file 644 "$root/apps/helper/LICENSE-musl" "$helpers/LICENSE-musl"
for machine in x86_64 aarch64; do
    add_file 755 "$stage/helpers/retrowork-helper-$machine" "$helpers/retrowork-helper-$machine"
done
add_file 755 "$build/retrowork" bin/retrowork
add_file 644 "$stage/retrowork.desktop" "$desktop"

# Earlier releases installed a separate module analysis worker.
retired=$share/retrowork-module-analysis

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
    launcher=
    if ! "$explicit_prefix"; then
        # A caller's PATH can reach this directory through a dangling symlink.
        mkdir -p -- "$prefix/bin"
        choose_launcher
    fi

    (
        cd -- "$root"
        for manifest in apps/demo plugins/external-sample; do
            output=$stage/${manifest##*/}-licenses.html
            cargo about generate --locked --fail --target "$host" --manifest-path "$manifest/Cargo.toml" \
                --config scripts/about.toml --output-file "$output" scripts/licenses.hbs
            [[ -s $output ]] || fail "cargo-about produced no inventory for $manifest"
        done
        cargo build --locked --release --target "$host" --target-dir "$root/target" \
            -p retrowork-demo -p retrowork-plugin-sample
        bash scripts/build-helpers.sh "$stage/helpers" "${machines[@]}"
    )
    version=$("$build/retrowork" --version)
    [[ $version == *$'\nBuild profile: release\n'"Target: $host"$'\n'* ]] ||
        fail "the executable does not report a release build for $host"

    # Escape the quoted Exec argument, then apply desktop string escaping.
    exec_path=$(printf '%s' "$prefix/bin/retrowork" | sed 's/["`$\\]/\\&/g; s/%/%%/g; s/\\/\\\\/g')
    icon_path=$(printf '%s' "$prefix/$icon" | sed 's/\\/\\\\/g')
    cat > "$stage/retrowork.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=RetroWork
Comment=Develop Rust projects
Exec="$exec_path" %F
Icon=$icon_path
Terminal=false
Categories=Development;IDE;
StartupWMClass=$app_id
EOF
    if [[ ! -d $records ]]; then
        mkdir -m 700 -- "$records"
    fi
    for index in "${!paths[@]}"; do
        # Not every installation has all helpers.
        if [[ ${paths[index]} == "$helpers"/retrowork-* && ! -e ${sources[index]} ]]; then
            remove_file "${paths[index]}"
        else
            install_file "$index"
        fi
    done
    remove_file "$retired"
    if [[ -n $launcher ]]; then
        directory=${launcher%/*}
        [[ -O $directory && $(realpath -e -- "$directory") == "$directory" ]] ||
            fail "PATH launcher directory changed: $directory"
        if [[ $launcher != "$recorded_launcher" ]]; then
            remove_launcher
            ln -sT -- "$launcher" "$launcher_record"
        fi
        if ! owned_launcher "$launcher"; then
            ln -sT -- "$executable" "$launcher"
        fi
    fi
    if ! "$explicit_prefix"; then
        resolves_to_executable "$(type -P retrowork)" || fail "retrowork is unavailable on PATH"
    elif ! resolves_to_executable "$(type -P retrowork)"; then
        printf 'Add %s to the front of PATH to run retrowork by name.\n' "$prefix/bin" >&2
    fi
else
    if [[ -d $records ]]; then
        remove_launcher
        for ((index=${#paths[@]}-1; index>0; index--)); do
            remove_file "${paths[index]}"
        done
        remove_file "$retired"
        rmdir -- "$prefix/$packages/sample-workspace/data" "$prefix/$packages/sample-workspace" \
            "$prefix/$packages/sample-top-components" "$prefix/$packages" "$prefix/$helpers" \
            "$prefix/$share" 2>/dev/null || :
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
