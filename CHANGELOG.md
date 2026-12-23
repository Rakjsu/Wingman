# Changelog

All notable changes to **Wingman** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Deep-clean uninstall** — an opt-out checkbox on the uninstall confirmation.
  Wingman snapshots the app's registry uninstall entry _before_ removal (the
  uninstaller erases it), then scans well-known leftover locations afterwards:
  AppData / ProgramData / Program Files folders, `HKCU`/`HKLM` Software keys,
  autostart (Run) values, and Start Menu / Desktop shortcuts. Every finding is
  previewed with its size and the reason it matched; nothing is deleted until
  the user confirms the selection. Folders and shortcuts go to the **Recycle
  Bin**; registry keys are exported to a **`.reg` backup** under
  `%LOCALAPPDATA%\Wingman\backups` before deletion. Matching is guarded by a
  deny-list (never `Microsoft`, `Windows`, bare vendor nodes of multi-product
  publishers, drive roots, the user profile, …) and the guards are re-checked
  at deletion time; the frontend only ever sends opaque item ids, never paths.
- **Light / dark / system theme** with a switcher in the sidebar; "system" follows the OS live
- **Sidebar navigation** replacing the tab bar, with live badges for installed and upgradable counts
- **History** section listing every operation with its outcome and timestamp
- **Favorites** — star any package to pin it to the top of Discover
- **Pins** — mark a package to be skipped by "Update all"
- **Cancel what is still waiting** — queued operations can be dropped one by one or all at once
- **Batch uninstall** — select several installed packages and remove them in sequence
- **Package details** dialog: publisher, licence, description, homepage, and installable version list
- **Install a specific version** from the details dialog
- **Export / import** package lists via `winget export` / `winget import`
- **Cancel** a running install, uninstall or upgrade; the whole process tree is killed
- **Progress bars** on each row, with a percentage when winget reports one. winget 1.29 and newer report none when another program reads their output
- **Confirmation dialogs** before uninstalling, batch-uninstalling, updating everything, or importing a list
- **Toasts** for completed operations, with an activity log panel that can be copied or opened on disk
- **Onboarding screen** when winget is missing or older than 1.6, linking to the Microsoft Store
- **Administrator relaunch** offered automatically when winget reports it needs elevation
- **Local filtering and sorting** of the installed list (by name, identifier or source)
- **Source filter** for search (winget / msstore)
- **Background update check** every six hours with a native notification
- **Persistent logs** in `%LOCALAPPDATA%\Wingman\logs`, rotated daily
- **Window position and size** are remembered between sessions
- `Ctrl+4` opens History alongside the existing shortcuts
- Frontend test suite (Vitest + Testing Library) and Rust integration tests against a live winget
- GitHub Actions CI: type-check, lint, format check, unit tests, clippy, `cargo fmt`, npm/cargo audit, and a tagged release job that bundles the MSI and NSIS installers
- ESLint, Prettier, and Dependabot configuration

### Changed

- Renamed Cargo package from `tauri-app` to `wingman` and added an explicit `[[bin]]` section so the produced binary is `Wingman.exe` (was `tauri-app.exe`)
- Renamed the Rust library crate from `tauri_app_lib` to `wingman_lib`
- Errors are now a typed enum mapped from winget's exit codes, so the UI can offer the right recovery instead of printing raw text
- Read-only winget calls retry with backoff after a transient failure (network, timeout, winget busy), and each attempt times out after 90 seconds
- Search results are cached for five minutes and invalidated after any mutating operation
- The installed list loads at startup; updates are checked a few seconds later, or as soon as the Updates section is opened
- Lists over 40 rows are virtualised
- Release profile builds with LTO, one codegen unit, symbol stripping and `panic = "abort"`
- Package identifiers coming from the frontend are validated before reaching the process layer
- "Update all" queues one update per listed package instead of running `winget upgrade --all`. Packages whose manifest asks to be updated only by name are left out, as winget itself does
- The installed and update lists reload once the queue is empty, instead of after every operation
- An operation is stopped automatically after four silent hours instead of 30 minutes, which could cut a long install in half
- The restart-as-administrator dialog says so when it would interrupt a running operation
- A running import is shown and can be stopped
- Building needs Rust 1.89, which the dependencies already required
- A failure winget explains only on standard output now shows that explanation

### Fixed

- **Duplicate log lines**: every winget event was handled twice because a subscription that resolved after React's StrictMode teardown was never unsubscribed. Covered by a regression test
- **Truncated names in non-Latin scripts**: the table parser sliced by character index while winget pads by display width, dropping one character per wide (CJK) glyph
- **stderr was discarded**: winget's error output is now streamed and surfaced alongside stdout
- **Orphaned installers**: closing the window now kills the winget process tree instead of leaving installs running invisibly
- **"Update all" ignored pins**: skipped packages were left out of the preview and then updated anyway
- **"Restart as administrator" did nothing**: the program path never reached PowerShell, and the elevated copy would have closed itself on finding the old one still open. It now asks Windows directly and waits for the old copy to exit
- **Six of the nine winget exit codes were mapped to the wrong error** — a failed MSI showed as "winget is busy", and "no update available" as "no installer for your system". An integration test now checks them against `winget error`
- **The log stopped at the first line that was not UTF-8**, which installers printing in the system code page produce
- **Closing the window could start the next queued operation** and leave it running with no window
- Cancelling an operation, or needing administrator rights, also raised an error banner
- Packages whose installed version winget cannot read were listed as updatable, but updating one failed
- Messages for queued packages showed the identifier instead of the name
- A cancel that Windows refused was reported as done
- A second copy could open while an elevated one was running
- An import that failed partway did not reload the lists
- **An error could appear on startup**, with the installed list left empty: when winget had to refresh its package index, the two lists were requested at once and one of them failed. They now take turns, and a query that meets an index refresh is retried
- winget queries that timed out kept running next to their own retry
- Every visible row was redrawn on each progress tick
- The release job never ran, because the workflow did not start on tags
- Content Security Policy was disabled (`csp: null`) and is now an explicit allow-list
- The capability file granted the whole `opener` plugin. The window now has no opener permission at all: links and folders open only through Wingman's own commands, which validate the target

### Security

- Cleared every advisory reported by `npm audit` (all in build and test tooling) and the five `cargo audit` vulnerabilities, in `cookie`, `serde_json` and `url`

### Removed

- Unused scaffold images, iOS and Android icons, dependencies, translations and commands

### Planned

- **Drive winget through its COM API** (`Microsoft.Management.Deployment`) instead of parsing
  console output. Verified feasible on 2026-08-21: the winmd ships with App Installer and the
  out-of-process COM server activates from an unpackaged process. The `Backend` enum in
  `winget.rs` is the seam it will plug into. Note that `winget search --output json` does **not**
  exist (checked against winget v1.29.290), so COM is the only route to structured results.
- Code-signed MSI (unsigned builds trip SmartScreen)
- Auto-updater via `tauri-plugin-updater`
- Publish manifest to [winget-pkgs](https://github.com/microsoft/winget-pkgs) as `Rakjsu.Wingman`
- Landing page on GitHub Pages

## [0.1.0] - 2026-05-14

Initial public MVP.

### Added

- Tauri 2 + React 19 + TypeScript scaffold with tokio-based winget wrapper
- Three-tab UI: **Discover** / **Installed** / **Updates**
- Search packages with 400 ms debounce
- Install, uninstall, upgrade individual packages
- Upgrade all available packages in one click
- Streaming progress events (`winget-progress` / `winget-done`) shown in a live log panel
- UTF-16 BOM-aware tabular parser for `winget` output, tolerant of progress/spinner noise
- Featured grid of curated popular packages on the empty Discover state
- Minimal in-house i18n (PT-BR / EN) auto-detected from `navigator.language`
- Keyboard shortcuts: `Ctrl+F` focus search, `Ctrl+1/2/3` switch tabs, `Esc` dismiss error
- Custom Wingman icon (W glyph in blue gradient) generated for Windows / macOS / Linux / iOS / Android targets
- Dark theme with accessible contrast
- Unit tests for the table parser

[Unreleased]: https://github.com/Rakjsu/Wingman/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/Rakjsu/Wingman/releases/tag/v0.1.0
