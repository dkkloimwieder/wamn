        digest_entry = manifest.Model("digest_entry", "digest_extra") {
            table = "entry"
            owner = "platform_fixture"
            default_sort = {field = "id", direction = "ascending"}
            audit_log = {columns = []}
            operations = {}
        }
        migration_entry = manifest.Model("migration_entry", _schema) {
            table = "migration_entry"
            owner = "platform_fixture"
            default_sort = {field = "id", direction = "ascending"}
            audit_log = {columns = []}
            operations = {}
        }
