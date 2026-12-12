// The Go client of a redis datasource, generated from ../../typescript/test/kv/cache.udb,
// against a real Redis: it needs UDB_REDIS_URL (its database 7, which must be empty) and the
// built udb (cargo build -p udb, or UDB_BIN) to push the schema. The TypeScript client is
// held to the same behaviour (clients/typescript/test/kv.test.ts). Do not run the two at
// once against one server: both push the datasource `cache`, and a server holds one library
// of that name.
package cache

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"net"
	"net/url"
	"os"
	osexec "os/exec"
	"reflect"
	"strconv"
	"testing"
	"time"
)

// conn is a Redis for the tests, so they need no driver: RESP2 over a socket, one command
// at a time. A program uses its own driver.
type conn struct {
	c net.Conn
	r *bufio.Reader
}

func (c *conn) Do(_ context.Context, args ...string) (any, error) {
	frame := fmt.Sprintf("*%d\r\n", len(args))
	for _, arg := range args {
		frame += fmt.Sprintf("$%d\r\n%s\r\n", len(arg), arg)
	}
	if _, err := c.c.Write([]byte(frame)); err != nil {
		return nil, err
	}
	return c.reply()
}

func (c *conn) reply() (any, error) {
	line, err := c.r.ReadString('\n')
	if err != nil || len(line) < 3 {
		return nil, fmt.Errorf("redis: a broken reply: %v", err)
	}
	kind, text := line[0], line[1:len(line)-2]
	switch kind {
	case '+':
		return text, nil
	case '-':
		return nil, errors.New(text)
	case ':':
		return strconv.ParseInt(text, 10, 64)
	case '$', '*':
		length, err := strconv.Atoi(text)
		if err != nil || length < 0 {
			return nil, err
		}
		if kind == '$' {
			bytes := make([]byte, length+2)
			for read := 0; read < len(bytes); {
				n, err := c.r.Read(bytes[read:])
				if err != nil {
					return nil, err
				}
				read += n
			}
			return string(bytes[:length]), nil
		}
		items := make([]any, length)
		for i := range items {
			if items[i], err = c.reply(); err != nil {
				return nil, err
			}
		}
		return items, nil
	}
	return nil, fmt.Errorf("redis: unknown reply %q", line)
}

// open connects to database 7 of UDB_REDIS_URL, which must be empty, pushes the schema's
// redis datasource to it, and empties it at the end.
func open(t *testing.T) (*DB, *conn) {
	t.Helper()
	server, udb := os.Getenv("UDB_REDIS_URL"), os.Getenv("UDB_BIN")
	if udb == "" {
		udb = "../../../target/debug/udb"
	}
	if server == "" {
		t.Skip("set UDB_REDIS_URL")
	}
	if _, err := os.Stat(udb); err != nil {
		t.Skip("build udb: cargo build -p udb")
	}
	at, err := url.Parse(server)
	if err != nil {
		t.Fatal(err)
	}
	at.Path = "/7"
	socket, err := net.DialTimeout("tcp", at.Host, 5*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	redis := &conn{socket, bufio.NewReader(socket)}
	ctx := context.Background()
	if _, err := redis.Do(ctx, "SELECT", "7"); err != nil {
		t.Fatal(err)
	}
	if size, err := redis.Do(ctx, "DBSIZE"); err != nil || size != int64(0) {
		t.Fatalf("database 7 of UDB_REDIS_URL must be empty: this test empties it (%v %v)", size, err)
	}
	t.Cleanup(func() {
		_, _ = redis.Do(ctx, "FLUSHDB")
		_ = socket.Close()
	})
	push := osexec.Command(udb, "push", "../../typescript/test/kv/cache.udb", "--datasource", "cache")
	push.Env = append(os.Environ(), "UDB_REDIS_URL="+at.String())
	if out, err := push.CombinedOutput(); err != nil {
		t.Fatalf("udb push: %v\n%s", err, out)
	}
	return New(redis), redis
}

// code is the Code of a library refusal, or "" for anything else.
func code(err error) string {
	var refused *Error
	if errors.As(err, &refused) {
		return refused.Code
	}
	return ""
}

func ptr[T any](v T) *T { return &v }

func TestRowsUniqueValuesIndexesDefaultsRelationsAndRoutinesHoldTogether(t *testing.T) {
	db, redis := open(t)
	ctx := context.Background()
	fatal := func(what string, err error) {
		t.Helper()
		if err != nil {
			t.Fatalf("%s: %v", what, err)
		}
	}

	// Every type reads back exactly, an Int beyond 2^53 included; a nil field is null.
	seen := time.Date(2026, 1, 2, 3, 4, 5, 678_000_000, time.UTC)
	big := int64(9007199254740993)
	fatal("set", db.Session.Set(ctx, SessionInput{Token: "s1", CustomerId: big, Tier: Tiergold, Tags: []string{"a", "b"}, SeenAt: &seen}))
	got, err := db.Session.Get(ctx, "s1")
	want := &Session{Token: "s1", CustomerId: big, Tier: Tiergold, Tags: []string{"a", "b"}, SeenAt: &seen}
	if err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("get: %+v %v", got, err)
	}
	// The text is the one the TypeScript client stores for this row.
	if text, _ := redis.Do(ctx, "HGET", "session:s1", "customerId"); text != `{"Int":9007199254740993}` {
		t.Fatalf("stored %v", text)
	}
	fatal("set", db.Session.Set(ctx, SessionInput{Token: "s1", CustomerId: 7, Tier: Tierstandard, Tags: []string{}}))
	if got, err := db.Session.Get(ctx, "s1"); err != nil || got.SeenAt != nil || got.CustomerId != 7 {
		t.Fatalf("a write is the whole row: %+v %v", got, err)
	}
	if kept, err := db.Session.Expire(ctx, "s1", 600); err != nil || !kept {
		t.Fatalf("expire: %v %v", kept, err)
	}
	if left, _ := redis.Do(ctx, "TTL", "session:s1"); left != int64(600) {
		t.Fatalf("ttl %v", left)
	}
	if gone, err := db.Session.Delete(ctx, "s1"); err != nil || !gone {
		t.Fatalf("delete: %v %v", gone, err)
	}
	if none, err := db.Session.Get(ctx, "s1"); err != nil || none != nil {
		t.Fatalf("after delete: %+v %v", none, err)
	}
	// The library checks what Go's types do not: a value that is not one of the enum's.
	if err := db.Session.Set(ctx, SessionInput{Token: "x", CustomerId: 1, Tier: "platinum", Tags: []string{}}); code(err) != "Invalid" {
		t.Fatalf("an unknown enum value: %v", err)
	}

	// Defaults are filled in the server; a unique value is one row's.
	first, err := db.Visit.Create(ctx, VisitInput{Token: "t1", CustomerId: 7})
	if err != nil || len(first.Id) != 36 || first.Tier != Tierstandard || first.At.Before(time.Unix(1_700_000_000, 0)) {
		t.Fatalf("create: %+v %v", first, err)
	}
	if _, err := db.Visit.Create(ctx, VisitInput{Token: "t1", CustomerId: 8}); code(err) != "Conflict" {
		t.Fatalf("a taken unique value: %v", err)
	}
	for _, v := range []VisitInput{
		{Token: "t2", CustomerId: 7, At: ptr(time.UnixMicro(20)), Tier: ptr(Tiergold)},
		{Token: "t3", CustomerId: 7, At: ptr(time.UnixMicro(10))},
		{Token: "t4", CustomerId: 8, At: ptr(time.UnixMicro(15))},
	} {
		if _, err := db.Visit.Create(ctx, v); err != nil {
			t.Fatal(err)
		}
	}
	tokens := func(q Query) []string {
		t.Helper()
		rows, err := db.Visit.Find(ctx, q)
		fatal("find", err)
		out := []string{}
		for _, row := range rows {
			out = append(out, row.Token)
		}
		return out
	}
	f := VisitFields
	// An index answers equality on its first field and a range on the next, in its order.
	if got := tokens(Query{Where: []Cond{f.CustomerId.Eq(7)}}); !reflect.DeepEqual(got, []string{"t3", "t2", "t1"}) {
		t.Fatalf("by customer: %v", got)
	}
	if got := tokens(Query{Where: []Cond{f.CustomerId.Eq(7)}, Desc: true, Take: 2}); !reflect.DeepEqual(got, []string{"t1", "t2"}) {
		t.Fatalf("desc, take: %v", got)
	}
	if got := tokens(Query{Where: []Cond{f.CustomerId.Eq(7), f.At.Gt(time.UnixMicro(10)), f.At.Le(time.UnixMicro(20))}}); !reflect.DeepEqual(got, []string{"t2"}) {
		t.Fatalf("a range: %v", got)
	}
	// A condition no index orders is checked on the rows the index gave.
	if got := tokens(Query{Where: []Cond{f.CustomerId.Eq(7), f.Tier.Eq(Tiergold)}}); !reflect.DeepEqual(got, []string{"t2"}) {
		t.Fatalf("a residual: %v", got)
	}
	if got := tokens(Query{Where: []Cond{f.Token.Eq("t4")}}); !reflect.DeepEqual(got, []string{"t4"}) {
		t.Fatalf("by a unique value: %v", got)
	}
	if count, err := db.Visit.Count(ctx, f.CustomerId.Eq(7)); err != nil || count != 3 {
		t.Fatalf("count: %d %v", count, err)
	}
	// What no key or index answers is refused, not walked.
	if _, err := db.Visit.Find(ctx, Query{Where: []Cond{f.Tier.Eq(Tiergold)}}); code(err) != "Invalid" {
		t.Fatalf("a query no index answers: %v", err)
	}

	// @@paging(cursor): pages of two, each with the cursor of the one behind it, are the
	// rows once each, in order. @@paging(offset): Skip, capped by the model's max.
	paged, after := []string{}, ""
	for {
		rows, next, err := db.Visit.FindPage(ctx, Query{Where: []Cond{f.CustomerId.Eq(7)}, Take: 2, After: after})
		fatal("a page", err)
		for _, row := range rows {
			paged = append(paged, row.Token)
		}
		if after = next; after == "" {
			break
		}
	}
	if !reflect.DeepEqual(paged, []string{"t3", "t2", "t1"}) {
		t.Fatalf("pages: %v", paged)
	}
	_, cursor, err := db.Visit.FindPage(ctx, Query{Where: []Cond{f.CustomerId.Eq(7)}, Take: 1})
	fatal("a first page", err)
	if _, _, err := db.Visit.FindPage(ctx, Query{Where: []Cond{f.CustomerId.Eq(8)}, Take: 1, After: cursor}); code(err) != "Invalid" {
		t.Fatalf("a cursor of another query: %v", err)
	}
	if got := tokens(Query{Where: []Cond{f.CustomerId.Eq(7)}, Skip: 1, Take: 2}); !reflect.DeepEqual(got, []string{"t2", "t1"}) {
		t.Fatalf("skip: %v", got)
	}
	if _, err := db.Visit.Find(ctx, Query{Where: []Cond{f.CustomerId.Eq(7)}, Skip: 49, Take: 2}); code(err) != "Invalid" {
		t.Fatalf("skip + take past the model's max: %v", err)
	}
	// A model whose schema picked neither is refused both by the library.
	byUser := []Cond{MemberFields.UserId.Eq("c")}
	if _, err := db.Member.Find(ctx, Query{Where: byUser, Skip: 1, Take: 1}); code(err) != "Invalid" {
		t.Fatalf("skip without @@paging(offset): %v", err)
	}
	if _, _, err := db.Member.FindPage(ctx, Query{Where: byUser, Take: 1}); code(err) != "Invalid" {
		t.Fatalf("a page without @@paging(cursor): %v", err)
	}

	// An update moves the row's index entries and unique value with it.
	moved, err := db.Visit.Update(ctx, first.Id, f.CustomerId.Set(8), f.Token.Set("t9"), f.Note.Set("moved"))
	if err != nil || moved.CustomerId != 8 || moved.Token != "t9" || moved.Note == nil || *moved.Note != "moved" || !moved.At.Equal(first.At) {
		t.Fatalf("update: %+v %v", moved, err)
	}
	if got := tokens(Query{Where: []Cond{f.CustomerId.Eq(8)}}); !reflect.DeepEqual(got, []string{"t4", "t9"}) {
		t.Fatalf("after the update: %v", got)
	}
	if got := tokens(Query{Where: []Cond{f.Token.Eq("t1")}}); len(got) != 0 {
		t.Fatalf("the old unique value: %v", got)
	}
	if cleared, err := db.Visit.Update(ctx, first.Id, f.Note.SetNull()); err != nil || cleared.Note != nil {
		t.Fatalf("set null: %+v %v", cleared, err)
	}
	if none, err := db.Visit.Update(ctx, "00000000-0000-4000-8000-000000000000", f.Note.Set("x")); err != nil || none != nil {
		t.Fatalf("no such row: %+v %v", none, err)
	}

	// Routines run in the server, one call each.
	if count, err := db.Visits(ctx, 7); err != nil || count == nil || *count != 2 {
		t.Fatalf("visits: %v %v", count, err)
	}
	// A loop with `chunk`: the client repeats the call until the rows are done.
	fatal("mark", db.Mark(ctx, 7, "seen"))
	noted, err := db.Visit.Find(ctx, Query{Where: []Cond{f.CustomerId.Eq(7)}})
	fatal("the marked rows", err)
	for _, v := range noted {
		if v.Note == nil || *v.Note != "seen" {
			t.Fatalf("mark left %+v", v)
		}
	}
	if len(noted) == 0 {
		t.Fatal("mark had no rows to do")
	}
	fatal("forget", db.Forget(ctx, 7))
	if count, err := db.Visits(ctx, 7); err != nil || *count != 0 {
		t.Fatalf("visits after forget: %v %v", count, err)
	}

	// A key of several fields; a relation needs its row, and takes its rows with it.
	if err := db.Member.Set(ctx, MemberInput{TeamId: 1, UserId: "a:b", Role: "admin"}); code(err) != "Constraint" {
		t.Fatalf("a member of no team: %v", err)
	}
	fatal("team", db.Team.Set(ctx, TeamInput{Id: 1, Name: "one"}))
	fatal("team", db.Team.Set(ctx, TeamInput{Id: 2, Name: "two"}))
	for _, m := range []MemberInput{{TeamId: 1, UserId: "a:b", Role: "admin"}, {TeamId: 1, UserId: "c", Role: "dev"}, {TeamId: 2, UserId: "c", Role: "dev"}} {
		fatal("member", db.Member.Set(ctx, m))
	}
	if got, err := db.Member.Get(ctx, MemberKey{TeamId: 1, UserId: "a:b"}); err != nil || got == nil || got.Role != "admin" {
		t.Fatalf("a key of two fields: %+v %v", got, err)
	}
	if gone, err := db.Team.Delete(ctx, 1); err != nil || !gone {
		t.Fatalf("delete a team: %v %v", gone, err)
	}
	if got, err := db.Member.Get(ctx, MemberKey{TeamId: 1, UserId: "a:b"}); err != nil || got != nil {
		t.Fatalf("its members went with it: %+v %v", got, err)
	}
	left, err := db.Member.Find(ctx, Query{Where: []Cond{MemberFields.UserId.Eq("c")}})
	if err != nil || !reflect.DeepEqual(left, []Member{{TeamId: 2, UserId: "c", Role: "dev"}}) {
		t.Fatalf("the other team's member: %+v %v", left, err)
	}
}
