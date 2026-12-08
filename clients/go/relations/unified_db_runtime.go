// udb:owned 2f959777fcaa1099 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// The runtime every generated Go client carries: typed tables, conditions and queries over
// pgx. `udb generate --lang go` writes it next to the generated models under their package name.
package relations

import (
	"context"
	"database/sql/driver"
	"errors"
	"fmt"
	"strconv"
	"strings"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
)

// Querier is what a client runs on: *pgxpool.Pool, *pgx.Conn and pgx.Tx all satisfy it.
type Querier interface {
	Query(ctx context.Context, sql string, args ...any) (pgx.Rows, error)
	Exec(ctx context.Context, sql string, args ...any) (pgconn.CommandTag, error)
	Begin(ctx context.Context) (pgx.Tx, error)
}

// InTenant runs fn in a transaction in which the tables of @@tenant models are that tenant's
// (schema t_<tenant>); shared tables are unchanged. The search path is set for that
// transaction only, so a pooled connection goes back to the pool without it. It fails when
// the tenant has no schema rather than letting PostgreSQL skip it and read shared tables.
func InTenant(ctx context.Context, q Querier, tenant string, fn func(*DB) error) error {
	valid := len(tenant) >= 1 && len(tenant) <= 40 && tenant[0] >= 'a' && tenant[0] <= 'z'
	for _, c := range tenant {
		valid = valid && (c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '_')
	}
	if !valid {
		return errors.New("tenant: use 1 to 40 lowercase letters, digits and underscores, starting with a letter")
	}
	tx, err := q.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	var exists bool
	if err := tx.QueryRow(ctx, "SELECT to_regnamespace($1) IS NOT NULL", "t_"+tenant).Scan(&exists); err != nil {
		return err
	}
	if !exists {
		return fmt.Errorf("tenant %s has no schema; create it with udb push --tenant %s", tenant, tenant)
	}
	if _, err := tx.Exec(ctx, "SELECT set_config('search_path', $1, true)", `"t_`+tenant+`", public`); err != nil {
		return err
	}
	if err := fn(New(tx)); err != nil {
		return err
	}
	return tx.Commit(ctx)
}

// mark stands for one argument inside a Cond until the statement is numbered.
const mark = "\x00"

// Cond is a condition over one table's columns. The zero Cond matches every row in a read;
// Update and Delete refuse it, so say All() to mean every row there.
type Cond struct {
	sql  string
	args []any
}

// All matches every row.
func All() Cond { return Cond{sql: "TRUE"} }

// Raw is a condition the typed columns cannot express. Write ? for each argument and ?? for
// a literal question mark. Values only ever travel as arguments, never inside the text.
func Raw(sql string, args ...any) Cond {
	sql = strings.ReplaceAll(sql, "??", "\x01")
	sql = strings.ReplaceAll(sql, "?", mark)
	return Cond{sql: strings.ReplaceAll(sql, "\x01", "?"), args: args}
}

func join(op string, a, b Cond) Cond {
	if a.sql == "" {
		return b
	}
	if b.sql == "" {
		return a
	}
	return Cond{sql: "(" + a.sql + " " + op + " " + b.sql + ")", args: append(append([]any{}, a.args...), b.args...)}
}

func (c Cond) And(other Cond) Cond { return join("AND", c, other) }
func (c Cond) Or(other Cond) Cond  { return join("OR", c, other) }

// Not inverts a condition. Not of the zero Cond is the zero Cond.
func Not(c Cond) Cond {
	if c.sql == "" {
		return c
	}
	return Cond{sql: "NOT (" + c.sql + ")", args: c.args}
}

// number replaces each mark with $n, starting after the `before` arguments already used.
func number(sql string, before int) string {
	var out strings.Builder
	for _, part := range strings.SplitAfter(sql, mark) {
		if strings.HasSuffix(part, mark) {
			before++
			out.WriteString(part[:len(part)-len(mark)] + "$" + strconv.Itoa(before))
		} else {
			out.WriteString(part)
		}
	}
	return out.String()
}

// Col is a column holding T. A nullable column still compares against T; see IsNull.
type Col[T any] struct{ name string }

func (c Col[T]) cmp(op string, v T) Cond {
	return Cond{sql: c.name + " " + op + " " + mark, args: []any{v}}
}
func (c Col[T]) Eq(v T) Cond   { return c.cmp("=", v) }
func (c Col[T]) Ne(v T) Cond   { return c.cmp("<>", v) }
func (c Col[T]) Lt(v T) Cond   { return c.cmp("<", v) }
func (c Col[T]) Lte(v T) Cond  { return c.cmp("<=", v) }
func (c Col[T]) Gt(v T) Cond   { return c.cmp(">", v) }
func (c Col[T]) Gte(v T) Cond  { return c.cmp(">=", v) }
func (c Col[T]) IsNull() Cond  { return Cond{sql: c.name + " IS NULL"} }
func (c Col[T]) NotNull() Cond { return Cond{sql: c.name + " IS NOT NULL"} }

// In matches any of the values; with none it matches nothing.
func (c Col[T]) In(values ...T) Cond {
	if len(values) == 0 {
		return Cond{sql: "FALSE"}
	}
	args := make([]any, len(values))
	for i, v := range values {
		args[i] = v
	}
	return Cond{sql: c.name + " IN (" + strings.TrimSuffix(strings.Repeat(mark+", ", len(values)), ", ") + ")", args: args}
}

// OrderBy is one ORDER BY term.
type OrderBy struct{ sql string }

func (c Col[T]) Asc() OrderBy  { return OrderBy{c.name + " ASC"} }
func (c Col[T]) Desc() OrderBy { return OrderBy{c.name + " DESC"} }

// Assign sets one column in an Update.
type Assign struct {
	sql string
	arg any
}

func (c Col[T]) Set(v T) Assign  { return Assign{sql: c.name + " = " + mark, arg: v} }
func (c Col[T]) SetNull() Assign { return Assign{sql: c.name + " = NULL"} }

// TextCol adds text matching. The pattern characters % and _ in the value match themselves.
type TextCol struct{ Col[string] }

var likeEscape = strings.NewReplacer(`\`, `\\`, `%`, `\%`, `_`, `\_`)

func (c TextCol) like(op, before, value, after string) Cond {
	return Cond{sql: c.name + " " + op + " " + mark, args: []any{before + likeEscape.Replace(value) + after}}
}
func (c TextCol) Contains(s string) Cond     { return c.like("LIKE", "%", s, "%") }
func (c TextCol) HasPrefix(s string) Cond    { return c.like("LIKE", "", s, "%") }
func (c TextCol) HasSuffix(s string) Cond    { return c.like("LIKE", "%", s, "") }
func (c TextCol) ContainsFold(s string) Cond { return c.like("ILIKE", "%", s, "%") }

// Vector is a pgvector value. It travels as the text pgvector reads, `[1,2.5,3]`.
type Vector []float32

func (v Vector) Value() (driver.Value, error) {
	if v == nil {
		return nil, nil
	}
	parts := make([]string, len(v))
	for i, n := range v {
		parts[i] = strconv.FormatFloat(float64(n), 'g', -1, 32)
	}
	return "[" + strings.Join(parts, ",") + "]", nil
}

func (v *Vector) Scan(src any) error {
	var text string
	switch s := src.(type) {
	case nil:
		*v = nil
		return nil
	case string:
		text = s
	case []byte:
		text = string(s)
	default:
		return fmt.Errorf("cannot read a vector from %T", src)
	}
	text = strings.TrimSpace(text)
	if len(text) < 2 || text[0] != '[' || text[len(text)-1] != ']' {
		return fmt.Errorf("not a vector: %q", text)
	}
	out := Vector{}
	for _, part := range strings.Split(text[1:len(text)-1], ",") {
		if strings.TrimSpace(part) == "" {
			continue
		}
		n, err := strconv.ParseFloat(strings.TrimSpace(part), 32)
		if err != nil {
			return fmt.Errorf("not a vector: %q", text)
		}
		out = append(out, float32(n))
	}
	*v = out
	return nil
}

// VectorCol is a Vector(n) column.
type VectorCol struct{ Col[Vector] }

// Metric is a vector distance.
type Metric string

const (
	Cosine Metric = "<=>"
	L2     Metric = "<->"
	// InnerProduct orders by negative inner product, as pgvector defines it.
	InnerProduct Metric = "<#>"
)

// Query selects rows for FindMany and FindFirst. Limit 0 means no limit.
type Query struct {
	Where   Cond
	OrderBy []OrderBy
	Limit   int
	Offset  int
}

// Hit is a full-text match and its ts_rank score.
type Hit[M any] struct {
	Record M
	Score  float64
}

// Near is a nearest-neighbor match and its distance.
type Near[M any] struct {
	Record   M
	Distance float64
}

type searchIndex struct {
	// The indexed tsvector expression, the text search configuration as a literal, and the
	// field weights in ts_rank's D, C, B, A order.
	document, config, weights string
}

// Table reads and writes one model's rows. C is the model's create input.
type Table[M any, C any] struct {
	q       Querier
	name    string
	columns []string
	key     []string
	dests   func(*M) []any
	insert  func(C) ([]string, []any)
	search  map[string]searchIndex
}

func (t Table[M, C]) list() string { return strings.Join(t.columns, ", ") }

// scanAll reads every row; with lead, the first output column is read into it per row.
func scanAll[M any](rows pgx.Rows, dests func(*M) []any, lead *[]float64) ([]M, error) {
	defer rows.Close()
	out := []M{}
	for rows.Next() {
		var record M
		targets := dests(&record)
		var first float64
		if lead != nil {
			targets = append([]any{&first}, targets...)
		}
		if err := rows.Scan(targets...); err != nil {
			return nil, err
		}
		out = append(out, record)
		if lead != nil {
			*lead = append(*lead, first)
		}
	}
	return out, rows.Err()
}

func queryAll[M any](ctx context.Context, q Querier, dests func(*M) []any, lead *[]float64, sql string, args ...any) ([]M, error) {
	rows, err := q.Query(ctx, sql, args...)
	if err != nil {
		return nil, err
	}
	return scanAll(rows, dests, lead)
}

// Create inserts one row and returns it as stored, with the database's defaults filled in.
func (t Table[M, C]) Create(ctx context.Context, input C) (M, error) {
	columns, values := t.insert(input)
	sql := "INSERT INTO " + t.name + " DEFAULT VALUES"
	if len(columns) > 0 {
		marks := strings.TrimSuffix(strings.Repeat(mark+", ", len(columns)), ", ")
		sql = "INSERT INTO " + t.name + " (" + strings.Join(columns, ", ") + ") VALUES (" + number(marks, 0) + ")"
	}
	rows, err := queryAll(ctx, t.q, t.dests, nil, sql+" RETURNING "+t.list(), values...)
	if err == nil && len(rows) != 1 {
		err = pgx.ErrNoRows
	}
	if err != nil {
		var zero M
		return zero, err
	}
	return rows[0], nil
}

// FindMany returns the rows a query selects.
func (t Table[M, C]) FindMany(ctx context.Context, query Query) ([]M, error) {
	if query.Limit < 0 || query.Offset < 0 {
		return nil, errors.New("limit and offset cannot be negative")
	}
	sql := "SELECT " + t.list() + " FROM " + t.name
	if query.Where.sql != "" {
		sql += " WHERE " + number(query.Where.sql, 0)
	}
	if len(query.OrderBy) > 0 {
		terms := make([]string, len(query.OrderBy))
		for i, order := range query.OrderBy {
			terms[i] = order.sql
		}
		sql += " ORDER BY " + strings.Join(terms, ", ")
	}
	if query.Limit > 0 {
		sql += " LIMIT " + strconv.Itoa(query.Limit)
	}
	if query.Offset > 0 {
		sql += " OFFSET " + strconv.Itoa(query.Offset)
	}
	return queryAll(ctx, t.q, t.dests, nil, sql, query.Where.args...)
}

// FindFirst returns the first row a query selects, or nil when there is none.
func (t Table[M, C]) FindFirst(ctx context.Context, query Query) (*M, error) {
	query.Limit = 1
	rows, err := t.FindMany(ctx, query)
	if err != nil || len(rows) == 0 {
		return nil, err
	}
	return &rows[0], nil
}

// Count returns how many rows match.
func (t Table[M, C]) Count(ctx context.Context, where Cond) (int64, error) {
	sql := "SELECT count(*) FROM " + t.name
	if where.sql != "" {
		sql += " WHERE " + number(where.sql, 0)
	}
	rows, err := t.q.Query(ctx, sql, where.args...)
	if err != nil {
		return 0, err
	}
	return pgx.CollectExactlyOneRow(rows, pgx.RowTo[int64])
}

var errNoCondition = errors.New("a condition is required; use All() to mean every row")

// Update changes the matching rows and returns them as stored.
func (t Table[M, C]) Update(ctx context.Context, where Cond, set ...Assign) ([]M, error) {
	if where.sql == "" {
		return nil, errNoCondition
	}
	if len(set) == 0 {
		return nil, errors.New("nothing to set")
	}
	terms, args := make([]string, len(set)), []any{}
	for i, assign := range set {
		terms[i] = assign.sql
		if strings.Contains(assign.sql, mark) {
			args = append(args, assign.arg)
		}
	}
	sql := number("UPDATE "+t.name+" SET "+strings.Join(terms, ", ")+" WHERE "+where.sql, 0)
	return queryAll(ctx, t.q, t.dests, nil, sql+" RETURNING "+t.list(), append(args, where.args...)...)
}

// Delete removes the matching rows and returns how many there were.
func (t Table[M, C]) Delete(ctx context.Context, where Cond) (int64, error) {
	if where.sql == "" {
		return 0, errNoCondition
	}
	tag, err := t.q.Exec(ctx, "DELETE FROM "+t.name+" WHERE "+number(where.sql, 0), where.args...)
	return tag.RowsAffected(), err
}

// Search returns full-text matches in one of the model's @@search indexes, best first. The
// text is PostgreSQL's web search syntax: words, "phrases", or, -word.
func (t Table[M, C]) Search(ctx context.Context, index, text string, limit int) ([]Hit[M], error) {
	found, ok := t.search[index]
	if !ok || limit < 1 {
		return nil, fmt.Errorf("search needs one of the model's index names and a limit above zero, got %q and %d", index, limit)
	}
	sql := "SELECT ts_rank('" + found.weights + "', (" + found.document + "), _udb_q)::float8, " + t.list() +
		" FROM " + t.name + ", websearch_to_tsquery(" + found.config + ", $1) _udb_q WHERE (" + found.document +
		") @@ _udb_q ORDER BY 1 DESC, " + strings.Join(t.key, ", ") + " LIMIT " + strconv.Itoa(limit)
	scores := []float64{}
	rows, err := queryAll(ctx, t.q, t.dests, &scores, sql, text)
	hits := make([]Hit[M], len(rows))
	for i, row := range rows {
		hits[i] = Hit[M]{Record: row, Score: scores[i]}
	}
	return hits, err
}

// Nearest returns the rows whose vector is nearest to `vector`, nearest first. Rows without a
// vector are never returned. Pass the zero Cond for no further condition.
func (t Table[M, C]) Nearest(ctx context.Context, column VectorCol, vector Vector, metric Metric, limit int, where Cond) ([]Near[M], error) {
	if metric != Cosine && metric != L2 && metric != InnerProduct {
		return nil, fmt.Errorf("unknown metric %q", string(metric))
	}
	if limit < 1 || vector == nil {
		return nil, errors.New("nearest needs a vector and a limit above zero")
	}
	sql := "SELECT (" + column.name + " " + string(metric) + " $1::vector)::float8, " + t.list() + " FROM " + t.name +
		" WHERE " + column.name + " IS NOT NULL"
	if where.sql != "" {
		sql += " AND " + number(where.sql, 1)
	}
	distances := []float64{}
	rows, err := queryAll(ctx, t.q, t.dests, &distances, sql+" ORDER BY 1 LIMIT "+strconv.Itoa(limit), append([]any{vector}, where.args...)...)
	near := make([]Near[M], len(rows))
	for i, row := range rows {
		near[i] = Near[M]{Record: row, Distance: distances[i]}
	}
	return near, err
}

// related matches rows whose `local` columns equal the `remote` columns of a row in `table`
// that satisfies cond; the zero Cond asks only that such a row exists. Rows with a NULL
// remote column are left out, so Not(...) of it means "no related row matches".
func related(local []string, table string, remote []string, cond Cond) Cond {
	sql := "(" + strings.Join(local, ", ") + ") IN (SELECT " + strings.Join(remote, ", ") + " FROM " + table +
		" WHERE " + strings.Join(remote, " IS NOT NULL AND ") + " IS NOT NULL"
	if cond.sql != "" {
		sql += " AND " + cond.sql
	}
	return Cond{sql: sql + ")", args: cond.args}
}

func first[T any](found []T) *T {
	if len(found) == 0 {
		return nil
	}
	value := found[0]
	return &value
}

// keyText is a map key for a relation key. Two keys get the same text only when every part
// has the same type and value: each part is written as its type, the length of its value and
// the value, so neither large integers nor text holding a separator can run together.
func keyText(key []any) string {
	var out strings.Builder
	for _, part := range key {
		value := fmt.Sprintf("%v", part)
		fmt.Fprintf(&out, "%T:%d:%s;", part, len(value), value)
	}
	return out.String()
}

// load fills one relation on every record with a single query per 500 distinct keys: the
// target rows whose `columns` equal a record's local key, in primary key order. local
// returns nil when the record's key holds a NULL, which relates it to nothing.
func load[R, T, C any](ctx context.Context, target Table[T, C], records []R, columns []string, local func(*R) []any, remote func(*T) []any, set func(*R, []T)) error {
	text := keyText
	keys, seen := [][]any{}, map[string]bool{}
	for i := range records {
		if key := local(&records[i]); key != nil && !seen[text(key)] {
			seen[text(key)] = true
			keys = append(keys, key)
		}
	}
	row := "(" + strings.TrimSuffix(strings.Repeat(mark+", ", len(columns)), ", ") + ")"
	found := map[string][]T{}
	for start := 0; start < len(keys); start += 500 {
		chunk := keys[start:min(start+500, len(keys))]
		where := Cond{sql: "(" + strings.Join(columns, ", ") + ") IN (" + strings.TrimSuffix(strings.Repeat(row+", ", len(chunk)), ", ") + ")"}
		for _, key := range chunk {
			where.args = append(where.args, key...)
		}
		rows, err := target.FindMany(ctx, Query{Where: where, OrderBy: []OrderBy{{strings.Join(target.key, ", ")}}})
		if err != nil {
			return err
		}
		for i := range rows {
			key := text(remote(&rows[i]))
			found[key] = append(found[key], rows[i])
		}
	}
	for i := range records {
		match := []T{}
		if key := local(&records[i]); key != nil {
			match = append(match, found[text(key)]...)
		}
		set(&records[i], match)
	}
	return nil
}
