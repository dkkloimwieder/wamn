//! Stock wasmCloud host matching for connection HTTP calls.

use http::Uri;
use wamn_authority::connection_authority::{CanonicalAuthority, HostPolicy};
use wash_runtime::host::allowed_hosts::AllowedHost;

/// Applies wasmCloud host matching to a connection's exact authority.
pub static CONNECTION_HOST_POLICY: WasmHostPolicy = WasmHostPolicy;

/// Applies the stock host rules to an HTTP target.
#[derive(Debug)]
pub struct WasmHostPolicy;

impl HostPolicy for WasmHostPolicy {
    fn allows(&self, authority: &CanonicalAuthority, target: &Uri) -> bool {
        let host = authority.host();
        let port = authority.port();
        let explicit = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        AllowedHost::Authority(explicit.parse().expect("canonical connection authority"))
            .matches(target)
    }
}

#[cfg(test)]
mod tests;
