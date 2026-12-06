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
            digest = "sha256:b8e080d6468cb2fc44489ab98f4e5ecf252b6c88c1ed726ff5155b1f307023ec"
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
