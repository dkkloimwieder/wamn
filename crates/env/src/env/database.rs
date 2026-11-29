//! Database operations and guarded sessions used by deployment.

use chrono::{DateTime, Utc};
use wamn_registry::Triple;

#[derive(Debug)]
pub(crate) enum DatabaseConnection<'a> {
    Direct(&'a str),
    /// Use a transaction Pooler while the companion Job holds the lock.
    EnvPhase(&'a str),
    Wait {
        input: &'a str,
        database: &'a str,
    },
    Delete {
        input: &'a str,
        data: bool,
    },
}

#[derive(Debug)]
pub struct PendingCaptureGap<'a> {
    pub triple: &'a Triple,
    pub name: &'a str,
    pub reason: &'a str,
    pub start_lsn: Option<&'a str>,
    pub start_at: DateTime<Utc>,
    pub end_lsn: &'a str,
}

#[derive(Debug)]
pub struct CaptureStatus {
    pub reason: String,
    pub confirmed: Option<String>,
}

#[derive(Debug)]
pub struct ConnectionBinding {
    pub id: String,
    pub integration_type: String,
    pub parameters: serde_json::Value,
    pub target: String,
    pub authority: Option<String>,
}

#[derive(Debug)]
pub struct IntegrationBinding {
    pub integration_type: String,
    pub runtime: String,
    pub schema: Option<serde_json::Value>,
    pub digest: Option<String>,
    pub exclusive: bool,
    pub exports: Vec<String>,
    pub write_interfaces: Vec<String>,
    pub placement: String,
}

/// Reason recorded when a capture position is absent.
pub const MISSING_CAPTURE_REASON: &str = "missing";
