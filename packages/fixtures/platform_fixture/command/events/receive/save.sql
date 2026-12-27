INSERT INTO topic_message (message_id, app, device, topic, body) VALUES ($1, $2, $3, $4, $5)
RETURNING id
