import manifest

manifest.Package {
    package = {id = "edge_caller", version = "1.0.0"}
    models = {}
    custom_operations = {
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
    connections = {}
    components = {edge_caller = {edge_connections = True}}
    routes = {
        auth_modes = ["pat"]
        operations = {
            "weight.read" = {id = "weight-read-http", path = "/weight/read"}
            "label.print" = {id = "label-print-http", path = "/label/print"}
        }
    }
}
