# The overlay extends the platform fixture.
# The build writes packages/target/wamn/platform_fixture_overlay/wamn.json.
import manifest

manifest.Package {
    package = {id = "platform_fixture_overlay", version = "2.1.3"}
    # The pin is the contract with the base: its version and the digest of its
    # built component. Nothing here imports the base's wamn.k.
    base_dependencies = {
        base_fixture = {
            package = "platform_fixture"
            version = "2.2.0"
            digest = "sha256:57f40655b1d4e9511bba98c68c8c337e571a655680e43e55f11fa9e71f93d2f8"
            operations = ["widget.archive", "notice.record"]
        }
    }
    models = {
        numbered_label = manifest.Model("numbered_label", "inventory") {
            table = "numbered_label"
            owner = "platform_fixture"
            default_sort = {field = "created_at", direction = "ascending"}
            server_owned_fields = ["number", "edit_version"]
            operations: {
                create: {writable_fields = ["stock_id"], result = "one"}
            }
        }
        # The base's widget, with one field the overlay owns.
        widget = manifest.Model("widget", "inventory") {
            table = "widget"
            owner = "platform_fixture"
            default_sort = {field = "created_at", direction = "ascending"}
            field_owners = {overlay_note = "platform_fixture_overlay"}
            server_owned_fields = ["edit_version"]
            operations: {
                get: {result = "one"}
            }
        }
    }
    # This command calls the base command, which publishes from the composed component.
    custom_operations = {
        "notice.forward" = manifest.EventHandler("notice.forward") {
            topics = ["platform_fixture.request.record"]
            role = "admin"
        }
        "notice.record" = manifest.Command("notice.record") {
            connection = None
            idempotent_by = "claim"
            input: {
                request_id = "request_id"
                key = "idempotency_key"
            }
        }
    }
    connections = {}
    components = {fixture_overlay = {}}
    routes = {
        operations = {
            "notice.record" = {id = "platform-fixture-overlay-notice-record-http", path = "/overlay/notice/record"}
        }
        auth_modes = ["pat"]
        path_prefix = "/overlay"
        id_prefix = "platform-fixture-overlay"
    }
}
