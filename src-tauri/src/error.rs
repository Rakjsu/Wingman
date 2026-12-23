use serde::Serialize;
use thiserror::Error;

/// Exit codes emitted by winget that we can act on.
///
/// Never add one from memory: `winget error <code>` prints the symbol winget
/// itself assigns to a code, and the `exit_codes_match_winget` integration test
/// checks every entry of `SYMBOLS` against it.
pub mod exit_code {
    pub const DOWNLOAD_FAILED: i32 = 0x8A150008u32 as i32;
    pub const SOURCE_DATA_MISSING: i32 = 0x8A15000Fu32 as i32;
    pub const NO_APPLICABLE_INSTALLER: i32 = 0x8A150010u32 as i32;
    pub const INSTALLER_HASH_MISMATCH: i32 = 0x8A150011u32 as i32;
    pub const NO_PACKAGES_FOUND: i32 = 0x8A150014u32 as i32;
    pub const ADMIN_REQUIRED: i32 = 0x8A150019u32 as i32;
    pub const UPDATE_NOT_APPLICABLE: i32 = 0x8A15002Bu32 as i32;
    pub const SOURCE_OPEN_FAILED: i32 = 0x8A150045u32 as i32;
    pub const FAILED_TO_OPEN_ALL_SOURCES: i32 = 0x8A15004Bu32 as i32;
    pub const UPGRADE_VERSION_NOT_NEWER: i32 = 0x8A15004Fu32 as i32;
    pub const INSTALL_IN_PROGRESS: i32 = 0x8A150102u32 as i32;
    pub const NO_NETWORK: i32 = 0x8A150107u32 as i32;
    pub const CANCELLED_BY_USER: i32 = 0x8A15010Cu32 as i32;

    /// A Windows code, not one of winget's: "Fast Cache data not found". It is how
    /// a query ends when another one replaces the package index underneath it.
    pub const INDEX_REPLACED: i32 = 0x80071130u32 as i32;

    /// winget's own name for each code, without the `APPINSTALLER_CLI_ERROR_`
    /// prefix.
    pub const SYMBOLS: &[(i32, &str)] = &[
        (DOWNLOAD_FAILED, "DOWNLOAD_FAILED"),
        (SOURCE_DATA_MISSING, "SOURCE_DATA_MISSING"),
        (NO_APPLICABLE_INSTALLER, "NO_APPLICABLE_INSTALLER"),
        (INSTALLER_HASH_MISMATCH, "INSTALLER_HASH_MISMATCH"),
        (NO_PACKAGES_FOUND, "NO_APPLICATIONS_FOUND"),
        (ADMIN_REQUIRED, "COMMAND_REQUIRES_ADMIN"),
        (UPDATE_NOT_APPLICABLE, "UPDATE_NOT_APPLICABLE"),
        (SOURCE_OPEN_FAILED, "SOURCE_OPEN_FAILED"),
        (FAILED_TO_OPEN_ALL_SOURCES, "FAILED_TO_OPEN_ALL_SOURCES"),
        (UPGRADE_VERSION_NOT_NEWER, "UPGRADE_VERSION_NOT_NEWER"),
        (INSTALL_IN_PROGRESS, "INSTALL_INSTALL_IN_PROGRESS"),
        (NO_NETWORK, "INSTALL_NO_NETWORK"),
        (CANCELLED_BY_USER, "INSTALL_CANCELLED_BY_USER"),
    ];
}

/// Actionable error surface. Each variant maps to a distinct UI affordance,
/// so the frontend can offer the right recovery instead of dumping raw text.
#[derive(Debug, Error, Serialize, Clone)]
#[serde(tag = "kind", content = "detail")]
pub enum WingetError {
    #[error("winget is not installed or not on PATH")]
    NotInstalled,

    #[error("winget {found} is older than the minimum supported {minimum}")]
    Unsupported { found: String, minimum: String },

    #[error("no packages matched the query")]
    NotFound,

    #[error("this operation requires administrator privileges")]
    NeedsElevation,

    #[error("the package source is busy; another winget operation may be running")]
    SourceBusy,

    #[error("network failure while talking to the package source")]
    Network(String),

    #[error("the downloaded installer failed hash verification")]
    HashMismatch,

    #[error("no applicable installer for this system")]
    NoApplicableInstaller,

    #[error("no update available for this package")]
    NoUpdateAvailable,

    #[error("the operation was cancelled")]
    Cancelled,

    #[error("the operation timed out after {0} seconds")]
    Timeout(u64),

    #[error("invalid package identifier: {0}")]
    InvalidId(String),

    #[error("invalid search query: {0}")]
    InvalidQuery(String),

    #[error("winget exited with code {code:#X}: {message}")]
    CommandFailed { code: i32, message: String },

    #[error("io error: {0}")]
    Io(String),
}

impl From<std::io::Error> for WingetError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::NotFound {
            WingetError::NotInstalled
        } else {
            WingetError::Io(e.to_string())
        }
    }
}

impl WingetError {
    /// Map a winget process exit code (plus whatever it wrote to stderr) onto a
    /// variant the UI knows how to present.
    pub fn from_exit(code: Option<i32>, stderr: &str) -> Self {
        let lower = stderr.to_lowercase();
        match code {
            Some(exit_code::ADMIN_REQUIRED) => WingetError::NeedsElevation,
            Some(exit_code::NO_PACKAGES_FOUND) => WingetError::NotFound,
            Some(exit_code::INSTALL_IN_PROGRESS) => WingetError::SourceBusy,
            Some(exit_code::DOWNLOAD_FAILED) | Some(exit_code::NO_NETWORK) => {
                WingetError::Network(stderr.trim().to_string())
            }
            Some(exit_code::INSTALLER_HASH_MISMATCH) => WingetError::HashMismatch,
            Some(exit_code::NO_APPLICABLE_INSTALLER) => WingetError::NoApplicableInstaller,
            Some(exit_code::UPDATE_NOT_APPLICABLE) | Some(exit_code::UPGRADE_VERSION_NOT_NEWER) => {
                WingetError::NoUpdateAvailable
            }
            Some(exit_code::CANCELLED_BY_USER) => WingetError::Cancelled,
            other => {
                // Exit codes are not always populated (or are generic), so fall
                // back to sniffing the message for the cases users hit most.
                if lower.contains("administrator") || lower.contains("elevat") {
                    WingetError::NeedsElevation
                } else if lower.contains("no package found")
                    || lower.contains("no installed package")
                {
                    WingetError::NotFound
                } else if lower.contains("another installation")
                    || lower.contains("currently in use")
                {
                    WingetError::SourceBusy
                } else if lower.contains("network")
                    || lower.contains("internet")
                    || lower.contains("could not be resolved")
                {
                    WingetError::Network(stderr.trim().to_string())
                } else {
                    WingetError::CommandFailed {
                        code: other.unwrap_or(-1),
                        message: stderr.trim().to_string(),
                    }
                }
            }
        }
    }

    /// Whether retrying the same command has a realistic chance of succeeding.
    pub fn is_retryable(&self) -> bool {
        match self {
            WingetError::SourceBusy | WingetError::Network(_) | WingetError::Timeout(_) => true,
            // The package index could not be read just now. winget replaces it
            // every few minutes, and a query that crosses that moment fails.
            WingetError::CommandFailed { code, .. } => matches!(
                *code,
                exit_code::INDEX_REPLACED
                    | exit_code::SOURCE_DATA_MISSING
                    | exit_code::SOURCE_OPEN_FAILED
                    | exit_code::FAILED_TO_OPEN_ALL_SOURCES
            ),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_admin_exit_code() {
        assert!(matches!(
            WingetError::from_exit(Some(exit_code::ADMIN_REQUIRED), ""),
            WingetError::NeedsElevation
        ));
    }

    /// Written with literal codes on purpose: going through the constants would
    /// pass even if a constant held the wrong number.
    #[test]
    fn maps_literal_exit_codes() {
        let kind = |code: u32| WingetError::from_exit(Some(code as i32), "");
        assert!(matches!(kind(0x8A150008), WingetError::Network(_)));
        assert!(matches!(
            kind(0x8A150010),
            WingetError::NoApplicableInstaller
        ));
        assert!(matches!(kind(0x8A150011), WingetError::HashMismatch));
        assert!(matches!(kind(0x8A150014), WingetError::NotFound));
        assert!(matches!(kind(0x8A150019), WingetError::NeedsElevation));
        assert!(matches!(kind(0x8A15002B), WingetError::NoUpdateAvailable));
        assert!(matches!(kind(0x8A15004F), WingetError::NoUpdateAvailable));
        assert!(matches!(kind(0x8A150102), WingetError::SourceBusy));
        assert!(matches!(kind(0x8A150107), WingetError::Network(_)));
        assert!(matches!(kind(0x8A15010C), WingetError::Cancelled));
    }

    /// 0x8A150049 is "MSI install failed". It used to be read as "winget is
    /// busy", which told people to wait for something that would never finish.
    #[test]
    fn a_failed_msi_is_not_reported_as_busy() {
        assert!(matches!(
            WingetError::from_exit(Some(0x8A150049u32 as i32), ""),
            WingetError::CommandFailed { .. }
        ));
    }

    #[test]
    fn sniffs_admin_from_stderr_without_exit_code() {
        assert!(matches!(
            WingetError::from_exit(None, "Access denied. Run as administrator."),
            WingetError::NeedsElevation
        ));
    }

    #[test]
    fn source_busy_is_retryable() {
        assert!(WingetError::SourceBusy.is_retryable());
        assert!(!WingetError::NeedsElevation.is_retryable());
    }

    /// Text and code as winget 1.30 gave them when two queries met while the
    /// package index was being replaced.
    #[test]
    fn a_query_that_met_an_index_update_is_retried() {
        let error = WingetError::from_exit(
            Some(0x80071130u32 as i32),
            "Failed in attempting to update the source: winget\n\
             An unexpected error occurred while executing the command:\n\
             0x80071130 : Fast Cache data not found.",
        );
        assert!(error.is_retryable(), "{error:?}");
        assert!(WingetError::from_exit(Some(0x8A150045u32 as i32), "").is_retryable());
        // An installer that failed will fail again.
        assert!(!WingetError::from_exit(Some(0x8A150049u32 as i32), "").is_retryable());
    }

    #[test]
    fn unknown_code_falls_through_to_command_failed() {
        let e = WingetError::from_exit(Some(42), "something odd");
        match e {
            WingetError::CommandFailed { code, message } => {
                assert_eq!(code, 42);
                assert_eq!(message, "something odd");
            }
            other => panic!("expected CommandFailed, got {other:?}"),
        }
    }
}
