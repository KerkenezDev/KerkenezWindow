# KerkenezWindow

**Native Fused Window Groups & 3D Cursor Bridge for Windows 11** — built in Rust with Win32, Direct2D, DirectWrite, and DirectComposition.

KerkenezWindow lets you combine independent application windows into a single unified group frame that behaves like one native Windows 11 window on the desktop and taskbar — and optionally bridges your mouse cursor smoothly across physically angled, curved, or mixed-DPI monitors described by **KerkenezDesk** (`desk.v1.json`).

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
- **System Tray & Bare Configurator**
  - Persistent Windows 11 notification area icon (toggleable via **Show system tray icon** to keep the taskbar clutter-free) with dynamic status tooltip and automatic `TaskbarCreated` recovery if `explorer.exe` restarts.
  - Launching `KerkenezWindow.exe` directly (or left-clicking the tray icon, or right-click → **Configure...**) opens a compact theme-aware DirectComposition popup (`320 px` DIP) anchored to the active monitor work area:
    - Live **Desk Profile status card** with a subtle **`Quit`** button and inline **Calibrate in KerkenezDesk** link when missing or mismatched.
    - Primary **3D Cursor Bridge** toggle switch.
    - Focused controls: **Edge gap tolerance** (`− / +` + wheel, `10–250 mm`), **Air gap jump** (`− / +` + wheel, `10–60°` + toggle), **Corner deadzone** (`− / +` + wheel, `0–80 px`), **Pause in fullscreen apps**, **Allow while dragging windows**, **Start with Windows** (creates a Windows Task Scheduler logon task with `RunLevel=HighestAvailable` via one-time UAC so elevated instances launch silently at logon without repeated prompts), **Show system tray icon**, and **Add Start Menu & Desktop Shortcuts**.
    - Automatically registers and auto-heals Windows integration on launch (without triggering UAC prompts): `HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\KerkenezWindow` for elevated machine-wide `C:\Program Files\Kerkenez\KerkenezWindow\` installs (falling back cleanly to `HKCU` for per-user runs and cleaning up stale entries on migration), Task Scheduler logon task (auto-upgrading legacy `HKCU\...\Run` entries when running elevated), per-user `.kwindow` file association, and existing Start Menu (`Programs\Kerkenez\Kerkenez Window.lnk`) / Desktop shortcuts (including Common Start Menu / Public Desktop when elevated, never recreating shortcuts you deleted).
    - Footer actions: **Reload**, **Calibrate...**, **Desk Folder**, plus the emergency keyboard kill-switch hint (**`Rescue: Ctrl+Alt+Shift+M`**).
  - Settings persist atomically to `%LOCALAPPDATA%\KerkenezWindow\config.json` (`<name>.<pid>.tmp` → `sync_all()` → rename).
- **3D Cursor Bridge (`KerkenezDesk` `desk.v1.json` Integration)**
  - Consumes `%APPDATA%\Kerkenez\desk\desk.v1.json` with shared read/write/delete flags, linear retry backoff, and a debounced `ReadDirectoryChangesW` watcher that live-reloads atomic temp-file swaps without tearing down the mouse hook.
  - Matches live Windows displays using raw Registry EDID 1.3/1.4 + SHA-256 fingerprint parity (`edidFingerprint` → `monitorDevicePath` → `gdiDeviceName`), prefers physical `PerMonitorV2` CCD rects, skips detached monitors, and retries bounded post-wake enumeration lag.
  - Dedicated `WH_MOUSE_LL` worker thread with zero-lock `try_read()` hot path, two-step **Dihedral Edge Unfolding** + **Viewer-Eye Raycast Fallback** (supporting flat, hinged, and curved cylindrical displays), positive seam overlap + lateral-overhang bezel-wall clamping, corner deadzones, drag coordination, and a dedicated `RegisterHotKey` rescue thread (`Ctrl+Alt+Shift+M`, never `WH_KEYBOARD_LL`).
  - Operates gracefully standalone: if `desk.v1.json` is absent, malformed, or matches fewer than 2 displays, the cursor hook remains unloaded with zero overhead while window fusing continues normally.
  - *(Note: `speed_scaling` remains disabled/off by default — global `SPI_SETMOUSESPEED` mutation is deferred to avoid fighting Windows Enhance Pointer Precision.)*
- **`.kwindow` Saved Workspaces**
  - Save the active layout template, split ratios, resolution-scaled frame placement, and member panes (Win32 executables, File Explorer folder paths, and packaged/Windows Terminal AUMID apps) to a `.kwindow` file.
  - Registers per-user `.kwindow` shell file association so workspaces can be launched directly from File Explorer or passed to a running instance.
- **Crash Recovery & Low Idle Footprint**
  - Maintains a recovery journal at `%LOCALAPPDATA%\KerkenezWindow\active_state.json`, a panic restore hook, and an idle out-of-process `--watchdog <pid>` helper so fused windows are cleanly restored if the host terminates unexpectedly.
  - Uses lazy DirectComposition surface initialization (WARP-first) and trims working set when no overlays or configurator popup are open.

---

## Requirements & Building from Source

### Prerequisites
- **OS:** Windows 11 (x64)
- **Rust toolchain:** Rust (`x86_64-pc-windows-gnu`, Edition 2021)
- **Resource compiler:** MinGW-w64 `windres` available in `PATH` (invoked by `build.rs` to compile `resources/KerkenezWindow.rc` and embed `resources/KerkenezDev.ico`)

### Build, Test, and Diagnostics

```powershell
# Run the release unit test suite
cargo test --release

# Build the release binary
cargo build --release

# Run the built-in smoke check (theme, DComp surfaces, ConfiguratorPopup, AppConfig,
# synthetic 3-display Dihedral/Raycast solver, desk.v1.json summary, .kwindow round-trip)
.\target\release\KerkenezWindow.exe --self-test

# Inspect resolved desk.v1.json, live displays, EDID fingerprints, match tiers, and seam links
.\target\release\KerkenezWindow.exe --desk-status
```

*(Note: `KerkenezWindow` uses `#![windows_subsystem = "windows"]`, so when running `--self-test` or `--desk-status` outside an attached console you can redirect output or run from a parent terminal.)*

---

## Usage & CLI Options

Launch `KerkenezWindow.exe` to run the background tray app, drag-to-fuse listener, and (when a matching `desk.v1.json` is present) 3D Cursor Bridge. A single-instance mutex prevents duplicate instances.

```powershell
# Launch normally (opens configurator popup, or focuses it if already running)
.\target\release\KerkenezWindow.exe

# Start silently in the background without opening the configurator (used by Start with Windows)
.\target\release\KerkenezWindow.exe --noconfigurator

# Open a saved workspace file directly (or double-click a .kwindow file in Explorer)
.\target\release\KerkenezWindow.exe --open "C:\Path\To\Workspace.kwindow"
.\target\release\KerkenezWindow.exe "C:\Path\To\Workspace.kwindow"

# Inspect live desk.v1.json match status and computed neighbor seam links
.\target\release\KerkenezWindow.exe --desk-status

# Run non-interactive initialization & round-trip self-test
.\target\release\KerkenezWindow.exe --self-test

# Remove scheduled startup task, shortcuts (per-user & common), startup entry,
# .kwindow association, and Uninstall registry entry (HKLM and/or HKCU)
# (keeps settings, saved workspaces, and the executable)
.\target\release\KerkenezWindow.exe --uninstall
.\target\release\KerkenezWindow.exe --uninstall --quiet
```

*(Internal mode: `--watchdog <pid>` is spawned automatically by the host process to restore fused windows on unexpected exit.)*

### Notes on Permissions, Safety & Privacy
- **UIPI / Elevated Windows:** Windows running with elevated (Administrator) integrity level cannot be fused by a non-elevated `KerkenezWindow` instance; the SnapBar displays an indicator when an elevated window is dragged. If `SetCursorPos` fails on an elevated target, the cursor bridge applies a brief backoff instead of spamming warps.
- **Fullscreen Auto-Pause & Pointer Lock:** When enabled, the cursor bridge pauses automatically on `QUNS_RUNNING_D3D_FULL_SCREEN` and borderless fullscreen non-browser apps (explicitly excluding `QUNS_BUSY` so fullscreen browser video keeps normal multi-monitor crossing). Active `ClipCursor` pointer confinement is always respected.
- **Touch & Stylus Passthrough:** Windows-promoted touch/pen events carrying signature `0xFF515700` pass through untouched.
- **Emergency Rescue Hotkey:** Press `Ctrl+Alt+Shift+M` at any time to immediately disable the 3D Cursor Bridge from a dedicated `RegisterHotKey` thread.
- **`.kwindow` Workspace Privacy:** Saved `.kwindow` JSON files record local executable paths, command-line arguments, and File Explorer folder paths. Review `.kwindow` files before sharing them publicly (`*.kwindow` is excluded in `.gitignore`).

---

## Project Structure

```text
├── build.rs                 # Invokes windres to embed application icon resource
├── Cargo.toml               # Crate manifest (Edition 2021, MIT)
├── Cargo.lock               # Locked dependency versions
├── .github/workflows/       # CI and tagged release workflows (windows-latest)
├── resources/
│   ├── KerkenezDev.ico      # Application icon
│   └── KerkenezWindow.rc    # Win32 resource script
└── src/
    ├── main.rs              # Entry point, single-instance handoff, --desk-status & --self-test
    ├── core/                # AppConfig + CursorBridgeConfig, DPI geometry, layout tree, .kwindow schema
    ├── cursor/              # WH_MOUSE_LL bridge worker, guards, rescue hotkey, lifecycle controller
    ├── desk/                # desk.v1.json schema/reader/watcher, EDID/SHA-256 matcher, 3D math & solver
    ├── group/               # GroupManager lifecycle, fusing, splitter drag, workspace launch, tray/bridge wiring
    ├── sys/                 # Win32 drag hook, UIPI checks, journal recovery, theme, window ops, OS/Run helpers
    └── ui/                  # DirectComposition context, tray, configurator, GroupFrame, SnapBar, SnapAssist, icons
```

---

## Open-Source Acknowledgments

KerkenezWindow relies on the Rust ecosystem, notably [`windows-rs`](https://github.com/microsoft/windows-rs), [`serde`](https://github.com/serde-rs/serde), and [`serde_json`](https://github.com/serde-rs/json), along with their transitive crates. Full attribution, versions, and license details are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

## License

This project is licensed under the MIT License — see [LICENSE](LICENSE) for the full text.
