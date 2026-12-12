// Read routing in the Go client, against a real primary and its streaming standby:
// UDB_PG_URL names the primary, as a superuser, UDB_PG_REPLICA_URL the standby, and the
// built udb (cargo build -p udb, or UDB_BIN) pushes the schema. Replay is paused on the
// standby so that it is behind for certain. The TypeScript client is held to the same
// (clients/typescript/test/route.test.ts).
package routed

import (
	"context"
	"fmt"
	"net/url"
	"os"
	osexec "os/exec"
	"reflect"
	"strings"
	"testing"
	"time"
)

func TestAReadAfterAWriteReturnsTheWriteWhileTheStandbyIsBehind(t *testing.T) {
	primary, replica, udb := os.Getenv("UDB_PG_URL"), os.Getenv("UDB_PG_REPLICA_URL"), os.Getenv("UDB_BIN")
	if udb == "" {
		udb = "../../../target/debug/udb"
	}
	if primary == "" || replica == "" {
		t.Skip("set UDB_PG_URL and UDB_PG_REPLICA_URL")
	}
	if _, err := os.Stat(udb); err != nil {
		t.Skip("build udb: cargo build -p udb")
	}
	ctx := context.Background()
	name := fmt.Sprintf("udb_goroute_%d", os.Getpid())
	admin, standbyAdmin := open(t, primary), open(t, replica)
	if _, err := admin.Exec("CREATE DATABASE " + name); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		standbyAdmin.Exec("SELECT pg_wal_replay_resume()")
		admin.Exec("DROP DATABASE " + name + " WITH (FORCE)")
	})
	at := func(server string) string {
		u, err := url.Parse(server)
		if err != nil {
			t.Fatal(err)
		}
		u.Path = "/" + name
		return u.String()
	}
	// The standby is someone's server, whatever it is called there: the push leaves the
	// cluster alone, and the client checks for itself what it is handed.
	push := osexec.Command(udb, "push", "routed.udb", "--no-cluster")
	push.Env = append(os.Environ(), "UDB_PG_URL="+at(primary))
	if out, err := push.CombinedOutput(); err != nil {
		t.Fatalf("udb push: %v\n%s", err, out)
	}
	caughtUp := func() {
		t.Helper()
		var lsn string
		if err := admin.QueryRow("SELECT pg_current_wal_lsn()::text").Scan(&lsn); err != nil {
			t.Fatal(err)
		}
		for i := 0; i < 100; i++ {
			var reached bool
			if err := standbyAdmin.QueryRow("SELECT pg_last_wal_replay_lsn() >= $1::pg_lsn", lsn).Scan(&reached); err == nil && reached {
				return
			}
			time.Sleep(50 * time.Millisecond)
		}
		t.Fatal("the standby did not catch up")
	}
	caughtUp()
	conn, standby := open(t, at(primary)), open(t, at(replica))

	// An address that is not a standby is refused before any call, and so is a standby
	// where the primary belongs.
	if err := New(conn).Route(ctx, Standbys{Replica: conn}); err == nil || !strings.Contains(err.Error(), "replica is not a standby") {
		t.Fatalf("a primary as the standby: %v", err)
	}
	if err := New(standby).Route(ctx, Standbys{Replica: standby}); err == nil || !strings.Contains(err.Error(), "must be the primary") {
		t.Fatalf("a standby as the primary: %v", err)
	}

	db := New(conn)
	if err := db.Route(ctx, Standbys{Replica: standby}); err != nil {
		t.Fatal(err)
	}
	notes := func() []Note {
		t.Helper()
		rows, err := db.Note.FindMany(ctx, Query{OrderBy: []OrderBy{NoteCols.Id.Asc()}})
		if err != nil {
			t.Fatal(err)
		}
		return rows
	}
	if got := notes(); len(got) != 0 || db.Routed() != (Route{Target: "standby", Standby: "replica"}) {
		t.Fatalf("a first read: %v %+v", got, db.Routed())
	}

	// Replay stops on the standby: whatever is written now, it cannot show.
	if _, err := standbyAdmin.Exec("SELECT pg_wal_replay_pause()"); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Note.Create(ctx, NoteCreate{Id: 1, Body: "written"}); err != nil {
		t.Fatal(err)
	}
	written := []Note{{Id: 1, Body: "written"}}
	if got := notes(); !reflect.DeepEqual(got, written) || db.Routed() != (Route{Target: "primary", Pinned: "after-write"}) {
		t.Fatalf("a read after a write: %v %+v", got, db.Routed())
	}
	if count, err := db.Note.Count(ctx, Cond{}); err != nil || count != 1 || db.Routed().Target != "primary" {
		t.Fatalf("count: %d %v %+v", count, err, db.Routed())
	}
	if count, err := db.Notes(ctx); err != nil || count == nil || *count != 1 || db.Routed().Target != "primary" {
		t.Fatalf("a function that only reads: %v %v %+v", count, err, db.Routed())
	}
	// Nothing reached the standby meanwhile but questions about its position.
	var seen int
	if err := standby.QueryRow(`SELECT count(*) FROM "Note"`).Scan(&seen); err != nil || seen != 0 {
		t.Fatalf("the standby holds %d notes: %v", seen, err)
	}

	// Once it has replayed the write, reads return to it, and the function with them.
	if _, err := standbyAdmin.Exec("SELECT pg_wal_replay_resume()"); err != nil {
		t.Fatal(err)
	}
	caughtUp()
	if got := notes(); !reflect.DeepEqual(got, written) || db.Routed() != (Route{Target: "standby", Standby: "replica"}) {
		t.Fatalf("after replay: %v %+v", got, db.Routed())
	}
	if count, err := db.Notes(ctx); err != nil || *count != 1 || db.Routed().Target != "standby" {
		t.Fatalf("the function after replay: %v %v %+v", count, err, db.Routed())
	}

	// A procedure writes: it runs on the primary, and the read after it waits for the standby.
	if err := db.Clear(ctx); err != nil {
		t.Fatal(err)
	}
	if got := notes(); len(got) != 0 {
		t.Fatalf("after the procedure: %v %+v", got, db.Routed())
	}
	// Inside a transaction every statement is the primary's, reads included.
	err := db.Tx(ctx, func(tx *DB) error {
		if _, err := tx.Note.Create(ctx, NoteCreate{Id: 2, Body: "in tx"}); err != nil {
			return err
		}
		rows, err := tx.Note.FindMany(ctx, Query{})
		if err == nil && len(rows) != 1 {
			err = fmt.Errorf("the transaction does not see its own write: %v", rows)
		}
		return err
	})
	if err != nil {
		t.Fatal(err)
	}

	// A transaction that only reads. Behind this client's write the standby is not used:
	// the transaction is the primary's, and the server refuses a write in it.
	where := func(tx *DB) (recovering bool, readOnly string, err error) {
		rows, err := tx.q.QueryContext(ctx, "SELECT pg_is_in_recovery(), current_setting('transaction_read_only')")
		if err != nil {
			return false, "", err
		}
		defer rows.Close()
		rows.Next()
		return recovering, readOnly, rows.Scan(&recovering, &readOnly)
	}
	if _, err := standbyAdmin.Exec("SELECT pg_wal_replay_pause()"); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Note.Create(ctx, NoteCreate{Id: 3, Body: "third"}); err != nil {
		t.Fatal(err)
	}
	err = db.Read(ctx, func(tx *DB) error {
		recovering, readOnly, err := where(tx)
		if err != nil || recovering || readOnly != "on" {
			return fmt.Errorf("behind a write: recovering %v, read only %q: %v", recovering, readOnly, err)
		}
		if count, err := tx.Note.Count(ctx, Cond{}); err != nil || count != 2 {
			return fmt.Errorf("the primary's rows: %d %v", count, err)
		}
		_, err = tx.Note.Create(ctx, NoteCreate{Id: 4, Body: "refused"})
		if SQLState(err) != "25006" {
			return fmt.Errorf("a write in a transaction that only reads: %v", err)
		}
		return nil
	})
	if err != nil || db.Routed() != (Route{Target: "primary", Pinned: "after-write"}) {
		t.Fatalf("a read transaction behind a write: %v %+v", err, db.Routed())
	}
	// Once the standby shows the write, the transaction is the standby's: one snapshot there.
	if _, err := standbyAdmin.Exec("SELECT pg_wal_replay_resume()"); err != nil {
		t.Fatal(err)
	}
	caughtUp()
	err = db.Read(ctx, func(tx *DB) error {
		recovering, readOnly, err := where(tx)
		if err != nil || !recovering || readOnly != "on" {
			return fmt.Errorf("after replay: recovering %v, read only %q: %v", recovering, readOnly, err)
		}
		rows, err := tx.Note.FindMany(ctx, Query{})
		if err == nil && len(rows) != 2 {
			err = fmt.Errorf("the standby's rows: %v", rows)
		}
		return err
	})
	if err != nil || db.Routed() != (Route{Target: "standby", Standby: "replica"}) {
		t.Fatalf("a read transaction on the standby: %v %+v", err, db.Routed())
	}
	// Nothing was written by either: the refused row is nowhere.
	if count, err := db.Note.Count(ctx, NoteCols.Id.Eq(4)); err != nil || count != 0 {
		t.Fatalf("the refused write: %d %v", count, err)
	}
	// Inside Tx there is no transaction of its own to make read-only.
	err = db.Tx(ctx, func(tx *DB) error { return tx.Read(ctx, func(*DB) error { return nil }) })
	if err == nil || !strings.Contains(err.Error(), "Read runs its own transaction") {
		t.Fatalf("Read inside Tx: %v", err)
	}
}
