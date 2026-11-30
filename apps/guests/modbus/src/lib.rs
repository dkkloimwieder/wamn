//! Bound Modbus TCP register operations.

#![cfg_attr(target_arch = "wasm32", expect(unsafe_code, reason = "wit-bindgen"))]

#[cfg(target_arch = "wasm32")]
#[expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
mod component {
    wit_bindgen::generate!({
        path: ["../../../wit/wamn-integration", "wit"],
        world: "wamn:modbus/client@1.0.0",
        generate_all,
    });

    use exports::wamn::modbus::{read, write};
    use read::Error;
    use wasi::clocks::monotonic_clock::subscribe_duration;
    use wasi::io::poll::{Pollable, poll};
    use wasi::sockets::network::{
        ErrorCode, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, Ipv6SocketAddress,
    };

    const EXCHANGE_TIMEOUT_NS: u64 = 5_000_000_000;

    struct Modbus;
    export!(Modbus);

    fn transport(error: impl core::fmt::Debug) -> Error {
        Error::Transport(format!("{error:?}"))
    }

    fn socket_error(error: ErrorCode) -> Error {
        match error {
            ErrorCode::AccessDenied => Error::AuthorityDenied,
            ErrorCode::Timeout => Error::Timeout,
            error => transport(error),
        }
    }

    fn wait(ready: &Pollable, deadline: &Pollable) -> Result<(), Error> {
        if poll(&[deadline, ready]).contains(&0) {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    impl read::Guest for Modbus {
        fn read_registers(unit: u8, addr: u16, count: u16) -> Result<Vec<u16>, Error> {
            read_registers(unit, addr, count)
        }
    }

    impl write::Guest for Modbus {
        fn read_registers(unit: u8, addr: u16, count: u16) -> Result<Vec<u16>, Error> {
            read_registers(unit, addr, count)
        }
        fn write_register(unit: u8, addr: u16, value: u16) -> Result<(), Error> {
            write_register(unit, addr, value)
        }
    }

    fn write_register(unit: u8, addr: u16, value: u16) -> Result<(), Error> {
        let mut frame =
            super::request_frame(unit, addr, 1).map_err(|_| transport("invalid Modbus unit"))?;
        // A write uses function 6 and carries a value in place of the count.
        frame[7] = 6;
        frame[10..].copy_from_slice(&value.to_be_bytes());
        let response = exchange(&frame)?;
        if response != frame {
            return Err(transport(
                "Modbus write response does not match the request",
            ));
        }
        Ok(())
    }

    fn read_registers(unit: u8, addr: u16, count: u16) -> Result<Vec<u16>, Error> {
        let frame = super::request_frame(unit, addr, count).map_err(transport)?;
        let response = exchange(&frame)?;
        let registers = super::response_registers(&frame, &response).map_err(transport)?;
        Ok(registers
            .as_chunks::<2>()
            .0
            .iter()
            .map(|register| u16::from_be_bytes(*register))
            .collect())
    }

    #[expect(
        clippy::many_single_char_names,
        reason = "the eight IPv6 segments map directly to the WIT tuple"
    )]
    fn exchange(frame: &[u8; 12]) -> Result<Vec<u8>, Error> {
        let _call = wamn::integration::bound::begin().map_err(|_| Error::Unavailable)?;
        let authority = wamn::integration::bound::authority();
        // Modbus connections use an explicit IP literal and TCP port.
        let address: core::net::SocketAddr = authority.parse().map_err(transport)?;
        let (family, address) = match address {
            core::net::SocketAddr::V4(address) => {
                let [a, b, c, d] = address.ip().octets();
                (
                    IpAddressFamily::Ipv4,
                    IpSocketAddress::Ipv4(Ipv4SocketAddress {
                        port: address.port(),
                        address: (a, b, c, d),
                    }),
                )
            }
            core::net::SocketAddr::V6(address) => {
                let [a, b, c, d, e, f, g, h] = address.ip().segments();
                (
                    IpAddressFamily::Ipv6,
                    IpSocketAddress::Ipv6(Ipv6SocketAddress {
                        port: address.port(),
                        address: (a, b, c, d, e, f, g, h),
                        flow_info: 0,
                        scope_id: 0,
                    }),
                )
            }
        };
        let network = wasi::sockets::instance_network::instance_network();
        let socket =
            wasi::sockets::tcp_create_socket::create_tcp_socket(family).map_err(socket_error)?;
        let deadline = subscribe_duration(EXCHANGE_TIMEOUT_NS);
        socket
            .start_connect(&network, address)
            .map_err(socket_error)?;
        let connect_ready = socket.subscribe();
        let (input, output) = loop {
            wait(&connect_ready, &deadline)?;
            match socket.finish_connect() {
                Ok(streams) => break streams,
                Err(ErrorCode::WouldBlock) => {}
                Err(error) => return Err(socket_error(error)),
            }
        };
        output.blocking_write_and_flush(frame).map_err(transport)?;
        let mut response = Vec::new();
        // A normal response has nine header bytes and two bytes per register.
        let size = if frame[7] == 6 {
            12
        } else {
            9 + usize::from(u16::from_be_bytes([frame[10], frame[11]])) * 2
        };
        let read_ready = input.subscribe();
        while response.len() < size {
            wait(&read_ready, &deadline)?;
            let bytes = input
                .read((size - response.len()) as u64)
                .map_err(transport)?;
            if bytes.is_empty() {
                continue;
            }
            response.extend(bytes);
            if response.len() >= 9 && response[7] & 0x80 != 0 {
                return Err(transport("Modbus exception"));
            }
        }
        Ok(response)
    }
}

#[cfg(any(test, target_arch = "wasm32"))]
fn request_frame(unit: u8, start: u16, count: u16) -> Result<[u8; 12], &'static str> {
    if unit == 0
        || unit > 247
        || count == 0
        || count > 125
        || u32::from(start) + u32::from(count) > 65536
    {
        return Err("invalid Modbus register range");
    }
    let [start_hi, start_lo] = start.to_be_bytes();
    let [count_hi, count_lo] = count.to_be_bytes();
    // One request per TCP connection uses transaction 1 and protocol 0.
    Ok([
        0, 1, 0, 0, 0, 6, unit, 3, start_hi, start_lo, count_hi, count_lo,
    ])
}

/// Return the raw big-endian register bytes after the response matches its request.
#[cfg(any(test, target_arch = "wasm32"))]
fn response_registers(request: &[u8; 12], response: &[u8]) -> Result<Vec<u8>, &'static str> {
    let count = usize::from(u16::from_be_bytes([request[10], request[11]]));
    let bytes = count * 2;
    if response.len() != 9 + bytes
        || response[..4] != request[..4]
        || usize::from(u16::from_be_bytes([response[4], response[5]])) != bytes + 3
        || response[6] != request[6]
        || response[7] != 3
        || usize::from(response[8]) != bytes
    {
        return Err("Modbus response does not match the request");
    }
    Ok(response[9..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_ranges_and_mismatched_responses_refuse() {
        for (unit, start, count) in [(0, 0, 1), (1, 0, 0), (1, 0, 126), (1, u16::MAX, 2)] {
            assert!(request_frame(unit, start, count).is_err());
        }
        let request = request_frame(1, 7, 1).unwrap();
        let response = vec![0, 1, 0, 0, 0, 5, 1, 3, 2, 0x12, 0x34];
        assert_eq!(
            response_registers(&request, &response).unwrap(),
            [0x12, 0x34]
        );
        for index in [0, 2, 4, 5, 6, 7, 8] {
            let mut wrong = response.clone();
            wrong[index] ^= 1;
            assert!(response_registers(&request, &wrong).is_err());
        }
        assert!(response_registers(&request, &response[..8]).is_err());
    }
}
