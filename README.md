# nordlys-shell

The compositor-agnostic Wayland desktop shell for [Nordlys](https://github.com/nordlys-de/nordlys): top bar, launcher, shelf flyout, notifications, OSD, lock screen, and workspace overview (built on `iced` + `wlr-layer-shell` + `ext-session-lock`).

Plugs into `nordlys-comp`, **Niri**, **Hyprland**, or any generic `wlr-layer-shell` Wayland compositor.

## Build & Test

```sh
cargo test
cargo build --release
```

## Local development with sibling `nordlys-core`

```sh
cp .cargo/config.toml.local.example .cargo/config.toml
```
