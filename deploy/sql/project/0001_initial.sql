-- Project-environment package, release, graph, and registration storage.
--
-- Package directories are the authoring truth: raw `wamn.json` bytes identify
-- an immutable package coordinate and ordered migration bytes are recorded in
-- the same transaction that applies them. Effective releases independently
-- compose exact package coordinates. No catalog-document, schema-model, or
-- generated semantic-table registry survives this schema.

CREATE SCHEMA catalog AUTHORIZATION CURRENT_USER;

GRANT USAGE ON SCHEMA catalog TO wamn_app;

CREATE FUNCTION catalog.reject_immutable_row_change() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION USING
        ERRCODE = '55000',
        MESSAGE = TG_TABLE_SCHEMA || '.' || TG_TABLE_NAME || ' is immutable';
END
$$;
REVOKE ALL ON FUNCTION catalog.reject_immutable_row_change() FROM PUBLIC;

-- Package and release facts carry the four NOT NULL record history stamps.
-- Their triggers use wamn_history.stamp_row() from the shared history SQL.
-- Package application binds wamn:apply-package. Connection and workflow
-- administration bind the caller and the sealed operation. The history tables
-- below retain row changes for unlimited time.
-- The platform schema below adds the stamp keys after it seeds the project principals.

CREATE TABLE catalog.package (
    package_id         text        NOT NULL,
    package_version    text        NOT NULL,
    registered_at      timestamptz NOT NULL DEFAULT now(),
    -- Current SQL source, independent of executable release selection.
    -- NULL: wamn dev applied a working tree.
    artifact_digest    text,
    created_at         timestamptz NOT NULL,
    created_by         uuid        NOT NULL,
    updated_at         timestamptz NOT NULL,
    updated_by         uuid        NOT NULL,
    CONSTRAINT package_pkey PRIMARY KEY (package_id),
    CONSTRAINT package_package_id_check
        CHECK (package_id ~ '^[a-z][a-z0-9]*(_[a-z0-9]+)*$'),
    CONSTRAINT package_package_version_check CHECK (
        package_version <> ''
        AND package_version = btrim(package_version)
        AND strpos(package_version, '@') = 0
        AND strpos(package_version, '::') = 0
    ),
    CONSTRAINT package_artifact_digest_check
        CHECK (artifact_digest IS NULL OR artifact_digest ~ '^sha256:[0-9a-f]{64}$')
);

CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON catalog.package
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');

-- The database instance owns these records. Replacing it starts a new baseline.
CREATE FUNCTION catalog.guard_package_schema()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF ROW(NEW.package_id, NEW.registered_at)
       IS DISTINCT FROM ROW(OLD.package_id, OLD.registered_at) THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'package-baseline-immutable';
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER package_schema_guard
    BEFORE UPDATE ON catalog.package
    FOR EACH ROW EXECUTE FUNCTION catalog.guard_package_schema();
CREATE TRIGGER package_delete_immutable
    BEFORE DELETE ON catalog.package
    FOR EACH ROW EXECUTE FUNCTION catalog.reject_immutable_row_change();


-- Project-owned connections precede the catalog references to them.
CREATE SCHEMA IF NOT EXISTS platform AUTHORIZATION CURRENT_USER;

CREATE TABLE platform.external_system (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    name text NOT NULL UNIQUE CHECK (name ~ '^[a-z][a-z0-9_-]{0,62}$')
);

CREATE TABLE platform.connection (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    name text NOT NULL UNIQUE CHECK (name ~ '^[a-z][a-z0-9_-]{0,62}$'),
    integration_type text NOT NULL,
    auth_type text NOT NULL,
    external_system_id uuid REFERENCES platform.external_system (id),
    target_id uuid NOT NULL,
    resource_key text,
    authority text CHECK (authority IS NULL OR authority <> ''),
    active_generation bigint NOT NULL,
    service_principal_id uuid NOT NULL UNIQUE,
    active boolean NOT NULL DEFAULT true
);
CREATE UNIQUE INDEX connection_resource_per_target
    ON platform.connection (target_id, resource_key)
    WHERE resource_key IS NOT NULL;

CREATE TABLE platform.connection_event_type (
    code text PRIMARY KEY,
    label text NOT NULL
);
INSERT INTO platform.connection_event_type VALUES
    ('activate', 'Activate'),
    ('deactivate', 'Deactivate'),
    ('credential_change', 'Credential change'),
    ('oauth_authorize', 'OAuth authorize'),
    ('oauth_callback', 'OAuth callback'),
    ('token_refresh', 'OAuth token refresh');

CREATE TABLE platform.connection_event_outcome (
    code text PRIMARY KEY,
    label text NOT NULL,
    success boolean NOT NULL
);
INSERT INTO platform.connection_event_outcome VALUES
    ('succeeded', 'Succeeded', true),
    ('refused', 'Refused', false),
    ('failed', 'Failed', false),
    ('superseded', 'Connection generation changed', false);

CREATE TABLE platform.connection_event (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    connection_id uuid NOT NULL REFERENCES platform.connection (id) ON DELETE RESTRICT,
    generation bigint NOT NULL,
    principal_id uuid NOT NULL,
    occurred_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    event_type text NOT NULL REFERENCES platform.connection_event_type (code),
    outcome text NOT NULL REFERENCES platform.connection_event_outcome (code)
);
CREATE INDEX connection_event_timeline
    ON platform.connection_event (connection_id, occurred_at DESC, id DESC);
CREATE INDEX connection_event_latest_refresh
    ON platform.connection_event (connection_id, occurred_at DESC, id DESC) INCLUDE (generation)
    WHERE event_type = 'token_refresh';

CREATE TRIGGER connection_event_immutable
    BEFORE UPDATE OR DELETE OR TRUNCATE ON platform.connection_event
    FOR EACH STATEMENT EXECUTE FUNCTION catalog.reject_immutable_row_change();

CREATE TABLE platform.credential (
    id            uuid PRIMARY KEY DEFAULT uuidv7(),
    connection_id uuid NOT NULL REFERENCES platform.connection (id) ON DELETE RESTRICT,
    created_at    timestamptz NOT NULL,
    created_by    uuid NOT NULL,
    UNIQUE (id, connection_id)
);
CREATE TABLE platform.credential_value (
    credential_id uuid PRIMARY KEY REFERENCES platform.credential (id) ON DELETE RESTRICT,
    ciphertext    bytea NOT NULL,
    nonce         bytea NOT NULL,
    wrapped_key   bytea NOT NULL,
    key_id        text NOT NULL
);
CREATE TABLE platform.oauth_token (                    -- host-only; every OAuth type, shared across pods
    connection_id  uuid PRIMARY KEY REFERENCES platform.connection (id) ON DELETE RESTRICT,
    ciphertext     bytea NOT NULL,                       -- AES-256-GCM: access token; refresh token for authorization code
    nonce          bytea NOT NULL,
    wrapped_key    bytea NOT NULL,                       -- the row's AES-256 data key, wrapped by the envelope key
    key_id         text NOT NULL,                        -- the envelope key: a Cloud KMS key version (local: key file id)
    expires_at     timestamptz NOT NULL,
    updated_at     timestamptz NOT NULL,
    refresh_lease_until timestamptz NOT NULL DEFAULT '-infinity'
);
-- A lease can create a placeholder with updated_at = '-infinity' before the first token exists.
-- Authorization-code calls require a published token. Client credentials can fetch the first token.
-- Callback and refresh commit a lease and release the connection before provider I/O.
-- Short SQL transactions check the generation and lease before publishing a token.
--   client credentials: delete this row when the credential or parameters.auth changes
--   authorization code: delete this row when parameters.auth changes (authorize again);
--                       set expires_at = '-infinity' when only the secret changes (the refresh token stays)

CREATE TABLE platform.oauth_authorization (            -- one pending connection.authorize; single use
    state         text PRIMARY KEY,                      -- project/env/32 random bytes, base64url
    connection_id uuid NOT NULL REFERENCES platform.connection (id) ON DELETE RESTRICT,
    generation    bigint NOT NULL,                       -- a newer active generation refuses the callback
    code_verifier bytea NOT NULL,                        -- PKCE, encrypted like the token (wrapped_key, nonce, key_id below)
    wrapped_key   bytea NOT NULL,
    nonce         bytea NOT NULL,
    key_id        text NOT NULL,
    created_by    uuid NOT NULL,
    expires_at    timestamptz NOT NULL                   -- 10 minutes after creation
);

CREATE TABLE platform.connection_generation (
    connection_id uuid NOT NULL REFERENCES platform.connection (id) ON DELETE RESTRICT,
    generation    bigint NOT NULL CHECK (generation > 0),
    parameters    jsonb NOT NULL DEFAULT '{}',
    credential_id uuid,
    created_at    timestamptz NOT NULL,
    created_by    uuid NOT NULL,
    PRIMARY KEY (connection_id, generation),
    FOREIGN KEY (credential_id, connection_id)
        REFERENCES platform.credential (id, connection_id)
);
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT ON platform.credential
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by');
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT ON platform.connection_generation
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by');
ALTER TABLE platform.connection ADD FOREIGN KEY (id, active_generation)
    REFERENCES platform.connection_generation (connection_id, generation) DEFERRABLE INITIALLY DEFERRED;

CREATE FUNCTION platform.reject_connection_generation_change() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'DELETE' AND NOT EXISTS (
        SELECT FROM platform.connection WHERE id = OLD.connection_id
    ) THEN
        RETURN OLD;
    END IF;
    RAISE EXCEPTION 'connection_generation_is_immutable' USING ERRCODE = '55000';
END $$;
REVOKE ALL ON FUNCTION platform.reject_connection_generation_change() FROM PUBLIC;
CREATE TRIGGER connection_generation_immutable BEFORE UPDATE OR DELETE ON platform.connection_generation
    FOR EACH ROW EXECUTE FUNCTION platform.reject_connection_generation_change();
CREATE TRIGGER credential_immutable BEFORE UPDATE OR DELETE ON platform.credential
    FOR EACH ROW EXECUTE FUNCTION platform.reject_connection_generation_change();

CREATE FUNCTION platform.keep_active_generation() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF NEW.active_generation < OLD.active_generation THEN
        RAISE EXCEPTION 'active_generation_cannot_decrease' USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION platform.keep_active_generation() FROM PUBLIC;
CREATE TRIGGER connection_generation_forward BEFORE UPDATE OF active_generation ON platform.connection
    FOR EACH ROW EXECUTE FUNCTION platform.keep_active_generation();

CREATE FUNCTION platform.keep_connection_identity() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF ROW(NEW.name, NEW.integration_type, NEW.auth_type, NEW.authority) IS DISTINCT FROM
       ROW(OLD.name, OLD.integration_type, OLD.auth_type, OLD.authority) THEN
        RAISE EXCEPTION 'connection_identity_is_immutable' USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION platform.keep_connection_identity() FROM PUBLIC;
CREATE TRIGGER connection_identity_immutable BEFORE UPDATE ON platform.connection
    FOR EACH ROW EXECUTE FUNCTION platform.keep_connection_identity();

CREATE FUNCTION platform.keep_external_system_name() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF NEW.name IS DISTINCT FROM OLD.name THEN
        RAISE EXCEPTION 'name_is_immutable' USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION platform.keep_external_system_name() FROM PUBLIC;
CREATE TRIGGER external_system_name_immutable BEFORE UPDATE OF name ON platform.external_system
    FOR EACH ROW EXECUTE FUNCTION platform.keep_external_system_name();

GRANT USAGE ON SCHEMA platform TO wamn_app;
GRANT SELECT ON platform.external_system, platform.connection, platform.connection_generation TO wamn_app;
REVOKE ALL ON platform.credential, platform.credential_value,
    platform.oauth_token, platform.oauth_authorization FROM wamn_app;
REVOKE ALL ON platform.connection_event, platform.connection_event_type,
    platform.connection_event_outcome FROM wamn_app;

CREATE TABLE catalog.connection_requirement (
    component_digest text NOT NULL CHECK (component_digest ~ '^sha256:[0-9a-f]{64}$'),
    package_id text NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z][a-z0-9-]{0,62}$'),
    interface text NOT NULL,
    mode text NOT NULL CHECK (mode IN ('read', 'write')),
    PRIMARY KEY (component_digest, package_id, name)
);

-- One version of a workflow. Authoring derives immutable trigger columns
-- from the graph. Enable records a new WAL boundary.
CREATE TABLE catalog.workflow (
    env            text        NOT NULL CHECK (env <> ''),
    app            text        NOT NULL CHECK (app <> ''),
    workflow_id    text        NOT NULL CHECK (workflow_id <> ''),
    version        int         NOT NULL CHECK (version > 0),
    graph_json     jsonb       NOT NULL,
    graph_hash    text        NOT NULL CHECK (graph_hash ~ '^sha256:[0-9a-f]{64}$'),
    trigger        text        NOT NULL CHECK (trigger IN ('request', 'schedule', 'data_change')),
    path           text        CHECK (path LIKE '/%'),
    -- The five-field cron, evaluated in UTC, of a schedule trigger.
    schedule       text,
    source_package text,
    entity         text,
    ops            text[],
    condition      text,
    enable_lsn     pg_lsn,
    execution_type text        NOT NULL CHECK (execution_type IN ('role', 'invoker')),
    execution_role text        CHECK (execution_role <> ''),
    enabled        boolean     NOT NULL DEFAULT false,
    created_by     uuid        NOT NULL,
    created_at     timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT workflow_pkey
        PRIMARY KEY (env, app, workflow_id, version),
    CONSTRAINT workflow_execution_identity_check
        CHECK ((execution_type = 'role') = (execution_role IS NOT NULL)
           AND (trigger = 'request' OR execution_role IS NOT NULL)),
    CONSTRAINT workflow_request_path_check
        CHECK ((trigger = 'request') = (path IS NOT NULL)),
    CONSTRAINT workflow_enable_lsn_check
        CHECK (NOT enabled OR enable_lsn IS NOT NULL),
    CONSTRAINT workflow_schedule_check
        CHECK ((trigger = 'schedule') = (schedule IS NOT NULL)),
    CONSTRAINT workflow_data_change_check CHECK (
        (trigger = 'data_change' AND source_package IS NOT NULL AND source_package <> ''
         AND entity IS NOT NULL AND entity <> '' AND ops IS NOT NULL
         AND cardinality(ops) BETWEEN 1 AND 3
         AND ops <@ ARRAY['insert', 'update', 'delete']::text[]
         AND array_position(ops, NULL) IS NULL
         AND cardinality(array_positions(ops, 'insert')) <= 1
         AND cardinality(array_positions(ops, 'update')) <= 1
         AND cardinality(array_positions(ops, 'delete')) <= 1
         AND (condition IS NULL OR btrim(condition) <> ''))
        OR (trigger <> 'data_change' AND source_package IS NULL AND entity IS NULL
            AND ops IS NULL AND condition IS NULL))
);
CREATE UNIQUE INDEX workflow_one_enabled
    ON catalog.workflow (env, app, workflow_id)
    WHERE enabled;
CREATE UNIQUE INDEX workflow_enabled_request_path
    ON catalog.workflow (env, app, path)
    WHERE enabled AND path IS NOT NULL;

CREATE FUNCTION catalog.guard_workflow_update()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF ROW(NEW.env, NEW.app, NEW.workflow_id,
           NEW.version, NEW.graph_json, NEW.graph_hash, NEW.trigger, NEW.path, NEW.schedule,
           NEW.source_package, NEW.entity, NEW.ops, NEW.condition,
           NEW.execution_type, NEW.execution_role, NEW.created_by, NEW.created_at)
       IS DISTINCT FROM
       ROW(OLD.env, OLD.app, OLD.workflow_id,
           OLD.version, OLD.graph_json, OLD.graph_hash, OLD.trigger, OLD.path, OLD.schedule,
           OLD.source_package, OLD.entity, OLD.ops, OLD.condition,
           OLD.execution_type, OLD.execution_role, OLD.created_by, OLD.created_at) THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'workflow-version-immutable';
    END IF;
    IF NEW.enable_lsn IS DISTINCT FROM OLD.enable_lsn AND NOT NEW.enabled THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'workflow-enable-lsn-requires-enable';
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION catalog.guard_workflow_update() FROM PUBLIC;
CREATE TRIGGER workflow_controlled_update
    BEFORE UPDATE ON catalog.workflow
    FOR EACH ROW EXECUTE FUNCTION catalog.guard_workflow_update();
CREATE TRIGGER workflow_delete_immutable
    BEFORE DELETE ON catalog.workflow
    FOR EACH ROW EXECUTE FUNCTION catalog.reject_immutable_row_change();

-- Project base grants are one mechanism applied to the complete current relation
-- set. The server catalog, rather than tracked SQL text, shows the result.
DO $project_base_grants$
DECLARE
    relation_name text;
BEGIN
    FOREACH relation_name IN ARRAY ARRAY[
        'package',
        'connection_requirement',
        'workflow'
    ] LOOP
        EXECUTE format('ALTER TABLE catalog.%I ENABLE ROW LEVEL SECURITY', relation_name);
        EXECUTE format('ALTER TABLE catalog.%I FORCE ROW LEVEL SECURITY', relation_name);
        EXECUTE format(
            'CREATE POLICY %I ON catalog.%I TO wamn_app USING ((SELECT wamn_authority.current_role()) IS NOT NULL) WITH CHECK ((SELECT wamn_authority.current_role()) IS NOT NULL)',
            relation_name || '_identity', relation_name
        );
        EXECUTE format(
            'CREATE POLICY %I ON catalog.%I AS PERMISSIVE FOR ALL TO wamn_platform USING ((SELECT wamn_authority.current_role()) IS NOT NULL) WITH CHECK ((SELECT wamn_authority.current_role()) IS NOT NULL)',
            relation_name || '_platform', relation_name
        );
    END LOOP;
END
$project_base_grants$;

-- Immutable facts reject both mutation and removal. Heads and connection
-- instances are the deliberately mutable control rows.
DO $immutable_facts$
DECLARE
    relation_name text;
BEGIN
    FOREACH relation_name IN ARRAY ARRAY[
        'connection_requirement'
    ] LOOP
        EXECUTE format(
            'CREATE TRIGGER %I BEFORE UPDATE OR DELETE ON catalog.%I FOR EACH ROW EXECUTE FUNCTION catalog.reject_immutable_row_change()',
            relation_name || '_immutable', relation_name
        );
    END LOOP;
END
$immutable_facts$;

GRANT SELECT ON catalog.package,
    catalog.connection_requirement,
    catalog.workflow
TO wamn_app;

DO $record_history$
DECLARE source record;
BEGIN
    FOR source IN SELECT * FROM (VALUES
        ('platform', 'connection'),
        ('platform', 'connection_generation'),
        ('platform', 'credential'),
        ('platform', 'external_system'),
        ('catalog', 'package'),
        ('catalog', 'connection_requirement'),
        ('catalog', 'workflow')
    ) AS relations(schema_name, relation_name) LOOP
        PERFORM wamn_history.create_history_table(source.schema_name, source.relation_name);
        EXECUTE format('CREATE TRIGGER wamn_record_history_log AFTER INSERT OR UPDATE OR DELETE '
                       'ON %I.%I FOR EACH ROW EXECUTE FUNCTION wamn_history.log_row_change(''unlimited'')',
                       source.schema_name, source.relation_name);
    END LOOP;
END
$record_history$;

REVOKE ALL ON ALL TABLES IN SCHEMA catalog FROM PUBLIC;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA catalog FROM PUBLIC;

-- A project environment database holds application access and configuration
-- tables such as `user`, `role`, `user_role`, `permission`, and `env`.
--
-- `catalog.package` records the applied SQL
-- package. Kubernetes WorkloadDeployment resources hold live deployment state.
-- Their `wamn.package-digest` annotation carries the selected release digest.
--
-- The restricted wamn_app role must already exist.
--
-- RECORD HISTORY: each stamped table carries created_at, created_by, updated_at, and
-- updated_by as NOT NULL columns, and a wamn_record_history_stamp trigger that calls
-- wamn_history.stamp_row(). Project setup installs the shared history SQL first.
-- The tables listed in HISTORY TABLES keep an unlimited log. Its wamn_record_history_log trigger
-- writes each row change to <table>_history.
-- The HISTORY TABLES section at the end creates them.
--
-- SECURITY SHAPE: one database per project environment separates these rows.
-- The account and configuration tables and their history tables have no project
-- column, row policy, or project-key index. Shared catalog and run tables retain
-- their existing project policies and use the authority functions below.
--
-- Grants control which relations a caller can read or write.
--
--   The platform writes the account and configuration tables. It reads
--   user, role, user_role, permission, and env to authorize requests.
--   wamn_app can read these tables. It writes number_counter through
--   platform.bump_counter, platform.assign_counter and platform.set_counter.
--   It writes number_sequence through platform.set_pattern.
--   The two set functions require the sequence's application and the
--   registered host operation name in the bound transaction identity.
--   The operation comparison ignores any version suffix starting with @.
--   Both functions return SQLSTATE 42501 for a missing sequence or a mismatch.
--
--   WRITE LOG — write_log. INSERT, SELECT, UPDATE (result) and DELETE only.
--   The engine claims the key of every create, update, delete and command here. It is outside
--   the project base grants and the record history. See the write log below.
--
--   History triggers write to <table>_history as the table owner.
--   The platform login can read history and delete entries for retention.
--
-- The table owner holds TRUNCATE.
--
-- Row policies read the caller's `user.id` through the authority functions.
-- The host inserts the caller before application SQL runs.

CREATE SCHEMA IF NOT EXISTS platform AUTHORIZATION CURRENT_USER;

-- Provisioning installs the shared privilege roles before applying this schema.
GRANT USAGE ON SCHEMA platform TO wamn_app;

-- ---------------------------------------------------------------------------
-- Application accounts. The caller supplies the org-issued UUID as `id`.
-- The table stores identity data without credentials.
-- The host checks `active` when the account authenticates. Email is unique in
-- the database.
--
-- `type` names the type of principal: a user, a service (a station or an
-- integration), or a platform component. It has no default, so every insert
-- names its type. A platform row carries its `wamn:<component>` name in
-- `display_name` and the fixed ID from wamn_authority.platform_principal().
-- `user_platform_principal_check` pins each (display_name, id) pair and
-- refuses a `wamn:` name on any other type. The schema seeds
-- the platform rows and the workflow service before installing their triggers.
--
-- The project environment database isolates these accounts.
-- ---------------------------------------------------------------------------
CREATE TABLE platform."user" (
    id           uuid NOT NULL,
    issuer       text NOT NULL,
    sub          text NOT NULL,
    type         text NOT NULL,
    email        text NOT NULL,
    display_name text,
    active       boolean NOT NULL DEFAULT true,
    created_at   timestamptz NOT NULL,
    created_by   uuid NOT NULL,
    updated_at   timestamptz NOT NULL,
    updated_by   uuid NOT NULL,
    PRIMARY KEY (id),
    UNIQUE (issuer, sub),
    UNIQUE (email),
    CONSTRAINT user_type_check
        CHECK (type IN ('user', 'service', 'platform')),
    CONSTRAINT user_platform_principal_check
        CHECK (CASE WHEN type = 'platform'
                    THEN COALESCE((display_name, id) IN (
                             ('wamn:provisioning', wamn_authority.platform_principal('wamn:provisioning')),
                             ('wamn:apply-package', wamn_authority.platform_principal('wamn:apply-package')),
                             ('wamn:executor', wamn_authority.platform_principal('wamn:executor')),
                             ('wamn:audit-retention', wamn_authority.platform_principal('wamn:audit-retention'))),
                         false)
                    ELSE display_name IS NULL OR display_name NOT LIKE 'wamn:%'
               END)
);
INSERT INTO platform."user"
    (id, issuer, sub, type, email, display_name, created_at, created_by, updated_at, updated_by)
SELECT id, CASE WHEN type = 'service' THEN 'wamn' ELSE 'wamn:platform' END,
       CASE WHEN type = 'service' THEN display_name ELSE id::text END, type, email, display_name,
       transaction_timestamp(), wamn_authority.platform_principal('wamn:provisioning'),
       transaction_timestamp(), wamn_authority.platform_principal('wamn:provisioning')
FROM (VALUES
    ('wamn:provisioning', 'platform', 'provisioning@platform.invalid'),
    ('wamn:apply-package', 'platform', 'apply-package@platform.invalid'),
    ('wamn:executor', 'platform', 'executor@platform.invalid'),
    ('wamn:audit-retention', 'platform', 'audit-retention@platform.invalid'),
    ('workflow', 'service', 'workflow@platform.invalid')
) AS seed(display_name, type, email)
CROSS JOIN LATERAL wamn_authority.platform_principal(seed.display_name) AS principal(id);

-- Install stamp keys now that the project principals exist.
ALTER TABLE platform."user"
    ADD CONSTRAINT user_created_by_fkey FOREIGN KEY (created_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    ADD CONSTRAINT user_updated_by_fkey FOREIGN KEY (updated_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT;

-- The catalog tables above already exist.
ALTER TABLE catalog.package
    ADD CONSTRAINT package_created_by_fkey FOREIGN KEY (created_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    ADD CONSTRAINT package_updated_by_fkey FOREIGN KEY (updated_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT;
ALTER TABLE platform.credential
    ADD CONSTRAINT credential_created_by_fkey FOREIGN KEY (created_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT;
ALTER TABLE platform.oauth_authorization
    ADD CONSTRAINT oauth_authorization_created_by_fkey FOREIGN KEY (created_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT;
ALTER TABLE platform.connection_generation
    ADD CONSTRAINT connection_generation_created_by_fkey FOREIGN KEY (created_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT;
ALTER TABLE platform.connection_event
    ADD CONSTRAINT connection_event_principal_id_fkey FOREIGN KEY (principal_id)
        REFERENCES platform."user" (id) ON DELETE RESTRICT;
ALTER TABLE catalog.workflow
    ADD CONSTRAINT workflow_created_by_fkey FOREIGN KEY (created_by)
        REFERENCES platform."user" (id) ON DELETE RESTRICT;

CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON platform."user"
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');
GRANT SELECT ON platform."user" TO wamn_app;

-- Retain the projection version even when there is no user row.
CREATE TABLE platform.user_authority_version (
    principal_id uuid PRIMARY KEY,
    version bigint NOT NULL CHECK (version >= 0)
);

-- The platform login reads and writes PATs. It reads their history.
CREATE TABLE platform.pat (
    id         uuid PRIMARY KEY DEFAULT uuidv7(),
    user_id    uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
    prefix     text NOT NULL UNIQUE CHECK (prefix ~ '^[0-9a-f]{16}$'),
    hash       text NOT NULL CHECK (hash ~ '^sha256:[0-9a-f]{64}$'),
    label      text NOT NULL CHECK (btrim(label) <> '' AND octet_length(label) <= 200),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL
        CONSTRAINT pat_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL
        CONSTRAINT pat_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    CHECK (expires_at > created_at)
);
CREATE INDEX pat_user_idx ON platform.pat (user_id);
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON platform.pat
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');

-- ---------------------------------------------------------------------------
-- Roles — named roles. `admin` is the one built-in role:
-- apply-package writes it, and it holds every operation the serving release
-- serves with no permission rows. Every other role is authored. A user or
-- service holds a role through `wamn grant-role`. Only active roles grant
-- authority. Deactivation keeps assignments and permissions. `role_name_check`
-- enforces the role slug of identity (`wamn_identity_protocol::RoleName`).
-- ---------------------------------------------------------------------------
CREATE TABLE platform.role (
    name        text NOT NULL,
    description text,
    active      boolean NOT NULL DEFAULT true,
    created_at  timestamptz NOT NULL,
    created_by  uuid NOT NULL
        CONSTRAINT role_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at  timestamptz NOT NULL,
    updated_by  uuid NOT NULL
        CONSTRAINT role_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (name),
    CONSTRAINT role_name_check
        CHECK (name ~ '^[a-z0-9][a-z0-9-]*$' AND octet_length(name) <= 64)
);
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON platform.role
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');
GRANT SELECT ON platform.role TO wamn_app;

-- ---------------------------------------------------------------------------
-- User↔role linkage (many-to-many). A grant prevents deletion of either
-- referenced row.
-- ---------------------------------------------------------------------------
CREATE TABLE platform.user_role (
    user_id    uuid NOT NULL,
    role_name  text NOT NULL,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL
        CONSTRAINT user_role_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL
        CONSTRAINT user_role_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (user_id, role_name),
    FOREIGN KEY (user_id)
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    FOREIGN KEY (role_name)
        REFERENCES platform.role (name) ON DELETE RESTRICT
);
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON platform.user_role
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');
GRANT SELECT ON platform.user_role TO wamn_app;

-- ---------------------------------------------------------------------------
-- Permissions grant operations to an authored role. A permission names an
-- operation as `<package>:<interface>/<operation>` without its version.
-- A caller holds the permissions of its roles. A permission grants access
-- only when the serving release provides the operation.
-- `admin` has no rows. A permission prevents deletion of its role.
-- ---------------------------------------------------------------------------
CREATE TABLE platform.permission (
    role_name   text NOT NULL,
    permission  text NOT NULL,
    created_at  timestamptz NOT NULL,
    created_by  uuid NOT NULL
        CONSTRAINT permission_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at  timestamptz NOT NULL,
    updated_by  uuid NOT NULL
        CONSTRAINT permission_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (role_name, permission),
    FOREIGN KEY (role_name)
        REFERENCES platform.role (name) ON DELETE RESTRICT,
    CONSTRAINT permission_admin_check CHECK (role_name <> 'admin'),
    CONSTRAINT permission_reference_check
        CHECK (permission ~ '^[a-z][a-z0-9]*(-[a-z0-9]+)*:[a-z][a-z0-9]*(-[a-z0-9]+)*/[a-z][a-z0-9]*(-[a-z0-9]+)*$'
            OR permission ~ '^wamn-workflow:[A-Za-z0-9_.~-]+/[A-Za-z0-9_.~-]+$')
);
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON platform.permission
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');
GRANT SELECT ON platform.permission TO wamn_app;

-- ---------------------------------------------------------------------------
-- Admission mirror — active when both the project and its env are active.
-- Control writes this row through the project administration login.
-- The host reads it as wamn_app. No row means active.
-- ---------------------------------------------------------------------------
CREATE TABLE platform.env (
    id         boolean NOT NULL DEFAULT true CHECK (id),
    active     boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL
        CONSTRAINT env_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL
        CONSTRAINT env_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (id)
);
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON platform.env
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.stamp_row('created_at', 'created_by', 'updated_at', 'updated_by');
GRANT SELECT ON platform.env TO wamn_app;

-- ---------------------------------------------------------------------------
-- HISTORY TABLES. The database separates environments, so these tables have
-- no project column or row policy. Each log keeps unlimited history.
-- ---------------------------------------------------------------------------
DO $history_tables$ BEGIN
  PERFORM wamn_history.create_history_table('platform', 'user');
  PERFORM wamn_history.create_history_table('platform', relation)
     FROM unnest(ARRAY['role', 'user_role', 'permission', 'env', 'pat']) AS relation;
END $history_tables$;

CREATE TRIGGER wamn_record_history_log
    AFTER INSERT OR UPDATE OR DELETE ON platform."user"
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited');

CREATE TRIGGER wamn_record_history_log
    AFTER INSERT OR UPDATE OR DELETE ON platform.role
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited');

CREATE TRIGGER wamn_record_history_log
    AFTER INSERT OR UPDATE OR DELETE ON platform.user_role
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited');

CREATE TRIGGER wamn_record_history_log
    AFTER INSERT OR UPDATE OR DELETE ON platform.permission
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited');

CREATE TRIGGER wamn_record_history_log
    AFTER INSERT OR UPDATE OR DELETE ON platform.env
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited');

CREATE TRIGGER wamn_record_history_log
    AFTER INSERT OR UPDATE OR DELETE ON platform.pat
    FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited', 'hash');

-- ---------------------------------------------------------------------------
-- The write log stores claims and results for idempotent operations that use
-- claims. In a host transaction, the claim, guest writes, and result commit
-- or roll back together. In a two-step operation, the claim first commits
-- with a null `result`. Completion stores the result, and a refusal deletes
-- the claim. If the host abandons the call, the committed claim can keep its
-- null result. A matching retry of an unfinished claim returns `in-progress`
-- until the claim age exceeds the host call limit plus clock skew.
-- After that, it returns `outcome-unknown`.
--
-- The primary key is the operation and the key. `operation` is the contract
-- operation without its @version, so a retry across a release answers the
-- stored result, and two packages in one database do not collide.
--
-- The table is outside the project base grants and the record history on purpose.
-- The database is the project, so it has no project_id and no row policy. The
-- rows that the work writes carry the actor, so it has no user columns and no
-- stamp or log trigger. wamn_app inserts a claim, reads a claim, writes the
-- result and deletes a refused two-step claim, and changes no other column.
--
-- IF NOT EXISTS, so that this section runs again on a database that has it.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS platform.write_log (
    operation       text NOT NULL CHECK (operation <> ''),
    idempotency_key text NOT NULL CHECK (idempotency_key <> ''),
    request         bytea NOT NULL CHECK (octet_length(request) > 0),
    result          text,
    created_at      timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT write_log_pkey PRIMARY KEY (operation, idempotency_key)
);
CREATE INDEX IF NOT EXISTS write_log_created_at_idx ON platform.write_log (created_at);
GRANT SELECT, INSERT ON platform.write_log TO wamn_app;
GRANT UPDATE (result) ON platform.write_log TO wamn_app;
GRANT DELETE ON platform.write_log TO wamn_app;

-- ---------------------------------------------------------------------------
-- Platform configuration.
-- The platform writes these rows through its routes and the host.
-- wamn_app can read each table and call the three counter functions below. An
-- integration is connector code, named here by its catalog code. A connection
-- is a configured instance of an integration. An external system is the
-- persistent identity that a group of connections reach. Credentials and
-- targets stay in the control plane, so no table here holds them.
--
-- The project environment database isolates these tables. The history log
-- records file and sequence changes. Number counters have no history table
-- or log trigger. The write log records the create that advances a counter.
--
-- Org and project ids are the text slugs of the system database, so target_id
-- and project_id are text. A role target names a role by name, and an
-- application target names an application by name.
--
-- ---------------------------------------------------------------------------
-- File objects belong to one application and use the active storage generation.
CREATE TABLE platform.file (
    id                    uuid NOT NULL DEFAULT uuidv7(),
    app                   text NOT NULL CHECK (app <> ''),
    connection_id         uuid NOT NULL REFERENCES platform.connection (id),
    name                  text NOT NULL CHECK (name <> ''),
    media_type            text NOT NULL CHECK (media_type <> ''),
    size                  bigint NOT NULL CHECK (size >= 0),
    sha256                text NOT NULL CHECK (sha256 ~ '^sha256:[0-9a-f]{64}$'),
    blob_key              text NOT NULL UNIQUE,
    exposure              text NOT NULL DEFAULT 'app'
                              CHECK (exposure IN ('private', 'app', 'public')),
    url                   text,
    created_at            timestamptz NOT NULL,
    created_by            uuid NOT NULL
        CONSTRAINT file_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at            timestamptz NOT NULL,
    updated_by            uuid NOT NULL
        CONSTRAINT file_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (id),
    CHECK (blob_key = '_wamn_files/live/' || id::text
        OR blob_key ~ ('^[a-z0-9-]+/_wamn_files/live/' || id::text || '$')),
    CHECK ((exposure = 'public') = (url IS NOT NULL)),
    CHECK (url IS NULL OR url <> '')
);

CREATE FUNCTION platform.require_file_store() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF NOT EXISTS (
        SELECT FROM platform.connection
        WHERE id = NEW.connection_id AND active AND integration_type IN ('gcs', 's3')
    ) THEN
        RAISE EXCEPTION 'file_connection_requires_host_store' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION platform.require_file_store() FROM PUBLIC;
CREATE TRIGGER file_store BEFORE INSERT OR UPDATE OF connection_id ON platform.file
    FOR EACH ROW EXECUTE FUNCTION platform.require_file_store();

-- One document number sequence of one application, and its pattern.
CREATE TABLE platform.number_sequence (
    id          uuid NOT NULL DEFAULT uuidv7(),
    app         text NOT NULL CHECK (app <> ''),
    name        text NOT NULL CHECK (name <> ''),
    pattern     text NOT NULL CHECK (pattern <> ''),
    created_at  timestamptz NOT NULL,
    created_by  uuid NOT NULL
        CONSTRAINT number_sequence_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at  timestamptz NOT NULL,
    updated_by  uuid NOT NULL
        CONSTRAINT number_sequence_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (id),
    UNIQUE (app, name)
);

-- One counter of a sequence for one key value. `value` is the next value to
-- render. The '' key value is the allocator row of a per= counter.
CREATE TABLE platform.number_counter (
    sequence_id uuid NOT NULL,
    counter     text NOT NULL CHECK (counter <> ''),
    key_value   text NOT NULL,
    value       bigint NOT NULL CHECK (value >= 1),
    created_at  timestamptz NOT NULL,
    created_by  uuid NOT NULL
        CONSTRAINT number_counter_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at  timestamptz NOT NULL,
    updated_by  uuid NOT NULL
        CONSTRAINT number_counter_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    PRIMARY KEY (sequence_id, counter, key_value),
    FOREIGN KEY (sequence_id)
        REFERENCES platform.number_sequence (id) ON DELETE RESTRICT
);

GRANT SELECT ON platform.external_system, platform.connection TO wamn_app;

-- The stamp trigger of each table, and the SELECT of wamn_app.
DO $platform_configuration$
DECLARE relation text;
BEGIN
  FOREACH relation IN ARRAY ARRAY['file', 'number_sequence', 'number_counter'] LOOP
    EXECUTE format('CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON platform.%I '
                   'FOR EACH ROW EXECUTE FUNCTION '
                   'wamn_history.stamp_row(''created_at'', ''created_by'', ''updated_at'', ''updated_by'')',
                   relation);
    EXECUTE format('GRANT SELECT ON platform.%I TO wamn_app', relation);
  END LOOP;
END $platform_configuration$;

-- The history table of each table except number_counter, with no project_id.
DO $platform_configuration_history$
DECLARE relation text;
BEGIN
  FOREACH relation IN ARRAY ARRAY['file', 'number_sequence'] LOOP
    PERFORM wamn_history.create_history_table('platform', relation);
    EXECUTE format('CREATE TRIGGER wamn_record_history_log AFTER INSERT OR UPDATE OR DELETE '
                   'ON platform.%I FOR EACH ROW EXECUTE FUNCTION '
                   'wamn_history.log_row_change(''unlimited'')',
                   relation);
  END LOOP;
END $platform_configuration_history$;

-- ---------------------------------------------------------------------------
-- Three platform functions write `number_counter`.
-- Each runs as its owner, the applier, so that wamn_app needs no write on
-- number_counter. None knows a pattern or parses one; the guest renderer
-- owns pattern parsing.
--
-- bump_counter advances one counter and returns the value to render: it
-- locks the counter row, inserts it at 1 when it is absent, returns its value
-- and increments it.
--
-- assign_counter gives a per= counter one value for each distinct key: under
-- a transaction advisory lock on the (sequence, counter, key), it returns the
-- value already assigned to the key, or allocates the next value from the
-- counter's '' allocator row and inserts the key row with it. Concurrent
-- first callers of one key wait on the lock, so the allocator advances once
-- for each key, and a rollback gives the value back. The '' key value is the
-- allocator itself, so it is refused with invalid_parameter_value.
--
-- set_counter is the write of the set_counter host route: under the counter
-- row's lock, it inserts the row of (counter, key) with the value, or sets
-- the value of the row that exists. The value is the next value to render. A
-- value below 1 is refused with invalid_parameter_value. The route refuses a
-- per= counter. Neither reads an application table: a set that gives a
-- number a record already carries is caught by that model's UQ.
--
-- The guest renderer resolves the sequence id from wamn_authority.current_app()
-- and the sequence name. It calls bump_counter and assign_counter through SQL
-- in the host operation transaction. These functions refuse an unknown id
-- with undefined_object.
-- set_counter and set_pattern check the bound application first. Then they
-- compare the operation name before @. A mismatch returns insufficient_privilege.
--
-- ---------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION platform.bump_counter(target_sequence uuid, target_counter text,
                                                 target_key text)
RETURNS bigint
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    allocated bigint;
BEGIN
    IF NOT EXISTS (SELECT FROM platform.number_sequence AS s WHERE s.id = target_sequence) THEN
        RAISE EXCEPTION 'number sequence % does not exist', target_sequence
            USING ERRCODE = 'undefined_object';
    END IF;
    INSERT INTO platform.number_counter AS c (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, target_key, 2)
    ON CONFLICT (sequence_id, counter, key_value)
    DO UPDATE SET value = c.value + 1
    RETURNING c.value - 1 INTO allocated;
    RETURN allocated;
END;
$$;
REVOKE ALL ON FUNCTION platform.bump_counter(uuid, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION platform.bump_counter(uuid, text, text) TO wamn_app;

CREATE OR REPLACE FUNCTION platform.assign_counter(target_sequence uuid, target_counter text,
                                                   target_key text)
RETURNS bigint
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    assigned bigint;
BEGIN
    IF NOT EXISTS (SELECT FROM platform.number_sequence AS s WHERE s.id = target_sequence) THEN
        RAISE EXCEPTION 'number sequence % does not exist', target_sequence
            USING ERRCODE = 'undefined_object';
    END IF;
    IF target_key = '' THEN
        RAISE EXCEPTION 'the '''' key value is the allocator row of counter %', target_counter
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(
        format('number_counter %s %s %s', target_sequence, target_counter, target_key), 0));
    SELECT c.value INTO assigned
      FROM platform.number_counter AS c
     WHERE c.sequence_id = target_sequence
       AND c.counter = target_counter
       AND c.key_value = target_key;
    IF assigned IS NOT NULL THEN
        RETURN assigned;
    END IF;
    INSERT INTO platform.number_counter AS c (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, '', 2)
    ON CONFLICT (sequence_id, counter, key_value)
    DO UPDATE SET value = c.value + 1
    RETURNING c.value - 1 INTO assigned;
    INSERT INTO platform.number_counter (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, target_key, assigned);
    RETURN assigned;
END;
$$;
REVOKE ALL ON FUNCTION platform.assign_counter(uuid, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION platform.assign_counter(uuid, text, text) TO wamn_app;

CREATE OR REPLACE FUNCTION platform.set_counter(target_sequence uuid, target_counter text,
                                                target_key text, target_value bigint)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    caller platform.tx_identity := wamn_authority.current_identity();
    sequence_app text;
BEGIN
    SELECT s.app INTO sequence_app
      FROM platform.number_sequence AS s
      WHERE s.id = target_sequence
      FOR SHARE;
    IF sequence_app IS NULL OR caller.app IS DISTINCT FROM sequence_app THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF split_part(caller.operation, '@', 1) IS DISTINCT FROM 'wamn-control:number-counter/set' THEN
        RAISE EXCEPTION 'operation cannot set a number counter'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF target_value IS NULL OR target_value < 1 THEN
        RAISE EXCEPTION 'counter % takes a value of 1 or more, not %', target_counter, target_value
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    INSERT INTO platform.number_counter AS c (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, target_key, target_value)
    ON CONFLICT (sequence_id, counter, key_value)
    DO UPDATE SET value = EXCLUDED.value;
END;
$$;
REVOKE ALL ON FUNCTION platform.set_counter(uuid, text, text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION platform.set_counter(uuid, text, text, bigint) TO wamn_app;

CREATE OR REPLACE FUNCTION platform.set_pattern(target_sequence uuid, target_pattern text)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    caller platform.tx_identity := wamn_authority.current_identity();
    sequence_app text;
BEGIN
    SELECT s.app INTO sequence_app
      FROM platform.number_sequence AS s
      WHERE s.id = target_sequence
      FOR UPDATE;
    IF sequence_app IS NULL OR caller.app IS DISTINCT FROM sequence_app THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF split_part(caller.operation, '@', 1) IS DISTINCT FROM 'wamn-control:number-sequence/set' THEN
        RAISE EXCEPTION 'operation cannot set a number sequence pattern'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE platform.number_sequence AS s SET pattern = target_pattern WHERE s.id = target_sequence;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END;
$$;
REVOKE ALL ON FUNCTION platform.set_pattern(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION platform.set_pattern(uuid, text) TO wamn_app;

-- The host stores one row per workflow execution in `run`. It uses the row
-- for run history and at-least-once execution.
--
-- Project provisioning installs the shared roles before applying this schema.
-- The platform schema also creates the project users.
--
-- The database isolates the project. FORCE RLS requires a protected caller identity.
--
-- Admission writes the run and its queue entry in the same transaction.

CREATE SCHEMA IF NOT EXISTS wamn_run AUTHORIZATION CURRENT_USER;

REVOKE ALL PRIVILEGES ON SCHEMA wamn_run
    FROM PUBLIC;
GRANT USAGE ON SCHEMA wamn_run TO wamn_app;

-- Causation is fixed by the admission transaction. Normal run-state updates
-- may advance status/checkpoints, but cannot rewrite event ancestry.
CREATE FUNCTION wamn_run.guard_event_lineage_immutable()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.event_source_run_id IS DISTINCT FROM OLD.event_source_run_id
       OR NEW.event_root_run_id IS DISTINCT FROM OLD.event_root_run_id
       OR NEW.event_depth IS DISTINCT FROM OLD.event_depth THEN
        RAISE EXCEPTION 'event causation lineage is immutable';
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION wamn_run.guard_event_lineage_immutable() FROM PUBLIC;

-- The workflow version and execution identity are fixed at admission.
CREATE FUNCTION wamn_run.guard_run_admission_pins_immutable()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.package_id IS DISTINCT FROM OLD.package_id
       OR NEW.env IS DISTINCT FROM OLD.env
       OR NEW.graph_id IS DISTINCT FROM OLD.graph_id
       OR NEW.graph_version IS DISTINCT FROM OLD.graph_version
       OR NEW.graph_hash IS DISTINCT FROM OLD.graph_hash
       OR NEW.trigger_source IS DISTINCT FROM OLD.trigger_source
       OR NEW.execution_principal_id IS DISTINCT FROM OLD.execution_principal_id
       OR NEW.execution_role IS DISTINCT FROM OLD.execution_role
       OR NEW.invoked_by IS DISTINCT FROM OLD.invoked_by
       OR NEW.invoked_by_user_id IS DISTINCT FROM OLD.invoked_by_user_id THEN
        RAISE EXCEPTION USING
            ERRCODE = '55000',
            MESSAGE = 'run-admission-pin-immutable';
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION wamn_run.guard_run_admission_pins_immutable() FROM PUBLIC;

-- ---------------------------------------------------------------------------
-- run: one row per workflow execution. `input_json` is the admitted trigger
-- payload; `result_json` is the last node's output on
-- completion. `state_json` stores the checkpoint at the Response.
-- The workflow identity and `idempotency_key` deduplicate redelivery. `fail_type` mirrors
-- the engine `FailType` so history can
-- flag an upstream bug (`invalid-input`) apart from a terminal error or an
-- exhausted retry budget. Status values match `wamn_plugin::RunStatus::as_sql`.
-- ---------------------------------------------------------------------------
CREATE TABLE wamn_run.run (
    run_id          text NOT NULL DEFAULT uuidv7()::text,
    package_id      text NOT NULL,
    env             text NOT NULL,
    -- Admission uses the source run to check the event root and depth.
    event_source_run_id text,
    event_root_run_id text,
    event_depth      int CHECK (event_depth BETWEEN 0 AND 16),
    status          text NOT NULL DEFAULT 'running'
        CHECK (status IN ('running', 'completed', 'failed',
                          'infrastructure-failure')),
    trigger_source  text,
    -- The principal and active role used when dispatching nodes.
    execution_principal_id uuid REFERENCES platform."user" (id) ON DELETE RESTRICT,
    execution_role  text,
    invoked_by      text,
    invoked_by_user_id uuid REFERENCES platform."user" (id) ON DELETE RESTRICT,
    -- The admission transaction freezes the execution identity.
    graph_id       text,
    graph_version  int,
    graph_hash     text,
    input_json      jsonb,
    result_json     jsonb,
    state_json      jsonb,
    idempotency_key text,
    terminal_reason text,
    fail_type       text CHECK (fail_type IN ('terminal', 'retry-exhausted', 'invalid-input',
                                              'runaway-budget',
                                              'unresolvable-name', 'foreign-revision')),
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    CHECK (package_id <> ''
           AND env <> ''),
    CHECK (
      (event_source_run_id IS NULL AND event_root_run_id IS NULL AND event_depth IS NULL)
      OR
      (trigger_source = 'data_change'
       AND event_source_run_id IS NOT NULL AND event_source_run_id <> ''
       AND event_root_run_id IS NOT NULL AND event_root_run_id <> ''
       AND event_depth IS NOT NULL)
    ),
    CHECK (
      event_depth IS DISTINCT FROM 0
      OR (event_source_run_id = run_id AND event_root_run_id = run_id)
    ),
    -- The executor stamps `updated_at` from its own host clock, while
    -- `created_at` keeps the server default above. A worker whose clock runs
    -- behind the database would otherwise store a terminal state that looks
    -- older than the admission that created the run. Refuse that write.
    -- At insert both columns take the same `now()`, so equal is admitted.
    CONSTRAINT run_updated_after_created
        CHECK (updated_at >= created_at),
    CONSTRAINT run_graph_identity_check CHECK (
      (graph_id IS NULL AND graph_version IS NULL)
      OR (graph_id IS NOT NULL AND graph_version IS NOT NULL
          AND graph_id <> '' AND graph_version > 0)
    ),
    -- Only workflow executions enter the durable queue.
    CONSTRAINT run_execution_grain_check CHECK (
      trigger_source IS NOT NULL AND trigger_source IN ('request', 'schedule', 'data_change', 'manual')
      AND graph_id IS NOT NULL AND graph_id <> ''
      AND graph_version IS NOT NULL AND graph_version > 0
      AND graph_hash IS NOT NULL AND graph_hash ~ '^sha256:[0-9a-f]{64}$'
      AND execution_principal_id IS NOT NULL
      AND execution_role IS NOT NULL AND execution_role <> ''
      AND invoked_by IS NOT NULL AND invoked_by <> ''
      AND ((trigger_source IN ('request', 'manual') AND invoked_by = trigger_source AND invoked_by_user_id IS NOT NULL)
        OR (trigger_source = 'schedule' AND invoked_by = 'schedule' AND invoked_by_user_id IS NULL)
        OR trigger_source = 'data_change')
    ),
    PRIMARY KEY (run_id)
);
-- At-least-once: a redelivered trigger with the same key collapses to one run.
CREATE UNIQUE INDEX run_idempotency ON wamn_run.run
    (env, package_id, graph_id, graph_version, trigger_source, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
-- History listing and trusted CDC event-causation traversal.
CREATE INDEX run_event_root ON wamn_run.run (event_root_run_id)
    WHERE event_root_run_id IS NOT NULL;
ALTER TABLE wamn_run.run ENABLE ROW LEVEL SECURITY;
ALTER TABLE wamn_run.run FORCE ROW LEVEL SECURITY;
CREATE POLICY run_identity ON wamn_run.run
    TO wamn_app
    USING ((SELECT wamn_authority.current_role()) IS NOT NULL)
    WITH CHECK ((SELECT wamn_authority.current_role()) IS NOT NULL);
CREATE POLICY run_platform ON wamn_run.run
    AS PERMISSIVE FOR ALL TO wamn_platform
    USING ((SELECT wamn_authority.current_role()) IS NOT NULL)
    WITH CHECK ((SELECT wamn_authority.current_role()) IS NOT NULL);

CREATE TRIGGER run_event_lineage_immutable
BEFORE UPDATE OF event_source_run_id, event_root_run_id, event_depth
ON wamn_run.run
FOR EACH ROW EXECUTE FUNCTION wamn_run.guard_event_lineage_immutable();
-- List each admission column so that the trigger checks changes to it.
CREATE TRIGGER run_admission_pins_immutable
BEFORE UPDATE OF package_id, env,
                 graph_id, graph_version,
                 graph_hash, trigger_source,
                 execution_principal_id, execution_role, invoked_by, invoked_by_user_id
ON wamn_run.run
FOR EACH ROW EXECUTE FUNCTION wamn_run.guard_run_admission_pins_immutable();
-- Application SQL reads run history.
REVOKE ALL PRIVILEGES ON TABLE wamn_run.run
    FROM PUBLIC, wamn_app;
GRANT SELECT ON wamn_run.run TO wamn_app;

-- The host writes the run state and its queue entry in one transaction.
-- The host selects expired leases with FOR UPDATE SKIP LOCKED.
-- Run persistence lives in crates/plugin/src/run_store.
-- The host grants the first lease during admission.
--
-- The platform schema seeds the project principals. The run schema creates the run table.
--
-- Only host roles can read or write the queue. A project database holds one
-- project. FORCE RLS requires the protected caller row, and table grants
-- select the host roles that can use it.
--
-- The host selects queue entries in `(available_at, run_id)` order.
-- Runs have no event ordering guarantee.
-- The CDC reader publishes row events through JetStream to workflow admission.

-- ---------------------------------------------------------------------------
-- The queue holds one entry per run that waits for dispatch or is active.
-- `available_at` records the enqueue time for ordering.
-- When a lease expires, another replica can recover it.
-- `attempts` counts attempts to recover an expired lease.
-- The host ends the run with `infrastructure-failure` when the lease is past
-- its grace period and `attempts` is at least `max_attempts`.
-- A queue entry prevents deletion of its run.
-- The host removes the entry when it finishes the run.
-- ---------------------------------------------------------------------------
CREATE TABLE wamn_run.run_queue (
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL
        CONSTRAINT run_queue_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL
        CONSTRAINT run_queue_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    run_id           text NOT NULL,
    available_at     timestamptz NOT NULL DEFAULT now(),
    lease_owner      text,
    lease_expires_at timestamptz,
    -- Each new lease increments the generation.
    -- Executor updates match the lease owner and generation.
    lease_generation bigint NOT NULL DEFAULT 0 CHECK (lease_generation >= 0),
    attempts         int  NOT NULL DEFAULT 0,
    max_attempts     int  NOT NULL DEFAULT 20,
    PRIMARY KEY (run_id),
    FOREIGN KEY (run_id) REFERENCES wamn_run.run (run_id) ON DELETE RESTRICT
);
CREATE TRIGGER wamn_record_history_stamp
    BEFORE INSERT OR UPDATE ON wamn_run.run_queue
    FOR EACH ROW EXECUTE FUNCTION wamn_history.stamp_row(
        'created_at', 'created_by', 'updated_at', 'updated_by');
-- The index orders the lease scan by `available_at` and `run_id`.
-- The scan filters on `lease_expires_at`.
CREATE INDEX run_queue_leasable ON wamn_run.run_queue
    (available_at, run_id, lease_expires_at);
ALTER TABLE wamn_run.run_queue ENABLE ROW LEVEL SECURITY;
ALTER TABLE wamn_run.run_queue FORCE ROW LEVEL SECURITY;
CREATE POLICY run_queue_identity ON wamn_run.run_queue
    TO wamn_platform
    USING ((SELECT wamn_authority.current_role()) IS NOT NULL)
    WITH CHECK ((SELECT wamn_authority.current_role()) IS NOT NULL);
REVOKE ALL PRIVILEGES ON TABLE wamn_run.run_queue
    FROM PUBLIC, wamn_app;
