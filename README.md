# tmux-deck

[![CI](https://github.com/Aristoddle/tmux-deck/actions/workflows/ci.yml/badge.svg)](https://github.com/Aristoddle/tmux-deck/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Zero-dependency Rust workspace engine for tmux.** Turn every terminal tab into an independent tmux desktop: pop any pane out of a split or grid into a solo focus session while keeping a live read-only mirror tile in place, assemble live `2×2` / `3×2` / `4×4` monitor grids, reuse idle blank shells on new-tab open, and safely reap detached ghost shells.

- **Single 379 KB binary**, zero external crates (`std` only, LTO + stripped)
- **19.7× faster startup** and **12.6× lower memory** than the Python prototype (`3.7 ms` / `1.7 MiB` vs `72.2 ms` / `21.6 MiB`)
- **Zero resident wrapper processes** for live mirror tiles (`exec` directly into read-only grouped tmux sessions with attach-armed `destroy-unattached on`)
- **Race-safe & fail-closed**: 10 s atomic `@fleet_claiming` lease on idle-shell reuse, fail-closed child-process check (`pgrep`/`ps`), and exact `SID=NAME` confirmation binding for idle-shell reaping

## Mental Model

```mermaid
flowchart LR
    subgraph Monitor["Monitor Tab (2×2 / 3×2 / 4×4 Grid)"]
        T1["Tile 1 [live mirror]"]
        T2["Tile 2 [live mirror]"]
        T3["Tile 3 [live mirror]"]
        T4["Tile 4 [live mirror]"]
    end

    subgraph Solo["Focus Tab (Full-screen Collaboration)"]
        S2["Solo Session (real pane, full input)"]
    end

    T2 -- "open-tile-solo / popout --mirror" --> S2
    S2 -. "read-only grouped mirror\n(ignore-size, destroy-unattached on)" .-> T2
    S2 -- "dock (returns pane & cleans mirror)" --> T2
```

- **Monitoring vs. Deep Collaboration:** Keep a `2×2` or `3×2` live grid on one tab to watch multiple agents or builds, then jump into any tile solo (`popout --mirror` / `open-tile-solo`) in a full-screen tab without breaking the grid layout. When you're done, `dock` snaps the real pane back into its original split.
- **No Ghost-Shell Sprawl:** Opening a new tab (`adopt-or-create`) first reuses an existing detached, idle, unlabeled blank shell (never stealing a labeled or active session) before minting a new one.

## Benchmarks (Apple Silicon, `hyperfine`)

Measured with `hyperfine --warmup 5 --runs 30` against the stdlib Python `tmux-workspace` prototype:

| Command | Rust `tmux-deck` | Python `tmux-workspace` | Delta |
|---|---:|---:|---|
| Cold CLI startup (`--help`) | **3.7 ± 0.5 ms** (`1.7 MiB`) | 72.2 ± 7.0 ms (`21.6 MiB`) | **19.7× faster**, **12.6× less RAM** |
| Live tmux IPC (`doctor`, 2 sessions) | **12.6 ± 2.5 ms** (`5.1 MiB`) | — | Single-binary direct IPC |
| Release artifact size | **379 KB** | Requires Python 3 runtime | Zero dependencies |

## Quick Start

### Build & Install

```bash
# From this repo (offline-safe, zero crates.io dependencies)
cargo build --release --locked --offline --manifest-path tools/tmux-deck/Cargo.toml
install -m 755 tools/tmux-deck/target/release/tmux-deck ~/.local/bin/tmux-deck

# Verify
tmux-deck --self-test
tmux-deck doctor
```

In this dotfiles repo, `.chezmoiscripts/run_onchange_after_51-build-tmux-deck.sh.tmpl` automatically rebuilds and `--self-test`-verifies `~/.local/bin/tmux-deck` whenever `tools/tmux-deck/` changes.

### Commands

```text
tmux-deck adopt-or-create   [--pane %ID] [--client TTY] [--cwd DIR] [--no-adopt] [--print-only]
tmux-deck popout            [--pane %ID] [--client TTY] [--mirror] [--stay] [--print-only]
tmux-deck open-tile-solo    [--pane %ID] [--client TTY] [--print-only]
tmux-deck dock              [--pane %ID] [--client TTY]
tmux-deck grid              --sessions SID1,SID2,... [--name NAME] [--label LABEL] [--client TTY] [--print-only]
tmux-deck grid-picker       [--client TTY]
tmux-deck reap-idle         [--min-idle SECS] [--include-named] [--apply] [--json]
tmux-deck reap-idle-prompt  [--client TTY] [--min-idle SECS] [--include-named] [--yes]
tmux-deck doctor
tmux-deck --self-test | --version | --help
```

### Example Keybindings (tmux + Alacritty)

```tmux
# Pop current split pane into a solo session while leaving a live mirror behind
bind-key O run-shell "tmux-deck popout --pane '#{pane_id}' --client '#{client_tty}' --mirror"

# Dock a solo pane back into its original split/grid
bind-key D run-shell "tmux-deck dock --pane '#{pane_id}' --client '#{client_tty}'"

# Build a multi-session live monitor grid via fzf
bind-key G display-popup -E -w 70% -h 70% "tmux-deck grid-picker --client '#{client_tty}'"

# Reuse an idle blank shell or create a new tab
bind-key N run-shell "tmux-deck adopt-or-create --pane '#{pane_id}' --client '#{client_tty}'"
```

For Linux Alacritty parity with macOS `Cmd+T` / `Cmd+Shift+P`, map `Ctrl+Shift+T` (new tab / adopt-or-create) and `Ctrl+Shift+P` (palette) in `alacritty.toml`.

## Environment Variables

| Variable | Purpose |
|---|---|
| `TMUX_DECK_SOCKET` / `TMUX_FLEET_SOCKET` | Target a named tmux server (`tmux -L <name>`) |
| `TMUX_DECK_SOCKET_PATH` / `TMUX_FLEET_SOCKET_PATH` | Target an explicit tmux socket path (`tmux -S <path>`) |
| `TMUX_BIN` | Override `tmux` binary path |
| `FZF_BIN` | Override `fzf` binary path for `grid-picker` |
| `FLEET_GHOST_REAPER_BIN` | Override idle-shell reaper executable for `reap-idle*` |
| `TERMINAL_ADOPT_STRICT_PRISTINE=1` | Restrict `adopt-or-create` to Pass 1 pristine sessions only |

## Demo

Record the terminal demo with [Charmbracelet VHS](https://github.com/charmbracelet/vhs):

```bash
vhs tools/tmux-deck/demo/tmux-deck.tape
```

## Testing

```bash
cargo test --manifest-path tools/tmux-deck/Cargo.toml
```

The integration suite (`tests/integration.rs`) spins up isolated `tmux -L tdeck-test-*` servers per test and tears them down via `Drop`, so it never touches your active tmux sessions.

## License

MIT — see [LICENSE](LICENSE).
