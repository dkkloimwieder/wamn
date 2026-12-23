//! NATS headers for platform calls to a device.
pub const METHOD: &str = "wamn-method";
pub const PATH: &str = "wamn-path";
pub const USER: &str = "wamn-user";
pub const REMAINING_MS: &str = "wamn-remaining-ms";
pub const TRACEPARENT: &str = "traceparent";
pub const TRACESTATE: &str = "tracestate";
pub const STATUS: &str = "wamn-status";
pub const CONTENT_TYPE: &str = "content-type";
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
