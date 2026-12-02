import manifest

_upstream_operations = [
    "record.get", "record.create", "record.update", "suiteql.query",
    "restlet.call", "sync.pull", "sync.push",
]

manifest.Package {
    package = {id = "netsuite", version = "0.1.1"}
    base_dependencies = {
        integration = {
            package = "wamn_integration"
            version = "0.1.2"
            digest = "sha256:7993c493cbe7ce643a5ddf2e8510a14e1d9af4cabef7e21838c62b27b6265675"
            operations = ["setting.read", "setting.write"]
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
    }
    custom_operations = {
        name = manifest.Command(name) {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            input: {request_id = "request_id"}
        } for name in _upstream_operations
    } | {
        "sync.finish" = manifest.Command("sync.finish") {
            visibility = "private"
            permission = None
            connection = None
            idempotent_by = "stateless"
            input: {
                request_id = "request_id"
            }
        }
    }
    connections = {upstream = {interface = "wamn:connection/http@0.1.0", mode = "write"}}
    components = {netsuite = {connections = ["upstream"]}}
    routes = {
        operations = {
            name = {id = "netsuite-" + name.replace(".", "-"), path = "/" + name.replace(".", "/")}
            for name in _upstream_operations
        }
    }
}
