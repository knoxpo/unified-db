# Implemented operator surface and preview restrictions

This matrix describes the current adapter surface. It does not replace the
acceptance evidence or certify full PRD conformance. Unsupported syntax returns
an explicit error. No PostgreSQL, Redis, Elasticsearch, or graph-language wire
compatibility is claimed.

## SQL and expressions

| Surface | Current behavior | Restriction |
| --- | --- | --- |
| Statement submission | Exactly one statement per operation | Transaction control uses the native session protocol |
| Parameters | Positional `$1` and `?` with typed values | No named SQL parameters |
| SELECT | Expressions, aliases, qualified columns, wildcards, DISTINCT | Unique output names required; use aliases |
| Joins | INNER, LEFT, RIGHT and FULL [OUTER] joins onto tables, derived tables and CTEs, and CROSS; ON predicates; `USING (columns)` as the equality on those columns, with one merged column per name (first non-NULL of the kept side then the other) that the unqualified name and `*` refer to, listed first in `*`; `NATURAL` joins as USING over every column name the two sides share (no shared name joins every pair); correlated INNER/LEFT UNNEST; `LATERAL (subquery) alias` after a comma or as an INNER, CROSS or LEFT join, run once per row of the sources to its left, whose readable columns (and those of an enclosing query's row) it may reference; USING and NATURAL onto UNNEST and LATERAL as well | No RIGHT or FULL join onto UNNEST or LATERAL (the kept side cannot depend on the other, as in PostgreSQL); a LATERAL subquery takes no column alias list and is not decorrelated; NATURAL reads every shared column, so a shared column the caller may not read refuses the join; a USING name must be a single readable column on each side (at most 16); FULL joins scan both sides and never use an index probe |
| Predicates | Comparisons, AND/OR/NOT, NULL tests, BETWEEN, IN lists; `IN (SELECT)`, `EXISTS (SELECT)` and scalar `(SELECT)` in SELECT, UPDATE and DELETE clauses, uncorrelated or referencing the row of any enclosing query, the nearest one that has the name | No subqueries in JOIN ... ON, INSERT VALUES or EXPLAIN; no reference to an enclosing row from the subquery's own JOIN ... ON; in a grouped query outside WHERE a correlated subquery runs once per group and may reference only plain GROUP BY columns (its IN operand only those and aggregates); with ROLLUP, CUBE or GROUPING SETS it runs once per output row and reads a key the row's set leaves out as NULL; IN subqueries share the 1,024-value IN-list bound per evaluation |
| Conditional and text | Searched and simple `CASE`, evaluated lazily: conditions in order, then only the chosen result, so an untaken branch cannot fail; `NULLIF`; `LIKE`/`ILIKE` with `%` and `_`, optional one-character `ESCAPE`, and `NOT`; `a \|\| b` (NULL if either is), `CONCAT` (skips NULL), `SUBSTRING` (both spellings, 1-based characters), `TRIM`/`LTRIM`/`RTRIM` (spaces or a character set), `REPLACE`, `POSITION`/`STRPOS`, regular expressions as `text ~ pattern` (`~*` ignoring case, `!~` and `!~*` negated) and `REGEXP_LIKE(text, pattern [, 'i'])` matching anywhere in the text, `REGEXP_REPLACE(text, pattern, replacement [, flags])` replacing the first match or, with flag `g`, every match (`\1` to `\9` are groups, `\&` the match, `\\` a backslash), `LIKE`/`ILIKE ANY (list, ARRAY[...] or one-column subquery)` true when some pattern matches (negated: when some pattern does not), `SIMILAR TO` with optional `ESCAPE` matching the whole text, `LEFT`/`RIGHT` (a negative count drops that many characters from the other end), `LPAD`/`RPAD`, `REVERSE`, `SPLIT_PART`. `COALESCE` stops at its first argument that is not NULL; `GREATEST`/`LEAST` skip NULL arguments. `POWER`, `SQRT`, `LN` and `EXP` return DOUBLE and fail outside their domain or range. `ABS`, `SIGN`, `ROUND(x [, digits])` half away from zero, `FLOOR`, `CEIL` exact on INTEGER and DECIMAL | No default LIKE escape character; `LIKE ANY` takes at most 64 patterns, written or returned by its subquery (a subquery standing alone is the patterns; inside a list or ARRAY it is one scalar pattern), and there is no `LIKE ALL`; regular expressions use the regex crate's syntax, are compiled per evaluation, limited to 1,024 bytes and a bounded compiled size, and have no backreferences or lookaround; no regular expression substring extraction; `ILIKE` lower-cases both sides rather than applying full case folding; text arguments only for the text functions (cast first); at most 64 CASE branches and 1,024 pattern tokens; `LOWER`, `UPPER` and `LENGTH` return NULL for NULL, so a CHECK on them accepts NULL; `ROUND(double, digits)` scales by a power of ten in binary floating point, so cast to DECIMAL first where decimal digits must be exact |
| Arithmetic | Checked integer/decimal arithmetic; finite floats; `a % b` and `MOD(a, b)` as the exact remainder of truncated division on INTEGER and DECIMAL (sign of the dividend, larger scale kept, NULL on NULL) | Overflow and division by zero are errors; no `%` on DOUBLE |
| Aggregates | COUNT, SUM, AVG, MIN, MAX; scalar GROUP BY keys and HAVING; `ROLLUP`, `CUBE` and `GROUPING SETS`, alone or combined with plain keys as the cross product of their sets, one aggregation per set with NULL for the keys a set leaves out | Selected nonaggregate subtrees must match group keys; `GROUPING(key)` takes exactly one GROUP BY key and returns 1 where the row's set leaves it out; no `WITH ROLLUP` modifier or GROUP BY ALL; at most 16 keys, 64 sets and 6 CUBE columns |
| Window functions | ROW_NUMBER, RANK, DENSE_RANK, PERCENT_RANK and CUME_DIST (DOUBLE), `NTILE(buckets)` (bucket sizes differ by at most one, larger first), `LAG`/`LEAD(value [, rows [, default]])`, `FIRST_VALUE`, `LAST_VALUE`, `NTH_VALUE(value, n)` (the row of the frame, NULL when the frame lacks it) and COUNT, SUM, AVG, MIN, MAX with `OVER (PARTITION BY ... ORDER BY ...)` or `OVER name` for a window defined in the query's `WINDOW` clause, in the select list and ORDER BY. In a query with GROUP BY, HAVING or aggregates they run over the groups, after HAVING, and read only group keys and aggregates (`RANK() OVER (ORDER BY SUM(x))`, `SUM(SUM(x)) OVER ()`). Aggregates and the three value functions take the default frame (with ORDER BY: partition start through the current row's last peer; without: the whole partition) or a `ROWS` frame bounded by UNBOUNDED, CURRENT ROW or a literal row count, clamped to the partition; a `GROUPS` frame counts peer groups the same way and needs ORDER BY; a `RANGE` frame takes UNBOUNDED, CURRENT ROW (the row's whole peer group) and value offsets, which select the rows whose ordering key is within that distance of the row's, a NULL key seeing only its peers; `IGNORE NULLS` makes LAG, LEAD, FIRST_VALUE, LAST_VALUE and NTH_VALUE count only rows whose argument is not NULL; `OVER (name ORDER BY ... frame)` extends a named window; an empty frame sums to NULL and counts zero | No EXCLUDE, DISTINCT, FILTER or `NTH_VALUE ... FROM LAST`; a RANGE offset is an integer literal over exactly one ORDER BY key of a type that subtracts (INTEGER, DECIMAL), computed with one subtraction per pair of rows; a window extending a named one may add only an ordering the base lacks and a frame; IGNORE NULLS only on LAG, LEAD and the value functions, written after the closing parenthesis; row counts, LAG/LEAD offsets, NTILE buckets and NTH_VALUE positions are integer literals up to 1,000,000 (the last two at least 1), never parameters; a frame on a ranking or navigation function is refused rather than ignored; none in WHERE, GROUP BY, HAVING, JOIN ... ON or DML, nor inside an aggregate or another window; no correlated subquery inside a window of a grouped query; at most 16 windows per query and 16 keys each; computed in memory, quadratic charged work in the size of a partition |
| Array expansion | UNNEST of one native/JSON-expanded array, alias, optional WITH ORDINALITY | No multi-array expansion or WITH OFFSET; row/byte/work budgets apply |
| Ordering | ORDER BY, direction, null order, LIMIT/OFFSET | No dialect-specific order/limit modifiers |
| INSERT | VALUES and supported query sources (SELECT, CTE, set operation); RETURNING `*` or column names; `ON CONFLICT (primary key) DO NOTHING` or `DO UPDATE SET` with `excluded` | No DEFAULT VALUES; no RETURNING expressions; no conflict target other than the primary key; no `DO UPDATE ... WHERE` |
| UPDATE/DELETE | Single-table predicates through core mutation paths; RETURNING `*` or column names, read back through authorized reads | No joined DML; primary-key mutation is rejected; RETURNING a denied field or without read authority is denied |
| DDL | Explicit-primary-key tables and blocking ordered indexes; `DROP INDEX name ON table`, `DROP FUNCTION/PROCEDURE name [CASCADE]`, `DROP TRIGGER name`, `DROP TABLE name [CASCADE]` and `ALTER TABLE` (`ADD COLUMN` with NULL, NOT NULL and a backfilling `DEFAULT`; `DROP COLUMN [CASCADE]`; `RENAME COLUMN`; `RENAME TO`; `ALTER COLUMN SET NOT NULL` or `DROP NOT NULL`) through the schema-migration path, several actions as one atomic migration | No IF EXISTS, multi-object DROP or online builds; no stored column defaults, so `DEFAULT` only backfills existing rows; no column type change from SQL other than between fractional-second precisions of one TIME or TIMESTAMP base, because the dialect has no conversion clause; no ADD or DROP CONSTRAINT; a table with dependents, including its own indexes, triggers and grants, needs CASCADE |
| Access control | `GRANT` and `REVOKE` of `SELECT`, of `INSERT, UPDATE, DELETE` together, or of `ALL` on named tables to principals in the session tenant; admin only; existing row conditions and field denials are kept | Read and write are the only table privileges, so a partial write list is rejected; no column privileges, roles, routines, schemas, WITH GRANT OPTION or CASCADE; write without read still needs native `constraint_probe` |
| Expression size | At most 64 nested expressions and 512 tokens in one expression run between commas, parentheses and clause keywords | Longer infix or postfix chains are rejected before parsing; split them with parentheses only up to the nesting bound |
| JSON DDL | Named schema registration and bound JSON types | Published validation subset only |
| Custom types | Named enums and pure VALUE-check domains, including arrays and routine signatures | No arbitrary user-defined binary types |
| Model DDL | Typed edge and full-text definitions | Native endpoint/index contracts apply |
| Referential actions | `REFERENCES ... ON DELETE RESTRICT \| CASCADE \| SET NULL`; `CREATE EDGE TYPE ... ON DELETE RESTRICT \| CASCADE`. Cascaded deletes and nulling updates run through the ordinary row path: policies, triggers, provenance, conflict fences and the work budget apply to every affected row, and the whole delete is validated once | `ON UPDATE` is RESTRICT only; no SET DEFAULT, MATCH or deferred constraints. A cascade onto a row the session may not delete fails the statement. SET NULL needs nullable non-key columns. Referencing rows are found by collection scan |
| EXPLAIN | Supported SELECT description, including primary-key lookup and bounded join strategy rules | EXPLAIN ANALYZE and runtime cardinalities are not exposed as unrestricted diagnostics |
| Procedural SQL | Typed routines, CALL, and row-trigger definitions | Narrow CORE_SQL grammar (legacy KERNEL_SQL spelling accepted); no dynamic SQL, arbitrary I/O, definer rights or autonomous transactions |

CTEs with optional column lists, uncorrelated derived tables (`FROM (SELECT ...) AS alias`),
and `UNION [ALL]`, `INTERSECT`, `EXCEPT` are materialized once under the ordinary
row, byte and work budgets and compared by column position; NULLs are one value
in set operations. ORDER BY or LIMIT directly on a set operation is rejected:
wrap it in a derived table. Authorization, field denial and volatile provenance
apply inside each operand and are carried by the materialized rows. EXPLAIN
rejects these sources. Uncorrelated subquery expressions run once before
the outer statement binds; identical subquery text is evaluated once. Their
values keep row and relation provenance, an empty result keeps the subquery's
label, a scalar subquery with no row is NULL and with several rows is an error,
and `NOT IN` follows three-valued logic. A subquery that names a column of an
enclosing query is correlated: it is bound once, then executed once per
enclosing row with that row's readable field values, and follows the same rules
per row. A subquery nested deeper may name a column of any query around it; a
name resolves in its own query first, then outward to the nearest query that
has it, and a query that only passes such a reference inward runs once per row
of the query referenced. Its own columns shadow the enclosing ones; a denied enclosing field is
refused by name and is not passed to the subquery. Subqueries the WHERE clause
uses run for every source row, as every conjunct does; the others run only for
rows that pass it. In UPDATE and DELETE all of them run for every row of the
table before the first row changes, so a subquery in SET can report an error for
a row WHERE excludes, and none observes the statement's own writes. There is no
rewrite into a join and no reuse across equal outer values: cost is one inner
query per row, each free to use an index for `inner.column = outer.column`.
Parameter numbers above the supplied count are rejected before execution.
Under `WITH RECURSIVE`, a CTE written as `anchor UNION [ALL] step` whose step
reads the CTE is iterated: the anchor runs once without seeing the CTE, then the
step runs against the rows the previous round added until a round adds none.
`UNION` keeps each row once, so cyclic data terminates; `UNION ALL` keeps every
row, so cyclic data or an unbounded step ends at the row limit as a
`ResourceLimit` error, never as a truncated result. Every round is an ordinary
query under the caller's authorization, labels and budgets; work and rows are
charged, and `UNION` compares each new row with every kept row. A CTE under
`RECURSIVE` that never reads itself is evaluated once. The recursive body takes
no ORDER BY, LIMIT or nested WITH, and other set operators do not recurse;
restrictions some databases place on the step (one self-reference, no
aggregates) are not enforced: the step always reads the previous round's rows.
`SEARCH`, `CYCLE`, `INTERSECT ALL`,
`EXCEPT ALL`,
and PostgreSQL/COPY compatibility are not implemented.

`CAST(value AS type)` and `value::type` convert between INTEGER, TEXT, BOOLEAN,
DOUBLE and DECIMAL(p, s), and from text to JSON. A conversion is exact or the
statement fails, with one documented exception: a value with more fractional
digits than the target keeps is rounded half away from zero (decimal or double
to integer, decimal to a smaller scale). Text is parsed strictly: an optional
sign, digits and an optional fraction for numbers, `true` or `false` in any
case for booleans; surrounding whitespace, exponents and other spellings are
errors. Integers convert to boolean as zero or non-zero and booleans to integer
as 0 or 1. Results outside the target's range or decimal precision, and
non-finite doubles, are errors. NULL converts to NULL. A double converts to
decimal through its shortest decimal text. A UUID converts to and from its
canonical text (8-4-4-4-12 hexadecimal digits, written in lower case, read in
either). A timestamp is microseconds since 1970-01-01T00:00:00Z. It converts
to and from that integer, and to and from RFC 3339 text for years 0001 to
9999: written as `YYYY-MM-DDTHH:MM:SS[.ffffff]Z`; read with `T` or a space, an
optional time, up to six fractional digits and an optional `Z` or `+HH:MM`
offset, UTC when none is given. `TIMESTAMP '...'` is that cast.
`EXTRACT(field FROM ts)` returns an integer for YEAR, QUARTER, MONTH, DAY,
HOUR, MINUTE, SECOND (whole), MICROSECONDS (within the second), EPOCH (whole
seconds), DOW (0 is Sunday) and DOY; `DATE_TRUNC(unit, ts)` truncates to
second, minute, hour, day, week (Monday), month, quarter or year, all in UTC.
`NOW()` and `CURRENT_TIMESTAMP` return the wall clock, read once per transaction, and are accepted wherever an expression is, including CHECK constraints: such a constraint is checked against the clock at write time only. An INTERVAL is whole months plus microseconds (a day is always 86,400
seconds). It is written `INTERVAL '2 days'`, `INTERVAL '2' DAY` or as a cast of
text made of `<integer> <unit>` pairs (year, month, week, day, hour, minute,
second, millisecond, microsecond), is a column type, and reads back as such
text. A timestamp plus or minus an interval moves by the months on the UTC
calendar, clamping to the month's last day, then by the microseconds; the
difference of two timestamps is an interval of microseconds; intervals add,
subtract and multiply by an integer. Two intervals are equal when both parts
are, and order only when the months or the time parts are equal, since a
month has no fixed length; otherwise comparing them is an error. Intervals
have no order to key by, so declaring one as a primary key or index column is
refused. There is no fractional or `HH:MM:SS` interval text, no `YEAR TO MONTH`
qualifier. EXTRACT from an interval returns its parts as written (YEAR and
MONTH from the months; DAY, HOUR, MINUTE, SECOND and MICROSECOND from the
microseconds), never converting between the two; only EPOCH converts, to whole seconds with a
year as 365.25 days and a further month as 30. A DATE is a calendar day of years
0001 to 9999, written `YYYY-MM-DD`; a TIME is a time of day below 24 hours,
written `HH:MM:SS[.ffffff]`. Both are column types, key and index columns, and
are written `DATE '...'`, `TIME '...'` or as casts of that text; a timestamp
casts to its UTC day and time of day and a date to its midnight. A date plus
or minus an integer moves by days and stays within its range, two dates
subtract to a number of days, a date plus a time is a timestamp, and a date
plus or minus an interval is a timestamp. EXTRACT reads the calendar fields
of a date and the clock fields of a time; `CURRENT_DATE` is the UTC day of
`NOW()`. `TO_CHAR(value, pattern)` writes a timestamp, date or time with
`YYYY`, `MM`, `DD`, `HH24`, `MI`, `SS`, `MS`, `US`, quoted text and literal
characters, and fails for a part the value lacks; `Month`, `Mon`, `Day` and
`Dy` write the English month or weekday name in the case of the token, the
full names padded with blanks to nine characters. A time plus or minus an
interval moves around the clock and stays a time of day (the interval's
whole days and months do not change it), and two times subtract to an
interval. `timestamp AT TIME ZONE zone` returns the wall clock of that zone
as a timestamp, for `UTC`, `Z` or a fixed offset east of UTC written
`+05:30`, `+0530` or `-08` (at most 14 hours); the sign follows ISO 8601,
not the inverted POSIX reading PostgreSQL gives such text. Named zones such
as `Asia/Kolkata` are refused: there is no time-zone database. `TIME(6)` and
`TIMESTAMP(6)` name the stored precision. `TIME(p)` and `TIMESTAMP(p)` with p
from 0 to 5 keep p fractional-second digits: the core rounds a value, halves
away from zero, whenever it is assigned to such a column (SQL or native write,
also after a BEFORE trigger, and before the primary key is taken from the
row) and when it is cast to the type, and a value that is not rounded is
never valid for it. A time of day that would round up to 24:00:00 is an
error. Changing a column between `TIME`/`TIMESTAMP` precisions of the same
base type (`ALTER COLUMN ... SET DATA TYPE`, or a native AlterColumn with no
conversion) rounds the stored values to the new precision; rows that round
onto one primary key or unique value fail the whole change. An `ADD COLUMN`
backfill value is rounded like any assignment. Such a column is a
domain over its base type and a server that has them lists the feature
`time_precision`; an earlier build would not round. Precisions above 6 and
TIME WITH TIME ZONE are refused. There are no
leap seconds. Studio record forms take a DATE from a date picker, a TIME as
`HH:MM:SS[.ffffff]` and an INTERVAL as a tagged value, and result cells show
dates and times as text; these forms are covered by unit tests only, not by
a browser run. Servers with
these types list the features `interval` and `date_time` in their capabilities;
data containing such values is not readable by earlier builds. `TRY_CAST` and `SAFE_CAST` return NULL where the value
does not convert; an error in the operand or an unsupported target still
fails. `DECIMAL` or `NUMERIC` without precision converts to a decimal that
keeps the digits the value has. Bytes cast to text as `\x` followed by two
lower-case hexadecimal digits per byte, and that text (digits in either case)
casts back. `VARCHAR(n)` is text limited to n characters: as a column type a
longer value fails the write with a constraint error, and as a cast target a
longer result is an error, never a truncation. `CHAR(n)` is refused: besides
blank padding on write, SQL compares its values ignoring trailing blanks,
which text comparison here does not do, so it would be an approximation.
A cast to a domain converts to its base type and applies its check. Domain
checks may call `LENGTH`, `CHAR_LENGTH`, `ABS` and `SIGN` and no other
function, since they run on every write outside the work budget. `FORMAT` and casts to
or from arrays and files are not provided: supply those native types
through typed parameters.

Single-table SELECT chooses an exact lookup when its WHERE clause is a
conjunction of column comparisons (`=`, `<>`, `<`, `<=`, `>`, `>=` against a
type-exact literal or durable parameter, `IS NULL`, `IS NOT NULL`) and the
equalities cover every primary-key column or every column of a ready ordered
index. A unique index is preferred, then the widest key. AND evaluates both
operands, so a lookup is used only when no conjunct can raise an error on any
row; any function call, OR, column-to-column comparison, mixed numeric scale or
volatile parameter keeps the scan. The complete predicate is still evaluated on
returned rows. When no exact key applies, the longest equality prefix of a
ready ordered index is used, narrowed by `<`, `<=`, `>`, `>=` bounds on the
index column after it; at least a prefix or one bound must narrow the read.
Rows with NULL in any index column have no index entry, so such a range is
chosen only when every index column the predicate does not force non-null is
declared NOT NULL. Primary-key ranges and JSON-path indexes do not select an
index, and WHERE predicates of joined queries are not pushed into an index. An
INNER or LEFT join whose whole ON condition is one column equality, with the
inner table's column being its single-column primary key or a ready
single-column ordered index, reads the inner table by one lookup per distinct
outer key instead of scanning it. This applies only when there are 1 to 256
distinct non-NULL outer keys and each has exactly the inner column's type
(no float keys, no mixed decimal scales); otherwise the inner table is scanned
as before. The limit is a fixed number, not a cost estimate. SQL equality joins between
columns on opposite sides use a bounded hash lookup for compatible scalars,
including exact integer/decimal equality and signed floating zero. NULL never
matches NULL. Duplicate matches retain multiplicity. Expressions, JSON/arrays,
incompatible comparison families and oversized hash estimates retain the
nested-loop path. No general predicate pushdown or join reordering is claimed;
RIGHT joins, composite join keys and ON conditions with further conjuncts always
scan the inner table.

## Core types and native methods

| Surface | Current representation/behavior |
| --- | --- |
| Integers | Signed 64-bit values, checked operations |
| Decimals | Exact signed coefficient and explicit scale, at most 38 digits |
| Floats | Finite 64-bit values; indexed keys normalize negative zero |
| Text | Deterministic binary UTF-8 collation |
| Other scalars | Boolean, bytes, UUID, UTC timestamp in microseconds since 1970, interval of months and microseconds |
| Object-storage files | `OBJECT_STORAGE` SQL fields; inline bytes or immutable S3 references; commit-time uploads and authorized five-minute download URLs | 2 MiB per file; no file keys/indexes/ordering or nested file types; no cross-system atomic commit; [setup and retention](object-storage.md) |
| Composite values | Arrays, enum values, domain base types, untyped/schema-bound JSON |
| KV | Get/versioned get, put, insert, delete, range, CAS and labeled variants |
| JSON patch | Path-specific set/remove, final schema and policy validation, native protocol adapter |
| Transactions | Begin, commit, rollback, savepoint and rollback-to-savepoint |
| Authorization | Trusted session tenant, default-deny grants, row and field/path checks, revocation |
| Constraint probes | Filtered write grants require explicitly acknowledged `constraint_probe` permission |
| Copy | Separate volatile-export permission, insert-only durable chunks, explicit partial progress |

SQL NULL, JSON null and a missing JSON path are distinct. Scalar extraction
maps missing/JSON-null to SQL NULL according to the documented operation;
present incompatible typed extraction is an error. Validation does not coerce
numeric strings. Object containment is recursive subset matching. Array
containment is unordered and does not coerce a scalar into an array.

JSON paths support `$`, dotted object names, and numeric array indexes.
Wildcard and arbitrary path-language syntax are unsupported. JSON Schema
supports the published type/required/properties/additionalProperties/enum,
numeric bounds, array bounds/items, and bounded local-reference subset.
Unsupported validation keywords and remote references are rejected. Format is
annotation, not full format assertion. Full Draft 2020-12 conformance is not
claimed.

## Graph, search and routines

- Graph records carry typed endpoints; traversal uses collection-qualified
  identity, shared snapshot/policy checks, cycle suppression and work bounds.
  A bounded temporary adjacency map over the authorized edge scan avoids
  rescanning all edges at every frontier vertex. One-hop traversal stores only
  the starting vertex's candidates. The initial authorized scan remains.
  Weighted shortest path and general graph algorithms are deferred.
- Search scores with exact snapshot BM25 over authorized records. The query
  language has terms, `field:` scopes, `"phrases"`, `"phrases"~N` (the words in
  phrase order, spread over at most N more positions than the phrase has, N up
  to 16; never reordered, unlike Lucene's slop), `prefix*`, `wild?card*`,
  `fuzzy~` or `fuzzy~N` (0 to 2 single-character edits; unspecified grows with
  word length), `term^boost`, `AND`, `OR`, `NOT` and parentheses. `OR` binds
  loosest, then `AND` (also implied between adjacent terms), then `NOT`;
  `NOT a b` now means `(NOT a) AND b`. Nesting is bounded at 32.
  Each index names one analyzer, fixed for its life: `unicode_v1` (word split
  and lowercase, the default and the meaning of every older index), `folded_v1`
  (also strips accents) or `<language>_v1` for the 18 Snowball languages (stems,
  then folds). Prefix and wildcard terms are folded but not stemmed; fuzzy terms
  are compared in analyzed form. Per-index synonyms widen an exact word at query
  time and each alternative is scored as its own term. Wildcard and fuzzy terms
  read the field's term dictionary; that work is charged, not capped by a count.
  A structured request adds column filters (which narrow results without
  changing scoring statistics), term, range and fixed-width histogram counts and
  per-column statistics (count, minimum, maximum, exact sum) over all authorized
  matches, ordering by score or one column, paging by offset or continuation
  key, the total, and highlights as scalar-offset ranges into the stored text
  (words of a phrase are located individually). Counts are exact or the request
  fails on a bound: 1,000 hits per page, 16 facets, 1,000 buckets returned and
  10,000 distinct values per facet. A histogram buckets an integer or timestamp
  column by a positive interval given in the column's own unit; buckets start at
  multiples of the interval and only non-empty ones are returned. A sum that
  overflows fails the request; an average is left to the caller as sum over
  count. For a caller answered from postings, an equality, IN or range filter on
  a column with a ready single-column ordered index narrows the candidates
  before any record is read, when every filter value has exactly the column's
  type; every filter is still evaluated on the remaining matches, and filters
  on other columns, composite indexes and restricted callers are evaluated on
  the matches only. A suggest request returns up to 100 indexed terms that start
  with one typed word, optionally within one field of the index, with the number
  of the caller's authorized rows holding each, most rows first. Terms are in
  indexed form (lowercase; folded or stemmed where the analyzer does that) and
  the prefix is folded but never stemmed. A caller answered from postings reads
  the term dictionary; any other caller is answered from a scan of the rows it
  may read, so a term held only by hidden rows is never offered. More than
  10,000 distinct completions fails the request. Studio offers these as
  completions of the last word in the search box, and its search screen can
  request a summary per column and one fixed-width histogram over an integer or
  timestamp column; choosing a histogram bucket filters to that bucket's range.
  Each index also stores settings that apply to structured requests only; the
  plain search operation and SQL `SEARCH_MATCH`/`SEARCH_SCORE` never use them.
  Settings are query-time: an administrator replaces them with one operation
  that rewrites the catalog entry and no record or posting, and the defaults
  change nothing. They are: stored facets (values or fixed-width histogram, a
  size, and most-frequent or by-value order) that a request asks for as
  configured; typo tolerance for plain words (one edit from a minimum word
  length, default 4, two from a second, default 8, with fields and words that
  stay exact); a prefix mode that also matches the start of a longer word for
  the last word still being typed or for all words; ordered ranking rules (fewer
  edits, most important matching field, proximity, whole-word matches, BM25
  score) followed by custom ranking columns and the primary key; one hit per
  value of a distinct column; snippets (the run of N words of a field holding
  the most matches, with the matches inside it); and a default page size,
  highlight fields and sort column. A request that names no order follows the
  stored default sort, else the score; one that names the score gets the score.
  Explicit request fields override stored defaults. Tolerance
  and prefixes never apply to phrases, negated terms or words written with `*`,
  `?` or `~`; `word~0` keeps one word exact. A tolerant word reads the whole
  term dictionary of each field, charged and not capped by a count, exactly as
  `word~` does. Ranking signals are computed for every match from the hit's own
  indexed terms, so the order is the same on both search paths; a field sort
  overrides the rules. Proximity adds the smallest gap of each consecutive pair
  of query words on its own, capped at 8, so it can be lower than any single
  alignment of all the words reaches. With distinct, the total counts the hits
  kept while facets and statistics still count every matching row. A custom
  ranking or distinct column the caller may not read fails the request; asking
  for all configured facets leaves out the ones the caller may not read, and
  naming one is denied. Renaming a column a setting names renames it there, and
  such a column is a dependency of the index. An index may also search text
  one declared foreign key away, as a field named `alias.column`: the row an
  indexed row references, or every row that references it (the referencing
  columns then need an ordered index, and the foreign key must target a primary
  key between two collections of one storage policy). Such a field is scored,
  scoped (`alias.column:word`), highlighted and excerpted like an own field;
  for referencing rows the text is one value per line in primary-key order and
  phrases and proximity never span two rows. It is not a column: filters,
  facets, sorts, statistics, distinct and custom ranking reject it, and hits
  return only the indexed collection's own row. Every write to a related row
  re-derives the indexed rows it reaches in the same commit, without a trigger
  firing or a write grant on the indexed collection; an update of referenced
  text scans the indexed collection for referencing rows, and writers of rows
  under one indexed collection conflict with each other. A row may gather at
  most 256 referencing rows: the write that would add another is refused, as is
  creating the index over data already past it. Searching or suggesting on
  such an index needs read of the related collection without a row condition
  or masked path, of the related column and of the joining columns; otherwise
  the whole request is denied. Renaming or dropping a collection, column,
  foreign key or ordered index a relation names is refused until the index is
  dropped. Graph edges and more than one hop are not followed.
  Settings cannot be given in SQL
  `CREATE FULLTEXT INDEX`. Not provided: spelling suggestions
  ("did you mean"), an optional-words ranking rule, per-request typo or prefix
  overrides, multi-word synonyms, whole-phrase or popularity-ranked suggestions,
  per-field analyzers, index-time synonyms, nested aggregations, calendar
  (month, year, time-zone) histogram intervals, averages and percentiles,
  relevance models other than BM25, and Elasticsearch request compatibility.
  A caller who sees every row of the table unmodified is answered from stored
  postings: candidates come from posting sets, are confirmed by the same matcher,
  and are scored with document frequencies from posting sizes and field lengths
  from statistics maintained with the postings. Only the requested page is
  ordered and materialized. A row condition, a masked JSON path, a hidden key
  column, or a negation that no conjunction narrows keeps the exhaustive scan
  over the authorized subset, so restricted callers never receive tenant-wide
  statistics. Both paths return identical keys, scores and labels. SQL
  `SEARCH_MATCH`/`SEARCH_SCORE` evaluate one search per statement and reuse it
  per row until a row write or a changed control label.
- Routines support typed parameters/results, local values, conditions, bounded
  table iteration, calls, returns, safe errors and database mutations in their
  supported subset. SQL functions are read-only. Row triggers run in explicit
  deterministic order under invoker rights.
- No routine opcode can open arbitrary files, call a network service, or commit
  independently. The durable outbox is a normal pollable table; delivery is at
  least once and external consumers must deduplicate.

See `requirements.md` for incomplete gates and `evidence.md` for executed tests.

Metadata identifiers use ASCII letters, digits and underscores, at most 128
bytes. The traversal metadata field `__edge_id` is reserved. Ordered/JSON/text
index names are unique within a table. Range and search methods require access
to the key fields they expose. Hidden array paths use null placeholders in
projections; path removal cannot shift a hidden value into an allowed position.
Full replacements targeting restricted fields fail even if their guessed value
equals the stored value. Use path-specific patches for permitted JSON siblings.

`JSON_EXPAND(value,path)` returns an array for UNNEST; missing/JSON-null paths
produce an empty array. Present non-arrays fail. Source membership and absence
labels survive expansion. IN lowering is balanced and capped at 1,024 items.
AVG uses six additional decimal places and truncates toward zero.

## Schema file and generated client

Full description and limits: [schema-language.md](schema-language.md).

| Surface | Current behavior | Restriction |
| --- | --- | --- |
| Schema language | Models, enums, scalar and array types, `@id`/`@@id`, `@unique`/`@@unique`, ordered, JSON-path and full-text indexes, foreign-key relations with `onDelete`, graph edge models, namespaces, memory-only storage, column and collection name mapping | No syntax for hidden fields, bound JSON schemas, search synonyms, grants or policies; routines and triggers are written in the schema language but run on PostgreSQL only; other catalog types only as `Unsupported("…")`; source at most 1 MiB |
| `schema push` / `diff` | One transaction of ordinary wire operations: namespaces, index drops, new collections, one epoch-checked migration, new indexes; `diff` runs it and rolls back; renames through `@was`/`@@was`; added required fields backfilled from a literal or `now()` default | Administrator only; drops need `--accept-data-loss`; undeclared collections kept unless `--prune`; a type change converts no values and fails unless every stored value already fits; storage policy of an existing collection cannot change; blocking; no migration history or down migrations |
| `schema pull` | Catalog to schema text that plans nothing against the same database | Relation field and enum names are derived; client-side defaults are not recoverable; what the language cannot show is reported as notes |
| Defaults | `@default(uuid() \| now() \| literal)` applied by generated clients on create | Not stored in the catalog, so other writers and raw SQL do not get them |
| Generated Rust client (`generate`) | Typed models, conditions including relation quantifiers, ordering, paging, nested includes, create/update/upsert/delete with nested create, connect, disconnect and delete, bulk update and delete, count, aggregates, grouping, transactions, graph traversal, text search, JSON path patch | Typed reads return every scalar field (selection on the untyped API); cursor by primary key only; no `HAVING`; per-parent include limits applied in memory; one `INSERT` per record in `create_many`; conflicts returned, never retried |
| Generated TypeScript client (`generate --lang typescript`) | The same operations as the Rust client through option objects, over a dependency-free runtime that speaks the protocol itself: mutual TLS, framing, exact 64-bit and larger integers as `bigint`, parameterized SQL, transactions, `CommitUnknown` with the request ID | Node 22.18 or later, not run under Bun or Deno, no browser; one connection, operations queue, no pool or reconnect; fractional JSON numbers read as doubles; JSON `null` and SQL NULL both read as `null`; unpublished package; the Rust client's limits apply |
