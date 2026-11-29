-- The host writes the run state and its queue entry in one transaction.
-- The host selects expired leases with FOR UPDATE SKIP LOCKED.
-- Run persistence lives in crates/plugin/src/run_store.
-- The host grants the first lease during admission.
--
-- Project provisioning applies this schema after app-schema.sql seeds the project
-- principals and run-state.sql creates the run table.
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
