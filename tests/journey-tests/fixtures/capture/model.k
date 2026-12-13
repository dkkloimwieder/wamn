        entry = manifest.Model("entry", _schema) {
            table = "entry"
            owner = "platform_fixture"
            default_sort = {field = "id", direction = "ascending"}
            audit_log = {columns = []}
            operations = {}
        }
