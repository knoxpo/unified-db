// The same statements through the generated Go client that rust/src/bin/bench.rs sends
// through the generated Rust client, timed the same way. ../../bench.sh runs both.
//
//	STORE_DATABASE_URL=postgres://... go run ./bench
package main

import (
	"context"
	"database/sql"
	"fmt"
	"log"
	"os"
	"sort"
	"sync"
	"sync/atomic"
	"time"

	"store-example/store"

	_ "github.com/jackc/pgx/v5/stdlib"
)

const (
	products    = 2000
	connections = 16
)

// measure runs op(i) total times over tasks goroutines and prints operations per second and
// the p50 and p99 latency in microseconds.
func measure(what string, tasks int, total int64, op func(i int64) error) {
	// The first tenth warms up: connections open, statements prepared.
	for round, total := range []int64{total / 10, total} {
		var next atomic.Int64
		var all []time.Duration
		var lock sync.Mutex
		var wait sync.WaitGroup
		started := time.Now()
		for range tasks {
			wait.Add(1)
			go func() {
				defer wait.Done()
				var taken []time.Duration
				for {
					i := next.Add(1) - 1
					if i >= total {
						break
					}
					at := time.Now()
					if err := op(i); err != nil {
						log.Fatal(err)
					}
					taken = append(taken, time.Since(at))
				}
				lock.Lock()
				all = append(all, taken...)
				lock.Unlock()
			}()
		}
		wait.Wait()
		elapsed := time.Since(started).Seconds()
		sort.Slice(all, func(a, b int) bool { return all[a] < all[b] })
		at := func(q float64) int64 { return all[int(float64(len(all)-1)*q)].Microseconds() }
		if round == 1 {
			fmt.Printf("| %s | Go | %d | %.0f | %d | %d |\n", what, tasks, float64(total)/elapsed, at(0.5), at(0.99))
		}
	}
}

func id(i int64) int64 { return (i*7919)%(products-100) + 1 }

func main() {
	ctx := context.Background()
	conn, err := sql.Open("pgx", os.Getenv("STORE_DATABASE_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	conn.SetMaxOpenConns(connections)
	conn.SetMaxIdleConns(connections)
	db := store.New(conn)
	check := func(err error) {
		if err != nil {
			log.Fatal(err)
		}
	}
	clear := func() {
		for _, each := range []func() (int64, error){
			func() (int64, error) { return db.StockEvent.Delete(ctx, store.All()) },
			func() (int64, error) { return db.Customer.Delete(ctx, store.All()) },
			func() (int64, error) { return db.Product.Delete(ctx, store.All()) },
			func() (int64, error) { return db.Category.Delete(ctx, store.All()) },
			func() (int64, error) { return db.Supplier.Delete(ctx, store.All()) },
		} {
			_, err := each()
			check(err)
		}
	}
	clear()
	_, err = db.Category.Create(ctx, store.CategoryCreate{Id: 1, Name: "Hardware"})
	check(err)
	color := "silver"
	check(db.Tx(ctx, func(tx *store.DB) error {
		for n := int64(1); n <= products; n++ {
			specs := store.Specs{WeightG: 12, Color: &color, Attribute: map[string]string{"thread": "M6x1.0"}}
			_, err := tx.Product.Create(ctx, store.ProductCreate{Id: n, CategoryId: 1, Sku: fmt.Sprintf("SKU-%d", n), Name: fmt.Sprintf("Product number %d", n), Description: "Zinc plated hex bolt for wood and metal.", Price: n * 7, Stock: 100, Specs: specs})
			if err != nil {
				return err
			}
		}
		return nil
	}))
	var supplier atomic.Int64

	for _, tasks := range []int{1, 32} {
		scale := int64(1)
		if tasks > 1 {
			scale = 5
		}
		measure("read one row by key", tasks, 8000*scale, func(i int64) error {
			_, err := db.Product.FindFirst(ctx, store.Query{Where: store.ProductCols.Id.Eq(id(i))})
			return err
		})
		measure("read 100 rows", tasks, 2000*scale, func(i int64) error {
			_, err := db.Product.FindMany(ctx, store.Query{Where: store.ProductCols.Id.Gte(id(i)), OrderBy: []store.OrderBy{store.ProductCols.Id.Asc()}, Limit: 100})
			return err
		})
		measure("update one row, returning it", tasks, 4000*scale, func(i int64) error {
			_, err := db.Product.Update(ctx, store.ProductCols.Id.Eq(id(i)), store.ProductCols.Stock.Set(i))
			return err
		})
		measure("insert one row, returning it", tasks, 4000*scale, func(int64) error {
			_, err := db.Supplier.Create(ctx, store.SupplierCreate{Id: supplier.Add(1), Name: "Acme"})
			return err
		})
		measure("transaction: read, then update", tasks, 2000*scale, func(i int64) error {
			return db.Tx(ctx, func(tx *store.DB) error {
				found, err := tx.Product.FindFirst(ctx, store.Query{Where: store.ProductCols.Id.Eq(id(i))})
				if err != nil {
					return err
				}
				stock := int64(1)
				if found != nil {
					stock = found.Stock + 1
				}
				_, err = tx.Product.Update(ctx, store.ProductCols.Id.Eq(id(i)), store.ProductCols.Stock.Set(stock))
				return err
			})
		})
	}
	clear()
}
