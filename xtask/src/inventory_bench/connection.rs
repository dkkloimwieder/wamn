//! The HTTP connections of each configured client, and the requests in flight on them.

use std::cell::Cell;

use url::Url;
use wamn_cli::AppClient;
use wamn_http_client::{HttpClient, Protocols};

use super::Protocol;

/// An application client with its own HTTP client.
pub(super) struct Client {
    pub app: AppClient,
    pub connection: Connection,
}

impl Client {
    pub fn open(url: &Url, protocol: Protocol) -> anyhow::Result<Self> {
        let protocols = match protocol {
            Protocol::Http11 => Protocols::Http1,
            Protocol::Http2 => Protocols::Http2,
        };
        // An HTTP/2 client carries all its requests on one connection.
        // An HTTP/1.1 client opens a connection for each request in flight.
        let http = HttpClient::platform_builder()
            .protocols(protocols)
            .build()?;
        let app = AppClient::from_env(url, http)
            .map_err(|_| anyhow::anyhow!("load application CLI credentials"))?;
        Ok(Self {
            app,
            connection: Connection::new(protocol),
        })
    }
}

/// The requests in flight on the connections of one client.
pub(super) struct Connection {
    // An HTTP/1.1 connection carries one request at a time.
    one_request_each: bool,
    current: Cell<usize>,
    peak: Cell<usize>,
}

impl Connection {
    fn new(protocol: Protocol) -> Self {
        Self {
            one_request_each: protocol == Protocol::Http11,
            current: Cell::new(0),
            peak: Cell::new(0),
        }
    }

    /// Count a request until the result drops.
    pub fn start(&self) -> InUse<'_> {
        let current = self.current.get() + 1;
        self.current.set(current);
        self.peak.set(self.peak.get().max(current));
        InUse { connection: self }
    }
}

/// One request in flight.
pub(super) struct InUse<'a> {
    connection: &'a Connection,
}

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        let current = &self.connection.current;
        current.set(current.get() - 1);
    }
}

/// The connections of all clients since the last call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ConnectionLoad {
    /// The connections that carried requests.
    pub connections: usize,
    /// The highest count of requests in flight on one connection,
    /// including requests that the client holds until the connection can carry them.
    pub highest_in_flight: usize,
}

/// Read the load since the last call, and restart from the requests in flight now.
pub(super) fn take_load<'a>(
    connections: impl IntoIterator<Item = &'a Connection>,
) -> ConnectionLoad {
    let mut load = ConnectionLoad::default();
    for connection in connections {
        let peak = connection.peak.replace(connection.current.get());
        if connection.one_request_each {
            load.connections += peak;
            load.highest_in_flight = load.highest_in_flight.max(peak.min(1));
        } else {
            load.connections += usize::from(peak > 0);
            load.highest_in_flight = load.highest_in_flight.max(peak);
        }
    }
    load
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_connections_and_the_highest_requests_in_flight_on_one() {
        let busy = Connection::new(Protocol::Http2);
        let quiet = Connection::new(Protocol::Http2);
        let idle = Connection::new(Protocol::Http2);
        let first = busy.start();
        let second = busy.start();
        let third = busy.start();
        drop(quiet.start());
        drop(first);
        let all = [&busy, &quiet, &idle];
        assert_eq!(
            take_load(all),
            ConnectionLoad {
                connections: 2,
                highest_in_flight: 3
            }
        );
        drop(second);
        assert_eq!(
            take_load(all),
            ConnectionLoad {
                connections: 1,
                highest_in_flight: 2
            }
        );
        drop(third);
        assert_eq!(
            take_load(all),
            ConnectionLoad {
                connections: 1,
                highest_in_flight: 1
            }
        );
        assert_eq!(take_load(all), ConnectionLoad::default());

        let http1 = Connection::new(Protocol::Http11);
        let both = [http1.start(), http1.start()];
        assert_eq!(
            take_load([&http1]),
            ConnectionLoad {
                connections: 2,
                highest_in_flight: 1
            }
        );
        drop(both);
        assert_eq!(
            take_load([&http1]),
            ConnectionLoad {
                connections: 2,
                highest_in_flight: 1
            }
        );
        assert_eq!(take_load([&http1]), ConnectionLoad::default());
    }
}
