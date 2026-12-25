INSERT INTO topic_message (message_id, app, topic, body) VALUES ($1, $2, $3, $4)
RETURNING id
