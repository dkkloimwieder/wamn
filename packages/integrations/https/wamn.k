import manifest

manifest.Package {
    package = {id = "https", version = "0.1.0"}
    models = {}
    custom_operations = {
        "request.send" = manifest.Command("request.send") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            input: {request_id = "request_id"}
        }
    }
    connections = {upstream = {interface = "wamn:connection/http@0.1.0", mode = "write"}}
    components = {https = {connections = ["upstream"]}}
    routes = {
        operations = {
            "request.send" = {id = "https-request-send", path = "/request/send"}
        }
    }
}
