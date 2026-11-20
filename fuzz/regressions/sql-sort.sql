SELECT id FROM records ORDER BY JSON_VALUE(payload, '$.n')
