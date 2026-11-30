//! DNS resolution through the host's Tokio resolver.

use std::net::SocketAddr;
use tokio::time::{Instant, timeout_at};

use wamn_app::InvocationLifetime;
use wamn_authority::connection_authority::{AuthorityError, DnsResolver};

pub(crate) struct TokioDnsResolver<'a> {
    pub(crate) deadline: Instant,
    pub(crate) invocation: Option<&'a dyn InvocationLifetime>,
}

impl DnsResolver for TokioDnsResolver<'_> {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, AuthorityError> {
        let lookup = timeout_at(self.deadline, tokio::net::lookup_host((host, port)));
        let result = if let Some(invocation) = self.invocation {
            tokio::select! {
                biased;
                () = invocation.cancelled() => {
                    return Err(AuthorityError::dns_resolution_failed(format!(
                        "DNS resolution cancelled for {host}:{port}"
                    )));
                }
                result = lookup => result,
            }
        } else {
            lookup.await
        };
        result
            .map_err(|error| {
                AuthorityError::dns_resolution_failed(format!(
                    "DNS resolution timed out for {host}:{port}: {error}"
                ))
            })?
            .map(Iterator::collect)
            .map_err(|error| {
                AuthorityError::dns_resolution_failed(format!(
                    "DNS resolution failed for {host}:{port}: {error}"
                ))
            })
    }
}
