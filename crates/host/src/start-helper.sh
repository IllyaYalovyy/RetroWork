# Runs the helper where the project is, and asks for it first if this version was never there.
#
# It is sent as one line without these comments, so each command ends with a semicolon.
# Any login shell can be the first one that reads it, so it has no single quotes, no
# backslashes and no exclamation marks.
#
# Before it come the function `known`, which prints the name of the helper for a kind of
# computer, the words `mark`, `wanted` and `failed`, and the arguments of the helper.

say() { echo; echo "$mark$1"; };
fail() { say "$failed$1"; exit 1; };

kind=$(uname -sm);
name=$(known "$kind");
[ "$name" ] || fail "RetroWork has no helper for $kind. With --all-helpers, scripts/install.sh installs those for Linux on x86_64 and aarch64.";

# In many containers the user has no home folder. The other one can be used by all, so what
# is there under this name has to belong to this user.
folder="${XDG_CACHE_HOME:-$HOME/.cache}/retrowork";
[ -x "$folder/$name" ] || { (umask 077; mkdir -p "$folder") 2> /dev/null && [ -w "$folder" ]; } || {
    other="${TMPDIR:-/tmp}/retrowork-$(id -u)";
    (umask 077; mkdir "$other") 2> /dev/null;
    [ -h "$other" ] || { [ -O "$other" ] && [ -w "$other" ] && folder="$other"; };
};
helper="$folder/$name";

# The size comes as a line before the program.
copy() {
    read -r size && umask 077 && mkdir -p "$folder" && head -c "$size" > "$helper.$$" &&
    [ "$(wc -c < "$helper.$$")" -eq "$size" ] && chmod 700 "$helper.$$" &&
    mv -f "$helper.$$" "$helper";
};
[ -x "$helper" ] || {
    say "$wanted$kind";
    why=$(copy 2>&1) || {
        rm -f "$helper.$$";
        fail "the helper cannot be copied into $folder${why:+: $why}";
    };
};
exec "$helper" "$@"
