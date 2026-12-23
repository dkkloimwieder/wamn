DROP TRIGGER run_event_lineage_immutable ON wamn_run.run;
DROP FUNCTION wamn_run.guard_event_lineage_immutable();
DROP INDEX wamn_run.run_event_root;

-- Dropping the IDs also removes both checks that reference them.
ALTER TABLE wamn_run.run
    DROP COLUMN event_source_run_id,
    DROP COLUMN event_root_run_id,
    DROP CONSTRAINT run_event_depth_check;

-- Let the table owner update all rows within the migration transaction.
ALTER TABLE wamn_run.run NO FORCE ROW LEVEL SECURITY;
UPDATE wamn_run.run SET event_depth = 1
 WHERE trigger_source = 'data_change' AND (event_depth IS NULL OR event_depth = 0);
UPDATE wamn_run.run SET event_depth = NULL
 WHERE trigger_source IS DISTINCT FROM 'data_change' AND event_depth IS NOT NULL;
ALTER TABLE wamn_run.run FORCE ROW LEVEL SECURITY;

ALTER TABLE wamn_run.run ADD CONSTRAINT run_event_depth_check CHECK (
    CASE WHEN trigger_source = 'data_change'
         THEN event_depth IS NOT NULL AND event_depth BETWEEN 1 AND 16
         ELSE event_depth IS NULL END
);

CREATE FUNCTION wamn_run.guard_event_depth()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.event_depth IS DISTINCT FROM OLD.event_depth THEN
        RAISE EXCEPTION 'event depth is immutable';
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION wamn_run.guard_event_depth() FROM PUBLIC;

CREATE TRIGGER run_event_depth_immutable
BEFORE UPDATE OF event_depth ON wamn_run.run
FOR EACH ROW EXECUTE FUNCTION wamn_run.guard_event_depth();

ALTER TABLE catalog.workflow DROP COLUMN condition;
ALTER TABLE catalog.workflow ADD CONSTRAINT workflow_data_change_check CHECK (
        (trigger = 'data_change' AND source_package IS NOT NULL AND source_package <> ''
         AND entity IS NOT NULL AND entity <> '' AND ops IS NOT NULL
         AND cardinality(ops) BETWEEN 1 AND 3
         AND ops <@ ARRAY['insert', 'update', 'delete']::text[]
         AND array_position(ops, NULL) IS NULL
         AND cardinality(array_positions(ops, 'insert')) <= 1
         AND cardinality(array_positions(ops, 'update')) <= 1
         AND cardinality(array_positions(ops, 'delete')) <= 1)
        OR (trigger <> 'data_change' AND source_package IS NULL AND entity IS NULL
            AND ops IS NULL));

CREATE OR REPLACE FUNCTION catalog.guard_workflow_update()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF ROW(NEW.env, NEW.app, NEW.workflow_id,
           NEW.version, NEW.graph_json, NEW.graph_hash, NEW.trigger, NEW.path, NEW.schedule,
           NEW.source_package, NEW.entity, NEW.ops,
           NEW.execution_type, NEW.execution_role, NEW.created_by, NEW.created_at)
       IS DISTINCT FROM
       ROW(OLD.env, OLD.app, OLD.workflow_id,
           OLD.version, OLD.graph_json, OLD.graph_hash, OLD.trigger, OLD.path, OLD.schedule,
           OLD.source_package, OLD.entity, OLD.ops,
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
