WITH positions AS (
    SELECT (SELECT position FROM issue_position WHERE id = $1::uuid) AS old_position,
           (SELECT position FROM issue_position WHERE id = $2::uuid) AS target_position
), movement AS (
    SELECT old_position, target_position,
           -- Removing the moved issue shifts a later target by one.
           target_position - CASE WHEN target_position > old_position THEN 1 ELSE 0 END
                           + CASE WHEN $3::boolean THEN 1 ELSE 0 END AS new_position
    FROM positions
), shifted AS (
    UPDATE issue_position AS rank
    SET position = CASE
        WHEN rank.id = $1::uuid THEN movement.new_position
        WHEN movement.old_position < movement.new_position THEN rank.position - 1
        ELSE rank.position + 1
    END
    FROM movement
    WHERE movement.old_position <> movement.new_position
      AND rank.position BETWEEN LEAST(movement.old_position, movement.new_position)
                            AND GREATEST(movement.old_position, movement.new_position)
)
SELECT CASE
           WHEN old_position IS NULL THEN 'id'
           WHEN target_position IS NULL AND $3::boolean THEN 'after_id'
           WHEN target_position IS NULL THEN 'before_id'
       END AS "missing_field?",
       CASE WHEN old_position IS NOT NULL AND target_position IS NULL
            THEN $2::uuid ELSE $1::uuid END AS "id!"
FROM movement;
