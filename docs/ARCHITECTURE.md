# Architecture

How Wingman is put together, and why it is put together that way.

## The shape of it

Wingman is a [Tauri 2](https://tauri.app/) application: a Rust process that owns
a WebView2 window. The interface is React; the privileged work is Rust. They talk
over Tauri's IPC and nothing else.

```mermaid
flowchart TB
    subgraph Web["WebView2 (untrusted-by-design)"]
        UI["React components"]
        HOOKS["hooks/<br/>events · queue · storage"]
        API["lib/api.ts"]
        UI --> HOOKS --> API
    end

    subgraph Rust["Rust process"]
        CMD["commands.rs<br/>the command surface"]
        WG["winget.rs<br/>process control + parsing"]
        ERR["error.rs<br/>exit codes → typed errors"]
        LOG["logging.rs"]
        CMD --> WG --> ERR
        CMD --> LOG
    end

    EXE(["winget.exe"])

    API -->|"invoke(name, args)"| CMD
    WG -->|"argv"| EXE
    EXE -.->|"stdout / stderr"| WG
    CMD -.->|"emit()"| HOOKS
```

The frontend has no shell access, no filesystem access, and no network access
(the CSP forbids it). Every capability it has is a named command in
`commands.rs`. Adding a capability means adding a command — which is the point.

## Why an enum instead of a trait

`winget.rs` exposes a `Backend` enum with one variant today (`Cli`). The obvious
Rust idiom would be a `PackageSource` trait, but async trait objects need an
extra dependency, and the seam only ever has one implementation live at a time.
An enum keeps the dispatch honest and the dependency list short. When the COM
backend lands it becomes a second variant; no call site changes.

## Talking to winget

### Invocation

Every call goes through `base_command()`, which pipes stdout and stderr and sets
`CREATE_NO_WINDOW` so console windows never flash behind the interface.
Arguments are always separate argv entries. There is no shell anywhere in the
path, and `validate_id` rejects identifiers that start with `-` before they can
be read as flags.

### Reading the output

winget's table output is harder to parse than it looks:

1. **Columns are aligned by display width, not character count.** A CJK name
   occupies two terminal columns per character. Slicing by character index eats
   one character per wide glyph — which is exactly the bug the `handles_cjk_names`
   test was written to catch. `slice_cols` walks the string accumulating
   `unicode-width` instead.

2. **The dashed separator carries no column information.** It is one continuous
   run of dashes, so splitting it yields a single column. Boundaries come from
   the positions of the known header labels instead.

3. **The progress bar rewrites lines with `\r`.** A whole spinner animation, and
   sometimes the header itself, can arrive as one logical line. Everything is
   split on both `\r` and `\n` before parsing.

4. **Some shells return UTF-16 with a BOM.** `decode` sniffs the BOM and falls
   back to UTF-8.

A `proptest` case throws arbitrary strings at the parser and asserts it neither
panics nor produces a row without an identifier.

### There is no JSON

`winget search --output json` does not exist — verified against winget 1.29.290,
which answers `Argument name was not recognized for the current command`. Only
`winget export` emits JSON, and only for the installed list. Parsing the table is
the only route to search results today; the COM API is the way out, and the
`Backend` enum is where it will attach.

## Long-running operations

Installs stream rather than block:

```
run_action
  ├── spawn winget, register its pid
  ├── stdout reader ─┐
  │                  ├─→ mpsc channel ─→ progress callback ─→ emit("winget-progress")
  ├── stderr reader ─┘
  ├── idle watchdog: 4 hours with no output at all → kill
  └── wait() → exit code → typed error or Ok
```

Both streams feed one channel so ordering stays roughly chronological and a
chatty stderr cannot deadlock a full stdout pipe.

The watchdog is that patient because silence means nothing. Since 1.29 winget
prints no progress at all when its output is a pipe, so a long download is quiet
from "Downloading…" to the end. For the same reason the row shows a percentage
only with older versions; with current ones the bar is indeterminate.

### Cancellation

`OpRegistry` maps operation ids to process ids. Cancelling marks the entry and
runs `taskkill /F /T`, killing the _tree_ — winget launches the real installer as
a child, so killing winget alone leaves the installer running. The same registry
is drained when the window closes, for the same reason.

The entry stays until the operation ends. If Windows refuses the kill, which it
does for an elevated installer when Wingman is not elevated, the mark is taken
back: the user is told, can try again, and a later failure is not mistaken for a
cancellation.

Draining also _closes_ the registry. The frontend reacts to a killed operation by
starting the next one in its queue, so without that step closing the window
would launch an installer nobody is watching.

`cancel` is an `async` command deliberately: synchronous Tauri commands run on
the main thread, and a blocking `taskkill` there freezes the window.

### How an operation reports back

`winget-done` is the only report of how an operation ended. The promise returned
by `invoke("install", …)` rejects only when the operation never started, such as
an invalid identifier. Reporting through both showed every failure twice.

### One at a time

Windows Installer refuses to run two MSIs at once, and winget reports the second
as `0x8A150102`. The frontend's `useOperationQueue` therefore serialises
everything the user starts; the backend's `run_capture_retrying` adds backoff for
reads that fail because something _outside_ Wingman is in the way.

Reads have a conflict of their own. When winget's package index is more than 15
minutes old, the next query downloads and installs a new one, which can take half
a minute. A query running at that moment may see the index replaced underneath it
and fail with `0x80071130`. The two list commands therefore take turns, and that
failure is retried.

### Update all

"Update all" queues one `winget upgrade --id …` per package. `upgrade --all`
would be a single command, but it knows nothing about Wingman's pins and would
update the packages the user asked to skip.

winget has skips of its own: a manifest can ask to be updated only by name.
`winget upgrade` prints those in a second table, with different column widths, so
`parse_tables` re-reads the boundaries at every header and `parse_upgradable`
flags them. They stay in the list, but "Update all" leaves them alone.

### Restarting as administrator

`elevation.rs` starts an elevated copy through `ShellExecuteEx` and exits. The
copy receives `--wait-for-pid=<old pid>` and waits for that process to end before
doing anything else. Without the wait, the single-instance plugin would see the
old copy, focus it and quit — right before the old copy exits too.

The new copy also waits for WebView2 to let go of its data folder. The browser
process ends a moment after the window, and starting before that delayed the new
window by anything from 2 to more than 20 seconds.

The opposite case needs help as well. A normal launch cannot open the mutex of an
elevated copy, and the plugin reads that refusal as "nobody is running".
`defer_to_elevated_instance` checks for exactly that refusal, brings the elevated
window forward and exits.

An operation may be running when the dialog appears, because the queue moves on
as soon as one fails. The dialog names it and says it will be interrupted.

## Deep-clean uninstall

`cleanup.rs` finds what an uninstaller left behind — folders, registry keys,
autostart values, shortcuts — and removes what the user approves. This is the
one part of Wingman that deletes things winget does not know about, so its
design is deliberately paranoid:

```
confirm dialog (checkbox on)
  └── prepare_cleanup       BEFORE the uninstall: snapshot the ARP entry
                            (DisplayName, Publisher, InstallLocation) — the
                            uninstaller is about to erase it
  └── uninstall runs        (existing queue/flow)
  └── scan_leftovers        AFTER success: match snapshot + name against
                            well-known roots; return preview items with
                            opaque ids; store paths server-side
  └── CleanupDialog         user reviews, unchecks, confirms
  └── clean_leftovers(ids)  re-validate every guard, then delete
```

The rules, in order of importance:

1. **Nothing is deleted without a preview.** Scan and clean are separate
   commands; the scan is read-only.
2. **Deletions are recoverable.** Folders and shortcuts go through the `trash`
   crate to the Recycle Bin. Registry keys are exported with `reg.exe export`
   to `%LOCALAPPDATA%\Wingman\backups\<pkg>-<ts>\` first — and if the export
   fails, the key is _not_ deleted.
3. **The frontend never supplies a path.** Scan results live in a session store
   inside the Rust process keyed by opaque ids; `clean_leftovers` accepts only
   those ids. A compromised webview cannot name a path to delete.
4. **Guards are re-checked at delete time.** `is_protected_path` refuses drive
   roots, the Windows directory, every known root itself (AppData, Program
   Files, the user profile…), and Wingman's own data. `is_safe_reg_subkey`
   refuses anything outside `Software\*`, anything directly under
   `Software\Microsoft` (except the sanctioned `…\CurrentVersion\Uninstall\<app>`
   leftover), and any leaf on the deny-list.
5. **Matching is conservative.** Names are sanitized (`"7-Zip 23.01 (x64)"` →
   `"7-Zip"`), must be ≥ 3 characters, and generic words (`app`, `setup`,
   `cache`, …) plus multi-product vendors (`Google`, `Adobe`, …) are
   deny-listed as standalone targets — `Software\Google\Chrome` can be offered,
   `Software\Google` cannot. A vendor folder is only offered whole when the
   app's entry is its _single_ child. High-confidence findings are pre-checked
   in the dialog; "possible" matches start unchecked.

A `proptest`-style unit suite pins the guards; `clean_refuses_protected_targets…`
asserts that even a forged session item aimed at `C:\` or `Software\Microsoft`
is refused at the last line of defense.

## Errors

`error.rs` maps winget's exit codes onto variants that imply an action:

| Exit code    | Variant             | What the UI does                    |
| ------------ | ------------------- | ----------------------------------- |
| `0x8A150019` | `NeedsElevation`    | offers to relaunch as admin         |
| `0x8A150014` | `NotFound`          | shows an empty result, not an error |
| `0x8A150102` | `SourceBusy`        | suggests waiting                    |
| `0x8A150011` | `HashMismatch`      | reports that nothing was run        |
| `0x8A15002B` | `NoUpdateAvailable` | says there is nothing newer         |
| `0x8A15010C` | `Cancelled`         | a quiet toast                       |

Do not add a code from memory. `winget error <code>` prints the name winget gives
it, and the `exit_codes_match_winget` integration test checks the whole list that
way.

Exit codes are not always populated, so the mapper also sniffs stderr for the
cases users actually hit. Anything unrecognised becomes `CommandFailed`, carrying
the last lines winget printed. The enum is serialised with
`#[serde(tag = "kind", content = "detail")]`, and `lib/types.ts` mirrors it; a
test reads `error.rs` and fails when the two have different variants.

## Frontend notes

**Events.** `useWingetEvents` tracks a `disposed` flag because `listen()` resolves
_after_ the effect's cleanup runs under StrictMode. Without it the first
subscription leaks and every event arrives twice — which is exactly the duplicate
log bug that shipped in the MVP. There is a regression test.

**Identity discipline.** `PackageRow` is memoised, and anything unstable in its
props quietly defeats that. Its `state` is rebuilt for every row on every render,
so the comparison looks at the fields rather than the object. Handlers have to be
stable: `useOperationQueue` returns functions that never change, and
`handleCancel` reads progress through a ref. A test counts row renders during a
progress tick.

**Virtualisation.** Lists over 40 rows render through `@tanstack/react-virtual`.
Because only a slice is in the DOM, the wrapper elements carry `aria-posinset`
and `aria-setsize` so assistive tech reports the real position. Those attributes
belong on the element with the `listitem` role, not on the row itself — putting
them on a plain `div` is an `aria-allowed-attr` violation, which the `axe` test
now catches.

**Language.** `t()` is a plain function reading module state, not a hook. Changing
language calls `setLang` and remounts the tree via a `key`. Cheap, and it avoids
threading a context through every component. The cost is that tests must reset
the language between cases.

## Security posture

- **CSP is explicit and split.** Stylesheets must come from the bundle
  (`style-src-elem 'self'`), while `style-src-attr 'unsafe-inline'` is
  unavoidable: React and the virtualiser set element styles through the `style`
  attribute. `connect-src` allows only Tauri's own IPC origin, so the interface
  cannot reach the network at all.
- **Capabilities are enumerated.** `capabilities/default.json` lists the dialog
  permissions one by one. Core and notifications use their default sets.
- **No shell at all.** `relaunch_elevated` calls `ShellExecuteEx` with the
  executable path, so there is no command line to interpolate it into.
- **Only http(s) links open.** `open_url` refuses every other scheme, and the
  window has no permission to call the opener plugin around it.

## Testing

| Layer                    | Where                                                  | Runs in CI                                             |
| ------------------------ | ------------------------------------------------------ | ------------------------------------------------------ |
| Parser, registry, errors | `src-tauri/src/**` unit tests                          | yes                                                    |
| Property tests           | `proptest` in `winget.rs`                              | yes                                                    |
| Live winget              | `src-tauri/tests/integration.rs`                       | yes, non-blocking; `#[ignore]` elsewhere, needs winget |
| Components               | `src/**/*.test.tsx`                                    | yes                                                    |
| Whole app                | `src/App.test.tsx`                                     | yes                                                    |
| Accessibility            | `src/a11y.test.tsx` via `axe-core`                     | yes                                                    |
| Translations             | `src/i18n.test.ts` — key parity, placeholders, plurals | yes                                                    |

Coverage thresholds are a ratchet set just under current numbers: they exist to
stop coverage sliding backwards, not to describe a goal.
