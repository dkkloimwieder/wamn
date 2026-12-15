WITH RECURSIVE ancestors(id, parent_id, number, title, distance) AS (
    SELECT parent.id, parent.parent_id, parent.number, parent.title, 1
    FROM issue AS child
    JOIN issue AS parent ON parent.id = child.parent_id
    WHERE child.id = $1::uuid
    UNION ALL
    SELECT parent.id, parent.parent_id, parent.number, parent.title, ancestor.distance + 1
    FROM ancestors AS ancestor
    JOIN issue AS parent ON parent.id = ancestor.parent_id
    WHERE ancestor.distance < 15
)
SELECT ancestor.id AS "id!", ancestor.number AS "number!", ancestor.title AS "title!"
FROM ancestors AS ancestor
ORDER BY ancestor.distance DESC;
