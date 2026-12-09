CREATE SCHEMA IF NOT EXISTS wamn_authority AUTHORIZATION CURRENT_USER;
REVOKE ALL ON SCHEMA wamn_authority FROM PUBLIC;

CREATE TABLE IF NOT EXISTS wamn_authority.project_schema_revision (
    singleton boolean PRIMARY KEY CHECK (singleton),
    revision bigint NOT NULL
);
INSERT INTO wamn_authority.project_schema_revision VALUES (true, 0)
    ON CONFLICT (singleton) DO NOTHING;
REVOKE ALL ON wamn_authority.project_schema_revision FROM PUBLIC, wamn_app;
GRANT SELECT ON wamn_authority.project_schema_revision TO wamn_app;
