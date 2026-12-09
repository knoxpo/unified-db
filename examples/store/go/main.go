// The store example in Go. typescript/main.ts does the same steps and prints the same lines.
// Run from this directory: DATABASE_URL=postgres://... go run .   (README.md has the steps before it)
// The generated package store imports only the standard library; this program picks the
// driver: pgx through database/sql.
package main

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"log"
	"os"
	"strings"

	"store-example/store"

	"github.com/jackc/pgx/v5/pgconn"
	_ "github.com/jackc/pgx/v5/stdlib"
)

func ptr[T any](v T) *T { return &v }

func show(label string, values ...any) {
	parts := make([]string, len(values))
	for i, v := range values {
		parts[i] = fmt.Sprint(v)
	}
	fmt.Printf("%s: %s\n", label, strings.Join(parts, ", "))
}

// refused is PostgreSQL's own message, as the TypeScript client reports it.
func refused(err error) string {
	var pg *pgconn.PgError
	switch {
	case err == nil:
		return "accepted"
	case errors.As(err, &pg):
		return pg.Message
	default:
		return err.Error()
	}
}

func each[T any](items []T, text func(T) any) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = text(item)
	}
	return out
}

func main() {
	ctx := context.Background()
	conn, err := sql.Open("pgx", os.Getenv("DATABASE_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	db := store.New(conn)
	check := func(err error) {
		if err != nil {
			log.Fatal(err)
		}
	}

	// Start clean so the example can run again. Deleting customers cascades to their orders,
	// items, reviews and follows.
	for _, clear := range []func() (int64, error){
		func() (int64, error) { return db.SessionCache.Delete(ctx, store.All()) },
		func() (int64, error) { return db.StockEvent.Delete(ctx, store.All()) },
		func() (int64, error) { return db.Customer.Delete(ctx, store.All()) },
		func() (int64, error) { return db.Product.Delete(ctx, store.All()) },
		func() (int64, error) { return db.Category.Delete(ctx, store.All()) },
		func() (int64, error) { return db.Supplier.Delete(ctx, store.All()) },
	} {
		_, err := clear()
		check(err)
	}

	// A category tree.
	for _, category := range []store.CategoryCreate{{Id: 1, Name: "Hardware"}, {Id: 2, Name: "Fasteners", ParentId: ptr(int64(1))}, {Id: 3, Name: "Tools", ParentId: ptr(int64(1))}} {
		_, err := db.Category.Create(ctx, category)
		check(err)
	}
	roots, err := db.Category.FindMany(ctx, store.Query{Where: store.CategoryCols.ParentId.IsNull()})
	check(err)
	check(db.LoadCategoryChildren(ctx, roots))
	for _, root := range roots {
		names := []string{}
		for _, child := range root.Children {
			names = append(names, child.Name)
		}
		show("categories", root.Name+" > "+strings.Join(names, " + "))
	}

	// Products: typed JSON specs, an embedding for similarity, text for search.
	for _, product := range []store.ProductCreate{
		{Id: 1, CategoryId: 2, Sku: "B-M6", Name: "Steel bolt M6", Description: "Zinc plated hex bolt for wood and metal.", Price: 25, Stock: 100, Specs: store.Specs{WeightG: 12, Color: ptr("silver"), Attribute: map[string]string{"thread": "M6x1.0"}}, Embedding: store.Vector{1, 0, 0}},
		{Id: 2, CategoryId: 2, Sku: "S-440", Name: "Wood screw 4x40", Description: "Countersunk screw for timber.", Price: 8, Stock: 500, Specs: store.Specs{WeightG: 4}, Embedding: store.Vector{0.9, 0.1, 0}},
		{Id: 3, CategoryId: 3, Sku: "H-CLAW", Name: "Claw hammer", Description: "Steel hammer with a hickory handle.", Price: 1500, Stock: 10, Specs: store.Specs{WeightG: 600, Color: ptr("black")}, Embedding: store.Vector{0, 1, 0}},
		{Id: 4, CategoryId: 3, Sku: "D-18V", Name: "Cordless drill", Description: "Drill with two batteries.", Price: 8900, Stock: 3, Specs: store.Specs{WeightG: 1500}},
	} {
		_, err := db.Product.Create(ctx, product)
		check(err)
	}
	products, err := db.Product.Count(ctx, store.Cond{})
	check(err)
	show("products", products)
	// `thread` is not a declared spec: the `[attribute] Text` line of Specs lets it in.
	bolt, err := db.Product.FindFirst(ctx, store.Query{Where: store.ProductCols.Id.Eq(1)})
	check(err)
	show("bolt thread", bolt.Specs.Attribute["thread"])
	_, err = db.Product.Create(ctx, store.ProductCreate{Id: 9, CategoryId: 2, Sku: "X", Name: "x", Description: "x", Price: 1, Stock: 1, Specs: store.Specs{WeightG: 0}})
	show("bad specs", refused(err))

	// Customers with a typed JSON address; tier and created_at are database defaults.
	for _, c := range []struct {
		id         int64
		name, city string
	}{{1, "Ann", "Pune"}, {2, "Bob", "Lisbon"}, {3, "Cy", "Austin"}} {
		address := store.Address{Street: "1 Main St", City: c.city, Country: "XX"}
		_, err := db.Customer.Create(ctx, store.CustomerCreate{Id: c.id, Email: strings.ToLower(c.name) + "@example.com", Name: c.name, Address: address})
		check(err)
	}
	// Edges: who follows whom, who wants what, what goes with what, who supplies what.
	for _, edge := range []store.FollowsCreate{{FollowerId: 1, FolloweeId: 2}, {FollowerId: 2, FolloweeId: 3}} {
		_, err := db.Follows.Create(ctx, edge)
		check(err)
	}
	for _, edge := range []store.WishesCreate{{CustomerId: 1, ProductId: 3}, {CustomerId: 1, ProductId: 4}, {CustomerId: 3, ProductId: 4}} {
		_, err := db.Wishes.Create(ctx, edge)
		check(err)
	}
	for _, edge := range []store.PairsCreate{{BaseId: 3, AddOnId: 1}, {BaseId: 1, AddOnId: 2}} {
		_, err := db.Pairs.Create(ctx, edge)
		check(err)
	}
	for _, supplier := range []store.SupplierCreate{{Id: 1, Name: "Acme"}, {Id: 2, Name: "Forge"}} {
		_, err := db.Supplier.Create(ctx, supplier)
		check(err)
	}
	for _, edge := range []store.SuppliesCreate{{SupplierId: 1, ProductId: 1, LeadDays: 7}, {SupplierId: 1, ProductId: 2, LeadDays: 7}, {SupplierId: 2, ProductId: 1, LeadDays: 3}, {SupplierId: 2, ProductId: 3, LeadDays: 5}} {
		_, err := db.Supplies.Create(ctx, edge)
		check(err)
	}
	_, err = db.SessionCache.Create(ctx, store.SessionCacheCreate{Token: "t-ann", CustomerId: 1})
	check(err)
	customers, err := db.Customer.FindMany(ctx, store.Query{OrderBy: []store.OrderBy{store.CustomerCols.Id.Asc()}})
	check(err)
	show("customers", each(customers, func(c store.Customer) any { return fmt.Sprintf("%s %s", c.Name, c.Tier) })...)
	sessions, err := db.SessionCache.Count(ctx, store.Cond{})
	check(err)
	show("sessions", sessions)

	// An order: the keepOrderTotal trigger keeps its total, and orderTotal computes the same.
	_, err = db.Order.Create(ctx, store.OrderCreate{Id: 100, CustomerId: 1})
	check(err)
	for _, item := range []store.OrderItemCreate{{OrderId: 100, ProductId: 1, Qty: 10, UnitPrice: 25}, {OrderId: 100, ProductId: 3, Qty: 1, UnitPrice: 1500}} {
		_, err := db.OrderItem.Create(ctx, item)
		check(err)
	}
	order := func() *store.Order {
		found, err := db.Order.FindFirst(ctx, store.Query{Where: store.OrderCols.Id.Eq(100)})
		check(err)
		return found
	}
	show("order total from trigger", order().Total)
	total, err := db.OrderTotal(ctx, 100)
	check(err)
	show("order total from function", *total)
	// Made by the database with objectId() from the crypto plugin: 24 hex digits.
	ref := order().Ref
	show("order ref", len(ref), strings.Trim(ref, "0123456789abcdef") == "")

	// A procedure that refuses a bad amount; the auditStock trigger records each change.
	check(db.Restock(ctx, 1, 50))
	show("restock 0", refused(db.Restock(ctx, 1, 0)))

	// Paying takes stock and promotes the customer through two more triggers.
	check(db.PayOrder(ctx, 100))
	show("order 100", order().Status)
	stock, err := db.Product.FindMany(ctx, store.Query{Where: store.ProductCols.Id.In(1, 3), OrderBy: []store.OrderBy{store.ProductCols.Id.Asc()}})
	check(err)
	show("stock", each(stock, func(p store.Product) any { return fmt.Sprintf("%s %d", p.Name, p.Stock) })...)
	events, err := db.StockEvent.FindMany(ctx, store.Query{OrderBy: []store.OrderBy{store.StockEventCols.Delta.Asc()}})
	check(err)
	show("stock events", each(events, func(e store.StockEvent) any { return e.Delta })...)
	ann, err := db.Customer.FindFirst(ctx, store.Query{Where: store.CustomerCols.Id.Eq(1)})
	check(err)
	show("ann tier", ann.Tier)
	show("pay again", refused(db.PayOrder(ctx, 100)))

	// The checkRating trigger.
	_, err = db.Review.Create(ctx, store.ReviewCreate{Id: 1, ProductId: 3, CustomerId: 1, Rating: 7, Body: "great"})
	show("rating 7", refused(err))
	_, err = db.Review.Create(ctx, store.ReviewCreate{Id: 1, ProductId: 3, CustomerId: 1, Rating: 5, Body: "great"})
	check(err)
	reviews, err := db.Review.Count(ctx, store.WhereReviewProduct(store.ProductCols.Name.Eq("Claw hammer")))
	check(err)
	show("reviews", reviews)

	// Search and similarity.
	hits, err := db.Product.Search(ctx, "product_text", "hammer or bolt", 5)
	check(err)
	show("search", each(hits, func(h store.Hit[store.Product]) any { return h.Record.Name })...)
	near, err := db.Product.Nearest(ctx, store.ProductCols.Embedding, store.Vector{1, 0, 0}, store.Cosine, 2, store.Cond{})
	check(err)
	show("nearest", each(near, func(n store.Near[store.Product]) any { return fmt.Sprintf("%s %.3f", n.Record.Name, n.Distance) })...)

	// The graph, through traversal fields: one method per field, a hop count each.
	who := func(found []store.Customer, err error) []any {
		check(err)
		return each(found, func(c store.Customer) any { return c.Name })
	}
	what := func(found []store.Product, err error) []any {
		check(err)
		return each(found, func(p store.Product) any { return p.Name })
	}
	show("ann follows", who(db.ReachCustomerFollowing(ctx, 1, 1))...)
	show("ann reaches", who(db.ReachCustomerFollowing(ctx, 1, 2))...)
	show("cy followers within 2", who(db.ReachCustomerFollowers(ctx, 3, 2))...)
	show("ann wishlist", what(db.ReachCustomerWishlist(ctx, 1, 1))...)
	show("drill wished by", who(db.ReachProductWishedBy(ctx, 4, 1))...)
	_, err = db.ReachCustomerWishlist(ctx, 1, 2)
	show("wishlist 2 steps refused", err != nil)
	show("hammer add-ons within 2", what(db.ReachProductAddOns(ctx, 3, 2))...)
	show("screw is an add-on for", what(db.ReachProductAddOnFor(ctx, 2, 1))...)
	show("acme supplies", what(db.ReachSupplierSupplies(ctx, 1, 1))...)
	suppliers, err := db.ReachProductSuppliers(ctx, 1, 1)
	check(err)
	show("bolt suppliers", each(suppliers, func(s store.Supplier) any { return s.Name })...)
	// An edge is a table too: its own columns are read like any model's.
	leads, err := db.Supplies.FindMany(ctx, store.Query{Where: store.SuppliesCols.ProductId.Eq(1), OrderBy: []store.OrderBy{store.SuppliesCols.LeadDays.Asc()}})
	check(err)
	show("bolt lead days", each(leads, func(s store.Supplies) any { return s.LeadDays })...)

	// Relations both ways.
	anns := []store.Customer{*ann}
	check(db.LoadCustomerOrders(ctx, anns))
	check(db.LoadOrderItems(ctx, anns[0].Orders))
	show("ann orders", each(anns[0].Orders, func(o store.Order) any { return fmt.Sprintf("%d with %d items", o.Id, len(o.Items)) })...)
	tools, err := db.Product.FindMany(ctx, store.Query{Where: store.WhereProductCategory(store.CategoryCols.Name.Eq("Tools")), OrderBy: []store.OrderBy{store.ProductCols.Id.Asc()}})
	check(err)
	show("tools", each(tools, func(p store.Product) any { return p.Name })...)

	// Access: run as a customer, a request sees and changes only what the schema's rules allow
	// for that customer's role. Only the id is passed: the role is read from the row.
	asAnn := store.Auth{UserId: 1}
	orderIDs := func(found []store.Order, err error) []any {
		check(err)
		return each(found, func(o store.Order) any { return o.Id })
	}
	byID := store.Query{OrderBy: []store.OrderBy{store.OrderCols.Id.Asc()}}
	check(db.As(ctx, asAnn, func(tx *store.DB) error {
		show("ann sees orders", orderIDs(tx.Order.FindMany(ctx, byID))...)
		return nil
	}))
	err = db.As(ctx, asAnn, func(tx *store.DB) error {
		_, err := tx.Order.Create(ctx, store.OrderCreate{Id: 101, CustomerId: 2})
		return err
	})
	show("order for bob as ann refused", refused(err) != "accepted")
	check(db.As(ctx, asAnn, func(tx *store.DB) error {
		_, err := tx.Order.Create(ctx, store.OrderCreate{Id: 101, CustomerId: 1})
		return err
	}))
	check(db.As(ctx, asAnn, func(tx *store.DB) error {
		seen, err := tx.Customer.FindMany(ctx, store.Query{})
		check(err)
		show("ann sees customers", each(seen, func(c store.Customer) any { return c.Name })...)
		return nil
	}))
	err = db.As(ctx, asAnn, func(tx *store.DB) error {
		_, err := tx.Product.FindMany(ctx, store.Query{})
		return err
	})
	show("cost hidden from ann", refused(err) != "accepted")
	admin := store.CustomerCreate{Id: 4, Email: "dee@example.com", Name: "Dee", Role: ptr(store.CustomerRoleadmin), Address: store.Address{Street: "1 Main St", City: "Oslo", Country: "XX"}}
	_, err = db.Customer.Create(ctx, admin)
	check(err)
	check(db.As(ctx, store.Auth{UserId: 4}, func(tx *store.DB) error {
		show("admin sees orders", orderIDs(tx.Order.FindMany(ctx, byID))...)
		return nil
	}))
	// The role column is denied to staff, and so to admin, which inherits staff.
	err = db.As(ctx, store.Auth{UserId: 4}, func(tx *store.DB) error {
		_, err := tx.Customer.Update(ctx, store.CustomerCols.Id.Eq(1), store.CustomerCols.Role.Set(store.CustomerRoleadmin))
		return err
	})
	show("admin makes ann an admin refused", refused(err) != "accepted")
	review := func(id, customer int64) string {
		return refused(db.As(ctx, asAnn, func(tx *store.DB) error {
			_, err := tx.Review.Create(ctx, store.ReviewCreate{Id: id, ProductId: 3, CustomerId: customer, Rating: 4, Body: "solid"})
			return err
		}))
	}
	show("ann reviews claw hammer", review(2, 1))
	show("ann reviews as bob refused", review(3, 2) != "accepted")
	err = db.As(ctx, store.Auth{UserId: 99}, func(tx *store.DB) error {
		_, err := tx.Order.FindMany(ctx, byID)
		return err
	})
	show("unknown customer refused", refused(err) != "accepted")

	// A transaction that fails changes nothing.
	_ = db.Tx(ctx, func(tx *store.DB) error {
		if _, err := tx.Product.Update(ctx, store.ProductCols.Id.Eq(1), store.ProductCols.Price.Set(1)); err != nil {
			return err
		}
		return errors.New("changed my mind")
	})
	bolt, err = db.Product.FindFirst(ctx, store.Query{Where: store.ProductCols.Id.Eq(1)})
	check(err)
	show("price after rollback", bolt.Price)
}
