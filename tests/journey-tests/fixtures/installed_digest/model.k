        digest_entry = manifest.Model("digest_entry", "digest_extra") {
            table = "entry"
            owner = "platform_fixture"
            default_sort = {field = "id", direction = "ascending"}
            audit_log = {columns = []}
            operations = {}
        }
