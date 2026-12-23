export interface Package {
  name: string;
  id: string;
  version: string;
  available: string | null;
  source: string | null;
  matched_on?: string | null;
  /** winget only updates these when named, so "Update all" leaves them out. */
  requires_explicit_upgrade?: boolean;
}

export interface PackageDetails {
  id: string;
  name: string;
  publisher: string | null;
  version: string | null;
  description: string | null;
  homepage: string | null;
  license: string | null;
  versions: string[];
}

/** Mirrors the `#[serde(tag = "kind", content = "detail")]` enum in error.rs. */
export type WingetError =
  | { kind: "NotInstalled" }
  | { kind: "Unsupported"; detail: { found: string; minimum: string } }
  | { kind: "NotFound" }
  | { kind: "NeedsElevation" }
  | { kind: "SourceBusy" }
  | { kind: "Network"; detail: string }
  | { kind: "HashMismatch" }
  | { kind: "NoApplicableInstaller" }
  | { kind: "NoUpdateAvailable" }
  | { kind: "Cancelled" }
  | { kind: "Timeout"; detail: number }
  | { kind: "InvalidId"; detail: string }
  | { kind: "InvalidQuery"; detail: string }
  | { kind: "CommandFailed"; detail: { code: number; message: string } }
  | { kind: "Io"; detail: string };

export type OperationAction = "install" | "uninstall" | "upgrade" | "import";
/** "upgrade-all" is no longer run, but older history entries still carry it. */
export type HistoryAction = OperationAction | "upgrade-all";

export interface ProgressEvent {
  id: string;
  action: OperationAction;
  line: string;
  percent: number | null;
  is_stderr: boolean;
}

export interface DoneEvent {
  id: string;
  action: OperationAction;
  ok: boolean;
  error: WingetError | null;
}

export interface StartupInfo {
  winget_version: string | null;
  error: WingetError | null;
  backend: string;
  app_version: string;
  log_dir: string;
}

export interface HistoryEntry {
  id: string;
  action: HistoryAction;
  ok: boolean;
  at: number;
  errorKind?: string;
}

export type SortKey = "name" | "id" | "source";

// ---------------------------------------------------------------------------
// Deep-clean uninstall — mirrors the camelCase DTOs in cleanup.rs.
// ---------------------------------------------------------------------------

export type LeftoverKind = "folder" | "registryKey" | "registryValue" | "shortcut";
export type LeftoverReason =
  | "installLocation"
  | "nameMatch"
  | "publisherOnly"
  | "arpLeftover"
  | "runKey"
  | "shortcutMatch";

export interface LeftoverItem {
  id: string;
  kind: LeftoverKind;
  path: string;
  sizeBytes: number | null;
  reason: LeftoverReason;
  confidence: "high" | "medium";
  requiresAdmin: boolean;
}

export interface ScanResult {
  items: LeftoverItem[];
  elevated: boolean;
}

export interface CleanItemResult {
  id: string;
  ok: boolean;
  needsAdmin: boolean;
  error: string | null;
}

export interface CleanResult {
  results: CleanItemResult[];
  backupDir: string | null;
}
