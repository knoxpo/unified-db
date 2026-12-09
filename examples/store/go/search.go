// Full-text search (ts_rank) and nearest neighbours (pgvector cosine).
package main

import (
	"context"
	"fmt"

	"store-example/store"
)

func search(ctx context.Context, db *store.DB) {
	hits := must(db.Product.Search(ctx, "product_text", "hammer or bolt", 5))
	show("search", each(hits, func(h store.Hit[store.Product]) any { return h.Record.Name })...)
	near := must(db.Product.Nearest(ctx, store.ProductCols.Embedding, store.Vector{1, 0, 0}, store.Cosine, 2, store.Cond{}))
	show("nearest", each(near, func(n store.Near[store.Product]) any { return fmt.Sprintf("%s %.3f", n.Record.Name, n.Distance) })...)
}
