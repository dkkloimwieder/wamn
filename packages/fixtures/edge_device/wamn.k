# The edge device runs this package's operation on each frame.
# The build writes packages/target/wamn/edge_device/wamn.json.
import manifest

manifest.Package {
    package = {id = "edge_device", version = "5.0.0"}
    models = {}
    custom_operations = {
        "reading.send" = manifest.Command("reading.send") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            label = "Send a reading"
            description = "Post the trimmed frame as a counter label."
            input: {
                request_id = "request_id"
                labels = {
                    "frame" = {"label" = "Frame", "description" = "The frame that the device sent, without its line ending."}
                    "captured_at" = {"label" = "Captured at", "description" = "When the edge device read the frame."}
                }
            }
        }
        "reading.publish" = manifest.Command("reading.publish") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            label = "Publish a reading"
            description = "Publish the trimmed frame as a topic message."
            input: {
                request_id = "request_id"
                labels = {
                    "frame" = {"label" = "Frame", "description" = "The frame that the device sent, without its line ending."}
                    "captured_at" = {"label" = "Captured at", "description" = "When the edge device read the frame."}
                }
            }
        }
        "counter.ask" = manifest.Command("counter.ask") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            label = "Ask for a counter"
            description = "Read a counter label from the platform."
            input: {request_id = "request_id"}
        }
        "label.print" = manifest.Command("label.print") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            label = "Print a label"
            description = "Send the text to the printer."
            input: {request_id = "request_id"}
        }
        "weight.read" = manifest.Command("weight.read") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            label = "Read a weight"
            description = "Send a command and read one line from the scale."
            input: {request_id = "request_id"}
        }
    }
    connections = {
        printer = {interface = "wamn:device/bytes@0.1.0", mode = "write"}
        "scale-command" = {interface = "wamn:device/bytes@0.1.0", mode = "write"}
        readings = {interface = "wamn:connection/http@0.1.0", mode = "write"}
        platform = {interface = "wamn:connection/http@0.1.0", mode = "read"}
    }
    components = {device = {connections = ["readings", "platform", "printer", "scale-command"]}}
    routes = {
        operations = {
            "weight.read" = {id = "weight-read-http", path = "/weight/read"}
            "label.print" = {id = "label-print-http", path = "/label/print"}
            "reading.send" = {id = "reading-send-http", path = "/reading/send"}
            "reading.publish" = {id = "reading-publish-http", path = "/reading/publish"}
            "counter.ask" = {id = "counter-ask-http", path = "/counter/ask"}
        }
    }
}
