# eclipse-shell

A desktop shell for [Hyprland](https://hyprland.org) on FreeBSD, written in
Rust with GTK4 and gtk4-layer-shell. It draws a frame around the screen whose
top edge carries the bar, plus an app launcher. Colours follow the wallpaper
through [wallust](https://codeberg.org/explosion-mental/wallust).

Early work in progress.

## What's there

- **Bar:** workspace pills with per-window app icons, the focused window's
  title, a clock, and a power button. The media, resources, traffic, mixer and
  agent usage popouts come off it to stay open: pull the handle at the top of
  the card, or click it. Drag the card back to the bar, or click its bar item,
  to dock it again.
- **Launcher:** fuzzy app search; while the query is empty, a card with a
  greeting, clock, weather and a day/night horizon. Hyprland blurs the desktop
  behind it. Apps show how many you have launched, one that fails says so in a
  notification, and Ctrl+K lists the selected app's logs under it.

## Requirements

FreeBSD (Linux probably works too, untested). `install.sh` installs the rest:
Hyprland (with its default Lua config, when you have none), `gtk4`,
`gtk4-layer-shell`, Rust, `pkgconf`,
`curl`, wallust, the Papirus icon theme, JetBrains Mono, Symbols Nerd Font, PipeWire (with
its OSS backend) and WirePlumber, D-Bus, ConsoleKit, polkit and bsdisks, plus Material
Symbols Rounded from Google's repository and yt-dlp from its own releases.

## Install

From the checkout, as your desktop user:

```sh
./install.sh
```

It installs missing packages, builds the shell into `~/.local/bin`, installs a
small root helper for power profiles, the battery charge limit and the Wi-Fi
radio (asking for your password through doas or sudo), and restarts the shell
if it's running. It also enables and starts D-Bus and gives each console login
a ConsoleKit session, without which polkit won't let a file manager mount
drives. The first time, that session starts from your next login: log out and
back in before starting the desktop (install.sh says when).

On a first install, with no Hyprland config yet, it first walks you through
what Hyprland's own welcome app would: a terminal, a file manager, an
authentication agent and the desktop portal, the apps Hyprland counts as
needed that eclipse-shell doesn't provide. Each is recommended and installed
only if you say so, with what it would add shown. Skip it, and Hyprland's
welcome app opens on its first start instead. `./install.sh --setup` goes
through it again.

Run it again after pulling to update. `./install.sh --no-system` only builds
and installs the shell.

Log in on a console and start the desktop with a session bus:

```sh
dbus-run-session start-hyprland
```

Start `eclipse-shell` when Hyprland starts (in an `hl.on("hyprland.start", ...)`
handler), and bind the launcher to a key:

```sh
eclipse-shell toggle-launcher
```

Settings live in `~/.config/eclipse-shell/settings.json`. Edit them in the
hub, which also lists your Hyprland keybinds:

```sh
eclipse-shell hub           # settings
eclipse-shell hub keybinds  # the keybind legend
```

## License

BSD 2-Clause; see [LICENSE](LICENSE). The weather icons' path data comes from
Feather (MIT); see [LICENSES/Feather-MIT.txt](LICENSES/Feather-MIT.txt).
`protocols/hyprland-toplevel-export-v1.xml` is from
[hyprland-protocols](https://github.com/hyprwm/hyprland-protocols) (BSD
3-Clause); see
[LICENSES/hyprland-protocols-BSD-3-Clause.txt](LICENSES/hyprland-protocols-BSD-3-Clause.txt).
Weather data is from [Open-Meteo](https://open-meteo.com).
