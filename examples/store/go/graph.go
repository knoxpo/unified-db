// The graph: four edge models, walked through traversal fields with one method per field
// and a hop count each.
package main

import (
	"context"

	"store-example/store"
)

func graph(ctx context.Context, db *store.DB) {
	// Who follows whom, who wants what, what goes with what, who supplies what.
	for _, edge := range []store.FollowsCreate{{FollowerId: 1, FolloweeId: 2}, {FollowerId: 2, FolloweeId: 3}} {
		must(db.Follows.Create(ctx, edge))
	}
	for _, edge := range []store.WishesCreate{{CustomerId: 1, ProductId: 3}, {CustomerId: 1, ProductId: 4}, {CustomerId: 3, ProductId: 4}} {
		must(db.Wishes.Create(ctx, edge))
	}
	for _, edge := range []store.PairsCreate{{BaseId: 3, AddOnId: 1}, {BaseId: 1, AddOnId: 2}} {
		must(db.Pairs.Create(ctx, edge))
	}
	for _, supplier := range []store.SupplierCreate{{Id: 1, Name: "Acme"}, {Id: 2, Name: "Forge"}} {
		must(db.Supplier.Create(ctx, supplier))
	}
	for _, edge := range []store.SuppliesCreate{{SupplierId: 1, ProductId: 1, LeadDays: 7}, {SupplierId: 1, ProductId: 2, LeadDays: 7}, {SupplierId: 2, ProductId: 1, LeadDays: 3}, {SupplierId: 2, ProductId: 3, LeadDays: 5}} {
		must(db.Supplies.Create(ctx, edge))
	}

	who := func(found []store.Customer, err error) []any {
		return each(must(found, err), func(c store.Customer) any { return c.Name })
	}
	what := func(found []store.Product, err error) []any {
		return each(must(found, err), func(p store.Product) any { return p.Name })
	}
	show("ann follows", who(db.ReachCustomerFollowing(ctx, 1, 1))...)
	show("ann reaches", who(db.ReachCustomerFollowing(ctx, 1, 2))...)
	show("cy followers within 2", who(db.ReachCustomerFollowers(ctx, 3, 2))...)
	show("ann wishlist", what(db.ReachCustomerWishlist(ctx, 1, 1))...)
	show("drill wished by", who(db.ReachProductWishedBy(ctx, 4, 1))...)
	// An edge between two models is walked one step.
	_, err := db.ReachCustomerWishlist(ctx, 1, 2)
	show("wishlist 2 steps refused", err != nil)
	show("hammer add-ons within 2", what(db.ReachProductAddOns(ctx, 3, 2))...)
	show("screw is an add-on for", what(db.ReachProductAddOnFor(ctx, 2, 1))...)
	show("acme supplies", what(db.ReachSupplierSupplies(ctx, 1, 1))...)
	suppliers := must(db.ReachProductSuppliers(ctx, 1, 1))
	show("bolt suppliers", each(suppliers, func(s store.Supplier) any { return s.Name })...)
	// An edge is a table too: its own columns are read like any model's.
	leads := must(db.Supplies.FindMany(ctx, store.Query{Where: store.SuppliesCols.ProductId.Eq(1), OrderBy: []store.OrderBy{store.SuppliesCols.LeadDays.Asc()}}))
	show("bolt lead days", each(leads, func(s store.Supplies) any { return s.LeadDays })...)
}
