//! Raw bytes for devices beside the edge.

use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx};
use wash_runtime::wasmtime::{Result, component::Accessor};

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: "../../wit/wamn-device",
        inline: "package wamn:edge; world edge-device { import wamn:device/bytes@0.1.0; }",
        imports: { default: async | trappable },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

pub(crate) use bindings::wamn::device::bytes::add_to_linker;
use bindings::wamn::device::bytes::{self, DeviceError};

impl bytes::Host for ActiveCtx<'_> {}

impl<T: Send + 'static> bytes::HostWithStore<T> for SharedCtx {
    fn write(
        accessor: &Accessor<T, Self>,
        requirement: String,
        _data: Vec<u8>,
    ) -> impl Future<Output = Result<Result<(), DeviceError>>> {
        std::future::ready(refusal(accessor, requirement).map(Err))
    }

    fn ask(
        accessor: &Accessor<T, Self>,
        requirement: String,
        _data: Vec<u8>,
    ) -> impl Future<Output = Result<Result<Vec<u8>, DeviceError>>> {
        std::future::ready(refusal(accessor, requirement).map(Err))
    }
}

fn refusal<T: Send + 'static>(
    accessor: &Accessor<T, SharedCtx>,
    requirement: String,
) -> Result<DeviceError> {
    let (_, execution) = crate::connection::invocation(accessor)?;
    // No HTTP setting can bind a device requirement.
    let error = if execution.is_some() {
        DeviceError::Unbound
    } else {
        DeviceError::Transport("missing execution scope".into())
    };
    tracing::warn!(connection = %crate::connection::bounded(requirement), reason = ?error, "device call failed");
    Ok(error)
}
