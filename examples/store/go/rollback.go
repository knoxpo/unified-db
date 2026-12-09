// A transaction that fails changes nothing.
package main

import (
	"context"
	"errors"

	"store-example/store"
)

func rollback(ctx context.Context, db *store.DB) {
	_ = db.Tx(ctx, func(tx *store.DB) error {
		if _, err := tx.Product.Update(ctx, store.ProductCols.Id.Eq(1), store.ProductCols.Price.Set(1)); err != nil {
			return err
		}
		return errors.New("changed my mind")
	})
	show("price after rollback", must(db.Product.FindFirst(ctx, store.Query{Where: store.ProductCols.Id.Eq(1)})).Price)
}
