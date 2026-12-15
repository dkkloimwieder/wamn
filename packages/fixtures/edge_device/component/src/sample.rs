/// The stateless device command: one frame becomes one sample, with no SQL.
/// The engine's per request element intent is its replay guard.
mod read {
    use crate::exports::edge_device::sample::read as contract;
    mod operation {
        use super::contract;
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../target/wamn/edge_device/wit/sample_read_operation.rs"
        ));
    }

    async fn handle(
        (): &mut (),
        request: contract::ReadRequest,
    ) -> Result<contract::ReadResult, contract::ReadError> {
        let frame = request.frame.trim();
        if frame.is_empty() {
            return Err(contract::ReadError::InvalidInput(
                contract::InvalidInputDetail {
                    field: "value.frame".to_owned(),
                },
            ));
        }
        Ok(contract::ReadResult {
            frame: frame.to_owned(),
            captured_at: request.captured_at,
        })
    }
    operation::export_operation!(
        crate::Component,
        contract,
        crate::wamn::node::types,
        (),
        handle,
        operation
    );
}
