-- Execute each statement in sequence; submit one statement per SQL operation.
CREATE TABLE sort_values (id INTEGER PRIMARY KEY, value JSON NOT NULL);
INSERT INTO sort_values VALUES
 (1, JSON '{"n":0}'),
 (2, JSON '{"n":0.00000000000000000000000000000000000001}'),
 (3, JSON '{"n":9223372036854775807}');
SELECT id FROM sort_values ORDER BY JSON_VALUE(value, '$.n');
-- Existing exact-comparison overflow is returned as Validation, with no panic.
-- Records remain unchanged; see exact_numeric_sort_errors_never_panic_or_change_records.
