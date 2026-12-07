//! Control protocol version 1: the names both ends of the pipe agree on.
//!
//! The engine writes these names (`vinemix-engine`: `control` and the
//! snapshot in `engine`) and the desktop reads them (`vinemix-ui`:
//! `protocol`). Neither spells them out itself, so the two cannot drift
//! apart. `docs/CONTROL_PROTOCOL.md` describes the messages; the engine's
//! protocol tests send literal JSON and so pin the wire text of these names.

/// The only protocol version either end speaks.
pub const VERSION: i64 = 1;

/// Fields of a request and of its response.
pub mod field {
    pub const PROTOCOL_VERSION: &str = "protocolVersion";
    pub const REQUEST_ID: &str = "requestId";
    pub const COMMAND: &str = "command";
    /// `configure`: the whole configuration to apply.
    pub const CONFIGURATION: &str = "configuration";
    /// `configure`: the revision the sender edited.
    pub const EXPECTED_REVISION: &str = "expectedRevision";
    /// `configure`, optional: `false` applies without writing the settings file.
    pub const PERSIST: &str = "persist";
    /// Optional: the tokens of the snapshot parts the sender already holds.
    pub const KNOWN: &str = "known";
    /// Optional: what the sender is currently showing.
    pub const INTEREST: &str = "interest";
    /// Optional: the sender accepts a reply framed by its byte count.
    pub const LENGTH_PREFIXED_RESPONSE: &str = "lengthPrefixedResponse";
    pub const OK: &str = "ok";
    pub const ERROR: &str = "error";
    pub const ERROR_CODE: &str = "errorCode";
    /// `shutdown`: the engine stopped but could not write its workspace.
    pub const SAVE_ERROR: &str = "saveError";
    pub const MESSAGE: &str = "message";
    pub const SNAPSHOT: &str = "snapshot";
}

/// Values of [`field::COMMAND`].
pub mod command {
    pub const SNAPSHOT: &str = "snapshot";
    pub const CONFIGURE: &str = "configure";
    pub const RETRY: &str = "retry";
    pub const RECOVERY_RETRY: &str = "recoveryRetry";
    pub const RESTORE_BACKUP: &str = "restoreBackup";
    pub const START_FRESH: &str = "startFresh";
    pub const SHUTDOWN: &str = "shutdown";
}

/// Values of [`field::ERROR_CODE`].
pub mod error_code {
    pub const REVISION_CONFLICT: &str = "revision_conflict";
    pub const SETTINGS_WRITE_FAILED: &str = "settings_write_failed";
    pub const SNAPSHOT_TOO_LARGE: &str = "snapshot_too_large";
}

/// Fields of a snapshot.
pub mod snapshot {
    pub const CONFIGURATION: &str = "configuration";
    pub const ENDPOINTS: &str = "endpoints";
    pub const APPLICATIONS: &str = "applications";
    /// The engine's tokens for the parts it may leave out, by [`super::part`].
    pub const TOKENS: &str = "tokens";
    pub const ENGINE_PID: &str = "enginePid";
    pub const EXECUTABLE_PATH: &str = "executablePath";
    pub const ENGINE_PROTOCOL_VERSION: &str = "engineProtocolVersion";
    pub const ENGINE_VERSION: &str = "engineVersion";
    pub const DISPLAY_VERSION: &str = "displayVersion";
    pub const PHYSICAL_SETTINGS_PATH: &str = "physicalSettingsPath";
    pub const APP_CAPTURE_AVAILABLE: &str = "appCaptureAvailable";
    pub const STATUS: &str = "status";
    pub const SETTINGS_PATH: &str = "settingsPath";
    pub const LOG_PATH: &str = "logPath";
    pub const WARNING: &str = "warning";
    pub const SETTINGS_STATE: &str = "settingsState";
    pub const BACKUP_PATH: &str = "backupPath";
}

/// The snapshot parts a token stands for, in [`field::KNOWN`] and
/// [`snapshot::TOKENS`].
pub mod part {
    pub const CONFIGURATION: &str = "configuration";
    /// The endpoint and application lists together.
    pub const INVENTORY: &str = "inventory";
}

/// Fields of [`field::INTEREST`].
pub mod interest {
    /// The ids of the nodes whose spectrum is on screen.
    pub const SPECTRUM: &str = "spectrum";
    /// Whether the application list is on screen.
    pub const APPLICATIONS: &str = "applications";
}
