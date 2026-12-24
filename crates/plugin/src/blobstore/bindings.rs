//! Host-side bindings for `wasmcloud:blobstore@0.1.0`.
//!
//! Wasmtime generates these bindings from `wit/wasmcloud-blobstore/`.
//!
//! The container drop method is on `container::HostContainer`. The other
//! container methods are on `container::HostContainerWithStore<D>`. Store
//! methods are on `blobstore::HostWithStore<D>`.
//!
//! The host refuses `copy_object` and `move_object`. Their object IDs lack
//! the binding needed to apply bucket and prefix restrictions.
#![allow(dead_code)]

wash_runtime::wasmtime::component::bindgen!({
    path: [
        "../../wit/wamn-connection",
        "../../wit/wamn-ingress",
        "../../wit/wamn-postgres",
        "../../wit/wamn-node",
        "../../wit/wamn-operation",
        "../../wit/wamn-topic",
        "../../wit/wasmcloud-blobstore",
        "wit",
    ],
    world: "wamn:host/blobstore-plugin@0.1.0",
    imports: { default: async | trappable | tracing },
    with: {
        "wasmcloud:blobstore/container.container": super::host::ContainerHandle,
    },
    wasmtime_crate: wash_runtime::wasmtime,
});
