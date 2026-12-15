import manifest

manifest.Package {
    package = {id = "rest_connector", version = "0.1.1"}
    base_dependencies = {
        integration = {
            package = "wamn_integration"
            version = "0.1.2"
            digest = "sha256:b692ba58dd5cb6eb2ef30b45deec4c610eae5ec3e1f33e416e292c28b5025a4d"
            operations = ["setting.read", "setting.write", "log.append"]
        }
        consumer = {
            package = "rest_consumer_fixture"
            version = "0.1.2"
            digest = "sha256:853077d6db5ca10e7db505125ac5fa9275e00ad3ee8451f019d3ca607a09135d"
            operations = ["item.record"]
        }
    }
    # The composed base owns these relations. They select its SQL schema.
    models = {
        setting = manifest.Model("setting", "wamn_integration") {
            table = "setting"
            owner = "wamn_integration"
            default_sort = {field = "key", direction = "ascending"}
            operations = {}
        }
        log = manifest.Model("log", "wamn_integration") {
            table = "log"
            owner = "wamn_integration"
            default_sort = {field = "recorded_at", direction = "ascending"}
            operations = {}
        }
    }
    custom_operations = {
        "sync.finish" = manifest.Command("sync.finish") {
            visibility = "private"
            permission = None
            connection = None
            idempotent_by = "stateless"
            input: {
                request_id = "request_id"
            }
        }
        "sync.pushed" = manifest.Command("sync.pushed") {
            visibility = "private"
            permission = None
            connection = None
            idempotent_by = "stateless"
            input: {
                request_id = "request_id"
            }
        }
    }
    connections = {upstream = {interface = "wamn:connection/http@0.1.0", mode = "read"}}
    components = {rest_connector = {exports = {"wamn:node/async-handler@0.2.0": {"input-ports": [{"name": "input", "schema": {}}], "output-ports": [{"name": "main", "schema": {}}], "parameters": []}}}}
}
