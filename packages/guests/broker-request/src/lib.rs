#![cfg(target_env = "p3")]

#[expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen lifts canonical ABI lists with known length and capacity"
)]
mod bindings {
    wit_bindgen::generate!({
        world: "wamn:broker-request/broker-request@0.1.0",
        path: ["../../../wit/wasi-clocks", "../ingress/wit/deps/wasi-http", "wit"],
        generate_all,
    });
}

use bindings::exports::wasi::http::handler::Guest;
use bindings::upstream;
use bindings::wasi::http::types::{ErrorCode, Fields, Request, RequestOptions, Response, Scheme};

struct Component;

impl Guest for Component {
    async fn handle(input: Request) -> Result<Response, ErrorCode> {
        let method = input.get_method();
        let host = input.get_authority();
        let path = input.get_path_with_query();
        let headers = Fields::new();
        let incoming = input.get_headers();
        for value in incoming.get("content-type") {
            headers
                .append("content-type", &value)
                .map_err(|_| ErrorCode::ConfigurationError)?;
        }
        let options = if let Some(value) = incoming.get("x-first-byte-ns").first() {
            let ns = std::str::from_utf8(value)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or(ErrorCode::ConfigurationError)?;
            let options = RequestOptions::new();
            options
                .set_first_byte_timeout(Some(ns))
                .map_err(|_| ErrorCode::ConfigurationError)?;
            Some(options)
        } else {
            None
        };
        drop(incoming);
        let (_, consumed) = bindings::wit_future::new(|| Ok(()));
        let (body, trailers) = Request::consume_body(input, consumed);
        let (request, _sent) = Request::new(headers, Some(body), trailers, options);
        request
            .set_method(&method)
            .map_err(|()| ErrorCode::HttpRequestMethodInvalid)?;
        request
            .set_scheme(Some(&Scheme::Https))
            .map_err(|()| ErrorCode::HttpRequestUriInvalid)?;
        request
            .set_authority(host.as_deref())
            .map_err(|()| ErrorCode::HttpRequestUriInvalid)?;
        request
            .set_path_with_query(path.as_deref())
            .map_err(|()| ErrorCode::HttpRequestUriInvalid)?;

        let fields = Fields::new();
        fields
            .append("x-broker-response", b"1")
            .map_err(|_| ErrorCode::ConfigurationError)?;
        let (status, body, trailers) = match upstream::send(request).await {
            Ok(response) => {
                let status = response.get_status_code();
                let (_, consumed) = bindings::wit_future::new(|| Ok(()));
                let (body, trailers) = Response::consume_body(response, consumed);
                (status, Some(body), trailers)
            }
            Err(error) => {
                use upstream::{DeniedReason, ErrorCode as BrokerError};
                let name = match error {
                    BrokerError::Denied(DeniedReason::Other(_)) => "Denied.Other".into(),
                    BrokerError::Denied(reason) => format!("Denied.{reason:?}"),
                    BrokerError::Indeterminate(_) => "Indeterminate".into(),
                    BrokerError::Transport(ErrorCode::HttpResponseTimeout) => {
                        "Transport.HttpResponseTimeout".into()
                    }
                    BrokerError::Transport(ErrorCode::ConnectionReadTimeout) => {
                        "Transport.ConnectionReadTimeout".into()
                    }
                    BrokerError::Transport(_) => "Transport".into(),
                    BrokerError::Other(_) => "Other".into(),
                };
                fields
                    .append("x-broker-error", name.as_bytes())
                    .map_err(|_| ErrorCode::ConfigurationError)?;
                let (_, trailers) = bindings::wit_future::new(|| Ok(None));
                (502, None, trailers)
            }
        };
        let (response, _result) = Response::new(fields, body, trailers);
        response
            .set_status_code(status)
            .map_err(|()| ErrorCode::ConfigurationError)?;
        Ok(response)
    }
}

#[expect(unsafe_code, reason = "wit-bindgen generated exports")]
mod exports {
    use super::{Component, bindings};
    bindings::export!(Component with_types_in bindings);
}
