#!/usr/bin/env bash
# Checks that this machine can build RetroWork (`build`) or run its UI tests
# (`ui`). Prints exactly what is missing and exits non-zero; installs nothing.
set -euo pipefail

what="${1:-build}"
missing=0

need() {
    # need <description> <how to get it> <command...>
    local description="$1" remedy="$2"
    shift 2
    if ! "$@" >/dev/null 2>&1; then
        printf 'MISSING: %s\n         %s\n' "$description" "$remedy" >&2
        missing=1
    fi
}

case "$what" in
build)
    need "ACL test tool (setfacl)" "Fedora/Debian: install acl" command -v setfacl
    # rustup would install the toolchain of the checkout without a word.
    export RUSTUP_AUTO_INSTALL=0
    need "Rust toolchain (cargo)" "https://rustup.rs, then in this folder: rustup toolchain install" cargo --version
    need "rustfmt" "rustup component add rustfmt" cargo fmt --version
    need "clippy" "rustup component add clippy" cargo clippy --version
    need "rust-analyzer for the Rust language server tests" "rustup component add rust-analyzer" rust-analyzer --version
    need "cargo-nextest for the tests under coverage" "cargo install cargo-nextest --locked" cargo nextest --version
    need "Rust targets for the helpers on other computers" \
        "rustup target add aarch64-unknown-linux-musl x86_64-unknown-linux-musl" \
        sh -c 'cd "$(rustc --print sysroot)/lib/rustlib" && [ -d aarch64-unknown-linux-musl/lib ] && [ -d x86_64-unknown-linux-musl/lib ]'
    need "pkg-config" "Fedora: dnf install pkgconf-pkg-config | Debian: apt install pkg-config" command -v pkg-config
    need "GDB for Rust debugger integration tests" "Provide GDB with its DAP interpreter" gdb -nx -q -i dap </dev/null
    need "rust-gdb for Rust debugger integration tests" "Provide the Rust toolchain's rust-gdb wrapper" rust-gdb --version
    need "setsid for process runner tests" "Provide util-linux" /usr/bin/setsid --version
    need "Python for the scripted debug adapters" "Provide Python 3" python3 -I -c 'import json'
    need "Ninja for project integration tests" "Fedora: dnf install ninja-build | Debian: apt install ninja-build" command -v ninja
    need "Git for worktree operations, remotes and fixtures" "Provide the git executable" git --version
    need "OpenSSH for tests with another computer" "Fedora: dnf install openssh-clients openssh-server | Debian: apt install openssh-client openssh-server" \
        sh -c 'command -v ssh ssh-keygen && { [ -x /usr/sbin/sshd ] || [ -x /usr/bin/sshd ]; }'
    need "Podman for tests with containers" "Fedora: dnf install podman | Debian: apt install podman" \
        podman --version
    need "C compiler and linker (cc)" "Fedora: dnf install gcc | Debian: apt install build-essential" command -v cc
    # Libraries GPUI links against on Linux (X11 and Wayland back ends, text).
    for entry in \
        "xcb|libxcb-devel|libxcb1-dev" \
        "xkbcommon|libxkbcommon-devel|libxkbcommon-dev" \
        "xkbcommon-x11|libxkbcommon-x11-devel|libxkbcommon-x11-dev" \
        "wayland-client|wayland-devel|libwayland-dev" \
        "freetype2|freetype-devel|libfreetype-dev" \
        "fontconfig|fontconfig-devel|libfontconfig1-dev"; do
        IFS='|' read -r module fedora debian <<<"$entry"
        need "development files for $module" \
            "Fedora: dnf install $fedora | Debian: apt install $debian" \
            pkg-config --exists "$module"
    done
    ;;
ui)
    need "gdbus for desktop portal readiness" "Install glib2" command -v gdbus
    need "D-Bus for isolated system-picker tests" "Install dbus-daemon" command -v dbus-daemon
    need "desktop file chooser portal" "Install xdg-desktop-portal" test -x /usr/libexec/xdg-desktop-portal
    need "GTK system-picker backend for native tests" "Install xdg-desktop-portal-gtk" test -x /usr/libexec/xdg-desktop-portal-gtk
    if [ -n "${RETROWORK_E2E_DISPLAY:-}" ]; then
        echo "UI tests will use the X display in RETROWORK_E2E_DISPLAY ($RETROWORK_E2E_DISPLAY)."
    else
        need "a Wayland session to nest the test X server in (WAYLAND_DISPLAY is not set)" \
            "run inside a Wayland session, or set RETROWORK_E2E_DISPLAY to an X display, e.g. after: Xvfb :99 -screen 0 1280x860x24 &" \
            test -n "${WAYLAND_DISPLAY:-}"
        need "Xwayland (private X server for UI tests)" \
            "Fedora: dnf install xorg-x11-server-Xwayland | Debian: apt install xwayland" \
            command -v Xwayland
    fi
    # GPUI renders with Vulkan; a software implementation (Mesa lavapipe) is enough.
    need "a Vulkan driver (hardware, or Mesa lavapipe for software rendering)" \
        "Fedora: dnf install mesa-vulkan-drivers | Debian: apt install mesa-vulkan-drivers" \
        sh -c 'ls /usr/share/vulkan/icd.d/*.json /etc/vulkan/icd.d/*.json 2>/dev/null | grep -q .'
    ;;
*)
    echo "usage: scripts/prereqs.sh [build|ui]" >&2
    exit 2
    ;;
esac

if [ "$missing" -ne 0 ]; then
    echo "prereqs ($what): something is missing, see above. Nothing was installed." >&2
    exit 1
fi
echo "prereqs ($what): ok"
