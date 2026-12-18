#!/bin/sh
# Installs eclipse-shell. Run it as the desktop user, from the checkout; the
# root steps go through doas or sudo. Safe to run again: it's also how an
# updated checkout reaches the machine.
#
#   ./install.sh              packages, build, root helper, restart the shell
#   ./install.sh --no-system  skip packages and the root helper (build only)
#
# The root helper (eclipse-shell-priv) does the few things the shell needs root for:
# power profiles, the battery charge limit, the Wi-Fi radio (on M5 Macs,
# joining networks through the N1 Wi-Fi device), Bluetooth and installing the
# tools the shell runs. The user may run it, and only it, without a password.
# It keeps its settings in /var/db/eclipse-shell/.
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
hypr="$HOME/.config/hypr"

# ---- apps on keys ------------------------------------------------------------

# An app installed to open from a key (KCalc on Super+Alt+C, markdown-writer
# on Super+Alt+N) is installed only when that key can open it: the Hyprland
# config is Lua, where install.sh binds app keys, and the key is free or
# already opens the app. A key the config binds to something else keeps its
# bind, and the app it would have opened isn't installed.

# The rest of each line of the Lua config that binds a key, given as
# "SUPER + ALT + C": the action and any comment. Nothing when it's free. Keys
# match whatever their modifiers' order and case, and through string locals
# such as the stock config's `local mainMod = "SUPER"`.
key_binds() {
	[ -d "$hypr" ] || return 0
	find "$hypr" -name '*.lua' ! -name '*.bak*' ! -name '*.pre-*' -exec awk -v want="$1" '
	function trim(s) { gsub(/^[ \t]+|[ \t]+$/, "", s); return s }
	# A chord as "SUPER CTRL ALT SHIFT KEY", the modifiers in that order.
	function chord(s,   n, part, i, p, mods, key) {
		n = split(toupper(s), part, "+")
		for (i = 1; i <= n; i++) {
			p = trim(part[i])
			if (p == "MOD4") p = "SUPER"
			if (p == "MOD1") p = "ALT"
			if (p == "CONTROL") p = "CTRL"
			if (p ~ /^(SUPER|CTRL|ALT|SHIFT)$/) mods[p] = 1
			else if (p != "") key = p
		}
		return ("SUPER" in mods ? "SUPER " : "") ("CTRL" in mods ? "CTRL " : "") ("ALT" in mods ? "ALT " : "") ("SHIFT" in mods ? "SHIFT " : "") key
	}
	BEGIN { want = chord(want) }
	FNR == 1 { split("", vars) }
	{ line = trim($0) }
	line ~ /^--/ { next }
	line ~ /^local [A-Za-z_][A-Za-z0-9_]* *= *"[^"]*"/ {
		name = substr(line, 7); sub(/ *=.*/, "", name)
		value = line; sub(/^[^"]*"/, "", value); sub(/".*/, "", value)
		vars[name] = value
		next
	}
	(at = index(line, "hl.bind(")) == 0 { next }
	{
		args = substr(line, at + 8)
		# The key is the first argument: up to a comma outside quotes.
		quote = ""
		for (i = 1; i <= length(args); i++) {
			c = substr(args, i, 1)
			if (quote != "") { if (c == quote) quote = "" }
			else if (c == "\"" || c == "\047") quote = c
			else if (c == ",") break
		}
		n = split(substr(args, 1, i - 1), part, /\.\./)
		spelled = ""
		for (j = 1; j <= n; j++) {
			p = trim(part[j])
			if (p ~ /^["\047]/) spelled = spelled substr(p, 2, length(p) - 2)
			else if (p in vars) spelled = spelled vars[p]
			else spelled = spelled "?"  # a loop variable
		}
		if (chord(spelled) == want) print substr(args, i + 1)
	}' {} +
}

# Whether the app `command` may go on `key`; says why not when it may not.
# $3 names the key and $4 the app, for that.
key_opens() {
	if [ ! -f "$hypr/hyprland.lua" ] && [ -f "$hypr/hyprland.conf" ]; then
		say "$4 not installed: install.sh binds app keys only in a Lua Hyprland config"
		return 1
	fi
	bound=$(key_binds "$1")
	[ -n "$bound" ] || return 0
	if ! printf '%s\n' "$bound" | grep -qF -- "$2"; then
		say "$4 not installed: $3 is bound in your Hyprland config already"
		return 1
	fi
}
# The line binding `key` to the Lua `action`, when nothing in the config
# binds that key yet; else nothing, and it says so (on stderr, as callers
# take the line from stdout).
bind_free() {
	if [ -n "$(key_binds "$1")" ]; then
		say "$1 is bound in your Hyprland config already; left as it is" >&2
	else
		printf 'hl.bind(%-20s %s)\n' "\"$1\"," "$2"
	fi
}

kcalc=0
key_opens "SUPER + ALT + C" kcalc Super+Alt+C KCalc && kcalc=1
markdown_writer=0
key_opens "SUPER + ALT + N" "$HOME/.local/bin/markdown-writer" Super+Alt+N markdown-writer && markdown_writer=1

# ---- packages ----------------------------------------------------------------

packages="gtk4 adwaita-icon-theme gtk4-layer-shell rust curl wallust papirus-icon-theme nerd-fonts-jetbrainsmono pipewire pipewire-spa-oss-ng wireplumber webp-pixbuf-loader awww hyprsunset mpv mpv-mpris yt-dlp dbus consolekit2 polkit bsdisks ffmpeg pulseaudio slurp grim wl-clipboard cliphist"
[ $kcalc -eq 0 ] || packages="$packages kcalc"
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
# One build makes the shell and its root helper; only the shell goes in
# ~/.local/bin (the helper is installed root-owned, below).
build="$repo/target/release"
cargo build --quiet --release --manifest-path "$repo/Cargo.toml" --target-dir "$repo/target"
mkdir -p "$HOME/.local/bin"
install -m 755 "$build/eclipse-shell" "$HOME/.local/bin/eclipse-shell"
# Updates (`eclipse-shell update`, the hub's Updates page) follow this
# checkout from the commit installed here.
rm -f "$HOME/.local/bin/eclipse-update"
mkdir -p "$HOME/.local/state/eclipse-shell"
printf '%s\n' "$repo" >"$HOME/.local/state/eclipse-shell/repo"
git -C "$repo" rev-parse HEAD >"$HOME/.local/state/eclipse-shell/installed" 2>/dev/null || :
# Eclipse Shell's own apps (the hub, the wallpaper browser, the recorder) for any launcher,
# named "Eclipse Shell ..." under the Eclipse Shell mark. Full paths: ~/.local/bin need not be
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

# The notepad (Super+Alt+N), when that key can open it (see "apps on keys").
# It ships Linux packages only, so it is built from its latest release tag.
# Offline or broken, the copy already in ~/.local/bin stays and the install
# goes on.
mw="${XDG_CACHE_HOME:-$HOME/.cache}/eclipse-shell/markdown-writer"
if [ $markdown_writer -eq 0 ]; then
	:
elif [ -d "$mw/.git" ]; then
	git -C "$mw" fetch -q --tags || say "could not fetch markdown-writer"
else
	mkdir -p "$(dirname "$mw")"
	git clone -q https://github.com/bjthompson805/markdown-writer "$mw" || say "could not fetch markdown-writer"
fi
if [ $markdown_writer -eq 1 ] && [ -d "$mw/.git" ]; then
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

# eclipse-shell is installed (and other apps put theirs) in
# ~/.local/bin, so put it on the PATH of the shells a terminal opens. Each file
# is written once and left alone after, so it can be edited or removed.
fish_conf="$HOME/.config/fish/conf.d/eclipse-shell-path.fish"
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
# along for its pactl and parec (the recorder's audio) and as a dependency
# (qt6-multimedia), and libpulse spawns it for any app that finds no
# server: one that starts in that second takes the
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
	$as_root sh -s -- "$user" "$repo" "$build" <<'ROOT'
set -eu
user=$1
repo=$2
build=$3
# A root-owned copy: the one cargo built is the user's to change.
install -o root -g wheel -m 755 "$build/eclipse-shell-priv" /usr/local/libexec/eclipse-shell-priv
install -o root -g wheel -m 755 "$repo/system/rc.d/eclipse_shell_power" /usr/local/etc/rc.d/eclipse_shell_power

# The sudo rule, checked before it goes live.
rule=/usr/local/etc/sudoers.d/eclipse-shell
if [ -d /usr/local/etc/sudoers.d ]; then
	printf '%s ALL=(root) NOPASSWD: /usr/local/libexec/eclipse-shell-priv\n' "$user" >"$rule.new"
	chmod 440 "$rule.new"
	visudo -cf "$rule.new" >/dev/null
	mv -f "$rule.new" "$rule"
fi
# doas, if that's what this system uses.
if [ -f /usr/local/etc/doas.conf ] && ! grep -q 'eclipse-shell-priv' /usr/local/etc/doas.conf; then
	printf 'permit nopass %s as root cmd /usr/local/libexec/eclipse-shell-priv\n' "$user" >>/usr/local/etc/doas.conf
fi

# Find out whether there is a charge limit (again on every install: a newer
# kernel may have added one; only the "supported" setting changes).
/usr/local/libexec/eclipse-shell-priv charge-limit probe || :
sysrc -q eclipse_shell_power_enable=YES >/dev/null

# The session. Polkit lets a file manager mount a drive (through bsdisks)
# without a password only in an active local session, which ConsoleKit
# tracks; pam_ck_connector registers one for each console login.
sysrc -q dbus_enable=YES >/dev/null
if ! grep -q pam_ck_connector /etc/pam.d/login; then
	cp -p /etc/pam.d/login /etc/pam.d/login.pre-eclipse-shell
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

# A config that doesn't mention eclipse-shell gets a drop-in,
# eclipse_shell.lua, that starts it (with the wallpaper daemon and PipeWire
# it relies on) and binds its keys, the screenshot, brightness, volume,
# lock and app keys,
# each where the config leaves it free. Full paths: ~/.local/bin need not be
# on the compositor's PATH. A config that already runs it is left alone, so
# a hand-written setup stays as it is.
bin="$HOME/.local/bin/eclipse-shell"
if ! grep -rqs --exclude='*.bak*' --exclude='*.pre-*' 'eclipse-shell' "$hypr"; then
	mkdir -p "$hypr"
	if [ -f "$hypr/hyprland.conf" ] && [ ! -f "$hypr/hyprland.lua" ]; then
		cp -p "$hypr/hyprland.conf" "$hypr/hyprland.conf.pre-eclipse-shell"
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
		# Every key is bound only when nothing in the config binds it yet, so
		# a key of the user's own is never doubled up or replaced. All
		# checked before eclipse_shell.lua exists, so it doesn't see itself.
		shell_keys=$(
			bind_free "SUPER + Space"     'hl.dsp.exec_cmd(shell .. " toggle-launcher")'
			bind_free "SUPER + D"         'hl.dsp.exec_cmd(shell .. " toggle-sidebar-left")'
			bind_free "SUPER + ALT + D"   'hl.dsp.exec_cmd(shell .. " toggle-sidebar-right")'
			bind_free "SUPER + Tab"       'hl.dsp.exec_cmd(shell .. " toggle-overview")'
			bind_free "SUPER + Escape"    'hl.dsp.exec_cmd(shell .. " toggle-power")'
			bind_free "SUPER + comma"     'hl.dsp.exec_cmd(shell .. " hub")'
			bind_free "SUPER + K"         'hl.dsp.exec_cmd(shell .. " hub keybinds")'
			bind_free "SUPER + W"         'hl.dsp.exec_cmd(shell .. " toggle-wallpapers")'
			bind_free "SUPER + ALT + W"   'hl.dsp.exec_cmd(shell .. " wallpaper-next")'
			bind_free "SUPER + SHIFT + W" 'hl.dsp.exec_cmd(shell .. " walls")'
		)
		# Print takes a screenshot of a region or window, Shift+Print of a
		# monitor. Super+Alt+S does Print's, for keyboards without it (a Mac's);
		# the stock config binds Super+S and Super+Shift+S to its scratchpad.
		shot_keys=$(
			bind_free "Print"           'hl.dsp.exec_cmd(shell .. " screenshot")'
			bind_free "SUPER + ALT + S" 'hl.dsp.exec_cmd(shell .. " screenshot")'
			bind_free "SHIFT + Print"   'hl.dsp.exec_cmd(shell .. " screenshot monitor")'
		)
		# XF86MonBrightnessUp/Down (Fn+F2/F1 on a Mac). The stock config runs
		# brightnessctl for them, which is Linux-only; those binds are
		# commented out, and these send the keys to the shell, which steps the
		# panel through backlight(8) and shows the OSD. Not when a bind of the
		# user's own has them.
		stock_bright='^hl\.bind\("XF86MonBrightness(Up|Down)".*brightnessctl'
		bright_keys=
		if { key_binds XF86MonBrightnessUp; key_binds XF86MonBrightnessDown; } | grep -qv brightnessctl; then
			say "XF86MonBrightnessUp/Down are bound in your Hyprland config already; left as they are"
		else
			bright_keys='hl.bind("XF86MonBrightnessUp",   hl.dsp.exec_cmd(shell .. " brightness up"),   { locked = true, repeating = true })
hl.bind("XF86MonBrightnessDown", hl.dsp.exec_cmd(shell .. " brightness down"), { locked = true, repeating = true })'
		fi
		# The volume keys. The stock config runs wpctl for them, which works
		# but shows nothing; those binds are commented out, and these send the
		# keys to the shell, which runs the same wpctl and shows the OSD. Not
		# when a bind of the user's own has them.
		stock_volume='^hl\.bind\("XF86Audio(RaiseVolume|LowerVolume|Mute)".*wpctl'
		volume_keys=
		if { key_binds XF86AudioRaiseVolume; key_binds XF86AudioLowerVolume; key_binds XF86AudioMute; } | grep -qv wpctl; then
			say "XF86AudioRaiseVolume/LowerVolume/Mute are bound in your Hyprland config already; left as they are"
		else
			volume_keys='hl.bind("XF86AudioRaiseVolume", hl.dsp.exec_cmd(shell .. " volume up"),   { locked = true, repeating = true })
hl.bind("XF86AudioLowerVolume", hl.dsp.exec_cmd(shell .. " volume down"), { locked = true, repeating = true })
hl.bind("XF86AudioMute",        hl.dsp.exec_cmd(shell .. " volume mute"), { locked = true })'
		fi
		# Caps Lock and Num Lock show their state in the OSD. Non-consuming,
		# so the key still reaches the app and toggles the lock as usual.
		lock_keys=
		if [ -n "$(key_binds Caps_Lock)$(key_binds Num_Lock)" ]; then
			say "Caps_Lock/Num_Lock are bound in your Hyprland config already; left as they are"
		else
			lock_keys='hl.bind("Caps_Lock", hl.dsp.exec_cmd(shell .. " lock-keys caps"), { locked = true, non_consuming = true, ignore_mods = true })
hl.bind("Num_Lock",  hl.dsp.exec_cmd(shell .. " lock-keys num"),  { locked = true, non_consuming = true, ignore_mods = true })'
		fi
		# Super+Alt+C opens KCalc and Super+Alt+N markdown-writer (Alt is
		# Option on a Mac keyboard), each when installed above.
		app_keys=$(
			[ $kcalc -eq 0 ] || bind_free "SUPER + ALT + C" 'hl.dsp.exec_cmd("kcalc")'
			[ $markdown_writer -eq 0 ] || bind_free "SUPER + ALT + N" "hl.dsp.exec_cmd(\"$HOME/.local/bin/markdown-writer\")"
		)
		{
			cat <<EOF
-- eclipse-shell: starts it with the session, and binds its keys. Written by
-- eclipse-shell's install.sh, binding only keys the config left free; edit
-- freely (install.sh won't touch it again).
local shell = "$bin"

hl.on("hyprland.start", function()
    -- no user service manager starts PipeWire, so the session does, unless
    -- its own runtime dir has one (a PipeWire started from ssh lives in
    -- another dir, out of the shell's reach); \`test\`, as exec reads a
    -- leading "[...]" as window rules
    hl.exec_cmd('test -S "\$XDG_RUNTIME_DIR/pipewire-0" || { pipewire & sleep 1; pipewire-pulse & }')
    hl.exec_cmd("awww-daemon")
    hl.exec_cmd(shell)
end)
EOF
			[ -z "$shell_keys" ] || printf '\n-- the shell\n%s\n' "$shell_keys"
			[ -z "$shot_keys" ] || printf '\n-- screenshots\n%s\n' "$shot_keys"
			[ -z "$bright_keys" ] || printf '\n-- screen brightness\n%s\n' "$bright_keys"
			[ -z "$volume_keys" ] || printf '\n-- volume\n%s\n' "$volume_keys"
			[ -z "$lock_keys" ] || printf '\n-- caps lock and num lock\n%s\n' "$lock_keys"
			[ -z "$app_keys" ] || printf '\n-- apps\n%s\n' "$app_keys"
			[ $kcalc -eq 0 ] || cat <<'EOF'

hl.window_rule({
    name   = "float-kcalc",
    match  = { class = "org.kde.kcalc" },
    float  = true,
    size   = { 340, 460 },
    center = true,
})
EOF
			[ $markdown_writer -eq 0 ] || cat <<'EOF'

hl.window_rule({
    name   = "float-markdown-writer",
    match  = { class = "markdown-writer" },
    float  = true,
    size   = { 700, 500 },
    center = true,
})
EOF
			cat <<'EOF'

-- what the hub (Super + ,) changes in Hyprland: options, startup commands,
-- window rules. it writes eclipse_shell_hub_settings.lua on the first change; probe
-- for it, as Hyprland shows even a pcall'd require of a missing module as a
-- config error
if package.searchpath == nil or package.searchpath("eclipse_shell_hub_settings", package.path) then
    pcall(require, "eclipse_shell_hub_settings")
end
EOF
		} >"$hypr/eclipse_shell.lua"
		if [ -f "$hypr/hyprland.lua" ]; then
			cp -p "$hypr/hyprland.lua" "$hypr/hyprland.lua.pre-eclipse-shell"
			[ -z "$bright_keys" ] || sed -i '' -E "s/($stock_bright)/-- \\1/" "$hypr/hyprland.lua"
			[ -z "$volume_keys" ] || sed -i '' -E "s/($stock_volume)/-- \\1/" "$hypr/hyprland.lua"
			printf '\n-- eclipse-shell (added by its install.sh)\nrequire("eclipse_shell")\n' >>"$hypr/hyprland.lua"
		else
			printf -- '-- eclipse-shell (added by its install.sh)\nrequire("eclipse_shell")\n' >"$hypr/hyprland.lua"
		fi
		say "added eclipse-shell to Hyprland's startup (~/.config/hypr/eclipse_shell.lua)"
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
