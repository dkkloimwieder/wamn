INSERT INTO log (delivery_id, record_id) VALUES ($1, $2)
ON CONFLICT ON CONSTRAINT log_delivery_id_record_id_pkey DO NOTHING RETURNING delivery_id, record_id;
