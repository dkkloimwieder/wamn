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
            digest = "sha256:b099ad3e6db3cf54240cfa51366d7d0ae2259276cc2c27012c539714c10fc31c"
            operations = ["widget.archive"]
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
    connections = {}
    components = {fixture_overlay = {}}
    routes = {auth_modes = ["pat"], path_prefix = "/overlay", id_prefix = "platform-fixture-overlay"}
}
