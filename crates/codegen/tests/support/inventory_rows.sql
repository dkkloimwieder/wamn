INSERT INTO inv.item_type (id, code, name, inventory) VALUES (-1, 'a1', 'Test', true);
INSERT INTO inv.item_status (id, code, name) VALUES (-1, 'a1', 'Test');
INSERT INTO inv.item_revision_status (id, code, name) VALUES (-1, 'a1', 'Test');
INSERT INTO inv.facility_status (id, code, name) VALUES (-1, 'a1', 'Test');
INSERT INTO inv.location_type (id, code, name) VALUES (-1, 'a1', 'Test');
INSERT INTO inv.location_status (id, code, name) VALUES (-1, 'a1', 'Test');
INSERT INTO inv.inventory_type (id, code, name, composite)
VALUES (-1, 'a1', 'Test', false), (-2, 'a1-composite', 'Test composite', true);
INSERT INTO inv.inventory_status (id, code, name) VALUES (-1, 'a1', 'Test');
INSERT INTO inv.inv_trx_line_type (id, code, name) VALUES (-1, 'a1', 'Test');
INSERT INTO inv.inv_trx_reason (id, code, name) VALUES (-1, 'a1', 'Test');

DO $fixture$
DECLARE
    fixture_id uuid := '00000000-0000-7000-8000-000000000001';
    facility_key uuid := '00000000-0000-7000-8000-000000000002';
    location_key uuid := '00000000-0000-7000-8000-000000000003';
    item_key uuid := '00000000-0000-7000-8000-000000000004';
    stamp timestamptz := transaction_timestamp();
BEGIN
    INSERT INTO platform."user" (id) SELECT fixture_id
    WHERE NOT EXISTS (SELECT FROM platform."user" WHERE id = fixture_id);
    INSERT INTO inv.unit_of_measure_type (id, code, name, created_at, created_by, updated_at, updated_by)
    VALUES (fixture_id, 'a1', 'Test', stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.unit_of_measure
        (id, uom_type_id, code, name, base, conversion_rate, created_at, created_by, updated_at, updated_by)
    VALUES (fixture_id, fixture_id, 'a1', 'Test', true, 1, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.unit_of_measure
        (uom_type_id, code, name, base, conversion_rate, created_at, created_by, updated_at, updated_by)
    VALUES (fixture_id, 'a1-pair', 'Test pair', false, 2, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.facility (id, number, name, status_id, created_at, created_by, updated_at, updated_by)
    VALUES (facility_key, 'A1', 'Test', -1, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.location (id, facility_id, number, type_id, status_id, created_at, created_by, updated_at, updated_by)
    VALUES (location_key, facility_key, 'A1', -1, -1, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.item (id, number, name, uom_type_id, stock_uom_id, type_id, status_id, created_at, created_by, updated_at, updated_by)
    VALUES (item_key, 'A1', 'Test', fixture_id, fixture_id, -1, -1, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.item_revision (id, item_id, revision, status_id, created_at, created_by, updated_at, updated_by)
    VALUES (fixture_id, item_key, 'A1', -1, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.inventory
        (id, item_id, item_revision_id, quantity, uom_id, location_id, type_id, status_id, created_at, created_by, updated_at, updated_by)
    VALUES ('A1-inventory', item_key, fixture_id, 0, fixture_id, location_key, -1, -1, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.inv_trx (id, number, occurred_at, reason_id, created_at, created_by, updated_at, updated_by)
    VALUES (fixture_id, 'A1', stamp, -1, stamp, fixture_id, stamp, fixture_id);
    INSERT INTO inv.inv_trx_line
        (id, inv_trx_id, line_number, inventory_id, type_id, src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
    VALUES (fixture_id, fixture_id, 1, 'A1-inventory', -1, 0, 0, stamp, fixture_id, stamp, fixture_id);
END
$fixture$;
