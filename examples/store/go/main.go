// The store example in Go. typescript/main.ts does the same steps and prints the same lines.
// Run from this directory: DATABASE_URL=postgres://... go run .   (README.md has the steps before it)
// The generated package store imports only the standard library; this program picks the
// driver: pgx through database/sql.
// Each step lives in its own file of this package, one per feature, run in the order below.
package main

import (
	"context"
	"database/sql"
	"log"
	"os"

	"store-example/store"

	_ "github.com/jackc/pgx/v5/stdlib"
)

func main() {
	ctx := context.Background()
	conn, err := sql.Open("pgx", os.Getenv("DATABASE_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	db := store.New(conn)
	for _, step := range []func(context.Context, *store.DB){reset, catalog, customers, orders, search, graph, relations, access, rollback} {
		step(ctx, db)
	}
}

// reset starts clean so the example can run again. Deleting customers cascades to their
// orders, items, reviews and edges.
func reset(ctx context.Context, db *store.DB) {
	for _, table := range []interface {
		Delete(context.Context, store.Cond) (int64, error)
	}{db.SessionCache, db.StockEvent, db.Customer, db.Product, db.Category, db.Supplier} {
		_, err := table.Delete(ctx, store.All())
		check(err)
	}
}
