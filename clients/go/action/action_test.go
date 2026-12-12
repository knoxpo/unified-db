package action

// The actions of ../../typescript/test/action/shop.udb, end to end. Needs UDB_PG_URL naming a
// server where a database may be created, and the built udb (cargo build -p udb, or UDB_BIN)
// to push the schema to it. Redis is a recorder: what an action sends is compared with what
// the TypeScript key-value client stores for the same row.

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"net/url"
	"os"
	osexec "os/exec"
	"reflect"
	"regexp"
	"strings"
	"testing"
	"time"
)

// recorder keeps each FCALL it is sent, without the version in its shape, which is a clock
// reading; call number failAt, counted from 1, fails instead.
type recorder struct {
	sent   [][]string
	calls  int
	failAt int
}

var version = regexp.MustCompile(`"v":"[0-9]+"`)

func (r *recorder) Do(_ context.Context, args ...string) (any, error) {
	if r.calls++; r.calls == r.failAt {
		return nil, errors.New("connection lost")
	}
	sent := append([]string{}, args...)
	if len(sent) > 4 {
		sent[4] = version.ReplaceAllString(sent[4], `"v":"…"`)
	}
	r.sent = append(r.sent, sent)
	return int64(1), nil
}

// database makes a database of its own, pushes the schema to it and drops it at the end.
func database(t *testing.T) *sql.DB {
	t.Helper()
	server := os.Getenv("UDB_PG_URL")
	udb := os.Getenv("UDB_BIN")
	if udb == "" {
		udb = "../../../target/debug/udb"
	}
	if server == "" {
		t.Skip("set UDB_PG_URL")
	}
	if _, err := os.Stat(udb); err != nil {
		t.Skip("build udb: cargo build -p udb")
	}
	name := fmt.Sprintf("udb_goaction_%d_%d", os.Getpid(), time.Now().UnixNano()%1_000_000)
	admin := open(t, server)
	if _, err := admin.Exec("CREATE DATABASE " + name); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { admin.Exec("DROP DATABASE " + name + " WITH (FORCE)") })
	at, err := url.Parse(server)
	if err != nil {
		t.Fatal(err)
	}
	at.Path = "/" + name
	schema := "../../typescript/test/action/shop.udb"
	// With UDB_OUTBOX=counter the versions of queued writes are a counter: the same client,
	// the same results.
	if os.Getenv("UDB_OUTBOX") == "counter" {
		text, err := os.ReadFile(schema)
		if err != nil {
			t.Fatal(err)
		}
		counted := strings.Replace(string(text), `provider "redis"`, "provider \"redis\"\n  outbox   \"counter\"", 1)
		schema = t.TempDir() + "/shop.udb"
		if err := os.WriteFile(schema, []byte(counted[:strings.Index(counted, "generator go")]), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	push := osexec.Command(udb, "push", schema, "--datasource", "main")
	push.Env = append(os.Environ(), "UDB_PG_URL="+at.String(), "UDB_REDIS_URL=redis://127.0.0.1:1")
	if out, err := push.CombinedOutput(); err != nil {
		t.Fatalf("udb push: %v\n%s", err, out)
	}
	return open(t, at.String())
}

const ref = "00010203-0405-0607-0809-0a0b0c0d0eff"

var joined = time.Date(2026, 1, 2, 3, 4, 5, 678_000_000, time.UTC)

func seed(t *testing.T, ctx context.Context, db *DB) {
	t.Helper()
	for _, c := range []CustomerCreate{{Id: 1, Name: `Ann "A" é`, Tier: Tiergold, Joined: &joined}, {Id: 2, Name: "Bo", Tier: Tierstandard}} {
		if _, err := db.Customer.Create(ctx, c); err != nil {
			t.Fatal(err)
		}
	}
	for i, o := range [][3]float64{{7, 1, 2.5}, {3, 1, 1e-7}, {5, 2, 4}} {
		count, err := db.Place(ctx, int64(o[0]), int64(o[1]), o[2])
		if err != nil || count == nil || *count != []int64{1, 2, 1}[i] {
			t.Fatalf("place %v: %v %v", o, count, err)
		}
	}
}

func TestAnActionReturnsWhatTheTablesReadAndQueuesTheRedisWritesOfTheKeyValueClient(t *testing.T) {
	conn := database(t)
	ctx, db, redis := context.Background(), New(conn), &recorder{}
	seed(t, ctx, db)

	// A row, rows and a value come back as the tables return them.
	ann, err := db.Customer.FindFirst(ctx, Query{Where: CustomerCols.Id.Eq(1)})
	if err != nil || ann == nil {
		t.Fatal(ann, err)
	}
	got, err := db.SignIn(ctx, redis, 1, "s1", ref)
	if err != nil || got == nil || got.Id != 1 || got.Name != ann.Name || got.Tier != Tiergold || got.Joined == nil || !got.Joined.Equal(joined) {
		t.Fatalf("signIn: %+v %v", got, err)
	}
	if none, err := db.Find(ctx, 404); err != nil || none != nil {
		t.Fatalf("find: %+v %v", none, err)
	}
	if bo, err := db.Find(ctx, 2); err != nil || bo == nil || bo.Name != "Bo" || bo.Joined != nil {
		t.Fatalf("find: %+v %v", bo, err)
	}
	want, err := db.Order.FindMany(ctx, Query{Where: OrderCols.CustomerId.Eq(1), OrderBy: []OrderBy{OrderCols.Id.Asc()}})
	orders, err2 := db.Orders(ctx, 1)
	if err != nil || err2 != nil || len(want) != 2 || !reflect.DeepEqual(orders, want) {
		t.Fatalf("orders: %+v %+v %v %v", orders, want, err, err2)
	}
	if empty, err := db.Orders(ctx, 404); err != nil || len(empty) != 0 {
		t.Fatalf("orders: %+v %v", empty, err)
	}
	if spent, err := db.Spent(ctx, 1); err != nil || spent == nil || *spent != 2.5000001 {
		t.Fatalf("spent: %v %v", spent, err)
	}
	if spent, err := db.Spent(ctx, 404); err != nil || spent == nil || *spent != 0 {
		t.Fatalf("spent: %v %v", spent, err)
	}

	// Each queued write is one call of the redis datasource's library, with the values as the
	// text the TypeScript client stores (clients/typescript/test/action.test.ts holds the
	// same text), and is gone from the outbox once made.
	if err := db.SignOut(ctx, redis, "s1"); err != nil {
		t.Fatal(err)
	}
	sent := [][]string{
		{"FCALL", "udb_cache_apply", "0", "Session",
			`{"f":["token","customerId","tier","note","seenAt","ref","ok","score"],"op":"set","v":"…"}`,
			`{"Text":"s1"}`, `{"Int":1}`, `{"Text":"gold"}`, `{"Text":"Ann \"A\" é"}`, fmt.Sprintf(`{"Timestamp":%d}`, joined.UnixMicro()),
			`{"Uuid":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,255]}`, `{"Bool":true}`, `{"Float":1.5}`},
		{"FCALL", "udb_cache_apply", "0", "Session", `{"op":"delete","v":"…"}`, `{"Text":"s1"}`},
	}
	if !reflect.DeepEqual(redis.sent, sent) {
		t.Fatalf("sent %q", redis.sent)
	}
	if left := queued(t, conn); left != 0 {
		t.Fatalf("%d writes are still queued", left)
	}
}

// queued counts the writes waiting in the outbox.
func queued(t *testing.T, conn *sql.DB) int {
	t.Helper()
	var count int
	if err := conn.QueryRow(`SELECT count(*) FROM "public"."_udb_outbox"`).Scan(&count); err != nil {
		t.Fatal(err)
	}
	return count
}

func TestAFailedActionWritesNothingAndAFailedRedisWriteLeavesPostgresCommitted(t *testing.T) {
	conn := database(t)
	ctx, db, redis := context.Background(), New(conn), &recorder{failAt: 2}
	seed(t, ctx, db)
	exists := func(id int64) bool {
		t.Helper()
		row, err := db.Order.FindFirst(ctx, Query{Where: OrderCols.Id.Eq(id)})
		if err != nil {
			t.Fatal(err)
		}
		return row != nil
	}

	// Raised in the database: nothing is committed and redis is not called.
	if _, err := db.SignIn(ctx, redis, 404, "s", ref); err == nil || !strings.Contains(err.Error(), "no such customer") {
		t.Fatalf("signIn: %v", err)
	}
	if redis.calls != 0 {
		t.Fatalf("redis was called %d times", redis.calls)
	}

	// The second of two writes fails: the order is committed, the first write is made, and
	// the second waits in the outbox with its error. The next drain makes it.
	err := db.Welcome(ctx, redis, "w", 2)
	var failed *ActionError
	if !errors.As(err, &failed) || failed.Action != "welcome" {
		t.Fatalf("welcome: %v", err)
	}
	if err.Error() != "action welcome: postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain: 1 queued redis writes could not be made and stay queued; the first: connection lost" {
		t.Fatal(err)
	}
	if !exists(-2) || len(redis.sent) != 1 || redis.sent[0][5] != `{"Text":"w"}` || queued(t, conn) != 1 {
		t.Fatalf("committed %v, sent %q, queued %d", exists(-2), redis.sent, queued(t, conn))
	}
	var attempts int
	var reason string
	if err := conn.QueryRow(`SELECT "attempts", "error" FROM "public"."_udb_outbox"`).Scan(&attempts, &reason); err != nil || attempts != 1 || reason != "connection lost" {
		t.Fatalf("recorded: %d %q %v", attempts, reason, err)
	}
	if made, err := db.Drain(ctx, redis); err != nil || made != 1 || queued(t, conn) != 0 || redis.sent[1][5] != `{"Text":"w-2"}` {
		t.Fatalf("drain: %d %v, sent %q", made, err, redis.sent)
	}

	// Redis is written after the commit, so not from inside a transaction; an action that only
	// uses PostgreSQL is part of the transaction it is called in.
	err = db.Tx(ctx, func(tx *DB) error { return tx.SignOut(ctx, redis, "w") })
	if err == nil || !strings.Contains(err.Error(), "not inside Tx or As") {
		t.Fatalf("in Tx: %v", err)
	}
	undo := errors.New("undo")
	err = db.Tx(ctx, func(tx *DB) error {
		if count, err := tx.Place(ctx, 50, 2, 1); err != nil || *count != 3 {
			t.Fatalf("place in Tx: %v %v", count, err)
		}
		return undo
	})
	if err != undo || exists(50) {
		t.Fatalf("rolled back: %v %v", err, exists(50))
	}
	if err := db.Tx(ctx, func(tx *DB) error { _, err := tx.Place(ctx, 51, 2, 1); return err }); err != nil || !exists(51) {
		t.Fatalf("committed: %v %v", err, exists(51))
	}

	// Without a redis connection such an action is refused before it runs.
	if err := db.Welcome(ctx, nil, "x", 1); err == nil || exists(-1) {
		t.Fatalf("no redis: %v %v", err, exists(-1))
	}
}
