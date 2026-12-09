// A category tree, and products with typed JSON specs, an embedding and searchable text.
package main

import (
	"context"
	"strings"

	"store-example/store"
)

func catalog(ctx context.Context, db *store.DB) {
	for _, category := range []store.CategoryCreate{{Id: 1, Name: "Hardware"}, {Id: 2, Name: "Fasteners", ParentId: ptr(int64(1))}, {Id: 3, Name: "Tools", ParentId: ptr(int64(1))}} {
		must(db.Category.Create(ctx, category))
	}
	roots := must(db.Category.FindMany(ctx, store.Query{Where: store.CategoryCols.ParentId.IsNull()}))
	check(db.LoadCategoryChildren(ctx, roots))
	for _, root := range roots {
		names := []string{}
		for _, child := range root.Children {
			names = append(names, child.Name)
		}
		show("categories", root.Name+" > "+strings.Join(names, " + "))
	}

	for _, product := range []store.ProductCreate{
		{Id: 1, CategoryId: 2, Sku: "B-M6", Name: "Steel bolt M6", Description: "Zinc plated hex bolt for wood and metal.", Price: 25, Stock: 100, Specs: store.Specs{WeightG: 12, Color: ptr("silver"), Attribute: map[string]string{"thread": "M6x1.0"}}, Embedding: store.Vector{1, 0, 0}},
		{Id: 2, CategoryId: 2, Sku: "S-440", Name: "Wood screw 4x40", Description: "Countersunk screw for timber.", Price: 8, Stock: 500, Specs: store.Specs{WeightG: 4}, Embedding: store.Vector{0.9, 0.1, 0}},
		{Id: 3, CategoryId: 3, Sku: "H-CLAW", Name: "Claw hammer", Description: "Steel hammer with a hickory handle.", Price: 1500, Stock: 10, Specs: store.Specs{WeightG: 600, Color: ptr("black")}, Embedding: store.Vector{0, 1, 0}},
		{Id: 4, CategoryId: 3, Sku: "D-18V", Name: "Cordless drill", Description: "Drill with two batteries.", Price: 8900, Stock: 3, Specs: store.Specs{WeightG: 1500}},
	} {
		must(db.Product.Create(ctx, product))
	}
	show("products", must(db.Product.Count(ctx, store.Cond{})))
	// `thread` is not a declared spec: the `[attribute] Text` line of Specs lets it in.
	bolt := must(db.Product.FindFirst(ctx, store.Query{Where: store.ProductCols.Id.Eq(1)}))
	show("bolt thread", bolt.Specs.Attribute["thread"])
	_, err := db.Product.Create(ctx, store.ProductCreate{Id: 9, CategoryId: 2, Sku: "X", Name: "x", Description: "x", Price: 1, Stock: 1, Specs: store.Specs{WeightG: 0}})
	show("bad specs", refused(err))
}
