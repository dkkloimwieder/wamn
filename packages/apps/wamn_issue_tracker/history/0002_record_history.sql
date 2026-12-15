-- wamn-authored-migration-versions: [1]
SELECT wamn_history.create_history_table('tracker', 'document');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."document";
CREATE OR REPLACE FUNCTION wamn_history.tracker__document_stamp()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $stamp$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF TG_OP = 'INSERT' THEN
        NEW."created_at" := transaction_timestamp();
        NEW."created_by" := actor;
        NEW."updated_at" := transaction_timestamp();
        NEW."updated_by" := actor;
    ELSIF (NEW."archived"::text IS DISTINCT FROM OLD."archived"::text
            OR NEW."body"::text IS DISTINCT FROM OLD."body"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."title"::text IS DISTINCT FROM OLD."title"::text) THEN
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
        NEW."updated_at" := transaction_timestamp();
        NEW."updated_by" := actor;
    ELSE
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
        NEW."updated_at" := OLD."updated_at";
        NEW."updated_by" := OLD."updated_by";
    END IF;
    RETURN NEW;
END
$stamp$;;
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON tracker.document FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__document_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."document";
CREATE OR REPLACE FUNCTION wamn_history.tracker__document_log()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $log$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
    operation text := (SELECT (wamn_authority.current_identity()).operation);
    changed_before jsonb := '{}';
    changed_after jsonb := '{}';
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF operation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'operation-required';
    END IF;
    IF TG_OP = 'UPDATE' THEN
        -- A true no-op writes no entry.
        IF NOT (NEW."archived"::text IS DISTINCT FROM OLD."archived"::text
            OR NEW."body"::text IS DISTINCT FROM OLD."body"::text
            OR NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."title"::text IS DISTINCT FROM OLD."title"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."archived"::text IS DISTINCT FROM OLD."archived"::text THEN
                changed_before := changed_before || jsonb_build_object('archived', OLD."archived");
                changed_after := changed_after || jsonb_build_object('archived', NEW."archived");
            END IF;
            IF NEW."body"::text IS DISTINCT FROM OLD."body"::text THEN
                changed_before := changed_before || jsonb_build_object('body', OLD."body");
                changed_after := changed_after || jsonb_build_object('body', NEW."body");
            END IF;
            IF NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text THEN
                changed_before := changed_before || jsonb_build_object('created_at', wamn_history.timestamptz_image(OLD."created_at"));
                changed_after := changed_after || jsonb_build_object('created_at', wamn_history.timestamptz_image(NEW."created_at"));
            END IF;
            IF NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text THEN
                changed_before := changed_before || jsonb_build_object('created_by', OLD."created_by");
                changed_after := changed_after || jsonb_build_object('created_by', NEW."created_by");
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."title"::text IS DISTINCT FROM OLD."title"::text THEN
                changed_before := changed_before || jsonb_build_object('title', OLD."title");
                changed_after := changed_after || jsonb_build_object('title', NEW."title");
            END IF;
            IF NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_at', wamn_history.timestamptz_image(OLD."updated_at"));
                changed_after := changed_after || jsonb_build_object('updated_at', wamn_history.timestamptz_image(NEW."updated_at"));
            END IF;
            IF NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_by', OLD."updated_by");
                changed_after := changed_after || jsonb_build_object('updated_by', NEW."updated_by");
            END IF;
            INSERT INTO "tracker"."document_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "tracker"."document_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "tracker"."document_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.tracker__document_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON tracker.document FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__document_log('unlimited');
SELECT wamn_history.create_history_table('tracker', 'issue');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_stamp()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $stamp$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF TG_OP = 'INSERT' THEN
        NEW."created_at" := transaction_timestamp();
        NEW."created_by" := actor;
        NEW."updated_at" := transaction_timestamp();
        NEW."updated_by" := actor;
    ELSIF (NEW."acceptance_criteria"::text IS DISTINCT FROM OLD."acceptance_criteria"::text
            OR NEW."actual_end_at"::text IS DISTINCT FROM OLD."actual_end_at"::text
            OR NEW."actual_start_at"::text IS DISTINCT FROM OLD."actual_start_at"::text
            OR NEW."app"::text IS DISTINCT FROM OLD."app"::text
            OR NEW."assignee_id"::text IS DISTINCT FROM OLD."assignee_id"::text
            OR NEW."description"::text IS DISTINCT FROM OLD."description"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."parent_id"::text IS DISTINCT FROM OLD."parent_id"::text
            OR NEW."priority_id"::text IS DISTINCT FROM OLD."priority_id"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."scheduled_end_at"::text IS DISTINCT FROM OLD."scheduled_end_at"::text
            OR NEW."scheduled_start_at"::text IS DISTINCT FROM OLD."scheduled_start_at"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."title"::text IS DISTINCT FROM OLD."title"::text
            OR NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text) THEN
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
        NEW."updated_at" := transaction_timestamp();
        NEW."updated_by" := actor;
    ELSE
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
        NEW."updated_at" := OLD."updated_at";
        NEW."updated_by" := OLD."updated_by";
    END IF;
    RETURN NEW;
END
$stamp$;;
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON tracker.issue FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_log()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $log$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
    operation text := (SELECT (wamn_authority.current_identity()).operation);
    changed_before jsonb := '{}';
    changed_after jsonb := '{}';
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF operation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'operation-required';
    END IF;
    IF TG_OP = 'UPDATE' THEN
        -- A true no-op writes no entry.
        IF NOT (NEW."acceptance_criteria"::text IS DISTINCT FROM OLD."acceptance_criteria"::text
            OR NEW."actual_end_at"::text IS DISTINCT FROM OLD."actual_end_at"::text
            OR NEW."actual_start_at"::text IS DISTINCT FROM OLD."actual_start_at"::text
            OR NEW."app"::text IS DISTINCT FROM OLD."app"::text
            OR NEW."assignee_id"::text IS DISTINCT FROM OLD."assignee_id"::text
            OR NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."description"::text IS DISTINCT FROM OLD."description"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."parent_id"::text IS DISTINCT FROM OLD."parent_id"::text
            OR NEW."priority_id"::text IS DISTINCT FROM OLD."priority_id"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."scheduled_end_at"::text IS DISTINCT FROM OLD."scheduled_end_at"::text
            OR NEW."scheduled_start_at"::text IS DISTINCT FROM OLD."scheduled_start_at"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."title"::text IS DISTINCT FROM OLD."title"::text
            OR NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."acceptance_criteria"::text IS DISTINCT FROM OLD."acceptance_criteria"::text THEN
                changed_before := changed_before || jsonb_build_object('acceptance_criteria', OLD."acceptance_criteria");
                changed_after := changed_after || jsonb_build_object('acceptance_criteria', NEW."acceptance_criteria");
            END IF;
            IF NEW."actual_end_at"::text IS DISTINCT FROM OLD."actual_end_at"::text THEN
                changed_before := changed_before || jsonb_build_object('actual_end_at', wamn_history.timestamptz_image(OLD."actual_end_at"));
                changed_after := changed_after || jsonb_build_object('actual_end_at', wamn_history.timestamptz_image(NEW."actual_end_at"));
            END IF;
            IF NEW."actual_start_at"::text IS DISTINCT FROM OLD."actual_start_at"::text THEN
                changed_before := changed_before || jsonb_build_object('actual_start_at', wamn_history.timestamptz_image(OLD."actual_start_at"));
                changed_after := changed_after || jsonb_build_object('actual_start_at', wamn_history.timestamptz_image(NEW."actual_start_at"));
            END IF;
            IF NEW."app"::text IS DISTINCT FROM OLD."app"::text THEN
                changed_before := changed_before || jsonb_build_object('app', OLD."app");
                changed_after := changed_after || jsonb_build_object('app', NEW."app");
            END IF;
            IF NEW."assignee_id"::text IS DISTINCT FROM OLD."assignee_id"::text THEN
                changed_before := changed_before || jsonb_build_object('assignee_id', OLD."assignee_id");
                changed_after := changed_after || jsonb_build_object('assignee_id', NEW."assignee_id");
            END IF;
            IF NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text THEN
                changed_before := changed_before || jsonb_build_object('created_at', wamn_history.timestamptz_image(OLD."created_at"));
                changed_after := changed_after || jsonb_build_object('created_at', wamn_history.timestamptz_image(NEW."created_at"));
            END IF;
            IF NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text THEN
                changed_before := changed_before || jsonb_build_object('created_by', OLD."created_by");
                changed_after := changed_after || jsonb_build_object('created_by', NEW."created_by");
            END IF;
            IF NEW."description"::text IS DISTINCT FROM OLD."description"::text THEN
                changed_before := changed_before || jsonb_build_object('description', OLD."description");
                changed_after := changed_after || jsonb_build_object('description', NEW."description");
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."number"::text IS DISTINCT FROM OLD."number"::text THEN
                changed_before := changed_before || jsonb_build_object('number', OLD."number");
                changed_after := changed_after || jsonb_build_object('number', NEW."number");
            END IF;
            IF NEW."parent_id"::text IS DISTINCT FROM OLD."parent_id"::text THEN
                changed_before := changed_before || jsonb_build_object('parent_id', OLD."parent_id");
                changed_after := changed_after || jsonb_build_object('parent_id', NEW."parent_id");
            END IF;
            IF NEW."priority_id"::text IS DISTINCT FROM OLD."priority_id"::text THEN
                changed_before := changed_before || jsonb_build_object('priority_id', OLD."priority_id");
                changed_after := changed_after || jsonb_build_object('priority_id', NEW."priority_id");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."scheduled_end_at"::text IS DISTINCT FROM OLD."scheduled_end_at"::text THEN
                changed_before := changed_before || jsonb_build_object('scheduled_end_at', wamn_history.timestamptz_image(OLD."scheduled_end_at"));
                changed_after := changed_after || jsonb_build_object('scheduled_end_at', wamn_history.timestamptz_image(NEW."scheduled_end_at"));
            END IF;
            IF NEW."scheduled_start_at"::text IS DISTINCT FROM OLD."scheduled_start_at"::text THEN
                changed_before := changed_before || jsonb_build_object('scheduled_start_at', wamn_history.timestamptz_image(OLD."scheduled_start_at"));
                changed_after := changed_after || jsonb_build_object('scheduled_start_at', wamn_history.timestamptz_image(NEW."scheduled_start_at"));
            END IF;
            IF NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text THEN
                changed_before := changed_before || jsonb_build_object('status_id', OLD."status_id");
                changed_after := changed_after || jsonb_build_object('status_id', NEW."status_id");
            END IF;
            IF NEW."title"::text IS DISTINCT FROM OLD."title"::text THEN
                changed_before := changed_before || jsonb_build_object('title', OLD."title");
                changed_after := changed_after || jsonb_build_object('title', NEW."title");
            END IF;
            IF NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text THEN
                changed_before := changed_before || jsonb_build_object('type_id', OLD."type_id");
                changed_after := changed_after || jsonb_build_object('type_id', NEW."type_id");
            END IF;
            IF NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_at', wamn_history.timestamptz_image(OLD."updated_at"));
                changed_after := changed_after || jsonb_build_object('updated_at', wamn_history.timestamptz_image(NEW."updated_at"));
            END IF;
            IF NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_by', OLD."updated_by");
                changed_after := changed_after || jsonb_build_object('updated_by', NEW."updated_by");
            END IF;
            INSERT INTO "tracker"."issue_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "tracker"."issue_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "tracker"."issue_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.tracker__issue_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON tracker.issue FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_log('unlimited');
SELECT wamn_history.create_history_table('tracker', 'issue_comment');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_comment";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_comment_stamp()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $stamp$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF TG_OP = 'INSERT' THEN
        NEW."created_at" := transaction_timestamp();
        NEW."created_by" := actor;
        NEW."updated_at" := transaction_timestamp();
        NEW."updated_by" := actor;
    ELSIF (NEW."body"::text IS DISTINCT FROM OLD."body"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text) THEN
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
        NEW."updated_at" := transaction_timestamp();
        NEW."updated_by" := actor;
    ELSE
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
        NEW."updated_at" := OLD."updated_at";
        NEW."updated_by" := OLD."updated_by";
    END IF;
    RETURN NEW;
END
$stamp$;;
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON tracker.issue_comment FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_comment_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_comment";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_comment_log()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $log$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
    operation text := (SELECT (wamn_authority.current_identity()).operation);
    changed_before jsonb := '{}';
    changed_after jsonb := '{}';
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF operation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'operation-required';
    END IF;
    IF TG_OP = 'UPDATE' THEN
        -- A true no-op writes no entry.
        IF NOT (NEW."body"::text IS DISTINCT FROM OLD."body"::text
            OR NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."body"::text IS DISTINCT FROM OLD."body"::text THEN
                changed_before := changed_before || jsonb_build_object('body', OLD."body");
                changed_after := changed_after || jsonb_build_object('body', NEW."body");
            END IF;
            IF NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text THEN
                changed_before := changed_before || jsonb_build_object('created_at', wamn_history.timestamptz_image(OLD."created_at"));
                changed_after := changed_after || jsonb_build_object('created_at', wamn_history.timestamptz_image(NEW."created_at"));
            END IF;
            IF NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text THEN
                changed_before := changed_before || jsonb_build_object('created_by', OLD."created_by");
                changed_after := changed_after || jsonb_build_object('created_by', NEW."created_by");
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text THEN
                changed_before := changed_before || jsonb_build_object('issue_id', OLD."issue_id");
                changed_after := changed_after || jsonb_build_object('issue_id', NEW."issue_id");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_at', wamn_history.timestamptz_image(OLD."updated_at"));
                changed_after := changed_after || jsonb_build_object('updated_at', wamn_history.timestamptz_image(NEW."updated_at"));
            END IF;
            IF NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_by', OLD."updated_by");
                changed_after := changed_after || jsonb_build_object('updated_by', NEW."updated_by");
            END IF;
            INSERT INTO "tracker"."issue_comment_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "tracker"."issue_comment_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "tracker"."issue_comment_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.tracker__issue_comment_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON tracker.issue_comment FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_comment_log('unlimited');
SELECT wamn_history.create_history_table('tracker', 'issue_dependency');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_dependency";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_dependency_stamp()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $stamp$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF TG_OP = 'INSERT' THEN
        NEW."created_at" := transaction_timestamp();
        NEW."created_by" := actor;
    ELSIF (NEW."blocked_id"::text IS DISTINCT FROM OLD."blocked_id"::text
            OR NEW."blocker_id"::text IS DISTINCT FROM OLD."blocker_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text) THEN
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
    ELSE
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
    END IF;
    RETURN NEW;
END
$stamp$;;
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON tracker.issue_dependency FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_dependency_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_dependency";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_dependency_log()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $log$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
    operation text := (SELECT (wamn_authority.current_identity()).operation);
    changed_before jsonb := '{}';
    changed_after jsonb := '{}';
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF operation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'operation-required';
    END IF;
    IF TG_OP = 'UPDATE' THEN
        -- A true no-op writes no entry.
        IF NOT (NEW."blocked_id"::text IS DISTINCT FROM OLD."blocked_id"::text
            OR NEW."blocker_id"::text IS DISTINCT FROM OLD."blocker_id"::text
            OR NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."blocked_id"::text IS DISTINCT FROM OLD."blocked_id"::text THEN
                changed_before := changed_before || jsonb_build_object('blocked_id', OLD."blocked_id");
                changed_after := changed_after || jsonb_build_object('blocked_id', NEW."blocked_id");
            END IF;
            IF NEW."blocker_id"::text IS DISTINCT FROM OLD."blocker_id"::text THEN
                changed_before := changed_before || jsonb_build_object('blocker_id', OLD."blocker_id");
                changed_after := changed_after || jsonb_build_object('blocker_id', NEW."blocker_id");
            END IF;
            IF NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text THEN
                changed_before := changed_before || jsonb_build_object('created_at', wamn_history.timestamptz_image(OLD."created_at"));
                changed_after := changed_after || jsonb_build_object('created_at', wamn_history.timestamptz_image(NEW."created_at"));
            END IF;
            IF NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text THEN
                changed_before := changed_before || jsonb_build_object('created_by', OLD."created_by");
                changed_after := changed_after || jsonb_build_object('created_by', NEW."created_by");
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            INSERT INTO "tracker"."issue_dependency_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "tracker"."issue_dependency_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "tracker"."issue_dependency_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.tracker__issue_dependency_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON tracker.issue_dependency FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_dependency_log('unlimited');
SELECT wamn_history.create_history_table('tracker', 'issue_document');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_document";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_document_stamp()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $stamp$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF TG_OP = 'INSERT' THEN
        NEW."created_at" := transaction_timestamp();
        NEW."created_by" := actor;
    ELSIF (NEW."document_id"::text IS DISTINCT FROM OLD."document_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text) THEN
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
    ELSE
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
    END IF;
    RETURN NEW;
END
$stamp$;;
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON tracker.issue_document FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_document_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_document";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_document_log()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $log$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
    operation text := (SELECT (wamn_authority.current_identity()).operation);
    changed_before jsonb := '{}';
    changed_after jsonb := '{}';
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF operation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'operation-required';
    END IF;
    IF TG_OP = 'UPDATE' THEN
        -- A true no-op writes no entry.
        IF NOT (NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."document_id"::text IS DISTINCT FROM OLD."document_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text THEN
                changed_before := changed_before || jsonb_build_object('created_at', wamn_history.timestamptz_image(OLD."created_at"));
                changed_after := changed_after || jsonb_build_object('created_at', wamn_history.timestamptz_image(NEW."created_at"));
            END IF;
            IF NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text THEN
                changed_before := changed_before || jsonb_build_object('created_by', OLD."created_by");
                changed_after := changed_after || jsonb_build_object('created_by', NEW."created_by");
            END IF;
            IF NEW."document_id"::text IS DISTINCT FROM OLD."document_id"::text THEN
                changed_before := changed_before || jsonb_build_object('document_id', OLD."document_id");
                changed_after := changed_after || jsonb_build_object('document_id', NEW."document_id");
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text THEN
                changed_before := changed_before || jsonb_build_object('issue_id', OLD."issue_id");
                changed_after := changed_after || jsonb_build_object('issue_id', NEW."issue_id");
            END IF;
            INSERT INTO "tracker"."issue_document_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "tracker"."issue_document_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "tracker"."issue_document_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.tracker__issue_document_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON tracker.issue_document FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_document_log('unlimited');
SELECT wamn_history.create_history_table('tracker', 'issue_file');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_file";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_file_stamp()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $stamp$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF TG_OP = 'INSERT' THEN
        NEW."created_at" := transaction_timestamp();
        NEW."created_by" := actor;
    ELSIF (NEW."file_id"::text IS DISTINCT FROM OLD."file_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text) THEN
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
    ELSE
        NEW."created_at" := OLD."created_at";
        NEW."created_by" := OLD."created_by";
    END IF;
    RETURN NEW;
END
$stamp$;;
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON tracker.issue_file FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_file_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_file";
CREATE OR REPLACE FUNCTION wamn_history.tracker__issue_file_log()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $log$
DECLARE
    actor uuid := (SELECT wamn_authority.current_principal_id());
    operation text := (SELECT (wamn_authority.current_identity()).operation);
    changed_before jsonb := '{}';
    changed_after jsonb := '{}';
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    IF operation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'operation-required';
    END IF;
    IF TG_OP = 'UPDATE' THEN
        -- A true no-op writes no entry.
        IF NOT (NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."file_id"::text IS DISTINCT FROM OLD."file_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text THEN
                changed_before := changed_before || jsonb_build_object('created_at', wamn_history.timestamptz_image(OLD."created_at"));
                changed_after := changed_after || jsonb_build_object('created_at', wamn_history.timestamptz_image(NEW."created_at"));
            END IF;
            IF NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text THEN
                changed_before := changed_before || jsonb_build_object('created_by', OLD."created_by");
                changed_after := changed_after || jsonb_build_object('created_by', NEW."created_by");
            END IF;
            IF NEW."file_id"::text IS DISTINCT FROM OLD."file_id"::text THEN
                changed_before := changed_before || jsonb_build_object('file_id', OLD."file_id");
                changed_after := changed_after || jsonb_build_object('file_id', NEW."file_id");
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."issue_id"::text IS DISTINCT FROM OLD."issue_id"::text THEN
                changed_before := changed_before || jsonb_build_object('issue_id', OLD."issue_id");
                changed_after := changed_after || jsonb_build_object('issue_id', NEW."issue_id");
            END IF;
            INSERT INTO "tracker"."issue_file_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "tracker"."issue_file_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "tracker"."issue_file_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.tracker__issue_file_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON tracker.issue_file FOR EACH ROW EXECUTE FUNCTION wamn_history.tracker__issue_file_log('unlimited');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_position";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_position_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_position";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_position_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_priority";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_priority_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_priority";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_priority_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_status";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_status_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_status";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_status_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "tracker"."issue_type";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_type_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "tracker"."issue_type";
DROP FUNCTION IF EXISTS wamn_history.tracker__issue_type_log();
