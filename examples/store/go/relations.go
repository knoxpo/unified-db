// Relations in both directions: loading a customer's orders and their items, and filtering
// products by their category.
package main

import (
	"context"
	"fmt"

	"store-example/store"
)

func relations(ctx context.Context, db *store.DB) {
	anns := must(db.Customer.FindMany(ctx, store.Query{Where: store.CustomerCols.Id.Eq(1)}))
	check(db.LoadCustomerOrders(ctx, anns))
	check(db.LoadOrderItems(ctx, anns[0].Orders))
	show("ann orders", each(anns[0].Orders, func(o store.Order) any { return fmt.Sprintf("%d with %d items", o.Id, len(o.Items)) })...)
	tools := must(db.Product.FindMany(ctx, store.Query{Where: store.WhereProductCategory(store.CategoryCols.Name.Eq("Tools")), OrderBy: []store.OrderBy{store.ProductCols.Id.Asc()}}))
	show("tools", each(tools, func(p store.Product) any { return p.Name })...)
}
