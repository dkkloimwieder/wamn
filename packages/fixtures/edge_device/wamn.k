# The edge device runs this package's operation on each frame.
# The build writes packages/target/wamn/edge_device/wamn.json.
import manifest

manifest.Package {
    package = {id = "edge_device", version = "2.1.1"}
    models = {}
    custom_operations = {
        "sample.read" = manifest.Command("sample.read") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            label = "Read a sample"
            description = "The edge device turns one serial frame into a sample that it stores and can forward. This operation declares no SQL."
            input: {
                request_id = "request_id"
                labels = {
                    "frame" = {"label" = "Frame", "description" = "The frame that the device sent, without its line ending."}
                    "captured_at" = {"label" = "Captured at", "description" = "When the edge device read the frame."}
                }
            }
        }
    }
    connections = {}
    components = {device = {}}
    routes = {
        operations = {
            "sample.read" = {id = "sample-read-http", path = "/sample/read"}
        }
    }
}
