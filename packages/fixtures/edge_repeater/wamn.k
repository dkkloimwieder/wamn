import manifest

manifest.Package {
    package = {id = "edge_repeater", version = "1.0.0"}
    models = {}
    custom_operations = {
        # Publish the reading `repeat` again from its device, which starts this handler again.
        "reading.repeat" = manifest.EventHandler("reading.repeat") {
            transaction = None
            topics = ["edge_device.reading.captured"]
            role = "admin"
        }
    }
    connections = {}
    components = {edge_repeater = {edge_connections = True}}
}
