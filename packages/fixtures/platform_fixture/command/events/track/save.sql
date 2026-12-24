INSERT INTO counter_event (message_id) VALUES ($1)
RETURNING ($2::text::jsonb #>> '{new,label}') = 'fail-handler' AS "refuse?"
