// Customers with a typed JSON address (tier and created_at are database defaults), and a
// row in the memory-only session cache.
package main

import (
	"context"
	"fmt"
	"strings"

	"store-example/store"
)

func customers(ctx context.Context, db *store.DB) {
	for _, c := range []struct {
		id         int64
		name, city string
	}{{1, "Ann", "Pune"}, {2, "Bob", "Lisbon"}, {3, "Cy", "Austin"}} {
		address := store.Address{Street: "1 Main St", City: c.city, Country: "XX"}
		must(db.Customer.Create(ctx, store.CustomerCreate{Id: c.id, Email: strings.ToLower(c.name) + "@example.com", Name: c.name, Address: address}))
	}
	must(db.SessionCache.Create(ctx, store.SessionCacheCreate{Token: "t-ann", CustomerId: 1}))
	all := must(db.Customer.FindMany(ctx, store.Query{OrderBy: []store.OrderBy{store.CustomerCols.Id.Asc()}}))
	show("customers", each(all, func(c store.Customer) any { return fmt.Sprintf("%s %s", c.Name, c.Tier) })...)
	show("sessions", must(db.SessionCache.Count(ctx, store.Cond{})))
}
