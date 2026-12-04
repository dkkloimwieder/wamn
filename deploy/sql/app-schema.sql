-- A project environment database holds application access and configuration
-- tables such as `user`, `role`, `user_role`, `permission`, and `env`.
--
-- `catalog.package` in deploy/sql/catalog-schema.sql records the applied SQL
-- package. Kubernetes WorkloadDeployment resources hold live deployment state.
-- Their `wamn.package-digest` annotation carries the selected release digest.
--
-- Project provisioning applies this schema after deploy/sql/catalog-schema.sql.
-- The restricted wamn_app role must already exist.
--
-- RECORD HISTORY: each stamped table carries created_at, created_by, updated_at, and
-- updated_by as NOT NULL columns, and a wamn_record_history_stamp trigger that calls
-- wamn_history.stamp_row(). An applier installs the record history schema
-- first. The catalog bootstrap includes it, so an applier that applies the catalog
-- schema first already has it.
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

-- The project applier creates the catalog tables before this file.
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
