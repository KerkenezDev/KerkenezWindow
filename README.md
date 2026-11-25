# KerkenezWindow (`dev`)

**Native Fused Window Groups for Windows 11** — built in Rust with Win32, Direct2D, DirectWrite, and DirectComposition.

> **Branch note:** This is the active `dev` branch. Behavior, `.kwindow` workspace fields, and visuals are under active development.

KerkenezWindow lets you combine independent application windows into a single unified group frame that behaves like one native Windows 11 window on the desktop and taskbar.

---

## Features

- **Drag-to-Fuse SnapBar & Peek Pill**
  - Drag any eligible window near the bottom screen edge to reveal the translucent DirectComposition **Peek Pill** and **SnapBar** layout selector with animated ghost drop previews.
  - Aspect-aware built-in layout templates:
    - **Standard:** `50 / 50`, `66 / 34`, `Three Columns`, `50 + Right Stack`, `66 + Right Stack`, `2x2 Grid`
    - **Ultrawide:** `50 / 50`, `25 / 50 / 25 Focus`, `Three Columns`, `60 + Right Stack`, `25 / 50 / 25 Stack`, `Four Columns`
    - **Portrait:** `50 / 50 Stack`, `66 / 34 Stack`, `Three Rows`, `Top + 2 Bottom`, `2x2 Grid`
- **Single-Window Host Frame**
  - Unified titlebar displaying grouped app names, composite taskbar icon built from member window icons, native Windows 11 Snap compatibility, and synchronized move, resize, minimize, and restore.
  - Cross-process Z-order synchronization so all panes in the group rise and layer together as a single window.
  - Interactive DirectComposition splitter strips for live proportional pane resizing, plus per-pane minimum-size enforcement with limit-border visual feedback.
- **Group Menu & Snap Assist**
  - Built-in group menu actions: **Change Layout...** (visual layout picker), **Save Workspace...**, **Swap Panes**, **Replace Active Pane**, **Detach Active Pane**, **Always on Top**, **Unfuse Group** (`Shift+Click`), and **Close All Panes** (`Alt+F4`).
  - **Snap Assist** empty-slot picker to fill vacant layout zones with already-open windows.
- **`.kwindow` Saved Workspaces**
  - Save the active layout template, split ratios, resolution-scaled frame placement, and member panes (Win32 executables, File Explorer folder paths, and packaged/Windows Terminal AUMID apps) to a `.kwindow` file.
  - Registers per-user `.kwindow` shell file association so workspaces can be launched directly from File Explorer or passed to a running instance.
- **Crash Recovery & Low Idle Footprint**
  - Maintains a recovery journal at `%LOCALAPPDATA%\KerkenezWindow\active_state.json`, a panic restore hook, and an idle out-of-process `--watchdog <pid>` helper so fused windows are cleanly restored if the host terminates unexpectedly.
  - Uses lazy DirectComposition surface initialization so idle memory stays minimal when no groups or overlays are active.

---

## Requirements & Building from Source

### Prerequisites
- **OS:** Windows 11 (x64)
- **Rust toolchain:** Rust (`x86_64-pc-windows-gnu`, Edition 2021)
- **Resource compiler:** MinGW-w64 `windres` available in `PATH` (invoked by `build.rs` to compile `resources/KerkenezWindow.rc` and embed `resources/KerkenezDev.ico`)

### Build, Test, and Self-Test

```powershell
# Run the release unit test suite
cargo test --release

# Build the release binary
cargo build --release

# Run the built-in smoke check (initializes theme, DirectComposition surfaces, Host Frame, and .kwindow round-trip)
.\target\release\KerkenezWindow.exe --self-test
```

*(Note: `KerkenezWindow` uses `#![windows_subsystem = "windows"]`, so when running `--self-test` outside an attached console you can redirect output or run from a parent terminal.)*

---

## Usage & CLI Options

Launch `KerkenezWindow.exe` to run the background drag-to-fuse listener. A single-instance mutex prevents duplicate instances.

```powershell
# Launch normally (listens for drag-to-fuse gestures)
.\target\release\KerkenezWindow.exe

# Open a saved workspace file directly (or double-click a .kwindow file in Explorer)
.\target\release\KerkenezWindow.exe --open "C:\Path\To\Workspace.kwindow"
.\target\release\KerkenezWindow.exe "C:\Path\To\Workspace.kwindow"

# Run non-interactive initialization & round-trip self-test
.\target\release\KerkenezWindow.exe --self-test
```

*(Internal mode: `--watchdog <pid>` is spawned automatically by the host process to restore fused windows on unexpected exit.)*

### Notes on Permissions & Privacy
- **UIPI / Elevated Windows:** Windows running with elevated (Administrator) integrity level cannot be fused by a non-elevated `KerkenezWindow` instance; the SnapBar displays an indicator when an elevated window is dragged.
- **`.kwindow` Workspace Privacy:** Saved `.kwindow` JSON files record local executable paths, command-line arguments, and File Explorer folder paths. Review `.kwindow` files before sharing them publicly (`*.kwindow` is excluded in `.gitignore`).

---

## Project Structure

```text
├── build.rs                 # Invokes windres to embed application icon resource
├── Cargo.toml               # Crate manifest (Edition 2021, MIT)
├── Cargo.lock               # Locked dependency versions
├── resources/
│   ├── KerkenezDev.ico      # Application icon
│   └── KerkenezWindow.rc    # Win32 resource script
└── src/
    ├── main.rs              # Entry point, single-instance handoff, CLI & --self-test
    ├── core/                # AppConfig, DPI geometry, layout tree, .kwindow schema
    ├── group/               # GroupManager lifecycle, fusing, splitter drag, workspace launch
    ├── sys/                 # Win32 drag hook, UIPI checks, journal recovery, theme, window ops, OS launch
    └── ui/                  # DirectComposition context, GroupFrame, SnapBar, SnapAssist, icons, borders
```

---

## Open-Source Acknowledgments

KerkenezWindow relies on the Rust ecosystem, notably [`windows-rs`](https://github.com/microsoft/windows-rs), [`serde`](https://github.com/serde-rs/serde), and [`serde_json`](https://github.com/serde-rs/json), along with their transitive crates. Full attribution, versions, and license details are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

## License

This project is licensed under the MIT License — see [LICENSE](LICENSE) for the full text.
