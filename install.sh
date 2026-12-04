#!/bin/sh
# Installs eclipse-shell. Run it as the desktop user, from the checkout; the
# root steps go through doas or sudo. Safe to run again: it's also how an
# updated checkout reaches the machine.
#
#   ./install.sh              packages, build, root helper, restart the shell
#   ./install.sh --no-system  skip packages and the root helper (build only)
#
# The root helper (eclipse-priv) does the few things the shell needs root for:
# power profiles, the battery charge limit, the Wi-Fi radio and, on M5 Macs,
# joining networks through the N1 Wi-Fi device (eclipse-n1wifi). The user may
# run it, and only it, without a password.
#
# It also sets up the session: D-Bus, and a ConsoleKit session for every
# console login, which polkit needs before it lets a file manager mount a
# drive. Start the desktop with `dbus-run-session start-hyprland`.
#
# SPDX-License-Identifier: BSD-2-Clause
set -eu

repo=$(cd "$(dirname "$0")" && pwd)
system=1
for arg; do
	case "$arg" in
	--no-system) system=0 ;;
	*) echo "usage: $0 [--no-system]" >&2; exit 2 ;;
	esac
done
[ "$(id -u)" != 0 ] || { echo "install.sh: run this as your desktop user, not root" >&2; exit 1; }
user=$(id -un)
say() { printf '  %s\n' "$*"; }

if command -v doas >/dev/null 2>&1; then as_root=doas; else as_root=sudo; fi

# ---- packages ----------------------------------------------------------------

packages="gtk4 adwaita-icon-theme gtk4-layer-shell rust curl wallust papirus-icon-theme nerd-fonts-jetbrainsmono pipewire pipewire-spa-oss-ng wireplumber webp-pixbuf-loader awww hyprsunset mpv mpv-mpris yt-dlp dbus consolekit2 polkit bsdisks wf-recorder slurp grim wl-clipboard cliphist kcalc"
if [ $system -eq 1 ]; then
	# Ask for the password once, up front, so a missing tty fails here.
	if [ "$as_root" = sudo ] && ! sudo -v; then
		echo "install.sh: sudo needs a password; run this from a terminal" >&2
		exit 1
	fi
	missing=
	for p in $packages; do
		pkg info -q "$p" 2>/dev/null || missing="$missing $p"
	done
	if [ -n "$missing" ]; then
		say "installing packages:$missing"
		# shellcheck disable=SC2086
		$as_root pkg install -y $missing
	fi
fi

# ---- fonts pkg doesn't carry -------------------------------------------------

if ! fc-list 'Material Symbols Rounded' family | grep -q .; then
	fonts="$HOME/.local/share/fonts/eclipse-shell"
	mkdir -p "$fonts"
	say "fetching Material Symbols Rounded"
	fetch -q -o "$fonts/MaterialSymbolsRounded.ttf" \
		'https://raw.githubusercontent.com/google/material-design-icons/master/variablefont/MaterialSymbolsRounded%5BFILL,GRAD,opsz,wght%5D.ttf' ||
		say "could not fetch Material Symbols Rounded; glyphs will be missing"
	fc-cache -f "$fonts" >/dev/null 2>&1 || :
fi

# ---- cursor theme ------------------------------------------------------------

# With no "default" cursor theme Hyprland draws its built-in arrow for every
# shape, so clickable widgets never show a pointer. This theme keeps that
# arrow (data/cursors/default, its pixels from Hyprland's XCursorManager.cpp)
# and takes the other shapes from Adwaita. A theme already there is left alone.
cursors="$HOME/.local/share/icons/default"
if [ ! -e "$cursors/index.theme" ]; then
	mkdir -p "$cursors/cursors"
	printf '[Icon Theme]\nName=default\nComment=Hyprland arrow, Adwaita shapes\nInherits=Adwaita\n' >"$cursors/index.theme"
	cp "$repo/data/cursors/default" "$cursors/cursors/default"
	for n in left_ptr arrow top_left_arrow; do
		ln -sf default "$cursors/cursors/$n"
	done
fi

# ---- the shell ---------------------------------------------------------------

say "building eclipse-shell"
cargo install --quiet --path "$repo" --root "$HOME/.local"
# Updates (`eclipse-shell update`, the hub's Updates page) follow this
# checkout from the commit installed here.
rm -f "$HOME/.local/bin/eclipse-update"
mkdir -p "$HOME/.local/state/eclipse-shell"
printf '%s\n' "$repo" >"$HOME/.local/state/eclipse-shell/repo"
git -C "$repo" rev-parse HEAD >"$HOME/.local/state/eclipse-shell/installed" 2>/dev/null || :
# Eclipse's own apps (the hub, the wallpaper browser, the recorder) for any launcher, named
# "Eclipse ..." under the Eclipse mark. Full paths: ~/.local/bin need not be
# on the launcher's PATH.
apps="$HOME/.local/share/applications"
icons="$HOME/.local/share/icons/hicolor/scalable/apps"
mkdir -p "$apps" "$icons"
cp "$repo/data/icons/eclipse-shell.svg" "$icons/eclipse-shell.svg"
for app in EclipseHub EclipseWalls EclipseRecorder; do
	sed "s|^Exec=eclipse-shell|Exec=$HOME/.local/bin/eclipse-shell|" \
		"$repo/data/io.github.bjthompson805.$app.desktop" >"$apps/io.github.bjthompson805.$app.desktop"
done

# ---- markdown-writer ---------------------------------------------------------

# The notepad (Super+Alt+N). It ships Linux packages only, so it is built
# from its latest release tag. Offline or broken, the copy already in
# ~/.local/bin stays and the install goes on.
mw="${XDG_CACHE_HOME:-$HOME/.cache}/eclipse-shell/markdown-writer"
if [ -d "$mw/.git" ]; then
	git -C "$mw" fetch -q --tags || say "could not fetch markdown-writer"
else
	mkdir -p "$(dirname "$mw")"
	git clone -q https://github.com/bjthompson805/markdown-writer "$mw" || say "could not fetch markdown-writer"
fi
if [ -d "$mw/.git" ]; then
	tag=$(git -C "$mw" tag --sort=-v:refname | head -1)
	if [ "$(cat "$mw/.eclipse-installed" 2>/dev/null)" = "$tag" ] && [ -x "$HOME/.local/bin/markdown-writer" ]; then
		:
	elif say "building markdown-writer $tag" &&
		git -C "$mw" -c advice.detachedHead=false checkout -q "$tag" &&
		(cd "$mw" && cargo build -q --release --locked); then
		install -m 755 "$mw/target/release/markdown-writer" "$HOME/.local/bin/markdown-writer"
		mkdir -p "$HOME/.local/share/icons/hicolor/256x256/apps"
		install -m 644 "$mw/assets/icons/256x256/markdown-writer.png" "$HOME/.local/share/icons/hicolor/256x256/apps/markdown-writer.png"
		sed "s|^Exec=markdown-writer|Exec=$HOME/.local/bin/markdown-writer|" \
			"$mw/assets/markdown-writer.desktop" >"$apps/markdown-writer.desktop"
		printf '%s\n' "$tag" >"$mw/.eclipse-installed"
	else
		say "could not build markdown-writer $tag"
	fi
fi

# ---- ~/.local/bin on the user's PATH -----------------------------------------

# cargo installs eclipse-shell and its tools (and other apps put theirs) in
# ~/.local/bin, so put it on the PATH of the shells a terminal opens. Each file
# is written once and left alone after, so it can be edited or removed.
fish_conf="$HOME/.config/fish/conf.d/eclipse-path.fish"
if command -v fish >/dev/null 2>&1 && [ ! -e "$fish_conf" ]; then
	mkdir -p "$(dirname "$fish_conf")"
	cat >"$fish_conf" <<'EOF'
# Written by eclipse-shell's install.sh: programs installed for this user.
fish_add_path --global --path ~/.local/bin
EOF
	say "put ~/.local/bin on fish's PATH ($fish_conf)"
fi
# sh, bash and zsh login shells. The line checks the PATH itself, so a
# profile read twice doesn't add it twice.
for profile in "$HOME/.profile" "$HOME/.bash_profile" "$HOME/.zprofile"; do
	case $profile in
	"$HOME/.profile") ;;
	*) [ -f "$profile" ] || continue ;;  # only ones already in use
	esac
	if ! grep -qs 'eclipse-shell: ~/.local/bin' "$profile"; then
		printf '\n# eclipse-shell: ~/.local/bin on the PATH (added by its install.sh)\ncase ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) PATH="$HOME/.local/bin:$PATH"; export PATH ;; esac\n' >>"$profile"
		say "put ~/.local/bin on the PATH in $profile"
	fi
done

# ---- PulseAudio apps through PipeWire ----------------------------------------

# Pulse apps (browsers, mpv, GStreamer) reach PipeWire through pipewire-pulse,
# which the session starts a second after PipeWire. The real pulseaudio comes
# along as a dependency (wf-recorder, qt6-multimedia), and libpulse spawns it
# for any app that finds no server: one that starts in that second takes the
# socket, pipewire-pulse exits with "Address already in use", and Pulse apps
# play to pulseaudio's own default device, whatever the mixer is set to.
# Written once, and only when there is no client.conf: one already there is
# left alone.
pulse_conf="${XDG_CONFIG_HOME:-$HOME/.config}/pulse/client.conf"
if [ ! -e "$pulse_conf" ]; then
	mkdir -p "$(dirname "$pulse_conf")"
	cat >"$pulse_conf" <<'EOF'
# Written by eclipse-shell's install.sh. pipewire-pulse is the Pulse server;
# don't let an app spawn pulseaudio in its place.
autospawn = no
EOF
	say "turned off PulseAudio autospawn, so Pulse apps play through PipeWire ($pulse_conf)"
elif grep -qsE '^[[:space:]]*autospawn[[:space:]]*=[[:space:]]*(yes|true|on|1)' "$pulse_conf"; then
	say "$pulse_conf has autospawn on: pulseaudio may take the place of pipewire-pulse"
fi

# ---- root helper and boot script ---------------------------------------------

if [ $system -eq 1 ]; then
	say "installing the root helper"
	$as_root sh -s -- "$user" "$repo" "$HOME/.local/bin" <<'ROOT'
set -eu
user=$1
repo=$2
bin=$3
install -o root -g wheel -m 755 "$repo/system/eclipse-priv" /usr/local/libexec/eclipse-priv
# The N1 Wi-Fi ioctls (M5 Macs), which eclipse-priv runs as root. A root-owned
# copy: the one cargo built is the user's to change.
install -o root -g wheel -m 755 "$bin/eclipse-n1wifi" /usr/local/libexec/eclipse-n1wifi
install -o root -g wheel -m 755 "$repo/system/rc.d/eclipse_power" /usr/local/etc/rc.d/eclipse_power

# The sudo rule, checked before it goes live.
rule=/usr/local/etc/sudoers.d/eclipse-shell
if [ -d /usr/local/etc/sudoers.d ]; then
	printf '%s ALL=(root) NOPASSWD: /usr/local/libexec/eclipse-priv\n' "$user" >"$rule.new"
	chmod 440 "$rule.new"
	visudo -cf "$rule.new" >/dev/null
	mv -f "$rule.new" "$rule"
fi
# doas, if that's what this system uses.
if [ -f /usr/local/etc/doas.conf ] && ! grep -q 'eclipse-priv' /usr/local/etc/doas.conf; then
	printf 'permit nopass %s as root cmd /usr/local/libexec/eclipse-priv\n' "$user" >>/usr/local/etc/doas.conf
fi

# Find out whether there is a charge limit (again on every install: a newer
# kernel may have added one; only the "supported" setting changes).
/usr/local/libexec/eclipse-priv charge-limit probe || :
sysrc -q eclipse_power_enable=YES >/dev/null

# The session. Polkit lets a file manager mount a drive (through bsdisks)
# without a password only in an active local session, which ConsoleKit
# tracks; pam_ck_connector registers one for each console login.
sysrc -q dbus_enable=YES >/dev/null
if ! grep -q pam_ck_connector /etc/pam.d/login; then
	cp -p /etc/pam.d/login /etc/pam.d/login.pre-eclipse
	printf 'session\t\toptional\t/usr/local/lib/pam_ck_connector.so\n' >>/etc/pam.d/login
	echo "  added a ConsoleKit session to console logins (/etc/pam.d/login)"
fi

# The backlight: /dev/backlight is root:video 0660, and the brightness slider
# and keys run backlight(8) as the user. Applies from the next login.
if ! id -Gn "$user" | tr ' ' '\n' | grep -qx video; then
	pw groupmod video -m "$user"
	echo "  added $user to the video group (screen brightness); log out and back in for it to apply"
fi
ROOT
fi

# ---- start it with Hyprland --------------------------------------------------

# A config that doesn't mention eclipse-shell gets a drop-in that starts it
# (with the wallpaper daemon and PipeWire it relies on) and binds its main
# keys where a stock config leaves them free. Full paths: ~/.local/bin need
# not be on the compositor's PATH. A config that already runs it is left
# alone, so a hand-written setup stays as it is.
hypr="$HOME/.config/hypr"
bin="$HOME/.local/bin/eclipse-shell"
if ! grep -rqs --exclude='*.bak*' --exclude='*.pre-*' 'eclipse-shell' "$hypr"; then
	mkdir -p "$hypr"
	if [ -f "$hypr/hyprland.conf" ] && [ ! -f "$hypr/hyprland.lua" ]; then
		cp -p "$hypr/hyprland.conf" "$hypr/hyprland.conf.pre-eclipse"
		cat >>"$hypr/hyprland.conf" <<EOF

# eclipse-shell (added by its install.sh)
exec-once = test -S "\$XDG_RUNTIME_DIR/pipewire-0" || { pipewire & sleep 1; pipewire-pulse & }
exec-once = awww-daemon
exec-once = $bin
bind = SUPER, Space, exec, $bin toggle-launcher
bind = SUPER, D, exec, $bin toggle-sidebar-left
bind = SUPER ALT, D, exec, $bin toggle-sidebar-right
bind = SUPER, Tab, exec, $bin toggle-overview
bind = SUPER, Escape, exec, $bin toggle-power
bind = SUPER, comma, exec, $bin hub
bind = SUPER, K, exec, $bin hub keybinds
bind = SUPER, W, exec, $bin toggle-wallpapers
bind = SUPER ALT, W, exec, $bin wallpaper-next
bind = SUPER SHIFT, W, exec, $bin walls
EOF
		say "added eclipse-shell to Hyprland's startup (~/.config/hypr/hyprland.conf)"
	else
		cat >"$hypr/eclipse_shell.lua" <<EOF
-- eclipse-shell: start it with the session, and its main keys. Written by
-- eclipse-shell's install.sh; edit freely (install.sh won't touch it again).
local shell = "$bin"

hl.on("hyprland.start", function()
    -- no user service manager starts PipeWire, so the session does, unless
    -- its own runtime dir has one (a PipeWire started from ssh lives in
    -- another dir, out of the shell's reach); `test`, as exec reads a
    -- leading "[...]" as window rules
    hl.exec_cmd('test -S "\$XDG_RUNTIME_DIR/pipewire-0" || { pipewire & sleep 1; pipewire-pulse & }')
    hl.exec_cmd("awww-daemon")
    hl.exec_cmd(shell)
end)

hl.bind("SUPER + Space",      hl.dsp.exec_cmd(shell .. " toggle-launcher"))
hl.bind("SUPER + D",          hl.dsp.exec_cmd(shell .. " toggle-sidebar-left"))
hl.bind("SUPER + ALT + D",    hl.dsp.exec_cmd(shell .. " toggle-sidebar-right"))
hl.bind("SUPER + Tab",        hl.dsp.exec_cmd(shell .. " toggle-overview"))
hl.bind("SUPER + Escape",     hl.dsp.exec_cmd(shell .. " toggle-power"))
hl.bind("SUPER + comma",      hl.dsp.exec_cmd(shell .. " hub"))
hl.bind("SUPER + K",          hl.dsp.exec_cmd(shell .. " hub keybinds"))
hl.bind("SUPER + W",          hl.dsp.exec_cmd(shell .. " toggle-wallpapers"))
hl.bind("SUPER + ALT + W",    hl.dsp.exec_cmd(shell .. " wallpaper-next"))
hl.bind("SUPER + SHIFT + W",  hl.dsp.exec_cmd(shell .. " walls"))

-- what the hub (Super + ,) changes in Hyprland: options, startup commands,
-- window rules. it writes eclipse.lua on the first change; probe for it, as
-- Hyprland shows even a pcall'd require of a missing module as a config error
if package.searchpath == nil or package.searchpath("eclipse", package.path) then
    pcall(require, "eclipse")
end
EOF
		if [ -f "$hypr/hyprland.lua" ]; then
			cp -p "$hypr/hyprland.lua" "$hypr/hyprland.lua.pre-eclipse"
			printf '\n-- eclipse-shell (added by its install.sh)\nrequire("eclipse_shell")\n' >>"$hypr/hyprland.lua"
		else
			printf -- '-- eclipse-shell (added by its install.sh)\nrequire("eclipse_shell")\n' >"$hypr/hyprland.lua"
		fi
		say "added eclipse-shell to Hyprland's startup (~/.config/hypr/eclipse_shell.lua)"
	fi
fi

# ---- screenshot keys ---------------------------------------------------------

# Print takes a screenshot of a region or window, Shift+Print of a monitor.
# They live in eclipse_capture.lua, which the screenshot toolbar's gear
# rewrites. Written once, for a Lua config, and only when nothing in it binds
# Print already: an existing bind is never doubled up or replaced.
capture="$hypr/eclipse_capture.lua"
if [ -f "$hypr/hyprland.lua" ] && [ ! -f "$capture" ]; then
	if grep -rqsE --include='*.lua' --exclude='*.bak*' --exclude='*.pre-*' '^[^-]*hl\.bind\("([A-Z]+ \+ )*Print"' "$hypr"; then
		say "Print is bound in your Hyprland config already; screenshot keys not added (run $bin screenshot)"
	else
		cat >"$capture" <<EOF
-- eclipse-shell screenshot keys. Written by install.sh; the screenshot
-- toolbar's gear rewrites the first bind when you record a new key.
hl.bind("Print", hl.dsp.exec_cmd("$bin screenshot"))
hl.bind("SHIFT + Print", hl.dsp.exec_cmd("$bin screenshot monitor"))
EOF
		cp -p "$hypr/hyprland.lua" "$hypr/hyprland.lua.pre-capture"
		printf '\n-- eclipse-shell screenshot keys (added by its install.sh)\nrequire("eclipse_capture")\n' >>"$hypr/hyprland.lua"
		say "bound Print and Shift+Print to the screenshot tool (~/.config/hypr/eclipse_capture.lua)"
	fi
fi

# ---- brightness keys ---------------------------------------------------------

# XF86MonBrightnessUp/Down (Fn+F2/F1 on a Mac). Hyprland's stock config runs
# brightnessctl for them, which is Linux-only; those binds are commented out
# and eclipse_brightness.lua sends the keys to the shell, which steps the
# panel through backlight(8) and shows the OSD. Written once, and only when
# nothing but brightnessctl binds the keys: a bind of the user's own is kept.
bright="$hypr/eclipse_brightness.lua"
stock_bright='^hl\.bind\("XF86MonBrightness(Up|Down)".*brightnessctl'
if [ -f "$hypr/hyprland.lua" ] && [ ! -f "$bright" ]; then
	if grep -rhsE --include='*.lua' --exclude='*.bak*' --exclude='*.pre-*' '^[^-]*hl\.bind\("XF86MonBrightness(Up|Down)"' "$hypr" | grep -vqE "$stock_bright"; then
		say "the brightness keys are bound in your Hyprland config already; left as they are (run $bin brightness up|down)"
	else
		cat >"$bright" <<EOF
-- eclipse-shell brightness keys. Written by install.sh; edit freely.
hl.bind("XF86MonBrightnessUp",   hl.dsp.exec_cmd("$bin brightness up"),   { locked = true, repeating = true })
hl.bind("XF86MonBrightnessDown", hl.dsp.exec_cmd("$bin brightness down"), { locked = true, repeating = true })
EOF
		cp -p "$hypr/hyprland.lua" "$hypr/hyprland.lua.pre-brightness"
		sed -i '' -E "s/($stock_bright)/-- \\1/" "$hypr/hyprland.lua"
		printf '\n-- eclipse-shell brightness keys (added by its install.sh)\nrequire("eclipse_brightness")\n' >>"$hypr/hyprland.lua"
		say "bound the brightness keys to the shell (~/.config/hypr/eclipse_brightness.lua)"
	fi
fi

# ---- app keys ----------------------------------------------------------------

# Super+Alt+C opens KCalc and Super+Alt+N markdown-writer (Alt is Option on
# a Mac keyboard), both floating and centred. Written once, for a Lua config,
# and only when nothing in it binds either key already.
appkeys="$hypr/eclipse_apps.lua"
if [ -f "$hypr/hyprland.lua" ] && [ ! -f "$appkeys" ]; then
	if grep -rqsE --include='*.lua' --exclude='*.bak*' --exclude='*.pre-*' '^[^-]*hl\.bind\(("SUPER \+ ALT|mod \.\. " \+ ALT|mainMod \.\. " \+ ALT) \+ [CN]"' "$hypr"; then
		say "Super+Alt+C or Super+Alt+N is bound in your Hyprland config already; app keys not added"
	else
		cat >"$appkeys" <<EOF
-- Apps. Written by eclipse-shell's install.sh; edit freely.
hl.bind("SUPER + ALT + C", hl.dsp.exec_cmd("kcalc"))                               -- calculator (KCalc)
hl.bind("SUPER + ALT + N", hl.dsp.exec_cmd("$HOME/.local/bin/markdown-writer"))  -- notepad (markdown-writer)

hl.window_rule({
    name   = "float-kcalc",
    match  = { class = "org.kde.kcalc" },
    float  = true,
    size   = { 340, 460 },
    center = true,
})

hl.window_rule({
    name   = "float-markdown-writer",
    match  = { class = "markdown-writer" },
    float  = true,
    size   = { 700, 500 },
    center = true,
})
EOF
		cp -p "$hypr/hyprland.lua" "$hypr/hyprland.lua.pre-appkeys"
		printf '\n-- eclipse-shell app keys (added by its install.sh)\nrequire("eclipse_apps")\n' >>"$hypr/hyprland.lua"
		say "bound Super+Alt+C to KCalc and Super+Alt+N to markdown-writer (~/.config/hypr/eclipse_apps.lua)"
	fi
fi

# ---- restart a running shell -------------------------------------------------

# The running shell is whoever holds its D-Bus name: the first command run
# becomes it, so its command line can be `eclipse-shell toggle-launcher`
# as well as the bare binary, and matching processes missed it or killed
# the wrong ones. `eclipse-shell quit` asks it to go, whatever started it;
# the hub, Walls and this update are apps of their own and stay.
app_id=io.github.bjthompson805.EclipseShell
shell_running() {
	dbus-send --session --print-reply --dest=org.freedesktop.DBus \
	    /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner \
	    "string:$app_id" 2>/dev/null | grep -q 'boolean true'
}
if shell_running; then
	say "restarting eclipse-shell"
	"$bin" quit || :
	# Until the old one has let go of its name, a new one would only hand
	# it the command line. 5 s at most.
	n=0
	while shell_running && [ $n -lt 50 ]; do
		sleep 0.1
		n=$((n + 1))
	done
	daemon -f "$HOME/.local/bin/eclipse-shell"
elif [ -n "${WAYLAND_DISPLAY:-}" ]; then
	daemon -f "$HOME/.local/bin/eclipse-shell"
fi

echo "eclipse-shell is installed at ~/.local/bin/eclipse-shell"
