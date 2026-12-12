// udb:owned 4659d1fe7f2670f7 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// The runtime of a generated Go client for a redis datasource. A row is one hash; its unique
// values, indexes, defaults and relations are kept by the function library udb push loads
// into the server. Nothing here holds storage logic: every call encodes its arguments, runs
// one FCALL, and decodes the reply. A field travels as its tagged value in JSON text
// ({"Int":7}, {"Text":"a"}, "Null"), the text the TypeScript client stores, so a row one
// client writes the other reads.
package cache

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"regexp"
	"strconv"
	"strings"
	"time"
)

// Redis is the connection to the redis datasource. Do runs one command, its name and then
// its arguments, and gives the reply: a string, an int64, nil, or a []any of these. Over
// go-redis:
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

// Error is a refusal of the library, or of this client before anything is sent. Code is
// Invalid, Conflict (a key or unique value is taken), Constraint (a relation), Busy (a push
// is rebuilding indexes), Range, Raised (a routine's raise) or Configuration (the server
// has no library: run udb push).
type Error struct {
	Code    string
	Message string
}

func (e *Error) Error() string { return e.Code + ": " + e.Message }

var refusal = regexp.MustCompile(`(?s)UDB:(\w+) (.*?)(?: script: .*)?$`)

// call runs one function of the library and gives its reply.
func call(ctx context.Context, redis Redis, lib, name string, args ...string) (any, error) {
	reply, err := redis.Do(ctx, append([]string{"FCALL", lib + "_" + name, "0"}, args...)...)
	if err == nil {
		return reply, nil
	}
	if found := refusal.FindStringSubmatch(err.Error()); found != nil {
		return nil, &Error{Code: found[1], Message: found[2]}
	}
	if strings.Contains(strings.ToLower(err.Error()), "function not found") {
		return nil, &Error{Code: "Configuration", Message: "the server has no function " + lib + "_" + name + ": run udb push"}
	}
	return nil, err
}

// random is sixteen random bytes in hex: what every uuid() default of one call is made from.
func random() string {
	var bytes [16]byte
	_, _ = rand.Read(bytes[:])
	return hex.EncodeToString(bytes[:])
}

const null = `"Null"`

// Each enc function gives a value as the library stores it; each dec function reads one back.
func encBool(v bool) string      { return `{"Bool":` + strconv.FormatBool(v) + `}` }
func encInt(v int64) string      { return `{"Int":` + strconv.FormatInt(v, 10) + `}` }
func encTime(v time.Time) string { return `{"Timestamp":` + strconv.FormatInt(v.UnixMicro(), 10) + `}` }
func encFloat(v float64) string {
	// JSON has no spelling for NaN or infinity; the library refuses this text.
	text, err := json.Marshal(v)
	if err != nil {
		return `{"Float":invalid}`
	}
	return `{"Float":` + string(text) + `}`
}
func encText[T ~string](v T) string {
	text, _ := json.Marshal(string(v))
	return `{"Text":` + string(text) + `}`
}
func encUuid(v string) string {
	bytes, err := hex.DecodeString(strings.ReplaceAll(v, "-", ""))
	if err != nil || len(bytes) != 16 {
		// Not a UUID: sent as it is, for the library to refuse by name.
		return encText(v)
	}
	return encBytesAs("Uuid", bytes)
}
func encBytes(v []byte) string { return encBytesAs("Bytes", v) }
func encBytesAs(tag string, v []byte) string {
	parts := make([]string, len(v))
	for i, b := range v {
		parts[i] = strconv.Itoa(int(b))
	}
	return `{"` + tag + `":[` + strings.Join(parts, ",") + `]}`
}
func encJSON(v json.RawMessage) string { return `{"Json":` + string(v) + `}` }
func encList[T any](enc func(T) string) func([]T) string {
	return func(items []T) string {
		parts := make([]string, len(items))
		for i, item := range items {
			parts[i] = enc(item)
		}
		return `{"Array":[` + strings.Join(parts, ",") + `]}`
	}
}

// untag gives the body of a stored value whose tag is want; ok is false for null.
func untag(text, want string) (body json.RawMessage, ok bool, err error) {
	if text == "" || text == null {
		return nil, false, nil
	}
	var tagged map[string]json.RawMessage
	if json.Unmarshal([]byte(text), &tagged) != nil || len(tagged) != 1 || tagged[want] == nil {
		return nil, false, fmt.Errorf("a stored value is not a %s: %.60s", want, text)
	}
	return tagged[want], true, nil
}

// dec reads a required value with read; a null is an error.
func dec[T any](tag string, read func(json.RawMessage) (T, error)) func(string) (T, error) {
	return func(text string) (out T, err error) {
		body, ok, err := untag(text, tag)
		if err != nil {
			return out, err
		}
		if !ok {
			return out, errors.New("a required column is null")
		}
		return read(body)
	}
}

func plain[T any](body json.RawMessage) (out T, err error) {
	err = json.Unmarshal(body, &out)
	return out, err
}

var (
	decBool  = dec("Bool", plain[bool])
	decFloat = dec("Float", plain[float64])
	decInt   = dec("Int", func(body json.RawMessage) (int64, error) { return strconv.ParseInt(string(body), 10, 64) })
	decTime  = dec("Timestamp", func(body json.RawMessage) (time.Time, error) {
		micros, err := strconv.ParseInt(string(body), 10, 64)
		return time.UnixMicro(micros).UTC(), err
	})
	decBytes = dec("Bytes", unbytes)
	decJSON  = dec("Json", func(body json.RawMessage) (json.RawMessage, error) { return body, nil })
	decUuid  = dec("Uuid", func(body json.RawMessage) (string, error) {
		bytes, err := unbytes(body)
		if err != nil || len(bytes) != 16 {
			return "", errors.New("a stored value is not a UUID")
		}
		text := hex.EncodeToString(bytes)
		return text[:8] + "-" + text[8:12] + "-" + text[12:16] + "-" + text[16:20] + "-" + text[20:], nil
	})
)

func unbytes(body json.RawMessage) ([]byte, error) {
	var numbers []int
	if err := json.Unmarshal(body, &numbers); err != nil {
		return nil, err
	}
	out := make([]byte, len(numbers))
	for i, n := range numbers {
		if n < 0 || n > 255 {
			return nil, errors.New("a stored byte is out of range")
		}
		out[i] = byte(n)
	}
	return out, nil
}
func decText[T ~string](text string) (T, error) {
	out, err := dec("Text", plain[string])(text)
	return T(out), err
}
func decList[T any](item func(string) (T, error)) func(string) ([]T, error) {
	return dec("Array", func(body json.RawMessage) ([]T, error) {
		var parts []json.RawMessage
		if err := json.Unmarshal(body, &parts); err != nil {
			return nil, err
		}
		out := make([]T, len(parts))
		for i, part := range parts {
			value, err := item(string(part))
			if err != nil {
				return nil, err
			}
			out[i] = value
		}
		return out, nil
	})
}

// decOpt reads a nullable value as a pointer; decNil one whose Go type has nil already.
func decOpt[T any](text string, read func(string) (T, error)) (*T, error) {
	if text == "" || text == null {
		return nil, nil
	}
	out, err := read(text)
	return &out, err
}
func decNil[T any](text string, read func(string) (T, error)) (out T, err error) {
	if text == "" || text == null {
		return out, nil
	}
	return read(text)
}

// Cond is one condition of a query, made by a field: SessionFields.CustomerId.Eq(7).
type Cond struct{ field, op, value string }

// Change is one field's new value in an update, made by a field: SessionFields.Note.Set("x").
type Change struct{ field, value string }

// Field is a field of a model: it makes conditions and changes with its own Go type.
type Field[T any] struct {
	name string
	enc  func(T) string
}

func (f Field[T]) Eq(v T) Cond     { return Cond{f.name, "==", f.enc(v)} }
func (f Field[T]) Ne(v T) Cond     { return Cond{f.name, "!=", f.enc(v)} }
func (f Field[T]) Lt(v T) Cond     { return Cond{f.name, "<", f.enc(v)} }
func (f Field[T]) Le(v T) Cond     { return Cond{f.name, "<=", f.enc(v)} }
func (f Field[T]) Gt(v T) Cond     { return Cond{f.name, ">", f.enc(v)} }
func (f Field[T]) Ge(v T) Cond     { return Cond{f.name, ">=", f.enc(v)} }
func (f Field[T]) IsNull() Cond    { return Cond{f.name, "==", null} }
func (f Field[T]) Set(v T) Change  { return Change{f.name, f.enc(v)} }
func (f Field[T]) SetNull() Change { return Change{f.name, null} }

// Query is what Find reads: the rows that pass every condition, in the order of the index
// that answers them (Desc for the other way), at most Take of them when Take is set. The
// server refuses a query that no key, unique value or index answers.
//
// A model with @@paging(offset) takes Skip: that many rows are passed over first, read and
// thrown away each time, so Skip + Take is at most the model's max. A model with
// @@paging(cursor) takes After in FindPage. The server refuses either on a model whose
// schema did not pick it.
type Query struct {
	Where []Cond
	Take  int
	Desc  bool
	Skip  int
	After string
}

// Store is the rows of one model: R a row, I the input of a write, K the key.
type Store[R, I, K any] struct {
	redis Redis
	lib   string
	model string
	key   func(K) []string
	input func(I) (fields, values []string)
	read  func(map[string]string) (*R, error)
}

func (s *Store[R, I, K]) run(ctx context.Context, op string, shape map[string]any, values []string) (any, error) {
	text, err := json.Marshal(shape)
	if err != nil {
		return nil, err
	}
	return call(ctx, s.redis, s.lib, op, append([]string{s.model, string(text)}, values...)...)
}

// row reads a reply of field, value, field, value.
func (s *Store[R, I, K]) row(reply any) (*R, error) {
	flat, ok := reply.([]any)
	if !ok {
		return nil, fmt.Errorf("%s: the library answered with no row", s.model)
	}
	fields := map[string]string{}
	for i := 0; i+1 < len(flat); i += 2 {
		fields[fmt.Sprint(flat[i])] = fmt.Sprint(flat[i+1])
	}
	row, err := s.read(fields)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", s.model, err)
	}
	return row, nil
}

func conditions(where []Cond) (shape [][]string, values []string) {
	shape = [][]string{}
	for _, c := range where {
		shape, values = append(shape, []string{c.field, c.op}), append(values, c.value)
	}
	return shape, values
}

// Get gives the row with this key, or nil.
func (s *Store[R, I, K]) Get(ctx context.Context, key K) (*R, error) {
	reply, err := s.run(ctx, "get", map[string]any{}, s.key(key))
	if err != nil || reply == nil {
		return nil, err
	}
	return s.row(reply)
}

// Set writes the whole row, replacing any row with its key, and starts the model's @@ttl
// anew. A nil field takes its default, or null. One call: a reader sees the old row or the
// new one, with its unique values and index entries, never a mix.
func (s *Store[R, I, K]) Set(ctx context.Context, row I) error {
	fields, values := s.input(row)
	_, err := s.run(ctx, "set", map[string]any{"f": fields, "rand": random()}, values)
	return err
}

// Create writes a new row and gives it back with its defaults filled in. A key or unique
// value that is taken is an *Error with Code "Conflict".
func (s *Store[R, I, K]) Create(ctx context.Context, row I) (*R, error) {
	fields, values := s.input(row)
	reply, err := s.run(ctx, "create", map[string]any{"f": fields, "rand": random()}, values)
	if err != nil {
		return nil, err
	}
	return s.row(reply)
}

// Update changes the fields given of the row with this key and gives the row back; nil when
// there is none. The key is not changed.
func (s *Store[R, I, K]) Update(ctx context.Context, key K, changes ...Change) (*R, error) {
	fields, values := []string{}, s.key(key)
	for _, c := range changes {
		fields, values = append(fields, c.field), append(values, c.value)
	}
	reply, err := s.run(ctx, "update", map[string]any{"f": fields}, values)
	if err != nil || reply == nil {
		return nil, err
	}
	return s.row(reply)
}

func (q Query) shape() (map[string]any, []string) {
	where, values := conditions(q.Where)
	shape := map[string]any{"w": where}
	if q.Take > 0 {
		shape["take"] = q.Take
	}
	if q.Desc {
		shape["desc"] = true
	}
	return shape, values
}

// Find gives the rows that pass every condition of the query.
func (s *Store[R, I, K]) Find(ctx context.Context, q Query) ([]R, error) {
	shape, values := q.shape()
	if q.Skip > 0 {
		shape["skip"] = q.Skip
	}
	if q.After != "" {
		return nil, &Error{Code: "Invalid", Message: s.model + ": a cursor pages FindPage, not Find"}
	}
	reply, err := s.run(ctx, "find", shape, values)
	if err != nil {
		return nil, err
	}
	return s.rows(reply)
}

// FindPage gives one page of the rows that pass every condition, on a model with
// @@paging(cursor): at most Take rows in the index's order, and the cursor to pass as After
// for the page behind it, or "" at the end. A page reads its own rows only, however far in
// it is. The cursor is the index entry the page stopped at (the last value and the row's
// key), so rows written or removed between two pages neither repeat nor hide a row that
// stayed. It belongs to this Where and Desc.
func (s *Store[R, I, K]) FindPage(ctx context.Context, q Query) (rows []R, next string, err error) {
	shape, values := q.shape()
	if q.Skip > 0 {
		return nil, "", &Error{Code: "Invalid", Message: s.model + ": a query pages by a cursor or by Skip, not both"}
	}
	shape["page"] = true
	reply, err := s.run(ctx, "find", shape, append(values, q.After))
	if err != nil {
		return nil, "", err
	}
	parts, _ := reply.([]any)
	if len(parts) != 2 {
		return nil, "", fmt.Errorf("%s: the library answered with no page", s.model)
	}
	if parts[1] != nil {
		next = fmt.Sprint(parts[1])
	}
	rows, err = s.rows(parts[0])
	return rows, next, err
}

func (s *Store[R, I, K]) rows(reply any) ([]R, error) {
	found, _ := reply.([]any)
	rows := make([]R, 0, len(found))
	for _, one := range found {
		row, err := s.row(one)
		if err != nil {
			return nil, err
		}
		rows = append(rows, *row)
	}
	return rows, nil
}

// Count gives how many rows pass every condition.
func (s *Store[R, I, K]) Count(ctx context.Context, where ...Cond) (int64, error) {
	shape, values := conditions(where)
	reply, err := s.run(ctx, "count", map[string]any{"w": shape}, values)
	count, _ := reply.(int64)
	return count, err
}

// Delete removes the row, and what its relations say goes with it; false when there was none.
func (s *Store[R, I, K]) Delete(ctx context.Context, key K) (bool, error) {
	reply, err := s.run(ctx, "delete", map[string]any{}, s.key(key))
	return reply == int64(1), err
}

// Expire removes the row after seconds, or keeps it for good with 0; false when there is no row.
func (s *Store[R, I, K]) Expire(ctx context.Context, key K, seconds int64) (bool, error) {
	shape := map[string]any{}
	if seconds > 0 {
		shape["seconds"] = seconds
	}
	reply, err := s.run(ctx, "expire", shape, s.key(key))
	return reply == int64(1), err
}

// chunked runs a procedure whose loop has `chunk`: each call handles one chunk of rows and
// answers where it stopped, and the call is repeated from there until the rows are done.
// Each call runs alone on the server; the calls together do not, so another client's writes
// may fall between two of them, and a failure leaves the chunks before it made.
func chunked(ctx context.Context, redis Redis, lib, name string, args ...string) error {
	cursor := ""
	for {
		next, err := routine(ctx, redis, lib, name, append(append([]string{}, args...), cursor)...)
		if err != nil || next == "" {
			return err
		}
		cursor = next
	}
}

// routine runs a function or procedure of the library and gives its result as stored text,
// or "" for none.
func routine(ctx context.Context, redis Redis, lib, name string, args ...string) (string, error) {
	reply, err := call(ctx, redis, lib, "fn_"+name, append([]string{random()}, args...)...)
	if err != nil || reply == nil {
		return "", err
	}
	return fmt.Sprint(reply), nil
}
