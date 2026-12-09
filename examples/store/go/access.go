// Access rules: run as a role, a request sees and changes only what the schema's rules allow.
// The program's own connection, used by every other step, is not restricted.
package main

import (
	"context"

	"store-example/store"
)

var (
	asAnn   = store.Auth{Role: store.RoleCustomer, UserId: 1}
	asAdmin = store.Auth{Role: store.RoleAdmin}
)

func access(ctx context.Context, db *store.DB) {
	byID := store.Query{OrderBy: []store.OrderBy{store.OrderCols.Id.Asc()}}
	orderIDs := func(found []store.Order, err error) []any {
		return each(must(found, err), func(o store.Order) any { return o.Id })
	}
	// as runs fn as auth and returns its error, or the refusal.
	as := func(auth store.Auth, fn func(tx *store.DB) error) error { return db.As(ctx, auth, fn) }
	createOrder := func(customer int64) func(tx *store.DB) error {
		return func(tx *store.DB) error {
			_, err := tx.Order.Create(ctx, store.OrderCreate{Id: 101, CustomerId: customer})
			return err
		}
	}

	check(as(asAnn, func(tx *store.DB) error {
		show("ann sees orders", orderIDs(tx.Order.FindMany(ctx, byID))...)
		return nil
	}))
	show("order for bob as ann refused", refused(as(asAnn, createOrder(2))) != "accepted")
	check(as(asAnn, createOrder(1)))
	check(as(asAnn, func(tx *store.DB) error {
		seen := must(tx.Customer.FindMany(ctx, store.Query{}))
		show("ann sees customers", each(seen, func(c store.Customer) any { return c.Name })...)
		return nil
	}))
	// Product.cost is @deny(read, customer), so reading whole products is refused.
	err := as(asAnn, func(tx *store.DB) error {
		_, err := tx.Product.FindMany(ctx, store.Query{})
		return err
	})
	show("cost hidden from ann", refused(err) != "accepted")
	check(as(asAdmin, func(tx *store.DB) error {
		show("admin sees orders", orderIDs(tx.Order.FindMany(ctx, byID))...)
		return nil
	}))

	review := func(id, customer int64) string {
		return refused(as(asAnn, func(tx *store.DB) error {
			_, err := tx.Review.Create(ctx, store.ReviewCreate{Id: id, ProductId: 3, CustomerId: customer, Rating: 4, Body: "solid"})
			return err
		}))
	}
	show("ann reviews claw hammer", review(2, 1))
	show("ann reviews as bob refused", review(3, 2) != "accepted")
}
