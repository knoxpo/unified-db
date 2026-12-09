// The schema's logic: a function, two procedures and the triggers they set off.
package main

import (
	"context"
	"fmt"
	"strings"

	"store-example/store"
)

func orders(ctx context.Context, db *store.DB) {
	order := func() *store.Order {
		return must(db.Order.FindFirst(ctx, store.Query{Where: store.OrderCols.Id.Eq(100)}))
	}

	// The keepOrderTotal trigger keeps the total, and the orderTotal function computes the same.
	must(db.Order.Create(ctx, store.OrderCreate{Id: 100, CustomerId: 1}))
	for _, item := range []store.OrderItemCreate{{OrderId: 100, ProductId: 1, Qty: 10, UnitPrice: 25}, {OrderId: 100, ProductId: 3, Qty: 1, UnitPrice: 1500}} {
		must(db.OrderItem.Create(ctx, item))
	}
	show("order total from trigger", order().Total)
	show("order total from function", *must(db.OrderTotal(ctx, 100)))
	// Made by the database with objectId() from the crypto plugin: 24 hex digits.
	ref := order().Ref
	show("order ref", len(ref), strings.Trim(ref, "0123456789abcdef") == "")

	// A procedure that refuses a bad amount; the auditStock trigger records each change.
	check(db.Restock(ctx, 1, 50))
	show("restock 0", refused(db.Restock(ctx, 1, 0)))

	// Paying takes stock and promotes the customer through two more triggers.
	check(db.PayOrder(ctx, 100))
	show("order 100", order().Status)
	stock := must(db.Product.FindMany(ctx, store.Query{Where: store.ProductCols.Id.In(1, 3), OrderBy: []store.OrderBy{store.ProductCols.Id.Asc()}}))
	show("stock", each(stock, func(p store.Product) any { return fmt.Sprintf("%s %d", p.Name, p.Stock) })...)
	events := must(db.StockEvent.FindMany(ctx, store.Query{OrderBy: []store.OrderBy{store.StockEventCols.Delta.Asc()}}))
	show("stock events", each(events, func(e store.StockEvent) any { return e.Delta })...)
	show("ann tier", must(db.Customer.FindFirst(ctx, store.Query{Where: store.CustomerCols.Id.Eq(1)})).Tier)
	show("pay again", refused(db.PayOrder(ctx, 100)))

	// The checkRating trigger.
	_, err := db.Review.Create(ctx, store.ReviewCreate{Id: 1, ProductId: 3, CustomerId: 1, Rating: 7, Body: "great"})
	show("rating 7", refused(err))
	must(db.Review.Create(ctx, store.ReviewCreate{Id: 1, ProductId: 3, CustomerId: 1, Rating: 5, Body: "great"}))
	show("reviews", must(db.Review.Count(ctx, store.WhereReviewProduct(store.ProductCols.Name.Eq("Claw hammer")))))
}
