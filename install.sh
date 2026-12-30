#!/bin/sh
# Installs eclipse-shell. Run it as the desktop user, from the checkout; the
# root steps go through doas or sudo. Safe to run again: it's also how an
# updated checkout reaches the machine.
#
#   ./install.sh              packages, build, root helper, restart the shell
#   ./install.sh --no-system  skip packages and the root helper (build only)
#   ./install.sh --setup      go through the desktop setup again (below)
#   ./install.sh --image      for a system image being built (a chroot, as
#                             its desktop user): the setup's recommended
#                             answers without asking, and nothing done to a
#                             running system (no services started, no
#                             hardware probed, no shell restarted)
#
# The first time, with no Hyprland config yet, it walks through what
# Hyprland's own welcome app (hyprland-welcome) would: the apps a desktop
# needs that eclipse-shell doesn't provide (terminal, file manager,
# authentication agent, desktop portal), which of them open from Hyprland's
# keys, and where to go next. Without a terminal to ask on, or when skipped,
# Hyprland's welcome app opens on its first start instead.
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
setup=0
image=0
for arg; do
	case "$arg" in
	--no-system) system=0 ;;
	--setup) setup=1 ;;
	--image) image=1 ;;
	*) echo "usage: $0 [--no-system | --setup | --image]" >&2; exit 2 ;;
	esac
done
if [ $setup -eq 1 ] && [ $system -eq 0 ]; then
	echo "install.sh: --setup installs packages, so it can't go with --no-system" >&2
	exit 2
fi
if [ $image -eq 1 ] && { [ $setup -eq 1 ] || [ $system -eq 0 ]; }; then
	echo "install.sh: --image goes with neither --setup nor --no-system" >&2
	exit 2
fi
if [ $setup -eq 1 ] && [ ! -t 0 ]; then
	echo "install.sh: --setup asks questions; run it from a terminal" >&2
	exit 2
fi
[ "$(id -u)" != 0 ] || { echo "install.sh: run this as your desktop user, not root" >&2; exit 1; }
user=$(id -un)
say() { printf '  %s\n' "$*"; }

if command -v doas >/dev/null 2>&1; then as_root=doas; else as_root=sudo; fi
hypr="$HOME/.config/hypr"

# ---- packages ----------------------------------------------------------------

# Hyprland itself, and pkgconf, which the build uses to find gtk4. Python runs
# yt-dlp (below). PipeWire's OSS plugin comes from oss_plugin.
packages="hyprland pkgconf gtk4 adwaita-icon-theme gtk4-layer-shell rust curl wallust papirus-icon-theme jetbrains-mono nerd-fonts-symbols pipewire wireplumber webp-pixbuf-loader awww hyprsunset mpv mpv-mpris python3 dbus consolekit2 polkit bsdisks ffmpeg pulseaudio slurp grim wl-clipboard cliphist"
# Install what's missing of these.
pkg_add() {
	missing=
	for p; do
		pkg info -q "$p" 2>/dev/null || missing="$missing $p"
	done
	if [ -n "$missing" ]; then
		say "installing packages:$missing"
		# shellcheck disable=SC2086
		$as_root pkg install -y $missing
	fi
}
# On Eclipse FreeBSD: its own versions of the packages it patches (its
# "eclipse" repository), where pkg has FreeBSD's. pkg takes FreeBSD's for what
# a FreeBSD package needs (GTK brings libdrm), keeps them from then on, and
# Hyprland cannot start on an Apple GPU with FreeBSD's libdrm.
pkg_eclipse() {
	swap=
	for p in $(pkg rquery -U -r eclipse %n 2>/dev/null | grep -vE '^(eclipse|FreeBSD)-'); do
		case $(pkg query %R "$p" 2>/dev/null) in
		FreeBSD*) swap="$swap $p" ;;
		esac
	done
	if [ -n "$swap" ]; then
		say "installing Eclipse FreeBSD's versions of:$swap"
		# shellcheck disable=SC2086
		$as_root pkg install -y -r eclipse $swap
	fi
}
# PipeWire's OSS plugin, which sound goes through. FreeBSD's package of it
# lists LLVM (1.9 GB) as needed, which only building it does, so this
# installs the same files as a package of its own, without LLVM. The name
# differs so that `pkg upgrade` doesn't bring FreeBSD's, and LLVM, back; a
# newer one comes with the next run. FreeBSD's own is installed when that
# can't be done, or once it no longer lists LLVM.
theirs=pipewire-spa-oss-ng
ours=eclipse-shell-pipewire-oss
oss_plugin() {
	llvm=$(pkg rquery -U %dn $theirs 2>/dev/null | grep -E '^llvm[0-9]+$' | sort -u) || :
	version=$(pkg rquery -U %v $theirs 2>/dev/null | head -1)
	if [ -n "$version" ] && [ -z "$llvm" ]; then
		! pkg info -q $ours 2>/dev/null || $as_root pkg delete -qfy $ours
		pkg_add $theirs
		return
	fi
	if [ -z "$version" ] || [ "$(pkg query %v $ours 2>/dev/null)" != "$version" ]; then
		tmp=$(mktemp -d "${TMPDIR:-/tmp}/eclipse-shell.XXXXXX")
		if oss_repack; then
			say "installing PipeWire's OSS plugin, without LLVM"
			! pkg info -q $theirs 2>/dev/null || $as_root pkg delete -qfy $theirs
			! pkg info -q $ours 2>/dev/null || $as_root pkg delete -qfy $ours
			$as_root pkg add -q "$tmp/out/$ours-$version.pkg" || :
		fi
		# pkg fetched into it as root.
		$as_root rm -rf "$tmp"
	fi
	pkg info -q $ours 2>/dev/null || pkg_add $theirs
}
# Makes $tmp/out/$ours-$version.pkg from FreeBSD's package, which pkg fetches
# and checks: its files as they are, its manifest renamed and without LLVM.
oss_repack() {
	$as_root pkg fetch -qy -o "$tmp" $theirs || return 1
	file=$(find "$tmp" -type f -name "$theirs-$version*.pkg" | head -1)
	[ -n "$file" ] || return 1
	mkdir "$tmp/root" "$tmp/out" &&
		tar -xf "$file" -C "$tmp/root" &&
		sed -E "s/\"llvm[0-9]+\":\{[^}]*\},?//; s/\"name\":\"$theirs\"/\"name\":\"$ours\"/" "$tmp/root/+MANIFEST" >"$tmp/manifest" &&
		pkg create -q -M "$tmp/manifest" -r "$tmp/root" -o "$tmp/out" &&
		[ -f "$tmp/out/$ours-$version.pkg" ]
}
if [ $system -eq 1 ]; then
	# Ask for the password once, up front, so a missing tty fails here. Only
	# if a command needs one: `sudo -v` asks unless every rule for the user is
	# NOPASSWD, even when the one that counts is.
	if [ "$as_root" = sudo ] && ! sudo -n true 2>/dev/null && ! sudo -v; then
		echo "install.sh: sudo needs a password; run this from a terminal" >&2
		exit 1
	fi
	# shellcheck disable=SC2086
	pkg_add $packages
	oss_plugin
	pkg_eclipse
	# What it installed before and has smaller stand-ins for now, where no
	# package needs it. Not removed for you: a terminal may use the font, and
	# you may run yt-dlp or build with LLVM.
	unused=
	for p in nerd-fonts-jetbrainsmono yt-dlp $llvm; do
		[ "$(pkg query '%#r' $p 2>/dev/null)" != 0 ] || unused="$unused $p"
	done
	[ -z "$unused" ] || say "eclipse-shell no longer uses these; if you don't either: $as_root pkg delete$unused && $as_root pkg autoremove"
	# Setups from before the desktop portal's second half was installed with
	# it (see picks_install).
	if pkg info -q xdg-desktop-portal-hyprland 2>/dev/null; then
		pkg_add xdg-desktop-portal-gtk ||
			say "could not install xdg-desktop-portal-gtk; apps can't open links through the desktop portal without it"
	fi
fi

# ---- desktop setup -----------------------------------------------------------

# Hyprland's welcome app (hyprland-welcome, from hyprland-guiutils) opens on
# Hyprland's first start, while the config it wrote still has its
# `hl.config({ autogenerated = true })` line. It lists the apps Hyprland
# says a desktop needs (an authentication agent, a file manager, a terminal,
# PipeWire, the desktop portal, a notification daemon, the clipboard; a
# wallpaper tool, a bar and a launcher as extras), sets the terminal, file
# manager and launcher its keys open, points to the wiki, and lists the
# keys. This does the same in the terminal, for what eclipse-shell doesn't
# provide itself, and installs what's picked. Nothing is installed unasked.
#
# Before the key checks below, which read the config it starts.
bin="$HOME/.local/bin/eclipse-shell"
stock_hypr=/usr/local/share/hypr/hyprland.lua
# Hyprland's first-start marker line, which its welcome app removes when
# it's done.
autogen='^[[:space:]]*hl\.config\([[:space:]]*\{[[:space:]]*autogenerated[[:space:]]*=[[:space:]]*(true|1)[[:space:]]*\}[[:space:]]*\)'
# The first install: no Hyprland config yet, or only the one Hyprland wrote
# on a first start (when Hyprland ran before install.sh), its welcome not
# yet gone through. An empty one is none: a crash soon after it was written
# can leave that.
first=0
if [ ! -s "$hypr/hyprland.lua" ] && [ ! -s "$hypr/hyprland.conf" ]; then
	first=1
elif grep -qE "$autogen" "$hypr/hyprland.lua" 2>/dev/null; then
	first=2
fi
[ $first -eq 0 ] || [ $system -eq 0 ] || [ $image -eq 1 ] || [ ! -t 0 ] || setup=1
# Whether the config runs eclipse-shell already ("start it with Hyprland",
# below), looked at before the setup's own lines name it (its launcher key).
shell_in_config=0
grep -rqs --exclude='*.bak*' --exclude='*.pre-*' 'eclipse-shell' "$hypr" && shell_in_config=1

# Waits for Enter at a pause in the setup.
pause() {
	printf '\n  Press Enter to go on. '
	read -r _ || :
}
# What installing package $1 would add: "installed", or how many packages
# and how much space. Nothing, and false, when pkg doesn't have it here;
# status 2 when it can't be installed: one that needs linux_base (kitty,
# through its shader compiler) installs only with the kernel's Linux support
# loaded, and fails the whole install without it.
pkg_cost() {
	if pkg info -q "$1" 2>/dev/null; then
		echo "installed"
		return
	fi
	# A dry run, which fails when it would install anything: go by what it says.
	out=$(pkg install -n "$1" 2>/dev/null || :)
	n=$(printf '%s\n' "$out" | sed -n 's/^Number of packages to be installed: //p')
	[ -n "$n" ] || return 1
	if printf '%s\n' "$out" | grep -q '^[[:space:]]*linux_base-' &&
		[ "$(sysctl -qn kern.features.linux64 2>/dev/null)" != 1 ]; then
		return 2
	fi
	space=$(printf '%s\n' "$out" | sed -n 's/^The process will require \(.*\) more space\./\1/p')
	echo "$n package$([ "$n" = 1 ] || echo s), ${space:-little space}"
}
# Asks for one of the packages named after the title and the recommended
# one (only those pkg has for this machine); `picked` is the answer, or
# empty for none.
pick() {
	title=$1 recommended=$2
	shift 2
	echo
	echo "  $title"
	i=0 shown= default= linux=
	for p; do
		cost=$(pkg_cost "$p") || {
			[ $? -ne 2 ] || linux="$linux $p"
			continue
		}
		i=$((i + 1))
		shown="$shown $p"
		mark=
		if [ "$p" = "$recommended" ]; then mark=" (recommended)"; default=$i; fi
		printf '    %d) %s%s: %s\n' $i "$p" "$mark" "$cost"
	done
	echo "    0) none"
	[ -z "$linux" ] || echo "    (not offered:$linux, whose package needs the kernel's Linux support; see linux(4))"
	[ -n "$default" ] || default=$([ $i -gt 0 ] && echo 1 || echo 0)
	while :; do
		printf '  Choose [%s]: ' "$default"
		read -r answer || answer=
		answer=${answer:-$default}
		case $answer in
		*[!0-9]*) ;;
		*)
			if [ "$answer" -le $i ]; then
				# shellcheck disable=SC2086
				picked=$([ "$answer" -eq 0 ] || { set -- $shown; eval "echo \${$answer}"; })
				return
			fi
			;;
		esac
		echo "  Type a number from 0 to $i."
	done
}
# Asks whether to install the packages after $1, which describes them; yes
# unless told no.
want() {
	title=$1 costs=
	shift
	for p; do
		cost=$(pkg_cost "$p") || return 1
		costs="${costs:+$costs and }$p ($cost)"
	done
	echo
	echo "  $title"
	printf '  Install %s? [Y/n] ' "$costs"
	read -r answer || answer=
	case $answer in [Nn]*) return 1 ;; esac
}
# Sets `local <name> = "<value>"` in the Hyprland config, the line the stock
# config sets its key apps on (as Hyprland's welcome app does). A config
# without one is left as it is.
set_local() {
	conf="$hypr/hyprland.lua"
	grep -qE "^[[:space:]]*local[[:space:]]+$1[[:space:]]*=" "$conf" 2>/dev/null || return 0
	sed -i '' -E "s|^([[:space:]]*)local[[:space:]]+$1[[:space:]]*=.*|\\1local $1 = \"$2\"|" "$conf"
}
# Installs what the setup picked; one that won't install is left out.
picks_install() {
	new=
	for p in $terminal $file_manager; do new="$new $p"; done
	[ $agent -eq 0 ] || new="$new polkit-gnome"
	# Hyprland's portal does screen sharing and shortcuts only. The rest is
	# GTK's (Hyprland's hyprland-portals.conf names it second): without its
	# app chooser the portal has no OpenURI, and apps can't open links.
	[ $portal -eq 0 ] || new="$new xdg-desktop-portal-hyprland xdg-desktop-portal-gtk"
	# pkg installs all or nothing, so when that fails, one at a time; one
	# that won't install is left out, and the install goes on.
	# shellcheck disable=SC2086
	if [ -n "$new" ] && ! pkg_add $new; then
		for p in $new; do
			pkg_add "$p" || say "could not install $p; going on without it"
		done
		pkg info -q "$terminal" 2>/dev/null || terminal=
		pkg info -q "$file_manager" 2>/dev/null || file_manager=
		pkg info -q polkit-gnome 2>/dev/null || agent=0
	fi
}
# The config the picks go in: Hyprland's own on a first install.
picks_config() {
	if [ $first -eq 1 ] && [ -f "$stock_hypr" ]; then
		mkdir -p "$hypr"
		cp "$stock_hypr" "$hypr/hyprland.lua"
		say "wrote Hyprland's default config (~/.config/hypr/hyprland.lua)"
	elif [ -f "$hypr/hyprland.lua" ]; then
		cp -p "$hypr/hyprland.lua" "$hypr/hyprland.lua.pre-setup"
	fi
}
# The apps Hyprland's keys open, set in the config.
picks_keys() {
	[ -z "$terminal" ] || { set_local terminal "$terminal"; say "  terminal     $terminal (Super+Q)"; }
	[ -z "$file_manager" ] || { set_local fileManager "$file_manager"; say "  fileManager  $file_manager (Super+E)"; }
	set_local menu "$bin toggle-launcher"
	say "  menu         eclipse-shell's launcher (Super+R, as well as Super+Space)"
}
# Done, as Hyprland's welcome app is when finished: its marker line goes,
# so the welcome app doesn't open on top of the setup's answers.
picks_done() {
	configured=1
	if grep -qE "$autogen" "$hypr/hyprland.lua" 2>/dev/null; then
		sed -i '' -E "/$autogen/d" "$hypr/hyprland.lua"
	fi
}

welcomed=0 configured=0
terminal= file_manager= agent=0 portal=0
if [ $setup -eq 1 ]; then
	cat <<'EOF'

  Welcome to Hyprland, with eclipse-shell
  ---------------------------------------
  Hyprland is the compositor: it draws your windows. It leaves the rest of
  the desktop to you, so before the build, a few questions about the apps
  that do the rest. Enter takes the recommended answer, and you can change
  any of it later.

  eclipse-shell already gives you, of what Hyprland says a desktop needs:
    status bar and shell    eclipse-shell
    notifications           eclipse-shell
    app launcher            eclipse-shell (Super+Space)
    wallpaper               awww, set from eclipse-shell
    sound                   PipeWire and WirePlumber
    clipboard               wl-clipboard (wl-copy)
EOF
	printf '\n  Press Enter to start, or type s to skip (Hyprland will then\n  show its own welcome app on its first start): '
	read -r answer || answer=
	case $answer in
	[Ss]*) setup=0 ;;
	*)
		cat <<'EOF'

  1. What Hyprland needs
  ----------------------
  Hyprland counts these as needed for a working desktop. They're
  recommended, but none of them is installed unless you say so.
EOF
		pick "Terminal: opens on Super+Q." foot foot alacritty wezterm konsole gnome-terminal kitty
		terminal=$picked
		pick "File manager: opens on Super+E." nautilus nautilus thunar pcmanfm dolphin nemo
		file_manager=$picked
		want "Authentication agent: asks for your password when an app needs to do something as root (polkit)." polkit-gnome && agent=1
		want "Desktop portal: lets browsers and other apps share your screen, and sandboxed (Flatpak) and macOS (Darling) apps open links." xdg-desktop-portal-hyprland xdg-desktop-portal-gtk && portal=1

		picks_install
		picks_config
		cat <<'EOF'

  2. Default apps
  ---------------
  Hyprland's keys open the apps named at the top of
  ~/.config/hypr/hyprland.lua, under "MY PROGRAMS":
EOF
		picks_keys
		cat <<'EOF'

  3. Going further
  ----------------
  Hyprland starts nothing on its own: apps that should start with the
  desktop go in an hl.on("hyprland.start", ...) handler, as eclipse-shell's
  does in ~/.config/hypr/eclipse_shell.lua.

  Everything else, from the keys to the look of windows, is in
  ~/.config/hypr/hyprland.lua. The Hyprland wiki explains it all, and lists
  the other apps made for Hyprland: https://wiki.hypr.land
EOF
		pause
		welcomed=1
		picks_done
		;;
	esac
fi
# An image: the recommended answers, as Enter at each question gives them.
if [ $image -eq 1 ] && [ $first -ne 0 ]; then
	terminal=foot file_manager=nautilus agent=1 portal=1
	picks_install
	picks_config
	picks_keys
	picks_done
fi
# Skipped, or no one to ask: Hyprland's welcome app takes over, as it does
# for a config Hyprland writes itself. With the same marker line.
if [ $first -eq 1 ] && [ $configured -eq 0 ] && [ -f "$stock_hypr" ]; then
	mkdir -p "$hypr"
	{
		printf '\n-- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- --\n'
		printf -- '-- AUTOGENERATED HYPRLAND CONFIG.                        --\n'
		printf -- '-- EDIT THIS CONFIG ACCORDING TO THE WIKI INSTRUCTIONS.  --\n'
		printf -- '-- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- --\n\n'
		printf 'hl.config({ autogenerated = true }) -- remove this line to remove the warning\n\n'
		cat "$stock_hypr"
	} >"$hypr/hyprland.lua"
	say "wrote Hyprland's default config (~/.config/hypr/hyprland.lua); Hyprland's welcome app opens on its first start"
fi

# ---- apps on keys ------------------------------------------------------------

# An app installed to open from a key (GNOME Calculator on Super+Alt+C, markdown-writer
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

calculator=0 calculator_pkg=gnome-calculator
if key_binds "SUPER + ALT + C" | grep -q kcalc; then
	# Bound to KCalc, the calculator install.sh used to bind: it stays.
	calculator_pkg=kcalc
else
	key_opens "SUPER + ALT + C" gnome-calculator Super+Alt+C "GNOME Calculator" && calculator=1
fi
markdown_writer=0
key_opens "SUPER + ALT + N" "$HOME/.local/bin/markdown-writer" Super+Alt+N markdown-writer && markdown_writer=1
if [ $system -eq 1 ] && { [ $calculator -eq 1 ] || [ $calculator_pkg = kcalc ]; }; then
	pkg_add $calculator_pkg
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

# ---- yt-dlp ------------------------------------------------------------------

# The launcher's YouTube radio stations play through yt-dlp. Its own release
# is one 3 MB file; FreeBSD's package brings Deno (300 MB), which the stations
# don't need. The latest one on every run, as YouTube changes break old ones.
ytdlp="$HOME/.local/share/eclipse-shell/yt-dlp"
ytdlp_from=https://github.com/yt-dlp/yt-dlp/releases/latest/download
sum=$(fetch -q -o - "$ytdlp_from/SHA2-256SUMS" 2>/dev/null | awk '$2 == "yt-dlp" { print $1 }') || :
if [ -z "$sum" ]; then
	say "could not look for a new yt-dlp"
elif [ "$(sha256 -q "$ytdlp" 2>/dev/null)" != "$sum" ]; then
	mkdir -p "$(dirname "$ytdlp")"
	say "fetching yt-dlp"
	if fetch -q -o "$ytdlp.new" "$ytdlp_from/yt-dlp" && [ "$(sha256 -q "$ytdlp.new")" = "$sum" ]; then
		chmod 755 "$ytdlp.new"
		mv -f "$ytdlp.new" "$ytdlp"
	else
		rm -f "$ytdlp.new"
		say "could not fetch yt-dlp; the YouTube radio stations need it"
	fi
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
# checkout from the commit installed here. Not an image's: its build
# checkout is gone once the image is made.
rm -f "$HOME/.local/bin/eclipse-update"
if [ $image -eq 0 ]; then
	mkdir -p "$HOME/.local/state/eclipse-shell"
	printf '%s\n' "$repo" >"$HOME/.local/state/eclipse-shell/repo"
	git -C "$repo" rev-parse HEAD >"$HOME/.local/state/eclipse-shell/installed" 2>/dev/null || :
fi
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
# An image's build keeps its checkout and build with eclipse-shell's own,
# out of the image's home.
[ $image -eq 0 ] || mw="$repo/target/markdown-writer"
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

# ---- the wallpaper's palette in new terminals --------------------------------

# A palette the shell applies reaches the terminals open then: `wallust cs`
# writes its colours to each one as escape sequences. It keeps them in
# ~/.cache/wallust/sequences, and each new terminal's shell writes them out
# as it starts. Not on the vt console (ttyv*), which doesn't take them. Like
# the PATH lines, written once and left alone after.
fish_palette="$HOME/.config/fish/conf.d/eclipse-shell-palette.fish"
if command -v fish >/dev/null 2>&1 && [ ! -e "$fish_palette" ]; then
	mkdir -p "$(dirname "$fish_palette")"
	cat >"$fish_palette" <<'EOF'
# Written by eclipse-shell's install.sh: the wallpaper's palette in each new
# terminal. Terminals already open take a new one when it's applied.
if status is-interactive; and isatty stdout; and not string match -q '/dev/ttyv*' (tty)
    set -l cache ~/.cache
    set -q XDG_CACHE_HOME; and set cache $XDG_CACHE_HOME
    test -r $cache/wallust/sequences; and cat $cache/wallust/sequences
end
EOF
	say "new fish terminals take the wallpaper's palette ($fish_palette)"
fi
# bash and zsh, in the startup files of their interactive shells, when in use.
for rc in "$HOME/.bashrc" "$HOME/.zshrc"; do
	[ -f "$rc" ] || continue
	if ! grep -qs 'eclipse-shell: the wallpaper' "$rc"; then
		printf '\n# eclipse-shell: the wallpaper'"'"'s palette in each new terminal (added by its install.sh)\ncase $-:$(tty 2>/dev/null) in *i*:/dev/ttyv*) ;; *i*:/*) cat "${XDG_CACHE_HOME:-$HOME/.cache}/wallust/sequences" 2>/dev/null ;; esac\n' >>"$rc"
		say "new terminals take the wallpaper's palette in $rc"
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

relogin=0
if [ $system -eq 1 ]; then
	# What only a new login brings: a ConsoleKit session needs the system bus
	# up and pam_ck_connector in place when you log in, and the video group
	# applies from the next login.
	[ -S /var/run/dbus/system_bus_socket ] || relogin=1
	grep -qs pam_ck_connector /etc/pam.d/login || relogin=1
	id -Gn | tr ' ' '\n' | grep -qx video || relogin=1

	say "installing the root helper"
	$as_root sh -s -- "$user" "$repo" "$build" "$image" <<'ROOT'
set -eu
user=$1
repo=$2
build=$3
# An image being built: its settings only, nothing to the running system.
image=$4
# A root-owned copy: the one cargo built is the user's to change.
install -o root -g wheel -m 755 "$build/eclipse-shell-priv" /usr/local/libexec/eclipse-shell-priv
install -o root -g wheel -m 755 "$repo/system/rc.d/eclipse_shell_power" /usr/local/etc/rc.d/eclipse_shell_power

# The sudo rule, checked before it goes live. The last rule that matches
# wins, and sudo reads these files in order: as "eclipse-shell" it came before
# a "wheel" file's rule, which then asked for a password the shell cannot give.
rule=/usr/local/etc/sudoers.d/zz-eclipse-shell
if [ -d /usr/local/etc/sudoers.d ]; then
	printf '%s ALL=(root) NOPASSWD: /usr/local/libexec/eclipse-shell-priv\n' "$user" >"$rule.new"
	chmod 440 "$rule.new"
	visudo -cf "$rule.new" >/dev/null
	mv -f "$rule.new" "$rule"
	rm -f /usr/local/etc/sudoers.d/eclipse-shell
fi
# doas, if that's what this system uses.
if [ -f /usr/local/etc/doas.conf ] && ! grep -q 'eclipse-shell-priv' /usr/local/etc/doas.conf; then
	printf 'permit nopass %s as root cmd /usr/local/libexec/eclipse-shell-priv\n' "$user" >>/usr/local/etc/doas.conf
fi

# Find out whether there is a charge limit (again on every install: a newer
# kernel may have added one; only the "supported" setting changes). Not in
# an image, built on another machine: there the charge limit shows as
# unsupported until install.sh runs on the machine itself.
[ "$image" = 1 ] || /usr/local/libexec/eclipse-shell-priv charge-limit probe || :
sysrc -q eclipse_shell_power_enable=YES >/dev/null

# The session. Polkit lets a file manager mount a drive (through bsdisks)
# without a password only in an active local session, which ConsoleKit
# tracks; pam_ck_connector registers one for each console login.
sysrc -q dbus_enable=YES >/dev/null
# Now, not from the next boot (an image's starts when it boots).
[ "$image" = 1 ] || service dbus status >/dev/null 2>&1 || service dbus start >/dev/null
if ! grep -q pam_ck_connector /etc/pam.d/login; then
	cp -p /etc/pam.d/login /etc/pam.d/login.pre-eclipse-shell
	printf 'session\t\toptional\t/usr/local/lib/pam_ck_connector.so\n' >>/etc/pam.d/login
	echo "  added a ConsoleKit session to console logins (/etc/pam.d/login)"
fi

# The backlight: /dev/backlight is root:video 0660, and the brightness slider
# and keys run backlight(8) as the user. Applies from the next login.
if ! id -Gn "$user" | tr ' ' '\n' | grep -qx video; then
	pw groupmod video -m "$user"
	echo "  added $user to the video group (screen brightness)"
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
if [ $shell_in_config -eq 0 ]; then
	mkdir -p "$hypr"
	if [ -f "$hypr/hyprland.conf" ] && [ ! -f "$hypr/hyprland.lua" ]; then
		cp -p "$hypr/hyprland.conf" "$hypr/hyprland.conf.pre-eclipse-shell"
		cat >>"$hypr/hyprland.conf" <<EOF

# eclipse-shell (added by its install.sh)
exec-once = test -S "\$XDG_RUNTIME_DIR/pipewire-0" || { pipewire & sleep 1; pipewire-pulse & }
exec-once = awww-daemon
exec-once = $bin
misc:force_default_wallpaper = 2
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
bind = SUPER ALT, V, exec, $bin toggle-clipboard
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
			bind_free "SUPER + ALT + V"   'hl.dsp.exec_cmd(shell .. " toggle-clipboard")'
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
		# Super+Alt+C opens GNOME Calculator and Super+Alt+N markdown-writer
		# (Alt is Option on a Mac keyboard), each when installed above.
		app_keys=$(
			[ $calculator -eq 0 ] || bind_free "SUPER + ALT + C" 'hl.dsp.exec_cmd("gnome-calculator")'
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

-- Hyprland's own wallpaper, under awww's: its default 2, the one the shell
-- starts a new setup on, rather than a random pick
hl.config({ misc = { force_default_wallpaper = 2 } })
EOF
			[ -z "$shell_keys" ] || printf '\n-- the shell\n%s\n' "$shell_keys"
			[ -z "$shot_keys" ] || printf '\n-- screenshots\n%s\n' "$shot_keys"
			[ -z "$bright_keys" ] || printf '\n-- screen brightness\n%s\n' "$bright_keys"
			[ -z "$volume_keys" ] || printf '\n-- volume\n%s\n' "$volume_keys"
			[ -z "$lock_keys" ] || printf '\n-- caps lock and num lock\n%s\n' "$lock_keys"
			[ -z "$app_keys" ] || printf '\n-- apps\n%s\n' "$app_keys"
			[ $calculator -eq 0 ] || cat <<'EOF'

hl.window_rule({
    name   = "float-calculator",
    match  = { class = "org.gnome.Calculator" },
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

# The authentication agent picked in the setup starts with Hyprland, unless
# the config starts one already. Not Hyprland's own, hyprpolkitagent: it finds
# the session through systemd's logind and polkit's helper only in Linux's
# directories, so on FreeBSD it exits (and crashes doing so). A config this
# script gave that one gets the working one.
polkit_agent=/usr/local/libexec/polkit-gnome-authentication-agent-1
for f in "$hypr/hyprland.lua" "$hypr/hyprland.conf"; do
	if grep -qsE '^[[:space:]]*(hl\.exec_cmd\("|exec-once = )/usr/local/libexec/hyprpolkitagent("\))?$' "$f" && pkg_add polkit-gnome; then
		sed -i '' -E "s,^([[:space:]]*(hl\.exec_cmd\(\"|exec-once = ))/usr/local/libexec/hyprpolkitagent((\"\))?)\$,\1$polkit_agent\3," "$f"
		say "polkit-gnome is the authentication agent now: hyprpolkitagent does not work on FreeBSD"
	fi
done
if [ $agent -eq 1 ] && ! grep -rqsE --exclude='*.bak*' --exclude='*.pre-*' 'hyprpolkitagent|polkit-gnome-auth' "$hypr"; then
	if [ -f "$hypr/hyprland.lua" ]; then
		printf '\n-- the authentication agent (added by eclipse-shell'"'"'s install.sh)\nhl.on("hyprland.start", function()\n    hl.exec_cmd("%s")\nend)\n' "$polkit_agent" >>"$hypr/hyprland.lua"
	else
		printf '\n# the authentication agent (added by eclipse-shell'"'"'s install.sh)\nexec-once = %s\n' "$polkit_agent" >>"$hypr/hyprland.conf"
	fi
	say "the authentication agent (polkit-gnome) starts with Hyprland"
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
if [ $image -eq 1 ]; then
	:	# a shell running here is the build machine's, not the image's
elif shell_running; then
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

# The end of the setup: the keys to know, each one the config binds (the
# workspace keys, bound in a loop the check can't follow, always).
if [ $welcomed -eq 1 ]; then
	cat <<'EOF'

  That's it!
  ----------
  The keys to start with:
EOF
	while IFS='|' read -r chord shown what; do
		[ -z "$chord" ] || [ -n "$(key_binds "$chord")" ] || continue
		printf '    %-22s %s\n' "$shown" "$what"
	done <<'EOF'
SUPER + Space|Super+Space|app launcher
SUPER + Q|Super+Q|terminal
SUPER + E|Super+E|file manager
SUPER + C|Super+C|close the window
SUPER + V|Super+V|float the window, or tile it again
|Super+1 to 9|go to workspace 1 to 9
|Super+Shift+1 to 9|move the window to workspace 1 to 9
SUPER + left|Super+arrows|move between windows
SUPER + Tab|Super+Tab|overview
SUPER + D|Super+D|left sidebar
SUPER + comma|Super+,|eclipse-shell's settings
SUPER + Escape|Super+Escape|power menu
SUPER + ALT + V|Super+Alt+V|clipboard history
SUPER + M|Super+M|quit Hyprland
SUPER + K|Super+K|keybinds
EOF
fi
# All of it on the disk before the desktop's first start: UFS writes a new
# file up to 30 seconds later, and a crash before that leaves it empty.
sync
if [ $image -eq 1 ]; then
	:	# the image's own boot starts the desktop
elif [ $relogin -eq 1 ]; then
	echo
	echo "Log out and back in (or restart) first, then start the desktop with:"
	echo "  dbus-run-session start-hyprland"
elif [ -z "${WAYLAND_DISPLAY:-}" ]; then
	echo "Start the desktop with: dbus-run-session start-hyprland"
fi
