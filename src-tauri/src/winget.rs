use crate::error::WingetError;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthChar;

/// winget 1.6 (App Installer 1.21) is the first release where every flag this
/// app relies on is present — notably `--disable-interactivity`, which landed
/// in 1.4, and a stable `upgrade --include-unknown`. Older builds would need
/// interactive prompts we cannot answer from a GUI.
pub const MIN_SUPPORTED_VERSION: (u32, u32) = (1, 6);
/// Catalogue reads. Long enough for a cold source refresh over a slow link.
const LIST_TIMEOUT_SECS: u64 = 90;
/// Last resort for an operation that never ends. Silence proves nothing: since
/// 1.29 winget prints no progress at all when its output is a pipe, so a large
/// download or install is legitimately quiet from start to finish. A person who
/// can see that something is stuck has the Cancel button.
const ACTION_IDLE_TIMEOUT_SECS: u64 = 4 * 60 * 60;
/// Keeps console programs from flashing a window behind the UI.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How many of winget's last stdout lines explain a failure it did not write to
/// stderr — enough for "Installer failed with exit code: …" plus the log path.
const FAILURE_TAIL_LINES: usize = 3;
const MAX_QUERY_LEN: usize = 200;
const SEARCH_CACHE_CAPACITY: usize = 20;
const SEARCH_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub id: String,
    pub version: String,
    pub available: Option<String>,
    pub source: Option<String>,
    /// Populated by `search` when winget reports why a package matched
    /// (moniker, tag, …). Useful to explain surprising results to the user.
    pub matched_on: Option<String>,
    /// winget lists these apart and leaves them out of `upgrade --all`: their
    /// manifest asks to be updated only when named. Set by `list_upgradable`.
    pub requires_explicit_upgrade: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PackageDetails {
    pub id: String,
    pub name: String,
    pub publisher: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub versions: Vec<String>,
}

/// One line of streamed output plus, when winget reported one, a percentage.
#[derive(Debug, Clone, Serialize)]
pub struct ProgressLine {
    pub line: String,
    pub percent: Option<u8>,
    pub is_stderr: bool,
}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------

/// winget emits UTF-16 with a BOM in some shells and plain UTF-8 in others.
pub fn decode(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        cow.into_owned()
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        cow.into_owned()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

// ---------------------------------------------------------------------------
// Input validation
// ---------------------------------------------------------------------------

/// Package ids reach us from the frontend. They are passed as separate argv
/// entries (never through a shell), but a leading dash would still be read by
/// winget as a flag, so reject those outright.
pub fn validate_id(id: &str) -> Result<(), WingetError> {
    if id.is_empty() || id.len() > 256 {
        return Err(WingetError::InvalidId(
            "identifier must be 1-256 characters".into(),
        ));
    }
    if id.starts_with('-') {
        return Err(WingetError::InvalidId(
            "identifier must not start with '-'".into(),
        ));
    }
    if id.chars().any(|c| c.is_control()) {
        return Err(WingetError::InvalidId(
            "identifier must not contain control characters".into(),
        ));
    }
    Ok(())
}

fn validate_query(query: &str) -> Result<(), WingetError> {
    if query.len() > MAX_QUERY_LEN {
        return Err(WingetError::InvalidQuery(format!(
            "query must be at most {MAX_QUERY_LEN} characters"
        )));
    }
    if query.chars().any(|c| c.is_control()) {
        return Err(WingetError::InvalidQuery(
            "query must not contain control characters".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Output parsing
// ---------------------------------------------------------------------------

/// Extract a percentage from a winget progress line, e.g. `"███▒▒▒  42%"`.
pub fn parse_progress(line: &str) -> Option<u8> {
    let trimmed = line.trim_end();
    let idx = trimmed.rfind('%')?;
    let digits: String = trimmed[..idx]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u16>().ok().map(|v| v.min(100) as u8)
}

/// True for lines that are pure spinner / progress-bar noise.
pub fn is_noise(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return true;
    }
    // Block-drawing characters used by the progress bar.
    if t.contains('\u{2588}') || t.contains('\u{2592}') || t.contains('\u{2593}') {
        return true;
    }
    // Spinner frames: only -, \, |, / and spaces.
    if t.chars().all(|c| matches!(c, '-' | '\\' | '|' | '/' | ' ')) {
        return true;
    }
    false
}

/// Total terminal columns a string occupies.
fn display_width(s: &str) -> usize {
    s.chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum()
}

/// Take the characters that render between display columns `[start, end)`.
///
/// winget pads its table by *display width*, so a CJK name (2 columns per
/// character) shifts every later column relative to a plain character count.
/// Slicing by char index silently eats a character per wide glyph.
fn slice_cols(line: &str, start: usize, end: Option<usize>) -> String {
    let mut col = 0usize;
    let mut out = String::new();
    for ch in line.chars() {
        if col >= start && end.is_none_or(|e| col < e) {
            out.push(ch);
        }
        col += UnicodeWidthChar::width(ch).unwrap_or(0);
        if end.is_some_and(|e| col >= e) {
            break;
        }
    }
    out.trim().to_string()
}

const KNOWN_COLS: &[&str] = &["Name", "Id", "Version", "Match", "Available", "Source"];

/// (header, value) pairs, in column order.
type Row = Vec<(String, String)>;

struct ParsedLine {
    row: Row,
    /// Whether the line has the gaps a table row must have; see `fits_columns`.
    fits: bool,
}

/// winget leaves at least one blank before every column, so a real row has a
/// space right before each column starts. Prose is usually cut in mid-word.
fn fits_columns(line: &str, cols: &[(String, usize)]) -> bool {
    let mut col = 0usize;
    for ch in line.chars() {
        let next = col + UnicodeWidthChar::width(ch).unwrap_or(0);
        if ch != ' '
            && cols
                .iter()
                .any(|(_, start)| (col + 1..=next).contains(start))
        {
            return false;
        }
        col = next;
    }
    true
}

/// Where each column starts, in display columns. Empty when `header` is not a
/// usable header.
///
/// Boundaries come from the *header* line, not the dashed separator: the
/// separator is one continuous run of dashes, so it carries no column
/// information.
fn header_columns(header: &str) -> Vec<(String, usize)> {
    let header_chars: Vec<char> = header.chars().collect();
    let mut cols: Vec<(String, usize)> = Vec::new();
    let mut cursor = 0usize;
    for &name in KNOWN_COLS {
        let rest: String = header_chars[cursor..].iter().collect();
        if let Some(rel) = rest.find(name) {
            let char_idx = cursor + rest[..rel].chars().count();
            let after = char_idx + name.chars().count();
            let next_char = header_chars.get(after).copied().unwrap_or(' ');
            if next_char == ' ' || after == header_chars.len() {
                let prefix: String = header_chars[..char_idx].iter().collect();
                cols.push((name.to_string(), display_width(&prefix)));
                cursor = after;
            }
        }
    }
    if cols.len() < 2 {
        return Vec::new();
    }
    cols
}

/// Parse every table in winget's output.
///
/// `winget upgrade` can print a second one, for packages that must be named to
/// be updated, and it has its own column widths — reading it with the first
/// table's boundaries yields ids cut in half.
///
/// Lines are split on both `\r` and `\n` because winget rewrites its progress
/// bar with carriage returns, which otherwise buries the header inside one
/// enormous logical line.
fn parse_tables(output: &str) -> Vec<Vec<ParsedLine>> {
    let mut tables: Vec<Vec<ParsedLine>> = Vec::new();
    let mut cols: Vec<(String, usize)> = Vec::new();

    for line in output.split(['\n', '\r']) {
        let is_header = if tables.is_empty() {
            line.trim_start().starts_with("Name") && line.contains("Id")
        } else {
            // Past the first header, a package may well be called "Name…", so
            // only a line made entirely of column titles starts a new table.
            let mut words = line.split_whitespace();
            words.next() == Some("Name") && words.all(|w| KNOWN_COLS.contains(&w))
        };
        if is_header {
            let next = header_columns(line);
            if !next.is_empty() {
                cols = next;
                tables.push(Vec::new());
            } else if tables.is_empty() {
                // The one line that looked like a header was not usable.
                return tables;
            }
            continue;
        }

        // `is_noise` also covers the dashed separator.
        if is_noise(line) {
            continue;
        }
        let Some(rows) = tables.last_mut() else {
            continue;
        };
        rows.push(ParsedLine {
            row: cols
                .iter()
                .enumerate()
                .map(|(i, (name, start))| {
                    let end = cols.get(i + 1).map(|(_, next)| *next);
                    (name.clone(), slice_cols(line, *start, end))
                })
                .collect(),
            fits: fits_columns(line, &cols),
        });
    }
    tables
}

/// Parse winget table output into (header, value) pairs per row.
pub fn parse_table(output: &str) -> Vec<Row> {
    parse_tables(output)
        .into_iter()
        .flatten()
        .map(|line| line.row)
        .collect()
}

/// Parse raw winget table output straight into packages.
/// Exposed so integration tests can exercise the parser against live output.
pub fn parse_packages(output: &str) -> Vec<Package> {
    rows_to_packages(parse_table(output))
}

/// Parse `winget upgrade`, keeping apart what `upgrade --all` would skip.
pub fn parse_upgradable(output: &str) -> Vec<Package> {
    // With nothing else to update, the "explicit" table is the only one, so its
    // position alone does not identify it.
    let only_explicit = output
        .split(['\n', '\r'])
        .take_while(|l| !l.trim_start().starts_with("Name "))
        .any(|l| l.contains("explicit targeting"));

    parse_tables(output)
        .into_iter()
        .enumerate()
        .flat_map(|(index, lines)| {
            let rows = lines
                .into_iter()
                .filter(is_catalogue_row)
                .map(|line| line.row)
                .collect();
            rows_to_packages(rows).into_iter().map(move |mut pkg| {
                pkg.requires_explicit_upgrade = only_explicit || index > 0;
                pkg
            })
        })
        .filter(|p| p.available.is_some())
        .collect()
}

/// False for the sentences winget prints around its upgrade tables ("2 package(s)
/// have pins that prevent…"), which get sliced into columns like any other line.
/// These ids are fed back to `winget upgrade`, so a slice of prose must not pass.
///
/// A catalogue id has no spaces. That is not enough alone, because in a narrow
/// table a single word can fill the id column by chance, hence `fits`. Source
/// names may contain spaces: people name their own sources.
///
/// Only for this list, where a wrong row leads to a command. In the others,
/// hiding a real package over a width disagreement would be the worse mistake.
fn is_catalogue_row(line: &ParsedLine) -> bool {
    line.fits
        && line
            .row
            .iter()
            .all(|(column, value)| match column.as_str() {
                "Id" => !value.is_empty() && !value.contains(char::is_whitespace),
                "Source" => !value.is_empty(),
                _ => true,
            })
}

fn rows_to_packages(rows: Vec<Row>) -> Vec<Package> {
    rows.into_iter()
        .filter_map(|row| {
            let mut pkg = Package {
                name: String::new(),
                id: String::new(),
                version: String::new(),
                available: None,
                source: None,
                matched_on: None,
                requires_explicit_upgrade: false,
            };
            for (k, v) in row {
                match k.as_str() {
                    "Name" => pkg.name = v,
                    "Id" => pkg.id = v,
                    "Version" => pkg.version = v,
                    "Available" if !v.is_empty() => pkg.available = Some(v),
                    "Source" if !v.is_empty() => pkg.source = Some(v),
                    "Match" if !v.is_empty() => pkg.matched_on = Some(v),
                    _ => {}
                }
            }
            if pkg.id.is_empty() || pkg.id == "Id" {
                None
            } else {
                Some(pkg)
            }
        })
        .collect()
}

/// Parse the key/value layout produced by `winget show`.
/// Unlike the table output this is not width-limited, so names arrive whole.
pub fn parse_show(output: &str, id: &str) -> PackageDetails {
    let mut details = PackageDetails {
        id: id.to_string(),
        ..Default::default()
    };
    let mut in_versions = false;

    for raw in output.split(['\n', '\r']) {
        if is_noise(raw) {
            continue;
        }
        let line = raw.trim_end();
        let trimmed = line.trim();

        if in_versions {
            if trimmed.starts_with('-') && trimmed.chars().all(|c| c == '-' || c == ' ') {
                continue;
            }
            if trimmed == "Version" {
                continue;
            }
            if !trimmed.is_empty() && !trimmed.contains(':') {
                details.versions.push(trimmed.to_string());
                continue;
            }
        }

        if trimmed.starts_with("Available Versions") || trimmed == "Version" {
            in_versions = true;
            continue;
        }

        let Some((key, value)) = trimmed.split_once(':') else {
            // The banner line is `Found <Name> [<Id>]`. Match on the bracket
            // rather than the word, so a localised "Found" still yields a name.
            if details.name.is_empty() {
                if let Some(open) = trimmed.rfind('[') {
                    if trimmed.ends_with(']') {
                        let head = &trimmed[..open];
                        let name = head.split_once(' ').map_or(head, |(_, rest)| rest);
                        details.name = name.trim().to_string();
                    }
                }
            }
            continue;
        };
        let key = key.trim();
        let value = value.trim().to_string();
        if value.is_empty() {
            continue;
        }

        // winget prints these field labels from the manifest schema, so they
        // stay English even on a localised Windows (verified on a pt-BR system
        // running winget 1.29). The structural fallbacks below still cover us
        // if that ever changes.
        match key {
            "Version" if details.version.is_none() => details.version = Some(value),
            "Publisher" => details.publisher = Some(value),
            "Description" | "Short Description" if details.description.is_none() => {
                details.description = Some(value)
            }
            "Homepage" | "Publisher Url" if details.homepage.is_none() => {
                details.homepage = Some(value)
            }
            "License" => details.license = Some(value),
            _ => {
                // Structural fallbacks for an unrecognised (possibly localised)
                // label: the first bare URL becomes the homepage, and the first
                // version-shaped value becomes the version.
                if details.homepage.is_none()
                    && (value.starts_with("https://") || value.starts_with("http://"))
                    && !key.contains("Support")
                    && !key.contains("Url")
                {
                    details.homepage = Some(value);
                } else if details.version.is_none() && looks_like_version(&value) {
                    details.version = Some(value);
                }
            }
        }
    }
    details
}

/// Digits and dots, e.g. `1.85.0` or `26.02`.
fn looks_like_version(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|c| c.is_ascii_digit() || c == '.')
        && value.contains('.')
}

// ---------------------------------------------------------------------------
// Search cache
// ---------------------------------------------------------------------------

struct CacheEntry {
    packages: Vec<Package>,
    stored: Instant,
}

#[derive(Default)]
pub struct SearchCache {
    entries: Mutex<Vec<(String, CacheEntry)>>,
}

impl SearchCache {
    pub fn get(&self, key: &str) -> Option<Vec<Package>> {
        let mut entries = self.entries.lock().ok()?;
        entries.retain(|(_, e)| e.stored.elapsed() < SEARCH_CACHE_TTL);
        let pos = entries.iter().position(|(k, _)| k == key)?;
        // Refresh recency: move the hit to the back.
        let hit = entries.remove(pos);
        let packages = hit.1.packages.clone();
        entries.push(hit);
        Some(packages)
    }

    pub fn put(&self, key: String, packages: Vec<Package>) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        entries.retain(|(k, e)| k != &key && e.stored.elapsed() < SEARCH_CACHE_TTL);
        entries.push((
            key,
            CacheEntry {
                packages,
                stored: Instant::now(),
            },
        ));
        while entries.len() > SEARCH_CACHE_CAPACITY {
            entries.remove(0);
        }
    }

    /// Dropped after a mutating operation so the next search reflects reality
    /// instead of a stale snapshot of the catalogue.
    pub fn invalidate(&self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
    }
}

// ---------------------------------------------------------------------------
// Running operation registry (cancellation + orphan cleanup)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Operations {
    pids: HashMap<String, u32>,
    /// Operations being killed at the user's request, so that how they end is
    /// reported as a cancellation and not as a failure.
    cancelling: HashSet<String>,
    /// Set once the app is on its way out. The frontend queue reacts to a killed
    /// operation by starting the next one, which would outlive the window.
    closed: bool,
}

#[derive(Default)]
pub struct OpRegistry {
    ops: Mutex<Operations>,
}

impl OpRegistry {
    /// Track a running operation. Returns `false` when the app is closing, in
    /// which case nothing was recorded and the caller must stop the process.
    pub fn register(&self, op_id: &str, pid: u32) -> bool {
        match self.ops.lock() {
            Ok(mut ops) if !ops.closed => {
                ops.pids.insert(op_id.to_string(), pid);
                true
            }
            _ => false,
        }
    }

    /// Forget an operation that has ended. True when it was stopped on purpose,
    /// by the user or because the app is closing.
    fn finish(&self, op_id: &str) -> bool {
        match self.ops.lock() {
            Ok(mut ops) => {
                ops.pids.remove(op_id);
                ops.cancelling.remove(op_id) || ops.closed
            }
            Err(_) => false,
        }
    }

    #[cfg(test)]
    fn is_running(&self, op_id: &str) -> bool {
        self.ops.lock().unwrap().pids.contains_key(op_id)
    }

    fn is_closed(&self) -> bool {
        self.ops.lock().map(|ops| ops.closed).unwrap_or(true)
    }

    /// Mark a running operation as being cancelled and return its pid. The pid
    /// stays registered: if the kill fails, the user can try again and closing
    /// the window can still reach it.
    fn begin_cancel(&self, op_id: &str) -> Option<u32> {
        let mut ops = self.ops.lock().ok()?;
        let pid = *ops.pids.get(op_id)?;
        ops.cancelling.insert(op_id.to_string());
        Some(pid)
    }

    fn abort_cancel(&self, op_id: &str) {
        if let Ok(mut ops) = self.ops.lock() {
            ops.cancelling.remove(op_id);
        }
    }

    /// Refuse new operations and hand over the ones still running.
    fn close(&self) -> Vec<u32> {
        match self.ops.lock() {
            Ok(mut ops) => {
                ops.closed = true;
                ops.pids.drain().map(|(_, pid)| pid).collect()
            }
            Err(_) => Vec::new(),
        }
    }

    /// Kill one operation and every process it spawned. winget launches the
    /// real installer as a child, so killing only winget leaves it running.
    ///
    /// Async because `taskkill` can take a moment and this is invoked from a
    /// Tauri command — a blocking wait there would freeze the window.
    ///
    /// False when there was nothing to stop or Windows refused, which it does
    /// for an installer that was elevated while Wingman is not.
    pub async fn cancel(&self, op_id: &str) -> bool {
        // Marked before the kill: winget can be gone before taskkill returns.
        let Some(pid) = self.begin_cancel(op_id) else {
            return false;
        };
        let stopped = kill_tree(pid).await;
        if !stopped {
            self.abort_cancel(op_id);
        }
        stopped
    }

    /// Stop everything because the app is about to exit, so installs do not keep
    /// running with nobody watching them.
    pub async fn cancel_all(&self) {
        for pid in self.close() {
            kill_tree(pid).await;
        }
    }

    /// Same, for Tauri's window-event callback, which is synchronous.
    pub fn cancel_all_blocking(&self) {
        for pid in self.close() {
            let mut cmd = std::process::Command::new("taskkill");
            cmd.args(["/F", "/T", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let _ = cmd.status();
        }
    }
}

async fn kill_tree(pid: u32) -> bool {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/F", "/T", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    match cmd.status().await {
        Ok(status) => status.success(),
        Err(e) => {
            // Report the truth: if we could not kill it, the installer is still
            // running and the UI must not claim the operation was cancelled.
            tracing::error!(pid, error = %e, "taskkill failed");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Command execution
// ---------------------------------------------------------------------------

fn base_command() -> Command {
    let mut cmd = Command::new("winget");
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Run a read-only winget command to completion, with a timeout.
async fn run_capture(args: &[&str], timeout_secs: u64) -> Result<String, WingetError> {
    let mut cmd = base_command();
    // Without this a query that timed out keeps running next to its own retry.
    // Not in `base_command`: a mutating operation needs its whole tree killed.
    cmd.args(args).kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| WingetError::Timeout(timeout_secs))??;

    if !output.status.success() {
        let stderr = decode(&output.stderr);
        let stdout = decode(&output.stdout);
        // winget frequently reports "no packages found" on stdout with a
        // non-zero status, so consider both streams.
        let combined = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        return Err(WingetError::from_exit(output.status.code(), &combined));
    }
    Ok(decode(&output.stdout))
}

/// Retry read-only commands that failed for transient reasons.
async fn run_capture_retrying(args: &[&str], timeout_secs: u64) -> Result<String, WingetError> {
    const BACKOFF_MS: [u64; 3] = [500, 2_000, 5_000];
    let mut last = WingetError::Io("no attempt made".into());
    for (attempt, delay) in BACKOFF_MS.iter().enumerate() {
        match run_capture(args, timeout_secs).await {
            Ok(out) => return Ok(out),
            Err(e) if e.is_retryable() && attempt + 1 < BACKOFF_MS.len() => {
                tracing::warn!(attempt, error = %e, "retrying winget command");
                tokio::time::sleep(Duration::from_millis(*delay)).await;
                last = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

// ---------------------------------------------------------------------------
// Backend seam
// ---------------------------------------------------------------------------

/// The single seam between Wingman and whatever drives winget underneath.
///
/// Rust's async traits are not object-safe without an extra dependency, so the
/// seam is an enum rather than a `dyn Trait`. Adding a COM-based backend means
/// adding one variant and matching on it here — no call site changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum Backend {
    #[default]
    Cli,
}

/// Probe winget and return its version, or a typed error the UI can act on.
pub async fn check_available() -> Result<String, WingetError> {
    let out = run_capture(&["--version"], 15).await?;
    let version = out.trim().trim_start_matches('v').to_string();
    let mut parts = version.split('.');
    let major: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let minor: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    if (major, minor) < MIN_SUPPORTED_VERSION {
        return Err(WingetError::Unsupported {
            found: version,
            minimum: format!("{}.{}", MIN_SUPPORTED_VERSION.0, MIN_SUPPORTED_VERSION.1),
        });
    }
    Ok(version)
}

pub async fn search(query: &str, source: Option<&str>) -> Result<Vec<Package>, WingetError> {
    validate_query(query)?;
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec![
        "search",
        query,
        "--accept-source-agreements",
        "--disable-interactivity",
    ];
    if let Some(src) = source {
        args.push("--source");
        args.push(src);
    }
    match run_capture_retrying(&args, LIST_TIMEOUT_SECS).await {
        Ok(out) => Ok(rows_to_packages(parse_table(&out))),
        // "nothing matched" is an empty result, not a failure to surface.
        Err(WingetError::NotFound) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Lets the two list queries run one after the other.
///
/// The first query after a while makes winget download and install a new package
/// index, which can take half a minute. A second one started meanwhile cannot
/// update it as well and may fail when the index changes under it. The app asks
/// for both lists at startup and again after every batch of operations.
static LISTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn list_installed() -> Result<Vec<Package>, WingetError> {
    let _turn = LISTING.lock().await;
    let out = run_capture_retrying(
        &[
            "list",
            "--disable-interactivity",
            "--accept-source-agreements",
        ],
        LIST_TIMEOUT_SECS,
    )
    .await?;
    Ok(rows_to_packages(parse_table(&out)))
}

pub async fn list_upgradable() -> Result<Vec<Package>, WingetError> {
    let _turn = LISTING.lock().await;
    let out = run_capture_retrying(
        &[
            "upgrade",
            "--include-unknown",
            "--disable-interactivity",
            "--accept-source-agreements",
        ],
        LIST_TIMEOUT_SECS,
    )
    .await?;
    Ok(parse_upgradable(&out))
}

pub async fn show(id: &str) -> Result<PackageDetails, WingetError> {
    validate_id(id)?;

    // Metadata and the version list are two separate winget invocations; run
    // them concurrently so the details dialog opens in one round trip.
    let details_args = [
        "show",
        "--id",
        id,
        "--exact",
        "--disable-interactivity",
        "--accept-source-agreements",
    ];
    let versions_args = [
        "show",
        "--id",
        id,
        "--exact",
        "--versions",
        "--disable-interactivity",
        "--accept-source-agreements",
    ];
    let (details_out, versions_out) = tokio::join!(
        run_capture_retrying(&details_args, LIST_TIMEOUT_SECS),
        run_capture(&versions_args, LIST_TIMEOUT_SECS)
    );

    let mut details = parse_show(&details_out?, id);
    if let Ok(versions_out) = versions_out {
        let parsed = parse_show(&versions_out, id);
        if !parsed.versions.is_empty() {
            details.versions = parsed.versions;
        }
    }
    Ok(details)
}

pub async fn export_list(path: &str) -> Result<(), WingetError> {
    run_capture_retrying(
        &[
            "export",
            "-o",
            path,
            "--accept-source-agreements",
            "--disable-interactivity",
        ],
        LIST_TIMEOUT_SECS,
    )
    .await
    .map(|_| ())
}

/// Build the argv for a mutating operation.
pub fn action_args<'a>(action: &'a str, id: &'a str, version: Option<&'a str>) -> Vec<&'a str> {
    let mut args = vec![
        action,
        "--id",
        id,
        "--exact",
        "--silent",
        "--accept-package-agreements",
        "--accept-source-agreements",
        "--disable-interactivity",
    ];
    if action == "uninstall" {
        // uninstall rejects --accept-package-agreements
        args.retain(|a| *a != "--accept-package-agreements");
    }
    if action == "upgrade" {
        // `list_upgradable` offers packages whose installed version winget
        // cannot read; without this flag winget refuses to update them.
        args.push("--include-unknown");
    }
    if let Some(v) = version {
        args.push("--version");
        args.push(v);
    }
    args
}

/// Send a child's output line by line until it closes the stream.
///
/// Decoding is lossy on purpose. `AsyncBufReadExt::lines` returns an error at the
/// first byte that is not UTF-8 — installers print in the system code page — and
/// stopping there would lose the rest of the log and close the pipe the
/// installer is still writing to.
async fn forward_lines(
    stream: impl AsyncRead + Unpin,
    is_stderr: bool,
    tx: mpsc::UnboundedSender<(String, bool)>,
) {
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "could not read winget output");
                break;
            }
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
        }
        let line = String::from_utf8_lossy(&buf).into_owned();
        if tx.send((line, is_stderr)).is_err() {
            break;
        }
    }
}

/// Run a mutating winget operation, streaming both stdout and stderr.
///
/// The child pid is registered so `cancel` can kill the whole process tree.
pub async fn run_action(
    registry: &OpRegistry,
    op_id: &str,
    args: Vec<&str>,
    mut on_line: impl FnMut(ProgressLine) + Send,
) -> Result<(), WingetError> {
    if registry.is_closed() {
        return Err(WingetError::Cancelled);
    }
    let mut cmd = base_command();
    cmd.args(&args);
    let mut child = cmd.spawn()?;

    if let Some(pid) = child.id() {
        if !registry.register(op_id, pid) {
            kill_tree(pid).await;
            return Err(WingetError::Cancelled);
        }
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| WingetError::Io("failed to capture stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| WingetError::Io("failed to capture stderr".into()))?;

    // Both streams feed one channel so ordering stays roughly chronological and
    // a chatty stderr cannot deadlock a full stdout pipe.
    let (tx, mut rx) = mpsc::unbounded_channel::<(String, bool)>();
    tokio::spawn(forward_lines(stdout, false, tx.clone()));
    tokio::spawn(forward_lines(stderr, true, tx));

    let mut stderr_buf = String::new();
    let mut stdout_tail: VecDeque<String> = VecDeque::with_capacity(FAILURE_TAIL_LINES);
    let mut timed_out = false;
    loop {
        // Bound the wait between lines, not the whole operation, so something
        // that never ends does not hold the queue forever.
        let next =
            tokio::time::timeout(Duration::from_secs(ACTION_IDLE_TIMEOUT_SECS), rx.recv()).await;
        let (line, is_stderr) = match next {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => {
                tracing::error!(op_id, "operation produced no output; killing it");
                timed_out = true;
                if let Some(pid) = child.id() {
                    kill_tree(pid).await;
                }
                break;
            }
        };
        if is_stderr {
            stderr_buf.push_str(&line);
            stderr_buf.push('\n');
        }
        // winget rewrites the progress bar with \r, so one read can hold many
        // frames. Split them and keep only the last percentage.
        for chunk in line.split('\r') {
            if is_noise(chunk) {
                if let Some(pct) = parse_progress(chunk) {
                    on_line(ProgressLine {
                        line: String::new(),
                        percent: Some(pct),
                        is_stderr,
                    });
                }
                continue;
            }
            if !is_stderr {
                if stdout_tail.len() == FAILURE_TAIL_LINES {
                    stdout_tail.pop_front();
                }
                stdout_tail.push_back(chunk.trim().to_string());
            }
            on_line(ProgressLine {
                line: chunk.trim_end().to_string(),
                percent: parse_progress(chunk),
                is_stderr,
            });
        }
    }

    let status = child.wait().await?;
    let was_cancelled = registry.finish(op_id);

    if timed_out {
        return Err(WingetError::Timeout(ACTION_IDLE_TIMEOUT_SECS));
    }
    if !status.success() {
        if was_cancelled {
            return Err(WingetError::Cancelled);
        }
        let mut error = WingetError::from_exit(status.code(), &stderr_buf);
        // winget explains most failures on stdout. That text only fills in the
        // message: classifying by it would misfire, because a normal run can
        // mention "administrator" too.
        if let WingetError::CommandFailed { message, .. } = &mut error {
            if message.is_empty() {
                *message = Vec::from(stdout_tail).join("\n");
            }
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "Name               Id                          Version      Source
-----------------------------------------------------------------------
Visual Studio Code Microsoft.VisualStudioCode  1.85.0       winget
7-Zip              7zip.7zip                   23.01        winget
";

    #[test]
    fn parses_simple_table() {
        let pkgs = rows_to_packages(parse_table(SAMPLE));
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].id, "Microsoft.VisualStudioCode");
        assert_eq!(pkgs[0].name, "Visual Studio Code");
        assert_eq!(pkgs[0].version, "1.85.0");
        assert_eq!(pkgs[0].source.as_deref(), Some("winget"));
        assert_eq!(pkgs[1].id, "7zip.7zip");
    }

    const UPGRADE_SAMPLE: &str = "Name      Id           Version   Available  Source
----------------------------------------------------------
7-Zip     7zip.7zip    23.01     24.05      winget
";

    #[test]
    fn parses_upgrade_table_with_available() {
        let pkgs = rows_to_packages(parse_table(UPGRADE_SAMPLE));
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].available.as_deref(), Some("24.05"));
    }

    const MATCH_SAMPLE: &str =
        "Name       Id                          Version  Match             Source
--------------------------------------------------------------------------
VS Code    Microsoft.VisualStudioCode  1.85.0   Moniker: vscode   winget
";

    #[test]
    fn parses_match_column() {
        let pkgs = rows_to_packages(parse_table(MATCH_SAMPLE));
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].matched_on.as_deref(), Some("Moniker: vscode"));
    }

    const NO_SOURCE_SAMPLE: &str = "Name          Id              Version
-------------------------------------------
Some Local    Local.Thing     1.0.0
";

    #[test]
    fn parses_table_without_source_column() {
        let pkgs = rows_to_packages(parse_table(NO_SOURCE_SAMPLE));
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].id, "Local.Thing");
        assert!(pkgs[0].source.is_none());
    }

    #[test]
    fn parses_table_buried_after_carriage_returns() {
        let noisy = format!("  -  \\  |  /  ████▒▒  50%\r{SAMPLE}");
        let pkgs = rows_to_packages(parse_table(&noisy));
        assert_eq!(pkgs.len(), 2);
    }

    #[test]
    fn handles_cjk_names() {
        let sample = "Name        Id              Version  Source
------------------------------------------------
微信         Tencent.WeChat  3.9.0    winget
";
        let pkgs = rows_to_packages(parse_table(sample));
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].id, "Tencent.WeChat");
    }

    #[test]
    fn empty_output_yields_no_rows() {
        assert!(parse_table("").is_empty());
        assert!(parse_table("No installed package found matching input criteria.").is_empty());
    }

    #[test]
    fn parses_progress_percentages() {
        assert_eq!(parse_progress("████▒▒▒▒  42%"), Some(42));
        assert_eq!(parse_progress("  100%"), Some(100));
        assert_eq!(parse_progress("no percent here"), None);
        assert_eq!(parse_progress("120%"), Some(100));
    }

    #[test]
    fn detects_noise_lines() {
        assert!(is_noise("   -    \\    |    /   "));
        assert!(is_noise("██████▒▒▒▒  33%"));
        assert!(is_noise("   "));
        assert!(!is_noise("Successfully installed"));
    }

    #[test]
    fn rejects_flag_like_ids() {
        assert!(validate_id("--version").is_err());
        assert!(validate_id("").is_err());
        assert!(validate_id("Microsoft.VisualStudioCode").is_ok());
    }

    #[test]
    fn uninstall_args_drop_package_agreements() {
        let args = action_args("uninstall", "Foo.Bar", None);
        assert!(!args.contains(&"--accept-package-agreements"));
        assert!(args.contains(&"--silent"));
    }

    #[test]
    fn upgrade_args_cover_packages_of_unknown_version() {
        let args = action_args("upgrade", "Foo.Bar", None);
        assert!(args.contains(&"--include-unknown"));
        assert!(!args.contains(&"--all"));
        assert!(!action_args("install", "Foo.Bar", None).contains(&"--include-unknown"));
    }

    #[test]
    fn install_args_can_pin_a_version() {
        let args = action_args("install", "Foo.Bar", Some("1.2.3"));
        assert!(args.windows(2).any(|w| w == ["--version", "1.2.3"]));
    }

    #[test]
    fn parses_show_output() {
        let out = "Found Visual Studio Code [Microsoft.VisualStudioCode]
Version: 1.85.0
Publisher: Microsoft Corporation
Description: Visual Studio Code is a lightweight but powerful source code editor
Homepage: https://code.visualstudio.com
License: MIT
";
        let d = parse_show(out, "Microsoft.VisualStudioCode");
        assert_eq!(d.name, "Visual Studio Code");
        assert_eq!(d.publisher.as_deref(), Some("Microsoft Corporation"));
        assert_eq!(d.homepage.as_deref(), Some("https://code.visualstudio.com"));
        assert_eq!(d.license.as_deref(), Some("MIT"));
    }

    #[test]
    fn search_cache_round_trips_and_evicts() {
        let cache = SearchCache::default();
        let pkg = Package {
            name: "A".into(),
            id: "A.A".into(),
            version: "1".into(),
            available: None,
            source: None,
            matched_on: None,
            requires_explicit_upgrade: false,
        };
        cache.put("q".into(), vec![pkg.clone()]);
        assert_eq!(cache.get("q"), Some(vec![pkg]));
        assert_eq!(cache.get("missing"), None);

        for i in 0..SEARCH_CACHE_CAPACITY + 5 {
            cache.put(format!("k{i}"), Vec::new());
        }
        assert!(cache.get("q").is_none(), "oldest entry should be evicted");
    }

    #[test]
    fn decodes_utf16_with_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        for c in "hi".encode_utf16() {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
        assert_eq!(decode(&bytes), "hi");
    }

    #[test]
    fn parses_versions_from_show_versions_output() {
        let out = "Found 7-Zip [7zip.7zip]
Version
-------
26.02
25.01
24.09
";
        let details = parse_show(out, "7zip.7zip");
        assert_eq!(details.versions, vec!["26.02", "25.01", "24.09"]);
    }

    #[test]
    fn parses_show_with_unfamiliar_labels() {
        // winget prints English labels even on a localised Windows (verified on
        // pt-BR, winget 1.29). If that ever changes, the structural fallbacks
        // still have to recover the name, homepage and version.
        let out = "Encontrado 7-Zip [7zip.7zip]
Versao: 26.02
Editora: Igor Pavlov
Pagina inicial: https://7-zip.org/download.html
";
        let details = parse_show(out, "7zip.7zip");
        assert_eq!(details.name, "7-Zip");
        assert_eq!(details.version.as_deref(), Some("26.02"));
        assert_eq!(
            details.homepage.as_deref(),
            Some("https://7-zip.org/download.html")
        );
    }

    #[test]
    fn rejects_control_characters_in_queries() {
        assert!(validate_query("normal query").is_ok());
        assert!(validate_query("bad\u{0}query").is_err());
        assert!(validate_query(&"x".repeat(MAX_QUERY_LEN + 1)).is_err());
    }

    #[test]
    fn registry_tracks_and_forgets_operations() {
        let registry = OpRegistry::default();
        assert!(!registry.is_running("op"));

        registry.register("op", 4242);
        assert!(registry.is_running("op"));

        assert!(!registry.finish("op"), "it ended by itself");
        assert!(!registry.is_running("op"));
    }

    #[test]
    fn a_cancelled_operation_is_told_apart_from_a_failed_one() {
        let registry = OpRegistry::default();
        registry.register("op", 7);
        assert_eq!(registry.begin_cancel("op"), Some(7));
        assert!(registry.is_running("op"), "still reachable until it ends");
        assert!(registry.finish("op"));

        // The mark must not leak into the next operation on the same package.
        registry.register("op", 8);
        assert!(!registry.finish("op"));
        assert_eq!(registry.begin_cancel("op"), None);
    }

    #[test]
    fn a_kill_that_failed_does_not_disguise_a_later_failure() {
        let registry = OpRegistry::default();
        registry.register("op", 7);
        registry.begin_cancel("op");
        registry.abort_cancel("op");

        assert_eq!(registry.begin_cancel("op"), Some(7), "can be tried again");
        registry.abort_cancel("op");
        assert!(!registry.finish("op"));
    }

    #[test]
    fn closing_the_registry_drains_every_pid_once() {
        let registry = OpRegistry::default();
        registry.register("a", 1);
        registry.register("b", 2);

        let mut drained = registry.close();
        drained.sort_unstable();
        assert_eq!(drained, vec![1, 2]);
        assert!(registry.close().is_empty());
    }

    /// Killing an operation makes the frontend start the next queued one. Once
    /// the window is closing, that one must not get to run.
    #[tokio::test]
    async fn a_closed_registry_refuses_new_operations() {
        let registry = OpRegistry::default();
        registry.close();
        assert!(!registry.register("late", 9));
        assert!(!registry.is_running("late"));

        let result = run_action(&registry, "late", vec!["--version"], |_| {}).await;
        assert!(matches!(result, Err(WingetError::Cancelled)));
    }

    #[tokio::test]
    async fn forwards_lines_that_are_not_utf8() {
        // "Instalação" in the Windows-1252 code page, between two plain lines.
        let raw: &[u8] = b"first\r\nInstala\xE7\xE3o\nlast";
        let (tx, mut rx) = mpsc::unbounded_channel();
        forward_lines(raw, true, tx).await;

        let mut lines = Vec::new();
        while let Some((line, is_stderr)) = rx.recv().await {
            assert!(is_stderr);
            lines.push(line);
        }
        assert_eq!(lines, ["first", "Instala\u{FFFD}\u{FFFD}o", "last"]);
    }

    /// Layout of `winget upgrade` when some packages must be named explicitly.
    /// The second table is narrower than the first.
    const TWO_TABLES: &str = "\
Name                 Id                          Version   Available  Source
----------------------------------------------------------------------------
Visual Studio Code   Microsoft.VisualStudioCode  1.85.0    1.86.0     winget
1 upgrades available.

The following packages have an upgrade available, but require explicit targeting for upgrade:
Name     Id               Version  Available  Source
----------------------------------------------------
Discord  Discord.Discord  1.0.9    1.0.10     winget
2 package(s) have pins that prevent upgrade. Use the 'winget pin' command to view and edit pins.
";

    #[test]
    fn upgrades_that_need_naming_are_read_and_flagged() {
        let found: Vec<_> = parse_upgradable(TWO_TABLES)
            .into_iter()
            .map(|p| (p.id, p.available, p.requires_explicit_upgrade))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "Microsoft.VisualStudioCode".to_string(),
                    Some("1.86.0".to_string()),
                    false
                ),
                (
                    "Discord.Discord".to_string(),
                    Some("1.0.10".to_string()),
                    true
                ),
            ]
        );
    }

    /// Columns this narrow leave single words in the id column: "ollowing" from
    /// the first sentence and "kage(s)" from the last.
    #[test]
    fn sentences_around_a_narrow_table_are_not_packages() {
        let out = "\
Name Id      Version Available Source
-------------------------------------
Git  Git.Git 2.50.0  2.51.0    winget
1 upgrades available.

The following packages have an upgrade available, but require explicit targeting for upgrade:
Name     Id               Version  Available  Source
----------------------------------------------------
Discord  Discord.Discord  1.0.9    1.0.10     winget
1 package(s) have pins that prevent upgrade. Use the 'winget pin' command to view and edit pins.
";
        let ids: Vec<_> = parse_upgradable(out).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, ["Git.Git", "Discord.Discord"]);
    }

    #[test]
    fn updates_from_a_source_with_spaces_in_its_name_are_kept() {
        let out = "\
Name     Id          Version Available Source
----------------------------------------------------
微信     Foo.WeChat  1.0     2.0       Contoso Apps
Git      Git.Git     2.50.0  2.51.0    winget
";
        let found: Vec<_> = parse_upgradable(out)
            .into_iter()
            .map(|p| (p.id, p.source.unwrap_or_default()))
            .collect();
        assert_eq!(
            found,
            [
                ("Foo.WeChat".to_string(), "Contoso Apps".to_string()),
                ("Git.Git".to_string(), "winget".to_string()),
            ]
        );
    }

    #[test]
    fn a_lone_explicit_table_is_still_flagged() {
        let start = TWO_TABLES.find("The following").unwrap();
        let found = parse_upgradable(&TWO_TABLES[start..]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "Discord.Discord");
        assert!(found[0].requires_explicit_upgrade);
    }

    #[test]
    fn a_package_called_name_does_not_start_a_new_table() {
        let out = "\
Name          Id           Version  Source
------------------------------------------
Name Identity Foo.Identity 1.0      winget
7-Zip         7zip.7zip    23.01    winget
";
        let ids: Vec<_> = parse_packages(out).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, ["Foo.Identity", "7zip.7zip"]);
    }

    #[test]
    fn finishing_twice_is_harmless() {
        let registry = OpRegistry::default();
        registry.register("op", 7);
        registry.finish("op");
        registry.finish("op");
        assert!(!registry.is_running("op"));
    }

    #[test]
    fn version_shape_detection() {
        assert!(looks_like_version("1.85.0"));
        assert!(looks_like_version("26.02"));
        assert!(!looks_like_version("Igor Pavlov"));
        assert!(!looks_like_version("2026"));
        assert!(!looks_like_version(""));
    }

    proptest::proptest! {
        /// The parser runs on whatever winget prints, including partially
        /// written progress frames. It must never panic or hand back a row
        /// with an empty id, whatever the input looks like.
        #[test]
        fn parser_never_panics_on_arbitrary_input(input in ".{0,2000}") {
            let packages = parse_packages(&input);
            for package in packages {
                proptest::prop_assert!(!package.id.is_empty());
            }
        }

        /// Well-formed tables must round-trip regardless of column padding.
        #[test]
        fn parses_generated_tables(
            name in "[A-Za-z][A-Za-z ]{0,18}",
            id in "[A-Za-z]{1,10}\\.[A-Za-z]{1,10}",
            version in "[0-9]{1,3}\\.[0-9]{1,3}",
            pad in 1usize..8,
        ) {
            let gap = " ".repeat(pad);
            let name_width = name.chars().count().max(4) + pad;
            let id_width = id.chars().count().max(2) + pad;
            let table = format!(
                "Name{}Id{}Version\n{}\n{:<nw$}{:<iw$}{}\n",
                " ".repeat(name_width - 4),
                " ".repeat(id_width - 2),
                "-".repeat(name_width + id_width + 7),
                name,
                id,
                version,
                nw = name_width,
                iw = id_width,
            );
            let _ = gap;
            let packages = parse_packages(&table);
            proptest::prop_assert_eq!(packages.len(), 1);
            proptest::prop_assert_eq!(&packages[0].id, &id);
            proptest::prop_assert_eq!(&packages[0].name, name.trim());
            proptest::prop_assert_eq!(&packages[0].version, &version);
        }
    }
}
