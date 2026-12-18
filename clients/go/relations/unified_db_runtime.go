// udb:owned 4c6b1bc835cfc9e5 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// The runtime every generated Go client runs on: typed tables, conditions and queries over
// database/sql, so the package imports only the standard library. Pick any PostgreSQL driver
// in your own main package, such as github.com/jackc/pgx/v5/stdlib ("pgx") or
// github.com/lib/pq ("postgres"), and pass the *sql.DB to New.
package relations

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Querier is what a client runs on: *sql.DB, *sql.Conn and *sql.Tx all satisfy it.
type Querier interface {
	QueryContext(ctx context.Context, query string, args ...any) (*sql.Rows, error)
	ExecContext(ctx context.Context, query string, args ...any) (sql.Result, error)
}

// beginner is a Querier that can start a transaction: *sql.DB and *sql.Conn.
type beginner interface {
	BeginTx(ctx context.Context, opts *sql.TxOptions) (*sql.Tx, error)
}

// inTx runs fn in a transaction at REPEATABLE READ: committed if it returns nil, rolled back
// otherwise. Inside a transaction already, fn runs in a savepoint of it.
func inTx(ctx context.Context, q Querier, fn func(Querier) error) error {
	if b, ok := q.(beginner); ok {
		tx, err := b.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
		if err != nil {
			return err
		}
		if err := fn(tx); err != nil {
			_ = tx.Rollback()
			return err
		}
		return tx.Commit()
	}
	if _, err := q.ExecContext(ctx, "SAVEPOINT udb_tx"); err != nil {
		return err
	}
	if err := fn(q); err != nil {
		_, _ = q.ExecContext(ctx, "ROLLBACK TO SAVEPOINT udb_tx")
		return err
	}
	_, err := q.ExecContext(ctx, "RELEASE SAVEPOINT udb_tx")
	return err
}

// inReadTx runs fn in a transaction that only reads, at REPEATABLE READ: one snapshot, and
// the server refuses any write in it (SQLSTATE 25006), so a write fails and is made
// nowhere. It is rolled back at the end: there is nothing to commit.
func inReadTx(ctx context.Context, q Querier, fn func(Querier) error) error {
	b, ok := q.(beginner)
	if !ok {
		return errors.New("Read runs its own transaction: call it on a client over a *sql.DB or *sql.Conn, not inside Tx")
	}
	tx, err := b.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead, ReadOnly: true})
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	return fn(tx)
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
	return inTx(ctx, q, func(tx Querier) error {
		exists, err := queryOne[bool](ctx, tx, "SELECT to_regnamespace($1) IS NOT NULL", "t_"+tenant)
		if err != nil {
			return err
		}
		if exists == nil || !*exists {
			return fmt.Errorf("tenant %s has no schema; create it with udb push --tenant %s", tenant, tenant)
		}
		if err := exec(ctx, tx, "SELECT set_config('search_path', $1, true)", `"t_`+tenant+`", public`); err != nil {
			return err
		}
		return fn(New(tx))
	})
}

// asRole runs fn in a transaction as a role, one of roles, with each setting (name, value) set
// for that transaction only, so the database's rules for that role decide what fn sees and
// changes. resolve says which role and settings; it runs first, in the same transaction and as
// the program's own login, so it may read the row a user's role comes from. It needs a *sql.DB
// or *sql.Conn: inside an open transaction the role would outlast fn.
//
// With read set, the transaction only reads and runs on read, a standby or the primary.
// When lookup says resolve reads a row, it does so on q, the primary, first and in a
// transaction of its own: on a standby a role just taken away would go on applying for as
// long as the standby is behind.
//
// spread says a model of the schema is spread over Citus nodes: the settings are then set so
// that they reach the workers (see enterRole).
func asRole(ctx context.Context, q, read Querier, lookup bool, at string, spread bool, roles []string, resolve func(*DB) (string, [][2]string, error), fn func(*DB) error) error {
	if _, ok := q.(beginner); !ok {
		return errors.New("As runs its own transaction: call it on a client over a *sql.DB or *sql.Conn, not inside Tx")
	}
	if read == nil {
		return inTx(ctx, q, func(tx Querier) error {
			role, settings, err := resolve(New(tx))
			if err != nil {
				return err
			}
			return enterRole(ctx, tx, at, spread, roles, role, settings, fn)
		})
	}
	var role string
	var settings [][2]string
	var err error
	if lookup {
		err = inReadTx(ctx, q, func(tx Querier) error {
			role, settings, err = resolve(New(tx))
			return err
		})
	} else {
		role, settings, err = resolve(nil)
	}
	if err != nil {
		return err
	}
	return inReadTx(ctx, read, func(tx Querier) error {
		return enterRole(ctx, tx, at, spread, roles, role, settings, fn)
	})
}

// enterRole switches tx to role with its settings and runs fn on it.
func enterRole(ctx context.Context, tx Querier, at string, spread bool, roles []string, role string, settings [][2]string, fn func(*DB) error) error {
	known := false
	for _, r := range roles {
		known = known || r == role
	}
	if !known {
		return fmt.Errorf("%q is not a role of the schema", role)
	}
	// at is the schema's `rules`: "client" makes no database roles, so the client alone
	// applies the role's rules; "both" switches role and checks too.
	if at != "client" {
		if err := exec(ctx, tx, `SET LOCAL ROLE "`+strings.ReplaceAll(role, `"`, `""`)+`"`); err != nil {
			return err
		}
	}
	if spread && len(settings) > 0 {
		// With tables spread over Citus nodes, a statement runs in the workers' own sessions,
		// which a set_config on this one does not reach: the rules would read no auth value
		// there and match nothing. Citus carries SET LOCAL to them while
		// citus.propagate_set_commands is 'local'. SET takes no arguments, so each value is
		// written as a string in which a quote and a backslash stand for themselves. The
		// role, set before, is not carried.
		statements := []string{"SET LOCAL citus.propagate_set_commands TO 'local'"}
		for _, s := range settings {
			plain := s[0] != "" && strings.Trim(s[0], "abcdefghijklmnopqrstuvwxyz0123456789._") == ""
			if !plain || strings.ContainsRune(s[1], 0) {
				return fmt.Errorf("%q cannot name or hold an auth value", s[0])
			}
			value := strings.ReplaceAll(strings.ReplaceAll(s[1], `\`, `\\`), "'", "''")
			statements = append(statements, "SET LOCAL "+s[0]+" = E'"+value+"'")
		}
		for _, statement := range append(statements, "SET LOCAL citus.propagate_set_commands TO 'none'") {
			if err := exec(ctx, tx, statement); err != nil {
				return err
			}
		}
	} else if len(settings) > 0 {
		// Every setting in one statement: one round trip, however many there are.
		calls, args := make([]string, len(settings)), make([]any, 0, 2*len(settings))
		for i, s := range settings {
			calls[i] = fmt.Sprintf("set_config($%d, $%d, true)", 2*i+1, 2*i+2)
			args = append(args, s[0], s[1])
		}
		if err := exec(ctx, tx, "SELECT "+strings.Join(calls, ", "), args...); err != nil {
			return err
		}
	}
	db := New(tx)
	if at != "database" {
		db = db.checkedAs(role)
	}
	return fn(db)
}

// authText is an auth value in the text form PostgreSQL reads it back from a setting.
func authText(v any) string {
	if t, ok := v.(time.Time); ok {
		return t.UTC().Format(time.RFC3339Nano)
	}
	return fmt.Sprint(v)
}

// SQLState is the five-character SQLSTATE of a database error, such as 23505 for a unique
// violation, or "" when err is not one. Both pgx and lib/pq errors carry it.
func SQLState(err error) string {
	var coded interface{ SQLState() string }
	if errors.As(err, &coded) {
		return coded.SQLState()
	}
	return ""
}

// text reads a value a driver returns in PostgreSQL's text form.
func text(src any, what string) (string, error) {
	switch s := src.(type) {
	case string:
		return s, nil
	case []byte:
		return string(s), nil
	}
	return "", fmt.Errorf("cannot read %s from %T", what, src)
}

// Decimal is a numeric value as PostgreSQL writes it, such as "12.50": exact, never a float.
type Decimal string

func (d *Decimal) Scan(src any) error {
	s, err := text(src, "a decimal")
	*d = Decimal(s)
	return err
}
func (d Decimal) Value() (driver.Value, error) { return string(d), nil }

// TimeOfDay is a time without a date, as PostgreSQL writes it: "15:04:05.999999".
type TimeOfDay string

func (t *TimeOfDay) Scan(src any) error {
	if at, ok := src.(time.Time); ok {
		*t = TimeOfDay(at.Format("15:04:05.999999"))
		return nil
	}
	s, err := text(src, "a time of day")
	*t = TimeOfDay(s)
	return err
}
func (t TimeOfDay) Value() (driver.Value, error) { return string(t), nil }

// Interval is a duration as PostgreSQL writes it in the session's interval style, such as
// "1 day 02:00:00"; written back, PostgreSQL reads any of its styles.
type Interval string

func (i *Interval) Scan(src any) error {
	s, err := text(src, "an interval")
	*i = Interval(s)
	return err
}
func (i Interval) Value() (driver.Value, error) { return string(i), nil }

// jsonScanner reads a JSON column into the value p points at; NULL leaves its zero value.
type jsonScanner struct{ p any }

func (j jsonScanner) Scan(src any) error {
	if src == nil {
		v := reflect.ValueOf(j.p).Elem()
		v.Set(reflect.Zero(v.Type()))
		return nil
	}
	s, err := text(src, "JSON")
	if err != nil {
		return err
	}
	return json.Unmarshal([]byte(s), j.p)
}

// scanJSON reads a JSON column, such as one of a declared type, into *p.
func scanJSON[T any](p *T) sql.Scanner { return jsonScanner{p} }

// arrayScanner reads a PostgreSQL array into the slice p points at; NULL is a nil slice.
type arrayScanner struct{ p reflect.Value }

func (a arrayScanner) Scan(src any) error {
	slice := a.p.Elem()
	if src == nil {
		slice.Set(reflect.Zero(slice.Type()))
		return nil
	}
	s, err := text(src, "an array")
	if err != nil {
		return err
	}
	items, err := parseArray(s)
	if err != nil {
		return err
	}
	return setElements(slice, items)
}

// scanArray reads an array column into *p.
func scanArray[T any](p *[]T) sql.Scanner { return arrayScanner{reflect.ValueOf(p)} }

// parseArray reads a PostgreSQL array literal such as {1,"a b",NULL,{2,3}}: each element is
// a string, nil for NULL, or a nested []any.
func parseArray(s string) ([]any, error) {
	bad := fmt.Errorf("cannot read array %q", s)
	if strings.HasPrefix(s, "[") { // [1:2]={...} names explicit bounds
		s = s[strings.IndexByte(s, '=')+1:]
	}
	i := 0
	var list func() ([]any, error)
	list = func() ([]any, error) {
		if i >= len(s) || s[i] != '{' {
			return nil, bad
		}
		i++
		out := []any{}
		if i < len(s) && s[i] == '}' {
			i++
			return out, nil
		}
		for {
			switch {
			case i < len(s) && s[i] == '{':
				inner, err := list()
				if err != nil {
					return nil, err
				}
				out = append(out, inner)
			case i < len(s) && s[i] == '"':
				var b strings.Builder
				for i++; ; i++ {
					if i >= len(s) {
						return nil, bad
					}
					if s[i] == '"' {
						break
					}
					if s[i] == '\\' {
						i++
						if i >= len(s) {
							return nil, bad
						}
					}
					b.WriteByte(s[i])
				}
				i++
				out = append(out, b.String())
			default:
				end := strings.IndexAny(s[i:], ",}")
				if end < 0 {
					return nil, bad
				}
				if item := s[i : i+end]; item == "NULL" {
					out = append(out, nil)
				} else {
					out = append(out, item)
				}
				i += end
			}
			if i >= len(s) {
				return nil, bad
			}
			i++
			if s[i-1] == '}' {
				return out, nil
			}
			if s[i-1] != ',' {
				return nil, bad
			}
		}
	}
	out, err := list()
	if err == nil && i != len(s) {
		err = bad
	}
	return out, err
}

var timeType = reflect.TypeOf(time.Time{})

// setElements fills a slice from array elements in PostgreSQL's text form.
func setElements(slice reflect.Value, items []any) error {
	out := reflect.MakeSlice(slice.Type(), len(items), len(items))
	for i, item := range items {
		if err := setElement(out.Index(i), item); err != nil {
			return err
		}
	}
	slice.Set(out)
	return nil
}

func setElement(v reflect.Value, item any) error {
	if item == nil {
		v.Set(reflect.Zero(v.Type()))
		return nil
	}
	if v.Kind() == reflect.Pointer {
		v.Set(reflect.New(v.Type().Elem()))
		return setElement(v.Elem(), item)
	}
	if nested, ok := item.([]any); ok {
		if v.Kind() != reflect.Slice {
			return fmt.Errorf("a nested array cannot be read into %s", v.Type())
		}
		return setElements(v, nested)
	}
	s := item.(string)
	if scanner, ok := v.Addr().Interface().(sql.Scanner); ok {
		return scanner.Scan(s)
	}
	switch {
	case v.Type() == rawJSON:
		v.SetBytes([]byte(s))
		return nil
	case v.Type() == timeType:
		for _, layout := range []string{"2006-01-02 15:04:05.999999Z07", "2006-01-02 15:04:05.999999Z07:00", "2006-01-02 15:04:05.999999", "2006-01-02"} {
			if at, err := time.Parse(layout, s); err == nil {
				v.Set(reflect.ValueOf(at))
				return nil
			}
		}
		return fmt.Errorf("cannot read time %q", s)
	case v.Kind() == reflect.Slice && v.Type().Elem().Kind() == reflect.Uint8: // bytea, \x hex
		b, err := hexBytes(s)
		v.SetBytes(b)
		return err
	}
	switch v.Kind() {
	case reflect.String:
		v.SetString(s)
	case reflect.Bool:
		v.SetBool(s == "t" || s == "true")
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		n, err := strconv.ParseInt(s, 10, 64)
		if err != nil {
			return err
		}
		v.SetInt(n)
	case reflect.Float32, reflect.Float64:
		n, err := strconv.ParseFloat(s, 64)
		if err != nil {
			return err
		}
		v.SetFloat(n)
	default:
		return fmt.Errorf("cannot read an array element into %s", v.Type())
	}
	return nil
}

func hexBytes(s string) ([]byte, error) {
	if !strings.HasPrefix(s, `\x`) || len(s)%2 != 0 {
		return nil, fmt.Errorf("cannot read bytes %q", s)
	}
	out := make([]byte, (len(s)-2)/2)
	for i := range out {
		n, err := strconv.ParseUint(s[2+2*i:4+2*i], 16, 8)
		if err != nil {
			return nil, fmt.Errorf("cannot read bytes %q", s)
		}
		out[i] = byte(n)
	}
	return out, nil
}

var rawJSON = reflect.TypeOf(json.RawMessage{})

// arg makes a value something every driver sends the same way: a declared type (a struct or
// map) as its JSON text, a slice other than bytes as a PostgreSQL array literal (or JSON when
// its elements are declared types), json.RawMessage as text. Anything else is left alone.
func arg(value any) (any, error) {
	if value == nil {
		return nil, nil
	}
	if _, ok := value.(driver.Valuer); ok {
		return value, nil
	}
	v := reflect.ValueOf(value)
	for v.Kind() == reflect.Pointer {
		if v.IsNil() {
			return nil, nil
		}
		v = v.Elem()
	}
	if valuer, ok := v.Interface().(driver.Valuer); ok {
		return valuer, nil
	}
	switch {
	case v.Type() == rawJSON:
		return string(v.Bytes()), nil
	case v.Type() == timeType:
		return v.Interface(), nil
	case v.Kind() == reflect.Struct || v.Kind() == reflect.Map || (v.Kind() == reflect.Slice && jsonElements(v.Type())):
		out, err := json.Marshal(v.Interface())
		return string(out), err
	case v.Kind() == reflect.Slice && v.Type().Elem().Kind() != reflect.Uint8:
		if v.IsNil() {
			return nil, nil
		}
		return arrayLiteral(v)
	}
	return v.Interface(), nil
}

// jsonElements reports whether a slice type's elements, at any depth, are declared types.
func jsonElements(t reflect.Type) bool {
	for t.Kind() == reflect.Slice || t.Kind() == reflect.Pointer {
		t = t.Elem()
	}
	return (t.Kind() == reflect.Struct && t != timeType) || t.Kind() == reflect.Map
}

func arrayLiteral(v reflect.Value) (string, error) {
	parts := make([]string, v.Len())
	for i := range parts {
		item := v.Index(i)
		for item.Kind() == reflect.Pointer && !item.IsNil() {
			item = item.Elem()
		}
		switch {
		case item.Kind() == reflect.Pointer || (item.Kind() == reflect.Slice && item.IsNil() && item.Type().Elem().Kind() != reflect.Uint8):
			parts[i] = "NULL"
		case item.Kind() == reflect.Slice && item.Type().Elem().Kind() != reflect.Uint8:
			inner, err := arrayLiteral(item)
			if err != nil {
				return "", err
			}
			parts[i] = inner
		default:
			var s string
			switch x := item.Interface().(type) {
			case json.RawMessage:
				s = string(x)
			case time.Time:
				s = x.UTC().Format("2006-01-02 15:04:05.999999Z07:00")
			case []byte:
				s = fmt.Sprintf(`\x%x`, x)
			case driver.Valuer:
				value, err := x.Value()
				if err != nil {
					return "", err
				}
				s = fmt.Sprint(value)
			default:
				s = fmt.Sprint(x)
			}
			parts[i] = `"` + strings.NewReplacer(`\`, `\\`, `"`, `\"`).Replace(s) + `"`
		}
	}
	return "{" + strings.Join(parts, ",") + "}", nil
}

func args(values []any) ([]any, error) {
	out := make([]any, len(values))
	for i, value := range values {
		converted, err := arg(value)
		if err != nil {
			return nil, err
		}
		out[i] = converted
	}
	return out, nil
}

// query runs a statement with its arguments made portable by arg.
func query(ctx context.Context, q Querier, sql string, values ...any) (*sql.Rows, error) {
	values, err := args(values)
	if err != nil {
		return nil, err
	}
	return q.QueryContext(ctx, sql, values...)
}

// exec runs a statement that returns no rows.
func exec(ctx context.Context, q Querier, sql string, values ...any) error {
	_, err := execResult(ctx, q, sql, values...)
	return err
}

func execResult(ctx context.Context, q Querier, sql string, values ...any) (sql.Result, error) {
	values, err := args(values)
	if err != nil {
		return nil, err
	}
	return q.ExecContext(ctx, sql, values...)
}

// queryOne reads the single value of a statement that returns one row; nil when it is NULL.
func queryOne[T any](ctx context.Context, q Querier, sql string, values ...any) (*T, error) {
	rows, err := query(ctx, q, sql, values...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	if !rows.Next() {
		if err := rows.Err(); err != nil {
			return nil, err
		}
		return nil, errors.New("the statement returned no row")
	}
	var out *T
	if err := rows.Scan(&out); err != nil {
		return nil, err
	}
	return out, rows.Close()
}

// Route says where the last read that could go to a standby went. Target is "primary" or
// "standby"; Standby names it; Pinned says why a read stayed on the primary: "after-write"
// (no standby shows this client's last write yet), "lag" (none is within its bound) or
// "standby-error".
type Route struct {
	Target  string
	Standby string
	Pinned  string
}

// standbyConn is a standby a client may read from.
type standbyConn struct {
	name string
	q    Querier
	// lag bounds how far behind the primary a read from it may be.
	lag time.Duration
	// freshUntil is until when its last check holds; mustSee, when set, is the primary's
	// position after this client's last write: nothing older is read from it.
	freshUntil time.Time
	mustSee    string
}

// router sends reads outside a transaction to a standby and keeps everything else on the
// primary. A client never reads from a standby anything older than its own last write:
// after a write the primary's position is taken, and a standby is used only once it has
// replayed up to it. Otherwise a standby must have replayed the position the primary had
// its lag ago; that is asked at most once a second per standby, so a read may be up to one
// second staler than the bound.
type router struct {
	mu       sync.Mutex
	primary  Querier
	standbys []*standbyConn
	turn     int
	written  bool
	samples  []positionSample
	last     Route
}

type positionSample struct {
	at  time.Time
	lsn string
}

// newRouter checks that primary is the primary and every standby given is one, so that a
// miswired address is refused before any call. A standby whose Querier is nil is left out.
func newRouter(ctx context.Context, primary Querier, standbys []standbyConn) (*router, error) {
	if _, ok := primary.(beginner); !ok {
		return nil, errors.New("Route needs a client over a *sql.DB or *sql.Conn")
	}
	recovering := func(q Querier) (bool, error) {
		found, err := queryOne[bool](ctx, q, "SELECT pg_is_in_recovery()")
		return found != nil && *found, err
	}
	if standby, err := recovering(primary); err != nil || standby {
		return nil, errors.Join(err, errors.New("the client's own connection is a standby: it must be the primary"))
	}
	r := &router{primary: primary, last: Route{Target: "primary"}}
	for i := range standbys {
		s := standbys[i]
		if s.q == nil {
			continue
		}
		if standby, err := recovering(s.q); err != nil || !standby {
			return nil, errors.Join(err, fmt.Errorf("%s is not a standby: it is not in recovery", s.name))
		}
		r.standbys = append(r.standbys, &s)
	}
	return r, nil
}

// tracked is the primary as everything but a routed read uses it. Whatever is sent through
// it may have written, so the next routed read checks a standby against the primary's
// position first. Marking a statement that only read costs that check and nothing else.
type tracked struct{ r *router }

func (t tracked) wrote() {
	t.r.mu.Lock()
	t.r.written = true
	t.r.mu.Unlock()
}
func (t tracked) QueryContext(ctx context.Context, query string, args ...any) (*sql.Rows, error) {
	t.wrote()
	return t.r.primary.QueryContext(ctx, query, args...)
}
func (t tracked) ExecContext(ctx context.Context, query string, args ...any) (sql.Result, error) {
	t.wrote()
	return t.r.primary.ExecContext(ctx, query, args...)
}
func (t tracked) BeginTx(ctx context.Context, opts *sql.TxOptions) (*sql.Tx, error) {
	t.wrote()
	return t.r.primary.(beginner).BeginTx(ctx, opts)
}

// pick gives the standby the next read may use, or nil: then it runs on the primary.
func (r *router) pick(ctx context.Context) *standbyConn {
	r.mu.Lock()
	defer r.mu.Unlock()
	now := time.Now()
	position := func() (string, bool) {
		lsn, err := queryOne[string](ctx, r.primary, "SELECT pg_current_wal_lsn()::text")
		if err != nil || lsn == nil {
			return "", false
		}
		r.samples = append(r.samples, positionSample{now, *lsn})
		return *lsn, true
	}
	if r.written {
		lsn, ok := position()
		if !ok {
			r.last = Route{Target: "primary", Pinned: "standby-error"}
			return nil
		}
		for _, s := range r.standbys {
			s.mustSee = lsn
		}
		r.written = false
	}
	pinned := "lag"
	for i := range r.standbys {
		at := (r.turn + i) % len(r.standbys)
		s := r.standbys[at]
		use := func() *standbyConn {
			r.turn = (at + 1) % len(r.standbys)
			r.last = Route{Target: "standby", Standby: s.name}
			return s
		}
		if s.mustSee == "" && s.freshUntil.After(now) {
			return use()
		}
		bound := s.mustSee
		if bound == "" {
			if len(r.samples) == 0 || !r.samples[len(r.samples)-1].at.After(now.Add(-time.Second)) {
				if _, ok := position(); !ok {
					pinned = "standby-error"
					continue
				}
				// Keep what the longest bound needs, and one sample older than that.
				longest := time.Duration(0)
				for _, each := range r.standbys {
					longest = max(longest, each.lag)
				}
				for len(r.samples) > 1 && r.samples[1].at.Before(now.Add(-longest-2*time.Second)) {
					r.samples = r.samples[1:]
				}
			}
			// The newest position at least lag old. Before one exists the oldest known
			// position stands in: it is stricter, never looser.
			bound = r.samples[0].lsn
			for _, sample := range r.samples {
				if !sample.at.After(now.Add(-s.lag)) {
					bound = sample.lsn
				}
			}
		}
		reached, err := queryOne[bool](ctx, s.q, "SELECT pg_last_wal_replay_lsn() >= $1::pg_lsn", bound)
		switch {
		case err != nil:
			pinned = "standby-error"
		case reached != nil && *reached:
			s.mustSee, s.freshUntil = "", now.Add(time.Second)
			return use()
		case s.mustSee != "":
			pinned = "after-write"
		}
		s.freshUntil = time.Time{}
	}
	r.last = Route{Target: "primary", Pinned: pinned}
	return nil
}

// reader gives the connection a transaction that only reads runs on: a standby the next
// read may use, else the primary itself, not marked as written to.
func (r *router) reader(ctx context.Context) Querier {
	if s := r.pick(ctx); s != nil {
		return s.q
	}
	return r.primary
}

// read runs a read on a standby when one may serve it, else on the primary. A standby that
// fails it (it cancelled the query to replay, or is gone) is retried once on the primary,
// which is safe because nothing was written.
func (r *router) read(ctx context.Context, read func(q Querier) error) error {
	s := r.pick(ctx)
	if s == nil {
		return read(r.primary)
	}
	if err := read(s.q); err != nil {
		r.mu.Lock()
		s.freshUntil, r.last = time.Time{}, Route{Target: "primary", Pinned: "standby-error"}
		r.mu.Unlock()
		return read(r.primary)
	}
	return nil
}

// ClusterStatus is what a server reports of its replication, and how that differs from the
// schema's cluster block: the reading of DB.Cluster, udb stats --json and udb cluster check.
// No address, host or connection string is in it.
type ClusterStatus struct {
	// Role is "primary" or "standby"; Position the write position of a primary, the replay
	// position of a standby.
	Role     string  `json:"role"`
	Position *string `json:"position"`
	// Visible says whether the role may read other sessions' statistics. Without that no
	// standby is reported as missing.
	Visible                 bool   `json:"visible"`
	SynchronousCommit       string `json:"synchronous_commit"`
	SynchronousStandbyNames string `json:"synchronous_standby_names"`
	Standbys                []struct {
		Name             string   `json:"name"`
		State            string   `json:"state"`
		Sync             string   `json:"sync"`
		LagBytes         *int64   `json:"lag_bytes"`
		WriteLagSeconds  *float64 `json:"write_lag_seconds"`
		FlushLagSeconds  *float64 `json:"flush_lag_seconds"`
		ReplayLagSeconds *float64 `json:"replay_lag_seconds"`
		// From the schema: its slot, whether it is within its lag, whether clients may read from it.
		Slot      *string `json:"slot"`
		WithinLag *bool   `json:"within_lag"`
		Routed    bool    `json:"routed"`
		Declared  bool    `json:"declared"`
		Connected bool    `json:"connected"`
	} `json:"standbys"`
	Slots []struct {
		Name          string  `json:"name"`
		Kind          string  `json:"kind"`
		Active        bool    `json:"active"`
		WalStatus     *string `json:"wal_status"`
		RetainedBytes *int64  `json:"retained_bytes"`
		Declared      bool    `json:"declared"`
	} `json:"slots"`
	// Settings are the declared parameters, with what the server holds for each.
	Settings []struct {
		Scope          string  `json:"scope"`
		Name           string  `json:"name"`
		Set            string  `json:"set"`
		Held           *string `json:"held"`
		Same           bool    `json:"same"`
		Known          bool    `json:"known"`
		PendingRestart bool    `json:"pending_restart"`
		Context        *string `json:"context"`
	} `json:"settings"`
	Publications []struct {
		Name     string   `json:"name"`
		Tables   []string `json:"tables"`
		Declared bool     `json:"declared"`
		Managed  bool     `json:"managed"`
	} `json:"publications"`
	// Subscriptions are what this database receives by logical replication; Running is false
	// when a subscription's worker has stopped.
	Subscriptions []struct {
		Name         string   `json:"name"`
		Publications []string `json:"publications"`
		Enabled      bool     `json:"enabled"`
		Running      bool     `json:"running"`
		Declared     bool     `json:"declared"`
	} `json:"subscriptions"`
	// On a standby: its receiver's state and slot, and seconds since the last commit it replayed.
	Receiver *struct {
		Status *string `json:"status"`
		Slot   *string `json:"slot"`
	} `json:"receiver"`
	ReplayAgeSeconds *float64 `json:"replay_age_seconds"`
	// Drift is every difference between the schema's block and the server.
	Drift []struct {
		What    string `json:"what"`
		Problem string `json:"problem"`
		Kind    string `json:"kind"`
	} `json:"drift"`
}

// clusterStatus runs the cluster status statement a generated client embeds and reads its
// one document.
func clusterStatus(ctx context.Context, d *DB, sql string) (*ClusterStatus, error) {
	if d.role != "" {
		return nil, errUnchecked
	}
	text, err := queryOne[string](ctx, d.q, sql)
	if err != nil {
		return nil, err
	}
	var out ClusterStatus
	if text == nil || json.Unmarshal([]byte(*text), &out) != nil {
		return nil, errors.New("the cluster status statement returned no document")
	}
	return &out, nil
}

// Redis is the connection to a redis datasource. Do runs one command, its name and then its
// arguments, and gives the reply: a string, an int64, nil, or a []any of these. Every call
// this package makes is one FCALL of the library udb push loaded. Over go-redis:
//
//	func (r conn) Do(ctx context.Context, args ...string) (any, error) {
//		values := make([]any, len(args))
//		for i, a := range args {
//			values[i] = a
//		}
//		reply, err := r.c.Do(ctx, values...).Result()
//		if err == redis.Nil {
//			return nil, nil
//		}
//		return reply, err
//	}
type Redis interface {
	Do(ctx context.Context, args ...string) (any, error)
}

// ActionError says a redis write an action queued could not be made. The writes are queued
// in the action's PostgreSQL transaction and made after it commits: PostgreSQL stays
// committed, and the write that failed, and those after it, wait in the outbox for the next
// Drain. Nothing is lost.
type ActionError struct {
	Action string
	Err    error
}

func (e *ActionError) Error() string {
	return fmt.Sprintf("action %s: postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain: %v", e.Action, e.Err)
}
func (e *ActionError) Unwrap() error { return e.Err }

// Drain makes the redis writes that committed actions queued, in the order of their
// versions, and removes each from the outbox once it is made. One drain runs at a time for
// a database; another waits for it, up to five seconds, so the writes of an action are made
// by the time its call returns, or the caller is told. A write that fails is recorded with
// its error and stays queued; the drain goes on with the rest, since the order between rows
// does not matter: making a write twice, or after a newer one of the same row, changes
// nothing, the row's version decides. The error says how many failed and gives the first.
func (d *DB) Drain(ctx context.Context, redis Redis) (int, error) {
	if _, ok := d.q.(beginner); !ok || d.role != "" {
		return 0, errors.New("call Drain on a client over a *sql.DB or *sql.Conn, not inside Tx or As")
	}
	if redis == nil {
		return 0, errors.New("draining writes redis: pass a Redis")
	}
	const outbox = `"public"."_udb_outbox"`
	made, failed, first := 0, 0, error(nil)
	// Past the rows this drain has seen, so one that failed is not tried again in this call.
	afterV, afterID := int64(-1<<63), ""
	for {
		rows := 0
		err := inTx(ctx, d.q, func(tx Querier) error {
			if _, err := tx.ExecContext(ctx, "SET LOCAL lock_timeout = '5s'"); err != nil {
				return err
			}
			if _, err := tx.ExecContext(ctx, "SELECT pg_advisory_xact_lock(hashtext('_udb_outbox'))"); err != nil {
				return err
			}
			found, err := tx.QueryContext(ctx, `SELECT "id"::text, "v", "op"::text FROM `+outbox+` WHERE ("v", "id"::text) > ($1, $2) ORDER BY "v", "id"::text LIMIT 100`, afterV, afterID)
			if err != nil {
				return err
			}
			type queued struct {
				id, op string
				v      int64
			}
			var batch []queued
			for found.Next() {
				var q queued
				if err := found.Scan(&q.id, &q.v, &q.op); err != nil {
					_ = found.Close()
					return err
				}
				batch = append(batch, q)
			}
			if err := errors.Join(found.Err(), found.Close()); err != nil {
				return err
			}
			rows = len(batch)
			for _, q := range batch {
				afterV, afterID = q.v, q.id
				var op struct {
					Source string   `json:"source"`
					Model  string   `json:"model"`
					K      *string  `json:"k"`
					F      []string `json:"f"`
					Set    []string `json:"set"`
					Del    []string `json:"del"`
				}
				if err := json.Unmarshal([]byte(q.op), &op); err != nil {
					return fmt.Errorf("the outbox holds a write this client cannot read: %w", err)
				}
				version := strconv.FormatInt(q.v, 10)
				shape, values := map[string]any{"op": "delete", "v": version}, op.Del
				if op.Set != nil {
					shape, values = map[string]any{"op": "set", "v": version, "f": op.F}, op.Set
				}
				text, err := json.Marshal(shape)
				if err != nil {
					return err
				}
				args := append([]string{"FCALL", "udb_" + op.Source + "_apply", "0", op.Model, string(text)}, values...)
				if _, err := redis.Do(ctx, args...); err != nil {
					if failed++; first == nil {
						first = err
					}
					if _, err := tx.ExecContext(ctx, `UPDATE `+outbox+` SET "attempts" = "attempts" + 1, "error" = $2 WHERE "id" = $1::uuid`, q.id, err.Error()); err != nil {
						return err
					}
					continue
				}
				// Made: it goes, and with it the older writes of the same redis row that are still
				// queued. The library would refuse them as older; left to wait, one could outlive
				// the version a delete leaves behind and bring the row back.
				if _, err := tx.ExecContext(ctx, `DELETE FROM `+outbox+` WHERE "id" = $1::uuid OR ("v" < $2 AND "op"->>'source' = $3 AND "op"->>'model' = $4 AND "op"->>'k' = $5)`, q.id, q.v, op.Source, op.Model, op.K); err != nil {
					return err
				}
				made++
			}
			return nil
		})
		if err != nil {
			return made, err
		}
		if rows < 100 {
			if first != nil {
				return made, fmt.Errorf("%d queued redis writes could not be made and stay queued; the first: %w", failed, first)
			}
			return made, nil
		}
	}
}

// runAction runs an action's function in one transaction; read takes its result in that
// transaction. The redis writes it makes are rows of the outbox, committed with everything
// else, and made by Drain once the transaction has committed. redis is nil for an action
// that writes nothing to redis, which may run inside Tx as part of it.
func runAction(ctx context.Context, d *DB, name, sql string, values []any, redis Redis, writes bool, read func(q Querier, result []byte) error) error {
	if d.role != "" {
		return errUnchecked
	}
	if writes {
		if _, ok := d.q.(beginner); !ok {
			return fmt.Errorf("action %s writes redis after its transaction commits: call it on a client over a *sql.DB or *sql.Conn, not inside Tx or As", name)
		}
		if redis == nil {
			return fmt.Errorf("action %s writes redis: pass a Redis", name)
		}
	}
	err := inTx(ctx, d.q, func(tx Querier) error {
		text, err := queryOne[string](ctx, tx, sql, values...)
		if err != nil {
			return err
		}
		var out struct {
			Result json.RawMessage `json:"result"`
		}
		if text == nil || json.Unmarshal([]byte(*text), &out) != nil {
			return fmt.Errorf("action %s returned no result", name)
		}
		if read != nil {
			return read(tx, out.Result)
		}
		return nil
	})
	if err != nil || !writes {
		return err
	}
	if _, err := d.Drain(ctx, redis); err != nil {
		return &ActionError{Action: name, Err: err}
	}
	return nil
}

// actionRows reads the rows an action returned, each a JSON array of its columns as text, with
// sql, which casts each back to its column's type. one: result is a single row, or null.
func actionRows[M any](ctx context.Context, q Querier, dests func(*M) []any, sql string, result []byte, one bool) ([]M, error) {
	doc := string(result)
	if doc == "" || doc == "null" {
		return nil, nil
	}
	if one {
		doc = "[" + doc + "]"
	}
	return queryAll(ctx, q, dests, nil, sql, doc)
}

// actionValue reads the value an action returned, text or null, with sql, which casts it back.
func actionValue[T any](ctx context.Context, q Querier, sql string, result []byte) (*T, error) {
	var text *string
	if len(result) > 0 {
		if err := json.Unmarshal(result, &text); err != nil {
			return nil, err
		}
	}
	if text == nil {
		return nil, nil
	}
	return queryOne[T](ctx, q, sql, *text)
}

// mark stands for one argument inside a Cond until the statement is numbered.
const mark = "\x00"

// Cond is a condition over one table's columns. The zero Cond matches every row in a read;
// Update and Delete refuse it, so say All() to mean every row there.
type Cond struct {
	sql  string
	args []any
	// raw is set when the condition holds SQL written by hand (Raw), which a client checking
	// access rules cannot see into.
	raw bool
}

// All matches every row.
func All() Cond { return Cond{sql: "TRUE"} }

// Raw is a condition the typed columns cannot express. Write ? for each argument and ?? for
// a literal question mark. Values only ever travel as arguments, never inside the text.
func Raw(sql string, args ...any) Cond {
	sql = strings.ReplaceAll(sql, "??", "\x01")
	sql = strings.ReplaceAll(sql, "?", mark)
	return Cond{sql: strings.ReplaceAll(sql, "\x01", "?"), args: args, raw: true}
}

func join(op string, a, b Cond) Cond {
	if a.sql == "" {
		return b
	}
	if b.sql == "" {
		return a
	}
	return Cond{sql: "(" + a.sql + " " + op + " " + b.sql + ")", args: append(append([]any{}, a.args...), b.args...), raw: a.raw || b.raw}
}

func (c Cond) And(other Cond) Cond { return join("AND", c, other) }
func (c Cond) Or(other Cond) Cond  { return join("OR", c, other) }

// Not inverts a condition. Not of the zero Cond is the zero Cond.
func Not(c Cond) Cond {
	if c.sql == "" {
		return c
	}
	return Cond{sql: "NOT (" + c.sql + ")", args: c.args, raw: c.raw}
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

// Operand is a value a condition compares: a column, a member inside a JSON column, or an
// aggregate. A nullable one still compares against T; see IsNull.
type Operand[T any] struct{ name string }

func (c Operand[T]) cmp(op string, v T) Cond {
	return Cond{sql: c.name + " " + op + " " + mark, args: []any{v}}
}
func (c Operand[T]) Eq(v T) Cond   { return c.cmp("=", v) }
func (c Operand[T]) Ne(v T) Cond   { return c.cmp("<>", v) }
func (c Operand[T]) Lt(v T) Cond   { return c.cmp("<", v) }
func (c Operand[T]) Lte(v T) Cond  { return c.cmp("<=", v) }
func (c Operand[T]) Gt(v T) Cond   { return c.cmp(">", v) }
func (c Operand[T]) Gte(v T) Cond  { return c.cmp(">=", v) }
func (c Operand[T]) IsNull() Cond  { return Cond{sql: c.name + " IS NULL"} }
func (c Operand[T]) NotNull() Cond { return Cond{sql: c.name + " IS NOT NULL"} }

// In matches any of the values; with none it matches nothing.
func (c Operand[T]) In(values ...T) Cond {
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

func (c Operand[T]) Asc() OrderBy  { return OrderBy{c.name + " ASC"} }
func (c Operand[T]) Desc() OrderBy { return OrderBy{c.name + " DESC"} }

// Col is a column holding T: it compares, orders, groups and is set in an Update.
type Col[T any] struct{ Operand[T] }

func col[T any](name string) Col[T] { return Col[T]{Operand[T]{name}} }

// Column is a column to group by: any of a model's Cols.
type Column interface{ column() string }

func (c Col[T]) column() string { return c.name }

// Assign sets one column in an Update.
type Assign struct {
	sql string
	arg any
}

func (c Col[T]) Set(v T) Assign  { return Assign{sql: c.name + " = " + mark, arg: v} }
func (c Col[T]) SetNull() Assign { return Assign{sql: c.name + " = NULL"} }

// TextCol adds text matching. The pattern characters % and _ in the value match themselves.
type TextCol struct{ Col[string] }

func textCol(name string) TextCol { return TextCol{col[string](name)} }

var likeEscape = strings.NewReplacer(`\`, `\\`, `%`, `\%`, `_`, `\_`)

func (c TextCol) like(op, before, value, after string) Cond {
	return Cond{sql: c.name + " " + op + " " + mark, args: []any{before + likeEscape.Replace(value) + after}}
}
func (c TextCol) Contains(s string) Cond     { return c.like("LIKE", "%", s, "%") }
func (c TextCol) HasPrefix(s string) Cond    { return c.like("LIKE", "", s, "%") }
func (c TextCol) HasSuffix(s string) Cond    { return c.like("LIKE", "%", s, "") }
func (c TextCol) ContainsFold(s string) Cond { return c.like("ILIKE", "%", s, "%") }

// NumCol is an Int (int64) or Float (float64) column, which also aggregates.
type NumCol[T int64 | float64] struct{ Col[T] }

func numCol[T int64 | float64](name string) NumCol[T] { return NumCol[T]{col[T](name)} }

// Sum adds the column up. A sum of an Int column is read back as an integer; one beyond
// int64 is an error (SQLSTATE 22003), never a rounded value.
func (c NumCol[T]) Sum() Agg[T] {
	var zero T
	if _, integer := any(zero).(int64); integer {
		return agg[T]("sum(" + c.name + ")::bigint")
	}
	return agg[T]("sum(" + c.name + ")")
}

// Avg is the mean, as a float64.
func (c NumCol[T]) Avg() Agg[float64] { return agg[float64]("avg(" + c.name + ")::float8") }
func (c NumCol[T]) Min() Agg[T]       { return agg[T]("min(" + c.name + ")") }
func (c NumCol[T]) Max() Agg[T]       { return agg[T]("max(" + c.name + ")") }

// DecimalCol is a Decimal column; its aggregates stay exact.
type DecimalCol struct{ Col[Decimal] }

func decimalCol(name string) DecimalCol { return DecimalCol{col[Decimal](name)} }
func (c DecimalCol) Sum() Agg[Decimal]  { return agg[Decimal]("sum(" + c.name + ")") }
func (c DecimalCol) Avg() Agg[Decimal]  { return agg[Decimal]("avg(" + c.name + ")") }
func (c DecimalCol) Min() Agg[Decimal]  { return agg[Decimal]("min(" + c.name + ")") }
func (c DecimalCol) Max() Agg[Decimal]  { return agg[Decimal]("max(" + c.name + ")") }

// TimeCol is a Timestamp or Date column, which also has a least and a greatest value.
type TimeCol struct{ Col[time.Time] }

func timeCol(name string) TimeCol     { return TimeCol{col[time.Time](name)} }
func (c TimeCol) Min() Agg[time.Time] { return agg[time.Time]("min(" + c.name + ")") }
func (c TimeCol) Max() Agg[time.Time] { return agg[time.Time]("max(" + c.name + ")") }

// ListCol is a T[] column stored as a PostgreSQL array, E its element. Its conditions are
// the array operators a GIN index on the column serves. A NULL list matches none of them.
type ListCol[E any] struct{ Col[[]E] }

func listCol[E any](name string) ListCol[E] { return ListCol[E]{col[[]E](name)} }

func (c ListCol[E]) op(op string, values []E) Cond {
	if values == nil {
		values = []E{}
	}
	return Cond{sql: c.name + " " + op + " " + mark, args: []any{values}}
}

// Has matches lists that hold v.
func (c ListCol[E]) Has(v E) Cond { return c.op("@>", []E{v}) }

// HasSome matches lists that hold at least one of values; with none it matches nothing.
func (c ListCol[E]) HasSome(values []E) Cond { return c.op("&&", values) }

// HasEvery matches lists that hold every one of values; with none it matches every list.
func (c ListCol[E]) HasEvery(values []E) Cond { return c.op("@>", values) }

// IsEmpty matches empty lists.
func (c ListCol[E]) IsEmpty() Cond { return Cond{sql: c.name + " = '{}'"} }

// JSONCol is a Json column or one of a declared type, T its Go type.
type JSONCol[T any] struct{ Col[T] }

func jsonCol[T any](name string) JSONCol[T] { return JSONCol[T]{col[T](name)} }

// Contains matches values that contain doc, by PostgreSQL's jsonb containment (@>): an
// object holds at least doc's keys with matching values, an array at least doc's
// elements. A GIN index on the column serves it.
func (c JSONCol[T]) Contains(doc json.RawMessage) Cond {
	return Cond{sql: c.name + " @> " + mark + "::jsonb", args: []any{doc}}
}

// jsonPath is a JSON object inside a column, as SQL: the column, or a member of an object
// within it.
type jsonPath string

func jsonKey(key string) string { return "'" + strings.ReplaceAll(key, "'", "''") + "'" }

// object is the object at key.
func (p jsonPath) object(key string) jsonPath { return jsonPath(string(p) + "->" + jsonKey(key)) }

// member is the value at key read as cast ("" for text), for conditions. A member that is
// absent or JSON null is NULL.
func member[T any](p jsonPath, key, cast string) Operand[T] {
	name := "(" + string(p) + "->>" + jsonKey(key) + ")"
	if cast != "" {
		name += "::" + cast
	}
	return Operand[T]{name}
}

// Agg is an aggregate over the rows of a query or of each group: CountRows, or Sum, Avg,
// Min or Max of a column. It compares in Having, orders groups, and reads its value back
// from Totals with Of.
type Agg[T any] struct{ Operand[T] }

func agg[T any](sql string) Agg[T] { return Agg[T]{Operand[T]{sql}} }

// Aggregate is any Agg, as Aggregate and GroupBy take them.
type Aggregate interface{ target() (string, any) }

// target is the aggregate's SQL and a place to scan its value into.
func (a Agg[T]) target() (string, any) { return a.name, new(*T) }

// CountRows counts the rows; GroupBy and Aggregate report it as Count, but Having and
// OrderBy name it with this.
func CountRows() Agg[int64] { return agg[int64]("count(*)") }

// Totals are the aggregates of a query or a group: Count rows, and each Agg asked for.
type Totals struct {
	Count  int64
	values map[string]any
}

// Of is the aggregate's value: nil when the database gave NULL (no rows, or only NULLs)
// or when the aggregate was not asked for.
func (a Agg[T]) Of(t Totals) *T {
	found, _ := t.values[a.name].(**T)
	if found == nil {
		return nil
	}
	return *found
}

// GroupQuery groups a model's rows by columns. Where selects rows before grouping, Having
// groups after it, over aggregates. Groups come in the order of OrderBy, by default
// that of the By columns. Limit 0 means no limit.
type GroupQuery struct {
	By         []Column
	Aggregates []Aggregate
	Where      Cond
	Having     Cond
	OrderBy    []OrderBy
	Limit      int
	Offset     int
}

// Grouped is one group: Key holds its By columns (the others are zero) and Totals its
// aggregates.
type Grouped[M any] struct {
	Key M
	Totals
}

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

func vectorCol(name string) VectorCol { return VectorCol{col[Vector](name)} }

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
	q Querier
	// mirror says the table is a mirror: another datasource publishes it and replication
	// fills it here, so this client only reads it.
	mirror bool
	// route, when the client has standbys, sends this table's reads to one of them.
	route   *router
	name    string
	columns []string
	key     []string
	dests   func(*M) []any
	insert  func(C) ([]string, []any)
	// nested says an input also writes related records, which deep writes around the row
	// itself, on a client in one transaction; nil for a model without relations to write.
	nested func(C) bool
	deep   func(context.Context, *DB, C) (M, error)
	search map[string]searchIndex
	scope  *scope
	// model names the table in clientRules; role, set inside As with client-checked rules,
	// is the role whose rules every statement applies.
	model string
	role  string
}

// scope is the shard key column and value a client limited by Shard reads and writes.
type scope struct {
	column string
	value  any
}

// shard limits the table to one value of its shard key column: reads, updates and deletes
// get column = value, and Create fills the key or refuses another value.
func (t Table[M, C]) shard(column string, value any) Table[M, C] {
	t.scope = &scope{column, value}
	return t
}

// scoped adds the shard key to a condition of a table limited by Shard.
func (t Table[M, C]) scoped(where Cond) Cond {
	if t.scope == nil {
		return where
	}
	return where.And(Cond{sql: t.scope.column + " = " + mark, args: []any{t.scope.value}})
}

func (t Table[M, C]) list() string { return strings.Join(t.columns, ", ") }

// scanAll reads every row; with lead, the first output column is read into it per row.
func scanAll[M any](rows *sql.Rows, dests func(*M) []any, lead *[]float64) ([]M, error) {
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
	rows, err := query(ctx, q, sql, args...)
	if err != nil {
		return nil, err
	}
	return scanAll(rows, dests, lead)
}

// Create inserts one row and returns it as stored, with the database's defaults filled in.
// An input that also writes related records (a to-one parent to connect or create first,
// children to create after) writes them all in one transaction, or in a savepoint inside
// Tx: all of them, or none. The relation fields of the row returned stay empty; Load fills
// them.
func (t Table[M, C]) Create(ctx context.Context, input C) (M, error) {
	if t.mirror {
		var none M
		return none, t.readOnly()
	}
	if t.nested != nil && t.nested(input) {
		var out M
		if t.scope != nil {
			return out, errors.New("nested writes are not built for a client limited by Shard: create each record in Tx")
		}
		err := inTx(ctx, t.q, func(tx Querier) error {
			inner := New(tx)
			if t.role != "" {
				inner.checkedAs(t.role)
			}
			var err error
			out, err = t.deep(ctx, inner, input)
			return err
		})
		return out, err
	}
	columns, values := t.insert(input)
	if t.scope != nil {
		found := false
		for i, column := range columns {
			if column == t.scope.column {
				// ponytail: compared as text, which is exact for the key types @@shard allows.
				if fmt.Sprint(values[i]) != fmt.Sprint(t.scope.value) {
					var zero M
					return zero, fmt.Errorf("shard key %s is %v, but this client is limited to %v", column, values[i], t.scope.value)
				}
				found = true
			}
		}
		if !found {
			columns, values = append(columns, t.scope.column), append(values, t.scope.value)
		}
	}
	sql := "INSERT INTO " + t.name + " DEFAULT VALUES"
	if len(columns) > 0 {
		marks := strings.TrimSuffix(strings.Repeat(mark+", ", len(columns)), ", ")
		sql = "INSERT INTO " + t.name + " (" + strings.Join(columns, ", ") + ") VALUES (" + number(marks, 0) + ")"
	}
	if t.role == "" {
		rows, err := queryAll(ctx, t.q, t.dests, nil, sql+" RETURNING "+t.list(), values...)
		if err == nil && len(rows) != 1 {
			err = errNoRows
		}
		if err != nil {
			var zero M
			return zero, err
		}
		return rows[0], nil
	}
	// A checking role: the new row must pass its create rule and, being read back, its read
	// rule over every column, as PostgreSQL requires of RETURNING.
	var zero M
	table, set, err := rules(t.role, t.model, "create")
	if err != nil {
		return zero, err
	}
	if set.read == "" || len(set.denyRead) > 0 {
		return zero, fmt.Errorf("permission denied: role %q may not read back a new %s", t.role, t.model)
	}
	flags := []float64{}
	check := enforce(t.role, t.model, t.key[0], "("+set.create+") AND ("+set.read+")")
	rows, err := queryAll(ctx, t.q, t.dests, &flags, checkedWrite(table.base, sql, check, t.list()), values...)
	if err == nil && len(rows) != 1 {
		err = errNoRows
	}
	if err == nil {
		err = passed(flags, t.model, t.role)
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
	query.Where = t.scoped(query.Where)
	where, err := t.checked(query.Where)
	if err != nil {
		return nil, err
	}
	query.Where = where
	from, err := t.from()
	if err != nil {
		return nil, err
	}
	sql := "SELECT " + t.list() + " FROM " + from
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
	var rows []M
	err = t.reads(ctx, func(q Querier) (err error) {
		rows, err = queryAll(ctx, q, t.dests, nil, sql, query.Where.args...)
		return err
	})
	return rows, err
}

// readOnly is the refusal of a write to a mirror: a write here would not reach the
// datasource that publishes the table, and could stop replication into it.
func (t Table[M, C]) readOnly() error {
	return fmt.Errorf("%s is a mirror of another datasource: it is read here and written where it is published", t.model)
}

// reads runs a read of this table where it may be served: on a standby when the client has
// any and is not inside a transaction or As, else on its own connection.
func (t Table[M, C]) reads(ctx context.Context, read func(q Querier) error) error {
	if t.route == nil || t.role != "" {
		return read(t.q)
	}
	return t.route.read(ctx, read)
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
	where = t.scoped(where)
	where, err := t.checked(where)
	if err != nil {
		return 0, err
	}
	from, err := t.from()
	if err != nil {
		return 0, err
	}
	sql := "SELECT count(*) FROM " + from
	if where.sql != "" {
		sql += " WHERE " + number(where.sql, 0)
	}
	var n *int64
	err = t.reads(ctx, func(q Querier) (err error) {
		n, err = queryOne[int64](ctx, q, sql, where.args...)
		return err
	})
	if err != nil {
		return 0, err
	}
	return *n, nil
}

// Aggregate computes aggregates over the rows where matches, in one statement: Count is
// always there; read each Agg with Of. Over no rows, every Agg but CountRows is nil.
func (t Table[M, C]) Aggregate(ctx context.Context, where Cond, aggregates ...Aggregate) (Totals, error) {
	groups, err := t.group(ctx, GroupQuery{Aggregates: aggregates, Where: where})
	if err == nil && len(groups) != 1 {
		err = errNoRows
	}
	if err != nil {
		return Totals{}, err
	}
	return groups[0].Totals, nil
}

// GroupBy returns one Grouped per distinct combination of the By columns among the rows
// Where matches, kept by Having. Values only ever travel as arguments.
func (t Table[M, C]) GroupBy(ctx context.Context, query GroupQuery) ([]Grouped[M], error) {
	if len(query.By) == 0 {
		return nil, errors.New("GroupBy needs a column in By; Aggregate computes over all rows")
	}
	return t.group(ctx, query)
}

func (t Table[M, C]) group(ctx context.Context, request GroupQuery) ([]Grouped[M], error) {
	if request.Limit < 0 || request.Offset < 0 {
		return nil, errors.New("limit and offset cannot be negative")
	}
	// Each By column is read into the field of M that holds it.
	at := make([]int, len(request.By))
	keys := make([]string, len(request.By))
	for i, by := range request.By {
		if by == nil {
			return nil, errors.New("GroupBy: a nil column in By")
		}
		keys[i] = by.column()
		if at[i] = slices.Index(t.columns, keys[i]); at[i] < 0 {
			return nil, fmt.Errorf("%s is not a column of %s", keys[i], t.model)
		}
	}
	outputs := append(append([]string{}, keys...), "count(*)")
	for _, a := range request.Aggregates {
		if a == nil {
			return nil, errors.New("a nil aggregate")
		}
		name, _ := a.target()
		outputs = append(outputs, name)
	}
	where, err := t.checked(t.scoped(request.Where))
	if err != nil {
		return nil, err
	}
	having, err := t.checked(request.Having)
	if err != nil {
		return nil, err
	}
	from, err := t.from()
	if err != nil {
		return nil, err
	}
	sql := "SELECT " + strings.Join(outputs, ", ") + " FROM " + from
	if where.sql != "" {
		sql += " WHERE " + number(where.sql, 0)
	}
	if len(keys) > 0 {
		sql += " GROUP BY " + strings.Join(keys, ", ")
	}
	if having.sql != "" {
		sql += " HAVING " + number(having.sql, len(where.args))
	}
	order := make([]string, len(request.OrderBy))
	for i, o := range request.OrderBy {
		order[i] = o.sql
	}
	if len(order) == 0 {
		order = keys
	}
	if len(order) > 0 {
		sql += " ORDER BY " + strings.Join(order, ", ")
	}
	if request.Limit > 0 {
		sql += " LIMIT " + strconv.Itoa(request.Limit)
	}
	if request.Offset > 0 {
		sql += " OFFSET " + strconv.Itoa(request.Offset)
	}
	var out []Grouped[M]
	err = t.reads(ctx, func(q Querier) error {
		out = nil
		rows, err := query(ctx, q, sql, append(append([]any{}, where.args...), having.args...)...)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var g Grouped[M]
			all := t.dests(&g.Key)
			targets := make([]any, 0, len(outputs))
			for _, i := range at {
				targets = append(targets, all[i])
			}
			targets = append(targets, &g.Count)
			g.values = map[string]any{}
			for _, a := range request.Aggregates {
				name, dest := a.target()
				g.values[name] = dest
				targets = append(targets, dest)
			}
			if err := rows.Scan(targets...); err != nil {
				return err
			}
			out = append(out, g)
		}
		return errors.Join(rows.Err(), rows.Close())
	})
	return out, err
}

// ToOne is a to-one relation in a create input: the record the new one points at, whose key
// fills the new record's key fields. Give one of the two.
type ToOne[C any] struct {
	// Connect finds an existing record; exactly one must match.
	Connect Cond
	// Create makes it first, with its own nested writes.
	Create *C
}

// toOne finds or creates the record a ToOne names.
func toOne[M, C any](ctx context.Context, t Table[M, C], link *ToOne[C]) (M, error) {
	var zero M
	switch {
	case link.Create != nil && link.Connect.sql == "":
		return t.Create(ctx, *link.Create)
	case link.Create == nil && link.Connect.sql != "":
		found, err := t.FindMany(ctx, Query{Where: link.Connect, Limit: 2})
		if err != nil {
			return zero, err
		}
		if len(found) != 1 {
			return zero, fmt.Errorf("connect: %d %s records match, not exactly one", len(found), t.model)
		}
		return found[0], nil
	}
	return zero, fmt.Errorf("a to-one relation to %s takes Connect or Create, one of them", t.model)
}

// refTo is a pointer to a copy of v.
func refTo[T any](v T) *T { return &v }

// errNoRows is sql.ErrNoRows, named here because statements are held in variables called sql.
var errNoRows = sql.ErrNoRows

var errNoCondition = errors.New("a condition is required; use All() to mean every row")

// Update changes the matching rows and returns them as stored.
func (t Table[M, C]) Update(ctx context.Context, where Cond, set ...Assign) ([]M, error) {
	if t.mirror {
		return nil, t.readOnly()
	}
	if where.sql == "" {
		return nil, errNoCondition
	}
	where = t.scoped(where)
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
	if t.role == "" {
		sql := number("UPDATE "+t.name+" SET "+strings.Join(terms, ", ")+" WHERE "+where.sql, 0)
		return queryAll(ctx, t.q, t.dests, nil, sql+" RETURNING "+t.list(), append(args, where.args...)...)
	}
	// A checking role changes only rows it may read and update, never a column it is denied,
	// and each row must pass its rules afterwards. The rows come back, so it must be able to
	// read every column of them.
	table, rule, err := rules(t.role, t.model, "update")
	if err != nil {
		return nil, err
	}
	for _, assign := range set {
		column, _, _ := strings.Cut(assign.sql, " = ")
		if slices.Contains(rule.denyUpdate, column) {
			return nil, fmt.Errorf("permission denied: role %q may not set %s of %s", t.role, column, t.model)
		}
	}
	if len(rule.denyRead) > 0 {
		return nil, fmt.Errorf("permission denied: role %q may not read back every column of %s", t.role, t.model)
	}
	rows, err := t.rows(where)
	if err != nil {
		return nil, err
	}
	sql := number("UPDATE "+t.name+" SET "+strings.Join(terms, ", ")+" WHERE ("+rule.update+") AND "+rows.sql, 0)
	check := enforce(t.role, t.model, t.key[0], "("+rule.updateCheck+") AND ("+rule.read+")")
	flags := []float64{}
	found, err := queryAll(ctx, t.q, t.dests, &flags, checkedWrite(table.base, sql, check, t.list()), append(args, rows.args...)...)
	if err == nil {
		err = passed(flags, t.model, t.role)
	}
	return found, err
}

// rows is `(key) IN (…)`: the rows where selects among those the table's role may read. Its
// columns are unqualified, so a column the readable rows lack would resolve to the write's
// own table: callers refuse a role that has hidden columns on the table.
func (t Table[M, C]) rows(where Cond) (Cond, error) {
	where, err := t.checked(where)
	if err != nil {
		return where, err
	}
	from, err := t.from()
	if err != nil {
		return where, err
	}
	key := strings.Join(t.key, ", ")
	return Cond{sql: "(" + key + ") IN (SELECT " + key + " FROM " + from + " WHERE " + where.sql + ")", args: where.args}, nil
}

// Delete removes the matching rows and returns how many there were.
func (t Table[M, C]) Delete(ctx context.Context, where Cond) (int64, error) {
	if t.mirror {
		return 0, t.readOnly()
	}
	if where.sql == "" {
		return 0, errNoCondition
	}
	where = t.scoped(where)
	if t.role != "" {
		// A checking role deletes only rows it may read and delete.
		_, rule, err := rules(t.role, t.model, "delete")
		if err != nil {
			return 0, err
		}
		// Conditions name columns unqualified: a hidden column, absent from the readable rows,
		// would resolve to the table being deleted from and reveal its values through which
		// rows go. So, as for Update, a role with hidden columns here may not delete.
		if len(rule.denyRead) > 0 {
			return 0, fmt.Errorf("permission denied: role %q may not delete from %s, which hides columns from it", t.role, t.model)
		}
		rows, err := t.rows(where)
		if err != nil {
			return 0, err
		}
		where = Cond{sql: "(" + rule.delete + ") AND " + rows.sql, args: rows.args}
	}
	result, err := execResult(ctx, t.q, "DELETE FROM "+t.name+" WHERE "+number(where.sql, 0), where.args...)
	if err != nil {
		return 0, err
	}
	return result.RowsAffected()
}

// Search returns full-text matches in one of the model's @@search indexes, best first. The
// text is PostgreSQL's web search syntax: words, "phrases", or, -word.
func (t Table[M, C]) Search(ctx context.Context, index, text string, limit int) ([]Hit[M], error) {
	found, ok := t.search[index]
	if !ok || limit < 1 {
		return nil, fmt.Errorf("search needs one of the model's index names and a limit above zero, got %q and %d", index, limit)
	}
	from, err := t.from()
	if err != nil {
		return nil, err
	}
	// A client limited by Shard searches that key's rows only, as its other reads do.
	only, args := "", []any{text}
	if t.scope != nil {
		only, args = " AND "+t.scope.column+" = $2", append(args, t.scope.value)
	}
	sql := "SELECT ts_rank('" + found.weights + "', (" + found.document + "), _udb_q)::float8, " + t.list() +
		" FROM " + from + ", websearch_to_tsquery(" + found.config + ", $1) _udb_q WHERE (" + found.document +
		") @@ _udb_q" + only + " ORDER BY 1 DESC, " + strings.Join(t.key, ", ") + " LIMIT " + strconv.Itoa(limit)
	scores := []float64{}
	rows, err := queryAll(ctx, t.q, t.dests, &scores, sql, args...)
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
	where, err := t.checked(t.scoped(where))
	if err != nil {
		return nil, err
	}
	from, err := t.from()
	if err != nil {
		return nil, err
	}
	sql := "SELECT (" + column.name + " " + string(metric) + " $1::vector)::float8, " + t.list() + " FROM " + from +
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
func related(local []string, model, table string, remote []string, cond Cond) Cond {
	// The other table is a marker until a statement is built: the table itself, or inside As
	// with client-checked rules, the rows of it the role may read.
	sql := "(" + strings.Join(local, ", ") + ") IN (SELECT " + strings.Join(remote, ", ") + " FROM " + marker(model, table) +
		" WHERE " + strings.Join(remote, " IS NOT NULL AND ") + " IS NOT NULL"
	if cond.sql != "" {
		sql += " AND " + cond.sql
	}
	return Cond{sql: sql + ")", args: cond.args, raw: cond.raw}
}

// ---- access rules checked by the client ----

// ruleSet is what one role may do to one model: SQL conditions over the model's table, ""
// for not at all.
type ruleSet struct {
	read, create, update, updateCheck, delete string
	denyRead, denyUpdate                      []string
}

// tableRules are one model's table and its rules per role.
type tableRules struct {
	name, base string
	columns    []string
	roles      map[string]ruleSet
}

var errUnchecked = errors.New("permission denied: this is not checked by the client; run it outside As")

func marker(model, table string) string { return "\x02" + model + "\x03" + table + "\x02" }

// rules returns the role's rules for model, refused when they do not allow op.
func rules(role, model, op string) (tableRules, ruleSet, error) {
	table := clientRules[model]
	set, ok := table.roles[role]
	allowed := map[string]string{"read": set.read, "create": set.create, "update": set.update, "delete": set.delete}[op]
	if !ok || allowed == "" {
		return table, set, fmt.Errorf("permission denied: role %q may not %s %s", role, op, model)
	}
	return table, set, nil
}

// readable is model's table, or for a checking role, the rows and columns it may read: a
// column it may not read is left out, so a statement naming it fails.
func readable(role, model, name string) (string, error) {
	if role == "" {
		return name, nil
	}
	table, set, err := rules(role, model, "read")
	if err != nil {
		return "", err
	}
	columns := []string{}
	for _, column := range table.columns {
		if !slices.Contains(set.denyRead, column) {
			columns = append(columns, column)
		}
	}
	return "(SELECT " + strings.Join(columns, ", ") + " FROM " + table.name + " WHERE " + set.read + ") AS " + table.base, nil
}

// resolve replaces each table marker in sql with the table the role may read.
func resolve(role, sql string) (string, error) {
	var out strings.Builder
	for {
		start := strings.IndexByte(sql, '\x02')
		if start < 0 {
			return out.String() + sql, nil
		}
		end := strings.IndexByte(sql[start+1:], '\x02') + start + 1
		model, name, _ := strings.Cut(sql[start+1:end], "\x03")
		table, err := readable(role, model, name)
		if err != nil {
			return "", err
		}
		out.WriteString(sql[:start] + table)
		sql = sql[end+1:]
	}
}

// checked is the condition with its table markers resolved for the table's role; a Raw
// condition is refused for a checking role.
func (t Table[M, C]) checked(where Cond) (Cond, error) {
	if t.role != "" && where.raw {
		return where, errUnchecked
	}
	sql, err := resolve(t.role, where.sql)
	where.sql = sql
	return where, err
}

// from is the table a read names.
func (t Table[M, C]) from() (string, error) { return readable(t.role, t.model, t.name) }

// passed reads the leading 1 or 0 a checked write returns per row.
func passed(flags []float64, model, role string) error {
	for _, flag := range flags {
		if flag != 1 {
			return fmt.Errorf("new row violates the rules of role %q for %s", role, model)
		}
	}
	return nil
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

// enforce is 1 for a row that passes check; for one that does not, an error PostgreSQL raises
// while running the statement, so the write never stands, even if the caller ignores the
// error and commits. key is a primary key column of the row: the failing branch reads it
// (num_nulls of it is 0), so the planner cannot work the cast out early and fail a statement
// that changes no row when check is a constant.
func enforce(role, model, key, check string) string {
	message := strings.ReplaceAll(fmt.Sprintf("new row violates the rules of role %s for %s", role, model), "'", "''")
	return "(CASE WHEN COALESCE(" + check + ", FALSE) THEN 1 ELSE ('" + message + "' || pg_catalog.repeat('', pg_catalog.num_nulls(" + key + ")))::int END)::float8"
}

// checkedWrite is a write with its check as a term of a SELECT over the rows it returns,
// named as the table, in the same statement, not of the write's own RETURNING: on a
// distributed table Citus allows neither a subquery, which a rule's condition reads its auth
// values through, nor anything volatile there.
func checkedWrite(base, write, check, columns string) string {
	return "WITH " + base + " AS (" + write + " RETURNING *) SELECT " + check + ", " + columns + " FROM " + base
}
