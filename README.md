# vibebar-p4

⚠️ **Purely vibe-coded. Personal status bar for my own machine. Not intended for anyone else.** ⚠️

A custom Wayland status bar built with Rust and GTK4. It runs on my machine, against my compositors, my monitors, my mounts, and my external tools. The `flake.nix` and `PKGBUILD` exist for my own installs; they are not a promise of portability. Anything listed under [Hard-coded](#hard-coded--machine-specific) below is intentional and will not be made configurable.

This fork keeps its 32px layout, weather widget, D-Bus power profiles, per-monitor workspaces, Bluetooth audio details, and volume warning above 100%. It includes upstream fixes through `b16d0cf` plus child-process cleanup.

## Process cleanup

UI commands (`wpctl`, `brightnessctl`, terminal launchers, and optional module actions) use `src/process.rs` to wait asynchronously for every child. Script commands also wait for completion. This prevents zombie processes without blocking GTK or interfering with commands that capture output. On an in-place `SIGUSR2` restart, a startup reaper adopts the child PIDs inherited from the previous instance.

Brightness uses Sway IPC for the `eDP-1` toggle and off indicator, rather than repeatedly spawning `swaymsg`. Backlight changes use inotify with a bounded five-second fallback for drivers that accept watches without emitting events.

## Stack

- Rust 2024 edition, GTK4 + `gtk4-layer-shell` (Wayland layer-shell protocol)
- Compositor IPC: `niri-ipc`, `swayipc-async`, raw Unix sockets (Hyprland)
- Audio: `libpulse-binding`
- Media: `mpris` (D-Bus)
- System tray: `system-tray` (SNI host) + `x11rb` (XEmbed fallback for legacy icons)
- System info: `sysinfo`, `nix` (`statvfs`), direct sysfs reads
- Async: one shared `tokio` runtime (`src/runtime.rs`) for the tray/SNI backend and async modules (`aqi`, `scripts`); plain background threads for mainloop/polling modules (PulseAudio `volume`/`mic`, network, brightness inotify watcher)
- Full list in [`Cargo.toml`](Cargo.toml)

## Modules

```text
left:   battery  disk /  ram  cpu  weather  codex_usage
center: workspaces (per monitor)
right:  power_profiles  network  volume  brightness  clock  tray
```

| Module | What it does |
| --- | --- |
| `cpu` | Max frequency, temperature, per-core unicode load bars (▂▃▄▅▆▇█). Temperature hwmon is auto-discovered (`k10temp`/`coretemp`/`zenpower`/`k8temp`/`fam15h_power`). Click → `footclient -e btop`. 2s. |
| `ram` | Used memory %. 30s. |
| `disk` | Available space for a mount via `statvfs`. Registered for `/`. 300s. |
| `gpu` | AMD GPU busy %, frequency, power draw, and VRAM %. DRM card and hwmon are auto-discovered. Click → `lact`. 2s. |
| `network` | Default-route interface, IP, optional SSID, live up/down traffic with auto unit scaling. Hover → popover with details. Click → `footclient nmtui`. Traffic 1s, IP/SSID every 60 ticks. |
| `codex_usage` | ChatGPT icon and the lower of the remaining 5-hour and weekly Codex quotas. Hover for both quotas and reset times; click to refresh. Uses the Codex CLI's ChatGPT login and refreshes every 15 minutes, retrying failures after 15 seconds. Hidden when `codex` is not installed. |
| `workspaces` | Auto-detects **niri → Hyprland → sway**. Clickable workspace buttons with fixed icon mapping for names `1`–`7`. |
| `mpris` | Active player artist/title + playback-state icon. Click → `playerctl play-pause`. Truncates to ~60 chars. 1s. |
| `volume` | Default sink volume %, scroll adjusts ±5% via `wpctl`, click toggles mute. Reactive via libpulse subscription; hover shows sink and Bluetooth codec/battery details, with a warning above 100%. |
| `mic` | Default source; hidden unless muted. Click toggles mute via `wpctl`. Reactive via libpulse subscription. |
| `battery` | Aggregated `BAT0`/`BAT1` capacity with charging icon. Auto-hides when no battery is present. 30s. |
| `brightness` | Backlight %. Scroll adjusts ±5% via `brightnessctl`; click toggles `eDP-1` on Sway. Reads sysfs using inotify with a 5s fallback; output state comes from Sway IPC. Auto-hides when no backlight device exists. |
| `power_profiles` | Reactive D-Bus profile indicator; click cycles balanced/performance/power-saver. |
| `weather` | Location-aware weather with a three-day forecast popover; click to refresh. |
| `power_profile` (optional) | Cycles `powerprofilesctl` profiles (`power-saver` → `balanced` → `performance`) on click. 10s. |
| `clock` | Local time `Wed 19 Jun HH:MM`. Hover → full-year calendar popover. 30s. |
| `scripts` | Runs a command at an interval with an optional prefix and click command. Simple commands run directly; shell metacharacters fall back to `sh -c`. JSON stdout supporting `{"text": ...}`. `checkupdates \| wc -l` special-cased. |
| `aqi` | WAQI air-quality fetch for a hard-coded city/token. 30 min. |
| `tray` | StatusNotifierItem host plus a legacy XEmbed backend. |

The upstream `gpu`, `mpris`, `scripts`, `aqi`, `mic`, and command-based `power_profile` modules remain available in source but are not enabled in this fork's layout.

## Layer Shell

- Layer `Top`, namespace `vibebar-p4`, anchored bottom/left/right
- Surface height and exclusive zone: `32px`
- Input region is clipped to the bar height so any popover overflow above the bar stays click-through

## Running

```bash
cargo run --release
```

Send `SIGUSR2` to the running process to restart in-place via `execv`.

## NixOS

`flake.nix` exposes `packages.default` and `nixosModules.default`. The module (`programs.vibebar-p4.enable`) wraps `wpctl` (WirePlumber), `brightnessctl`, and `power-profiles-daemon` into `PATH`, installs the `brightnessctl` udev rules, enables `services.power-profiles-daemon` (toggle with `enablePowerProfilesDaemon`), and ships a `systemd.user.services.vibebar-p4` unit.

```nix
inputs.vibebar-p4.url = "github:linuxct/vibebar-p4";
# ...
modules = [
  vibebar-p4.nixosModules.default
  { programs.vibebar-p4.enable = true; }
];
```

An Arch [`dist/PKGBUILD`](dist/PKGBUILD) (`vibebar-p4-git`) is also included.

## Hard-coded / machine-specific

Intentional, not bugs:

- Optional `aqi.rs`: WAQI token + city `Murcia`
- `main.rs`: disk mount `/`
- `brightness.rs`: Sway display toggle targets `eDP-1`
- `weather.rs`: Cartagena/Murcia selection based on the local network
- `battery.rs`: only looks at `BAT0`/`BAT1`
- External commands assumed on `PATH`: `footclient`, `btop`, `lact`, `nmtui`, `wpctl`, `playerctl`, `ip`, `iwgetid`, `checkupdates`, `brightnessctl`, `powerprofilesctl`

CPU temperature hwmon and GPU DRM/hwmon paths are **auto-discovered**, not hard-coded.

## License

WTFPL (Do What The Fuck You Want To Public License) — see [LICENSE](LICENSE).
