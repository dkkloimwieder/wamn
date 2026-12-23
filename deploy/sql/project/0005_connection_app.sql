ALTER TABLE platform.connection
    DROP CONSTRAINT connection_name_check,
    ADD CONSTRAINT connection_name_check CHECK (
        name ~ '^[a-z][a-z0-9_-]{0,62}$' OR
        (integration_type = 'edge' AND name ~ '^[0-9][a-z0-9]*(-[a-z0-9]+)*$'
         AND char_length(name) <= 40)
    );

CREATE TABLE platform.connection_app (
    connection uuid NOT NULL REFERENCES platform.connection (id) ON DELETE RESTRICT,
    app text NOT NULL CHECK (app ~ '^[a-z0-9]+(-[a-z0-9]+)*$' AND char_length(app) <= 40),
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (connection, app)
);

CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON platform.connection_app
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');

SELECT wamn_history.create_history_table('platform', 'connection_app');

CREATE TRIGGER wamn_record_history_log
    AFTER INSERT OR UPDATE OR DELETE ON platform.connection_app
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited');
