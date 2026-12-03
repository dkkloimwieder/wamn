DROP INDEX inv.inv_trx_line_inventory_id_idx;
CREATE INDEX inv_trx_line_id_inventory_id_idx ON inv.inv_trx_line (inventory_id, id);
CREATE INDEX inv_trx_line_id_ref_inventory_id_idx ON inv.inv_trx_line (inventory_id, ref, id);

CREATE VIEW inv.inventory_ledger AS
SELECT effect.id,
       effect.inv_trx_id AS transaction_id,
       header.number AS transaction_number,
       header.occurred_at,
       header.created_at,
       header.reason_id,
       reason.code AS reason_code,
       reason.name AS reason_name,
       header.memo,
       effect.inventory_id,
       effect.type_id AS action_id,
       action.code AS action,
       action.name AS action_name,
       effect.line_number,
       effect.ref,
       effect.src_quantity,
       effect.dst_quantity,
       effect.dst_quantity - effect.src_quantity AS quantity_delta,
       effect.src_location_id,
       effect.dst_location_id,
       src_location.number AS src_location_number,
       dst_location.number AS dst_location_number,
       effect.src_parent_inventory_id,
       effect.dst_parent_inventory_id,
       effect.src_status_id,
       effect.dst_status_id,
       src_status.code AS src_status_code,
       dst_status.code AS dst_status_code,
       effect.src_inventory_type_id,
       effect.dst_inventory_type_id,
       src_type.code AS src_inventory_type_code,
       dst_type.code AS dst_inventory_type_code,
       effect.src_item_revision_id,
       effect.dst_item_revision_id,
       src_revision.revision AS src_item_revision,
       dst_revision.revision AS dst_item_revision,
       effect.memo AS effect_memo
FROM inv.inv_trx_line AS effect
JOIN inv.inv_trx AS header ON header.id = effect.inv_trx_id
JOIN inv.inv_trx_line_type AS action ON action.id = effect.type_id
LEFT JOIN inv.inv_trx_reason AS reason ON reason.id = header.reason_id
LEFT JOIN inv.location AS src_location ON src_location.id = effect.src_location_id
LEFT JOIN inv.location AS dst_location ON dst_location.id = effect.dst_location_id
LEFT JOIN inv.inventory_status AS src_status ON src_status.id = effect.src_status_id
LEFT JOIN inv.inventory_status AS dst_status ON dst_status.id = effect.dst_status_id
LEFT JOIN inv.inventory_type AS src_type ON src_type.id = effect.src_inventory_type_id
LEFT JOIN inv.inventory_type AS dst_type ON dst_type.id = effect.dst_inventory_type_id
LEFT JOIN inv.item_revision AS src_revision ON src_revision.id = effect.src_item_revision_id
LEFT JOIN inv.item_revision AS dst_revision ON dst_revision.id = effect.dst_item_revision_id;
