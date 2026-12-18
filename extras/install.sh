#!/bin/sh
# Installs the driftwm example setup. README.md says what it does.
set -eu

# The two EXTRAS_FLOTSAM_* variables override these, for a local clone in a test.
repo=${EXTRAS_FLOTSAM_REPO:-https://github.com/malbiruk/flotsam}
ref=${EXTRAS_FLOTSAM_REF:-v0.1.0}

usage() {
    echo "Usage: $0 [--island | --no-island]"
    echo "Installs the driftwm example setup into ~/.config."
    echo "  --island     also build and install flotsam, the island with a control center"
    echo "  --no-island  leave flotsam out, and don't ask about it"
}

island=ask
case "$*" in
    "") ;;
    --island) island=yes ;;
    --no-island) island=no ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac

if [ "$(id -u)" -eq 0 ]; then
    echo "Run it as your own user: it asks for sudo itself where it needs it." >&2
    exit 1
fi

src=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
config=${XDG_CONFIG_HOME:-$HOME/.config}
state=${XDG_STATE_HOME:-$HOME/.local/state}/driftwm-extras
cache=${XDG_CACHE_HOME:-$HOME/.cache}/driftwm-extras
stamp=$(date +%Y%m%d-%H%M%S)
failed=0

family=other
if [ -r /etc/os-release ]; then
    case $(. /etc/os-release && echo " ${ID:-} ${ID_LIKE:-} ") in
        *" fedora "*) family=fedora ;;
        *" arch "*) family=arch ;;
        *" debian "* | *" ubuntu "*) family=debian ;;
        *" suse "* | *" opensuse "*) family=suse ;;
    esac
fi

have() { command -v "$1" >/dev/null 2>&1; }

have_any() {
    for program; do
        have "$program" && return 0
    done
    return 1
}

if ! have cmp; then
    echo "install.sh needs cmp, from the diffutils package." >&2
    exit 1
fi

# place FILE DEST copies FILE to DEST under $config. A copy kept under $state
# lets a later run tell a file you edited from one it may update.
place() {
    from=$src/$1
    to=$config/$2
    record=$state/installed/$2
    bak=
    if [ ! -e "$to" ] && [ ! -L "$to" ]; then
        install_file
    elif cmp -s "$from" "$to"; then
        keep_record
    elif [ ! -e "$record" ]; then
        bak=$to.$stamp.bak
        n=1
        while [ -e "$bak" ] || [ -L "$bak" ]; do
            bak=$to.$stamp-$n.bak
            n=$((n + 1))
        done
        mv -- "$to" "$bak"
        install_file
        echo "Moved your $2 to ${bak##*/}"
    elif [ -f "$to" ] && [ ! -L "$to" ] && cmp -s "$to" "$record"; then
        install_file
        echo "Updated $2"
    elif ! cmp -s "$from" "$record"; then
        cp -- "$from" "$to.new"
        keep_record
        echo "Kept your edited $2. The new one is $2.new"
    fi
}

# Through a file beside it, so that an interrupted run leaves no half file.
install_file() {
    mkdir -p -- "${to%/*}"
    rm -f -- "$to.part"
    cp -- "$from" "$to.part"
    mv -f -- "$to.part" "$to"
    keep_record
}

keep_record() {
    mkdir -p -- "${record%/*}"
    cp -f -- "$from" "$record"
}

# keep_background OLD NEW puts the [background] of OLD in place of the one in NEW,
# or the default background if OLD has none.
keep_background() {
    awk '
        { header = /^[ \t]*\[[ \t]*background[ \t]*\]/ }
        /^[ \t]*\[/ || FNR == 1 { inside = header }
        { setting = inside && NF && $1 !~ /^#/ }
        FILENAME == ARGV[1] { if (setting) old = old $0 "\n"; next }
        header { printf "%s", old ? old : "[background]\ntype = \"default\"\n" }
        !setting
    ' "$1" "$2" >"$2.part"
    mv -f -- "$2.part" "$2"
}

island_pinned() {
    [ -x /usr/bin/flotsam ] && [ "$(cat "$state/flotsam-ref" 2>/dev/null)" = "$ref" ]
}

# Called in an if, where set -e is off: each step returns on failure itself.
build_island() {
    if [ -e /run/ostree-booted ]; then
        echo "flotsam can't be installed on this system: its /usr is read-only."
        return 1
    fi
    if [ ! -t 0 ]; then
        echo "flotsam needs a terminal: its installer asks for your password."
        return 1
    fi
    if ! have git; then
        echo "flotsam needs git first."
        return 1
    fi
    # The folder of an earlier version stays until this one is here: its
    # install.sh also uninstalls.
    dir=$cache/flotsam
    rm -rf -- "$dir.new" || return 1
    git init -q "$dir.new" || return 1
    git -C "$dir.new" fetch -q --depth 1 "$repo" "$ref" || return 1
    git -C "$dir.new" checkout -q FETCH_HEAD || return 1
    rm -rf -- "$dir" || return 1
    mv -- "$dir.new" "$dir" || return 1
    # Before the island's first start, which opens its settings app if it finds
    # none. Not over yours, nor over Tide Island's: flotsam moves those over then.
    if [ ! -e "$config/flotsam" ] && [ ! -L "$config/flotsam" ] &&
        [ ! -e "$config/tide-island" ]; then
        mkdir -p "$config/flotsam" || return 1
        cp -- "$src/flotsam/userconfig.json" "$src/flotsam/colors.json" "$config/flotsam/" || return 1
    fi
    # Extras asked already, so --yes.
    (cd "$dir" && ./install.sh --yes --clean-build-deps) || return 1
    mkdir -p "$state" || return 1
    echo "$ref" >"$state/flotsam-ref" || return 1
}

package() {
    case $family:$1 in
        *:wl-copy) echo wl-clipboard ;;
        *:wpctl) echo wireplumber ;;
        debian:notify-send) echo libnotify-bin ;;
        suse:notify-send) echo libnotify-tools ;;
        *:notify-send) echo libnotify ;;
        debian:mako) echo mako-notifier ;;
        arch:GTK*) echo python-gobject gtk4 ;;
        debian:GTK*) echo python3-gi gir1.2-gtk-4.0 librsvg2-common ;;
        suse:GTK*) echo python3-gobject typelib-1_0-Gtk-4_0 glycin-loaders ;;
        *:GTK*) echo python3-gobject gtk4 gobject-introspection ;;
        *) echo "$1" ;;
    esac
}

packages=
need() {
    [ -n "$packages" ] || printf '\nThese programs are missing:\n'
    printf '  %-18s %s\n' "$1" "$2"
    packages="$packages $(package "$1")"
}

echo "Installing the driftwm example setup into $config"
cd "$src"
for file in shortcuts.svg swaylock.conf scripts/* wallpapers/* wallpapers/*/*; do
    if [ -f "$file" ]; then
        place "$file" "driftwm/$file"
    fi
done
place fuzzel/fuzzel.ini fuzzel/fuzzel.ini
# Last, because a running driftwm loads it at once, and its wallpaper with it.
place config.toml driftwm/config.toml
config_bak=$bak
if [ -f "$config_bak" ]; then
    keep_background "$config_bak" "$config/driftwm/config.toml"
    echo "The new config.toml has the [background] of the old one, or the dot grid if"
    echo "there was none."
fi

case $family in
    fedora | arch) ;;
    *) [ "$island" = yes ] || island=no ;;
esac
if [ "$island" = ask ] && [ -t 0 ] && [ ! -e /run/ostree-booted ] && ! island_pinned &&
    { [ ! -x /usr/bin/flotsam ] || [ -e "$state/flotsam-ref" ]; }; then
    cat <<EOF

flotsam is a small island at the top of the screen with a control center and
notifications, a separate project under GPL-3.0: $repo
Its installer builds it from source, which takes several minutes. It uses sudo to
install packages, and itself into /usr. Tried on Fedora 45 and Arch Linux.
EOF
    printf 'Install flotsam? [y/N] '
    read -r answer || answer=
    case $answer in
        [yY]*) island=yes ;;
    esac
fi

if [ "$island" = yes ]; then
    if island_pinned; then
        echo "flotsam is up to date."
    elif ! build_island; then
        echo "The flotsam step failed. To try again: ./install.sh --island"
        failed=1
    fi
fi

have fuzzel || need fuzzel "the launcher"
have jq || need jq "search, on Super+D"
have swaylock || need swaylock "the lock screen"
have swayidle || need swayidle "lock before sleep"
have wl-copy || need wl-copy "screenshots to the clipboard"
have grim || need grim "screenshots"
have slurp || need slurp "screenshots of a region"
have wpctl || need wpctl "volume keys"
have brightnessctl || need brightnessctl "brightness keys"
have playerctl || need playerctl "media keys"
have notify-send || need notify-send "the low-battery alert"
python3 -c 'import gi; gi.require_version("Gtk", "4.0"); from gi.repository import Gtk' 2>/dev/null ||
    need "GTK 4 for Python" "the sheet of shortcuts"
[ -x /usr/bin/flotsam ] || have_any mako swaync dunst fnott ||
    need mako "notifications"
have_any foot alacritty ptyxis kitty wezterm gnome-terminal konsole ||
    need foot "a terminal, on Super+Return"

if [ -n "$packages" ]; then
    case $family in
        fedora) if [ -e /run/ostree-booted ]; then command="rpm-ostree install"; else command="sudo dnf install"; fi ;;
        arch) command="sudo pacman -S --needed" ;;
        debian) command="sudo apt install" ;;
        suse) command="sudo zypper install" ;;
        *) command= ;;
    esac
    if [ -n "$command" ]; then
        echo "Install them with:"
        echo "  $command$packages"
    else
        echo "Look for these packages:$packages"
    fi
fi

if have driftwm; then
    output=$(driftwm --check-config --config "$config/driftwm/config.toml" 2>&1) || :
    if [ "$output" != "Config OK" ]; then
        printf '\ndriftwm reports a problem in config.toml:\n%s\n' "$output"
        echo "If it isn't from a line of yours, this setup may need a newer driftwm: take both"
        echo "from the same version."
    fi
fi

if [ -n "$config_bak" ] && [ -e "$config/driftwm/quickshell/shell.qml" ]; then
    echo
    echo "The new config.toml doesn't start the dashboard of the earlier extras. Its"
    echo "files are still in $config/driftwm/quickshell. To go back to it:"
    echo "  mv \"$config_bak\" \"$config/driftwm/config.toml\""
fi

echo
echo "Log out and back in to driftwm. Super+A goes home, where the sheet of shortcuts is."
if [ "$config" != "$HOME/.config" ]; then
    echo "config.toml and the scripts look for their files in ~/.config/driftwm, not"
    echo "in $config/driftwm: change those paths."
fi
exit "$failed"
