-- wamn-authored-migration-versions: [1,3]
SELECT wamn_history.create_history_table('inv', 'facility');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."facility";
CREATE OR REPLACE FUNCTION wamn_history.inv__facility_stamp()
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
    ELSIF (NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text) THEN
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.facility FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__facility_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."facility";
CREATE OR REPLACE FUNCTION wamn_history.inv__facility_log()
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
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text) THEN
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
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."name"::text IS DISTINCT FROM OLD."name"::text THEN
                changed_before := changed_before || jsonb_build_object('name', OLD."name");
                changed_after := changed_after || jsonb_build_object('name', NEW."name");
            END IF;
            IF NEW."number"::text IS DISTINCT FROM OLD."number"::text THEN
                changed_before := changed_before || jsonb_build_object('number', OLD."number");
                changed_after := changed_after || jsonb_build_object('number', NEW."number");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text THEN
                changed_before := changed_before || jsonb_build_object('status_id', OLD."status_id");
                changed_after := changed_after || jsonb_build_object('status_id', NEW."status_id");
            END IF;
            IF NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_at', wamn_history.timestamptz_image(OLD."updated_at"));
                changed_after := changed_after || jsonb_build_object('updated_at', wamn_history.timestamptz_image(NEW."updated_at"));
            END IF;
            IF NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_by', OLD."updated_by");
                changed_after := changed_after || jsonb_build_object('updated_by', NEW."updated_by");
            END IF;
            INSERT INTO "inv"."facility_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "inv"."facility_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "inv"."facility_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.inv__facility_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON inv.facility FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__facility_log('unlimited');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."facility_status";
DROP FUNCTION IF EXISTS wamn_history.inv__facility_status_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."facility_status";
DROP FUNCTION IF EXISTS wamn_history.inv__facility_status_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."inv_trx";
CREATE OR REPLACE FUNCTION wamn_history.inv__inv_trx_stamp()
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
    ELSIF (NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."memo"::text IS DISTINCT FROM OLD."memo"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."occurred_at"::text IS DISTINCT FROM OLD."occurred_at"::text
            OR NEW."reason_id"::text IS DISTINCT FROM OLD."reason_id"::text) THEN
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.inv_trx FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__inv_trx_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."inv_trx";
DROP FUNCTION IF EXISTS wamn_history.inv__inv_trx_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."inv_trx_line";
CREATE OR REPLACE FUNCTION wamn_history.inv__inv_trx_line_stamp()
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
    ELSIF (NEW."dst_inventory_type_id"::text IS DISTINCT FROM OLD."dst_inventory_type_id"::text
            OR NEW."dst_item_revision_id"::text IS DISTINCT FROM OLD."dst_item_revision_id"::text
            OR NEW."dst_location_id"::text IS DISTINCT FROM OLD."dst_location_id"::text
            OR NEW."dst_parent_inventory_id"::text IS DISTINCT FROM OLD."dst_parent_inventory_id"::text
            OR NEW."dst_quantity"::text IS DISTINCT FROM OLD."dst_quantity"::text
            OR NEW."dst_status_id"::text IS DISTINCT FROM OLD."dst_status_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."inv_trx_id"::text IS DISTINCT FROM OLD."inv_trx_id"::text
            OR NEW."inventory_id"::text IS DISTINCT FROM OLD."inventory_id"::text
            OR NEW."line_number"::text IS DISTINCT FROM OLD."line_number"::text
            OR NEW."memo"::text IS DISTINCT FROM OLD."memo"::text
            OR NEW."ref"::text IS DISTINCT FROM OLD."ref"::text
            OR NEW."src_inventory_type_id"::text IS DISTINCT FROM OLD."src_inventory_type_id"::text
            OR NEW."src_item_revision_id"::text IS DISTINCT FROM OLD."src_item_revision_id"::text
            OR NEW."src_location_id"::text IS DISTINCT FROM OLD."src_location_id"::text
            OR NEW."src_parent_inventory_id"::text IS DISTINCT FROM OLD."src_parent_inventory_id"::text
            OR NEW."src_quantity"::text IS DISTINCT FROM OLD."src_quantity"::text
            OR NEW."src_status_id"::text IS DISTINCT FROM OLD."src_status_id"::text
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.inv_trx_line FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__inv_trx_line_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."inv_trx_line";
DROP FUNCTION IF EXISTS wamn_history.inv__inv_trx_line_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."inv_trx_line_type";
DROP FUNCTION IF EXISTS wamn_history.inv__inv_trx_line_type_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."inv_trx_line_type";
DROP FUNCTION IF EXISTS wamn_history.inv__inv_trx_line_type_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."inv_trx_reason";
DROP FUNCTION IF EXISTS wamn_history.inv__inv_trx_reason_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."inv_trx_reason";
DROP FUNCTION IF EXISTS wamn_history.inv__inv_trx_reason_log();
SELECT wamn_history.create_history_table('inv', 'inventory');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."inventory";
CREATE OR REPLACE FUNCTION wamn_history.inv__inventory_stamp()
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
    ELSIF (NEW."composite"::text IS DISTINCT FROM OLD."composite"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."item_id"::text IS DISTINCT FROM OLD."item_id"::text
            OR NEW."item_revision_id"::text IS DISTINCT FROM OLD."item_revision_id"::text
            OR NEW."location_id"::text IS DISTINCT FROM OLD."location_id"::text
            OR NEW."parent_inventory_id"::text IS DISTINCT FROM OLD."parent_inventory_id"::text
            OR NEW."quantity"::text IS DISTINCT FROM OLD."quantity"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text
            OR NEW."uom_id"::text IS DISTINCT FROM OLD."uom_id"::text) THEN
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.inventory FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__inventory_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."inventory";
CREATE OR REPLACE FUNCTION wamn_history.inv__inventory_log()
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
        IF NOT (NEW."composite"::text IS DISTINCT FROM OLD."composite"::text
            OR NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."item_id"::text IS DISTINCT FROM OLD."item_id"::text
            OR NEW."item_revision_id"::text IS DISTINCT FROM OLD."item_revision_id"::text
            OR NEW."location_id"::text IS DISTINCT FROM OLD."location_id"::text
            OR NEW."parent_inventory_id"::text IS DISTINCT FROM OLD."parent_inventory_id"::text
            OR NEW."quantity"::text IS DISTINCT FROM OLD."quantity"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text
            OR NEW."uom_id"::text IS DISTINCT FROM OLD."uom_id"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."composite"::text IS DISTINCT FROM OLD."composite"::text THEN
                changed_before := changed_before || jsonb_build_object('composite', OLD."composite");
                changed_after := changed_after || jsonb_build_object('composite', NEW."composite");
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
            IF NEW."item_id"::text IS DISTINCT FROM OLD."item_id"::text THEN
                changed_before := changed_before || jsonb_build_object('item_id', OLD."item_id");
                changed_after := changed_after || jsonb_build_object('item_id', NEW."item_id");
            END IF;
            IF NEW."item_revision_id"::text IS DISTINCT FROM OLD."item_revision_id"::text THEN
                changed_before := changed_before || jsonb_build_object('item_revision_id', OLD."item_revision_id");
                changed_after := changed_after || jsonb_build_object('item_revision_id', NEW."item_revision_id");
            END IF;
            IF NEW."location_id"::text IS DISTINCT FROM OLD."location_id"::text THEN
                changed_before := changed_before || jsonb_build_object('location_id', OLD."location_id");
                changed_after := changed_after || jsonb_build_object('location_id', NEW."location_id");
            END IF;
            IF NEW."parent_inventory_id"::text IS DISTINCT FROM OLD."parent_inventory_id"::text THEN
                changed_before := changed_before || jsonb_build_object('parent_inventory_id', OLD."parent_inventory_id");
                changed_after := changed_after || jsonb_build_object('parent_inventory_id', NEW."parent_inventory_id");
            END IF;
            IF NEW."quantity"::text IS DISTINCT FROM OLD."quantity"::text THEN
                changed_before := changed_before || jsonb_build_object('quantity', OLD."quantity");
                changed_after := changed_after || jsonb_build_object('quantity', NEW."quantity");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text THEN
                changed_before := changed_before || jsonb_build_object('status_id', OLD."status_id");
                changed_after := changed_after || jsonb_build_object('status_id', NEW."status_id");
            END IF;
            IF NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text THEN
                changed_before := changed_before || jsonb_build_object('type_id', OLD."type_id");
                changed_after := changed_after || jsonb_build_object('type_id', NEW."type_id");
            END IF;
            IF NEW."uom_id"::text IS DISTINCT FROM OLD."uom_id"::text THEN
                changed_before := changed_before || jsonb_build_object('uom_id', OLD."uom_id");
                changed_after := changed_after || jsonb_build_object('uom_id', NEW."uom_id");
            END IF;
            IF NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_at', wamn_history.timestamptz_image(OLD."updated_at"));
                changed_after := changed_after || jsonb_build_object('updated_at', wamn_history.timestamptz_image(NEW."updated_at"));
            END IF;
            IF NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_by', OLD."updated_by");
                changed_after := changed_after || jsonb_build_object('updated_by', NEW."updated_by");
            END IF;
            INSERT INTO "inv"."inventory_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "inv"."inventory_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "inv"."inventory_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.inv__inventory_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON inv.inventory FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__inventory_log('unlimited');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."inventory_status";
DROP FUNCTION IF EXISTS wamn_history.inv__inventory_status_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."inventory_status";
DROP FUNCTION IF EXISTS wamn_history.inv__inventory_status_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."inventory_type";
DROP FUNCTION IF EXISTS wamn_history.inv__inventory_type_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."inventory_type";
DROP FUNCTION IF EXISTS wamn_history.inv__inventory_type_log();
SELECT wamn_history.create_history_table('inv', 'item');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."item";
CREATE OR REPLACE FUNCTION wamn_history.inv__item_stamp()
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
    ELSIF (NEW."consumption_uom_id"::text IS DISTINCT FROM OLD."consumption_uom_id"::text
            OR NEW."description"::text IS DISTINCT FROM OLD."description"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."purchase_uom_id"::text IS DISTINCT FROM OLD."purchase_uom_id"::text
            OR NEW."reference_number"::text IS DISTINCT FROM OLD."reference_number"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."sales_uom_id"::text IS DISTINCT FROM OLD."sales_uom_id"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."stock_uom_id"::text IS DISTINCT FROM OLD."stock_uom_id"::text
            OR NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text
            OR NEW."uom_type_id"::text IS DISTINCT FROM OLD."uom_type_id"::text
            OR NEW."weight"::text IS DISTINCT FROM OLD."weight"::text
            OR NEW."weight_uom_id"::text IS DISTINCT FROM OLD."weight_uom_id"::text) THEN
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.item FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__item_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."item";
CREATE OR REPLACE FUNCTION wamn_history.inv__item_log()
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
        IF NOT (NEW."consumption_uom_id"::text IS DISTINCT FROM OLD."consumption_uom_id"::text
            OR NEW."created_at"::text IS DISTINCT FROM OLD."created_at"::text
            OR NEW."created_by"::text IS DISTINCT FROM OLD."created_by"::text
            OR NEW."description"::text IS DISTINCT FROM OLD."description"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."purchase_uom_id"::text IS DISTINCT FROM OLD."purchase_uom_id"::text
            OR NEW."reference_number"::text IS DISTINCT FROM OLD."reference_number"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."sales_uom_id"::text IS DISTINCT FROM OLD."sales_uom_id"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."stock_uom_id"::text IS DISTINCT FROM OLD."stock_uom_id"::text
            OR NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text
            OR NEW."uom_type_id"::text IS DISTINCT FROM OLD."uom_type_id"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text
            OR NEW."weight"::text IS DISTINCT FROM OLD."weight"::text
            OR NEW."weight_uom_id"::text IS DISTINCT FROM OLD."weight_uom_id"::text) THEN
            RETURN NULL;
        END IF;
        IF to_jsonb(OLD."id") = to_jsonb(NEW."id") THEN
            IF NEW."consumption_uom_id"::text IS DISTINCT FROM OLD."consumption_uom_id"::text THEN
                changed_before := changed_before || jsonb_build_object('consumption_uom_id', OLD."consumption_uom_id");
                changed_after := changed_after || jsonb_build_object('consumption_uom_id', NEW."consumption_uom_id");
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
            IF NEW."name"::text IS DISTINCT FROM OLD."name"::text THEN
                changed_before := changed_before || jsonb_build_object('name', OLD."name");
                changed_after := changed_after || jsonb_build_object('name', NEW."name");
            END IF;
            IF NEW."number"::text IS DISTINCT FROM OLD."number"::text THEN
                changed_before := changed_before || jsonb_build_object('number', OLD."number");
                changed_after := changed_after || jsonb_build_object('number', NEW."number");
            END IF;
            IF NEW."purchase_uom_id"::text IS DISTINCT FROM OLD."purchase_uom_id"::text THEN
                changed_before := changed_before || jsonb_build_object('purchase_uom_id', OLD."purchase_uom_id");
                changed_after := changed_after || jsonb_build_object('purchase_uom_id', NEW."purchase_uom_id");
            END IF;
            IF NEW."reference_number"::text IS DISTINCT FROM OLD."reference_number"::text THEN
                changed_before := changed_before || jsonb_build_object('reference_number', OLD."reference_number");
                changed_after := changed_after || jsonb_build_object('reference_number', NEW."reference_number");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."sales_uom_id"::text IS DISTINCT FROM OLD."sales_uom_id"::text THEN
                changed_before := changed_before || jsonb_build_object('sales_uom_id', OLD."sales_uom_id");
                changed_after := changed_after || jsonb_build_object('sales_uom_id', NEW."sales_uom_id");
            END IF;
            IF NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text THEN
                changed_before := changed_before || jsonb_build_object('status_id', OLD."status_id");
                changed_after := changed_after || jsonb_build_object('status_id', NEW."status_id");
            END IF;
            IF NEW."stock_uom_id"::text IS DISTINCT FROM OLD."stock_uom_id"::text THEN
                changed_before := changed_before || jsonb_build_object('stock_uom_id', OLD."stock_uom_id");
                changed_after := changed_after || jsonb_build_object('stock_uom_id', NEW."stock_uom_id");
            END IF;
            IF NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text THEN
                changed_before := changed_before || jsonb_build_object('type_id', OLD."type_id");
                changed_after := changed_after || jsonb_build_object('type_id', NEW."type_id");
            END IF;
            IF NEW."uom_type_id"::text IS DISTINCT FROM OLD."uom_type_id"::text THEN
                changed_before := changed_before || jsonb_build_object('uom_type_id', OLD."uom_type_id");
                changed_after := changed_after || jsonb_build_object('uom_type_id', NEW."uom_type_id");
            END IF;
            IF NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_at', wamn_history.timestamptz_image(OLD."updated_at"));
                changed_after := changed_after || jsonb_build_object('updated_at', wamn_history.timestamptz_image(NEW."updated_at"));
            END IF;
            IF NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_by', OLD."updated_by");
                changed_after := changed_after || jsonb_build_object('updated_by', NEW."updated_by");
            END IF;
            IF NEW."weight"::text IS DISTINCT FROM OLD."weight"::text THEN
                changed_before := changed_before || jsonb_build_object('weight', OLD."weight");
                changed_after := changed_after || jsonb_build_object('weight', NEW."weight");
            END IF;
            IF NEW."weight_uom_id"::text IS DISTINCT FROM OLD."weight_uom_id"::text THEN
                changed_before := changed_before || jsonb_build_object('weight_uom_id', OLD."weight_uom_id");
                changed_after := changed_after || jsonb_build_object('weight_uom_id', NEW."weight_uom_id");
            END IF;
            INSERT INTO "inv"."item_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "inv"."item_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "inv"."item_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.inv__item_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON inv.item FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__item_log('unlimited');
SELECT wamn_history.create_history_table('inv', 'item_revision');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."item_revision";
CREATE OR REPLACE FUNCTION wamn_history.inv__item_revision_stamp()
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
    ELSIF (NEW."description"::text IS DISTINCT FROM OLD."description"::text
            OR NEW."effective_at"::text IS DISTINCT FROM OLD."effective_at"::text
            OR NEW."expiration_at"::text IS DISTINCT FROM OLD."expiration_at"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."item_id"::text IS DISTINCT FROM OLD."item_id"::text
            OR NEW."revision"::text IS DISTINCT FROM OLD."revision"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text) THEN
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.item_revision FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__item_revision_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."item_revision";
CREATE OR REPLACE FUNCTION wamn_history.inv__item_revision_log()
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
            OR NEW."description"::text IS DISTINCT FROM OLD."description"::text
            OR NEW."effective_at"::text IS DISTINCT FROM OLD."effective_at"::text
            OR NEW."expiration_at"::text IS DISTINCT FROM OLD."expiration_at"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."item_id"::text IS DISTINCT FROM OLD."item_id"::text
            OR NEW."revision"::text IS DISTINCT FROM OLD."revision"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text) THEN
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
            IF NEW."description"::text IS DISTINCT FROM OLD."description"::text THEN
                changed_before := changed_before || jsonb_build_object('description', OLD."description");
                changed_after := changed_after || jsonb_build_object('description', NEW."description");
            END IF;
            IF NEW."effective_at"::text IS DISTINCT FROM OLD."effective_at"::text THEN
                changed_before := changed_before || jsonb_build_object('effective_at', wamn_history.timestamptz_image(OLD."effective_at"));
                changed_after := changed_after || jsonb_build_object('effective_at', wamn_history.timestamptz_image(NEW."effective_at"));
            END IF;
            IF NEW."expiration_at"::text IS DISTINCT FROM OLD."expiration_at"::text THEN
                changed_before := changed_before || jsonb_build_object('expiration_at', wamn_history.timestamptz_image(OLD."expiration_at"));
                changed_after := changed_after || jsonb_build_object('expiration_at', wamn_history.timestamptz_image(NEW."expiration_at"));
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."item_id"::text IS DISTINCT FROM OLD."item_id"::text THEN
                changed_before := changed_before || jsonb_build_object('item_id', OLD."item_id");
                changed_after := changed_after || jsonb_build_object('item_id', NEW."item_id");
            END IF;
            IF NEW."revision"::text IS DISTINCT FROM OLD."revision"::text THEN
                changed_before := changed_before || jsonb_build_object('revision', OLD."revision");
                changed_after := changed_after || jsonb_build_object('revision', NEW."revision");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text THEN
                changed_before := changed_before || jsonb_build_object('status_id', OLD."status_id");
                changed_after := changed_after || jsonb_build_object('status_id', NEW."status_id");
            END IF;
            IF NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_at', wamn_history.timestamptz_image(OLD."updated_at"));
                changed_after := changed_after || jsonb_build_object('updated_at', wamn_history.timestamptz_image(NEW."updated_at"));
            END IF;
            IF NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text THEN
                changed_before := changed_before || jsonb_build_object('updated_by', OLD."updated_by");
                changed_after := changed_after || jsonb_build_object('updated_by', NEW."updated_by");
            END IF;
            INSERT INTO "inv"."item_revision_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "inv"."item_revision_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "inv"."item_revision_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.inv__item_revision_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON inv.item_revision FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__item_revision_log('unlimited');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."item_revision_status";
DROP FUNCTION IF EXISTS wamn_history.inv__item_revision_status_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."item_revision_status";
DROP FUNCTION IF EXISTS wamn_history.inv__item_revision_status_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."item_status";
DROP FUNCTION IF EXISTS wamn_history.inv__item_status_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."item_status";
DROP FUNCTION IF EXISTS wamn_history.inv__item_status_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."item_type";
DROP FUNCTION IF EXISTS wamn_history.inv__item_type_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."item_type";
DROP FUNCTION IF EXISTS wamn_history.inv__item_type_log();
SELECT wamn_history.create_history_table('inv', 'location');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."location";
CREATE OR REPLACE FUNCTION wamn_history.inv__location_stamp()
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
    ELSIF (NEW."facility_id"::text IS DISTINCT FROM OLD."facility_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.location FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__location_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."location";
CREATE OR REPLACE FUNCTION wamn_history.inv__location_log()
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
            OR NEW."facility_id"::text IS DISTINCT FROM OLD."facility_id"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text
            OR NEW."number"::text IS DISTINCT FROM OLD."number"::text
            OR NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text
            OR NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text
            OR NEW."type_id"::text IS DISTINCT FROM OLD."type_id"::text
            OR NEW."updated_at"::text IS DISTINCT FROM OLD."updated_at"::text
            OR NEW."updated_by"::text IS DISTINCT FROM OLD."updated_by"::text) THEN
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
            IF NEW."facility_id"::text IS DISTINCT FROM OLD."facility_id"::text THEN
                changed_before := changed_before || jsonb_build_object('facility_id', OLD."facility_id");
                changed_after := changed_after || jsonb_build_object('facility_id', NEW."facility_id");
            END IF;
            IF NEW."id"::text IS DISTINCT FROM OLD."id"::text THEN
                changed_before := changed_before || jsonb_build_object('id', OLD."id");
                changed_after := changed_after || jsonb_build_object('id', NEW."id");
            END IF;
            IF NEW."name"::text IS DISTINCT FROM OLD."name"::text THEN
                changed_before := changed_before || jsonb_build_object('name', OLD."name");
                changed_after := changed_after || jsonb_build_object('name', NEW."name");
            END IF;
            IF NEW."number"::text IS DISTINCT FROM OLD."number"::text THEN
                changed_before := changed_before || jsonb_build_object('number', OLD."number");
                changed_after := changed_after || jsonb_build_object('number', NEW."number");
            END IF;
            IF NEW."row_version"::text IS DISTINCT FROM OLD."row_version"::text THEN
                changed_before := changed_before || jsonb_build_object('row_version', OLD."row_version");
                changed_after := changed_after || jsonb_build_object('row_version', NEW."row_version");
            END IF;
            IF NEW."status_id"::text IS DISTINCT FROM OLD."status_id"::text THEN
                changed_before := changed_before || jsonb_build_object('status_id', OLD."status_id");
                changed_after := changed_after || jsonb_build_object('status_id', NEW."status_id");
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
            INSERT INTO "inv"."location_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
            VALUES (jsonb_build_object('id', NEW."id"), 'update', operation, actor, transaction_timestamp(),
                    pg_current_xact_id()::text::bigint, changed_before, changed_after);
            RETURN NULL;
        END IF;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        INSERT INTO "inv"."location_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', OLD."id"), 'delete', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, wamn_history.row_image(OLD), '{}');
    END IF;
    IF TG_OP <> 'DELETE' THEN
        INSERT INTO "inv"."location_history" (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES (jsonb_build_object('id', NEW."id"), 'insert', operation, actor, transaction_timestamp(),
                pg_current_xact_id()::text::bigint, '{}', wamn_history.row_image(NEW));
    END IF;
    RETURN NULL;
END
$log$;
REVOKE ALL ON FUNCTION wamn_history.inv__location_log() FROM PUBLIC;;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR DELETE OR UPDATE ON inv.location FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__location_log('unlimited');
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."location_status";
DROP FUNCTION IF EXISTS wamn_history.inv__location_status_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."location_status";
DROP FUNCTION IF EXISTS wamn_history.inv__location_status_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."location_type";
DROP FUNCTION IF EXISTS wamn_history.inv__location_type_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."location_type";
DROP FUNCTION IF EXISTS wamn_history.inv__location_type_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."unit_of_measure";
CREATE OR REPLACE FUNCTION wamn_history.inv__unit_of_measure_stamp()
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
    ELSIF (NEW."active"::text IS DISTINCT FROM OLD."active"::text
            OR NEW."base"::text IS DISTINCT FROM OLD."base"::text
            OR NEW."code"::text IS DISTINCT FROM OLD."code"::text
            OR NEW."conversion_rate"::text IS DISTINCT FROM OLD."conversion_rate"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text
            OR NEW."symbol"::text IS DISTINCT FROM OLD."symbol"::text
            OR NEW."uom_type_id"::text IS DISTINCT FROM OLD."uom_type_id"::text) THEN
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.unit_of_measure FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__unit_of_measure_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."unit_of_measure";
DROP FUNCTION IF EXISTS wamn_history.inv__unit_of_measure_log();
DROP TRIGGER IF EXISTS wamn_record_history_stamp ON "inv"."unit_of_measure_type";
CREATE OR REPLACE FUNCTION wamn_history.inv__unit_of_measure_type_stamp()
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
    ELSIF (NEW."code"::text IS DISTINCT FROM OLD."code"::text
            OR NEW."id"::text IS DISTINCT FROM OLD."id"::text
            OR NEW."name"::text IS DISTINCT FROM OLD."name"::text) THEN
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
CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON inv.unit_of_measure_type FOR EACH ROW EXECUTE FUNCTION wamn_history.inv__unit_of_measure_type_stamp();
DROP TRIGGER IF EXISTS wamn_record_history_log ON "inv"."unit_of_measure_type";
DROP FUNCTION IF EXISTS wamn_history.inv__unit_of_measure_type_log();
