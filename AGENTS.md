# Notes for agents working on eclipse-shell

## Say "eclipse-shell", never just "eclipse"

The OS this runs on is also called Eclipse ([eclipse-freebsd]), and
eclipse-shell is an optional layer installed on top of it, or on another
OS. A bare "eclipse" leaves a user unsure which one they're looking at.

So every name a user can meet outside the source says which it is:

- installed programs and files: `eclipse-shell-priv`, `eclipse_shell.lua`,
  `*.pre-eclipse-shell` backups
- system settings and state: rc.conf's `eclipse_shell_power_enable`, the
  `eclipse_shell_power` rc.d script, `/var/db/eclipse-shell/`, bectl's
  `eclipse-shell-pre-update-*` boot environments
- environment variables: `ECLIPSE_SHELL_*`
- on screen: app names (Eclipse Shell Hub, Eclipse Shell Walls, Eclipse
  Shell Recorder), notification app names, window titles and labels
- names other tools show: Hyprland window rules and layers
  (`eclipse-shell-*`), PipeWire sinks

Identifiers inside the code (`draw_eclipse`, `Logo::Eclipse`) and code
comments can stay as they are. The eclipse *mark* is the logo's shape, not
a product name.

## Keep the pieces few

Users see every program and file the shell installs, so add as few as
possible:

- `~/.local/bin` gets `eclipse-shell` and nothing else; new tools are
  subcommands of it.
- Everything that needs root goes through the one helper,
  `eclipse-shell-priv` (`src/bin/eclipse-shell-priv/`), as a new
  subcommand. It's kept apart from the shell, built with std and libc
  only, so what runs as root stays small. Every argument is checked
  against a fixed list before it reaches a command.
- What the helper keeps goes in `/var/db/eclipse-shell/`.

[eclipse-freebsd]: https://github.com/bjthompson805/eclipse-freebsd
