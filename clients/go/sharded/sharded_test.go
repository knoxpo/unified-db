// Rules the Go client applies itself (rules "client") on tables Citus spreads over its nodes,
// and a client limited to one shard key. Needs UDB_CITUS_SHARDED_URL naming a database of a
// Citus coordinator that `udb push` gave clients/rust/sharded/sharded.udb; the test empties
// its tables. With worker nodes added, the statements run in the workers' own sessions, and
// the auth values As sets must decide there too.
package sharded

import (
	"context"
	"os"
	"strings"
	"testing"
)

func TestClientRulesHoldOnDistributedTables(t *testing.T) {
	url := os.Getenv("UDB_CITUS_SHARDED_URL")
	if url == "" {
		t.Skip("set UDB_CITUS_SHARDED_URL")
	}
	ctx := context.Background()
	conn := open(t, url)
	db := New(conn)
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	for _, clear := range []func() (int64, error){
		func() (int64, error) { return db.Order.Delete(ctx, All()) },
		func() (int64, error) { return db.Customer.Delete(ctx, All()) },
		func() (int64, error) { return db.Country.Delete(ctx, All()) },
	} {
		_, err := clear()
		must(err)
	}
	_, err := db.Country.Create(ctx, CountryCreate{Code: "in"})
	must(err)
	for _, id := range []int64{1, 2} {
		_, err := db.Customer.Create(ctx, CustomerCreate{Id: id, Name: "c"})
		must(err)
		_, err = db.Order.Create(ctx, OrderCreate{CustomerId: id, Id: 1, Country: "in", Note: "first"})
		must(err)
	}
	buyer := Auth{Role: RoleBuyer, UserId: 1}
	// A client limited to a shard key searches that key's rows only.
	for client, want := range map[*DB]int{db: 2, db.Shard(int64(1)): 1} {
		hits, err := client.Order.Search(ctx, "notes", "first", 10)
		if err != nil || len(hits) != want {
			t.Fatalf("search found %d, want %d: %v", len(hits), want, err)
		}
	}

	// As a buyer, with and without the client limited to the buyer's shard key: the buyer's
	// rows only, and writes the rules allow go through.
	for _, client := range []*DB{db, db.Shard(int64(1))} {
		must(client.As(ctx, buyer, func(tx *DB) error {
			n, err := tx.Order.Count(ctx, Cond{})
			if err != nil || n != 1 {
				t.Fatalf("the buyer counts %d orders, %v", n, err)
			}
			made, err := tx.Order.Create(ctx, OrderCreate{CustomerId: 1, Id: 2, Country: "in", Note: "second"})
			if err != nil || made.Id != 2 {
				t.Fatalf("create: %+v, %v", made, err)
			}
			changed, err := tx.Order.Update(ctx, All(), OrderCols.Note.Set("edited"))
			if err != nil || len(changed) != 2 {
				t.Fatalf("update changed %d, %v", len(changed), err)
			}
			gone, err := tx.Order.Delete(ctx, OrderCols.Id.Eq(2))
			if err != nil || gone != 1 {
				t.Fatalf("delete removed %d, %v", gone, err)
			}
			return nil
		}))
	}
	// A row for another buyer fails the statement that writes it and does not stand.
	err = db.As(ctx, buyer, func(tx *DB) error {
		_, err := tx.Order.Create(ctx, OrderCreate{CustomerId: 2, Id: 9, Country: "in", Note: "stray"})
		return err
	})
	if err == nil || !strings.Contains(err.Error(), "violates the rules of role buyer for Order") {
		t.Fatalf("a row for another buyer: %v", err)
	}
	if n, err := db.Order.Count(ctx, OrderCols.Id.Eq(9)); err != nil || n != 0 {
		t.Fatalf("a refused row stood: %d, %v", n, err)
	}
	// Only the buyer's own row was ever changed.
	theirs, err := db.Order.FindFirst(ctx, Query{Where: OrderCols.CustomerId.Eq(2)})
	if err != nil || theirs == nil || theirs.Note != "first" {
		t.Fatalf("the other buyer's order: %+v, %v", theirs, err)
	}
}
