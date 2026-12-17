//! The store example in Rust. typescript/main.ts and go/main.go do the same steps and print
//! the same lines. Run from this directory:
//!   STORE_DATABASE_URL=postgres://... cargo run   (README.md has the steps before it)
//! The generated crate store_db runs on tokio-postgres with a deadpool-postgres pool.
use std::fmt::Display;
use store_db::runtime::{self as rt, Cond, Metric, Query, Vector};
use store_db::store::*;

fn show<T: Display>(label: &str, values: impl IntoIterator<Item = T>) {
    let parts: Vec<String> = values.into_iter().map(|v| v.to_string()).collect();
    println!("{label}: {}", parts.join(", "));
}

/// PostgreSQL's own message, as the other clients report it.
fn refused<T>(result: rt::Result<T>) -> String {
    match result {
        Ok(_) => "accepted".into(),
        Err(rt::Error::Database(e)) => match e.as_db_error() {
            Some(db) => db.message().to_string(),
            None => e.to_string(),
        },
        Err(other) => other.to_string(),
    }
}

fn address(city: &str) -> Address {
    Address {
        street: "1 Main St".into(),
        city: city.into(),
        country: "XX".into(),
        zip: None,
    }
}

fn specs(weight_g: i64, color: Option<&str>, attributes: &[(&str, &str)]) -> Specs {
    Specs {
        weight_g,
        color: color.map(str::to_string),
        attribute: (attributes.iter())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

#[tokio::main]
async fn main() -> rt::Result<()> {
    let url = std::env::var("STORE_DATABASE_URL")
        .map_err(|_| rt::Error::other("set STORE_DATABASE_URL"))?;
    let db = Db::new(rt::pool(&url, 8)?);

    // Start clean so the example can run again. Deleting customers cascades to their orders,
    // items, reviews and follows.
    db.stock_event().delete(Cond::all()).await?;
    db.customer().delete(Cond::all()).await?;
    db.product().delete(Cond::all()).await?;
    db.category().delete(Cond::all()).await?;
    db.supplier().delete(Cond::all()).await?;

    // A category tree.
    db.category()
        .create(CategoryCreate::new(1, "Hardware"))
        .await?;
    for (id, name) in [(2, "Fasteners"), (3, "Tools")] {
        let child = CategoryCreate {
            parent_id: Some(1),
            ..CategoryCreate::new(id, name)
        };
        db.category().create(child).await?;
    }
    let mut roots = db
        .category()
        .find_many(category::PARENT_ID.is_null())
        .await?;
    db.load_category_children(&mut roots).await?;
    for root in &roots {
        let names: Vec<&str> = root.children.iter().map(|c| c.name.as_str()).collect();
        show(
            "categories",
            [format!("{} > {}", root.name, names.join(" + "))],
        );
    }

    // Products: typed JSON specs, an embedding for similarity, text for search. A batch: one
    // transaction, the inserts sent together.
    let product = |id: i64,
                   category: i64,
                   sku: &str,
                   name: &str,
                   description: &str,
                   price: i64,
                   stock: i64,
                   specs: Specs,
                   embedding: Option<[f32; 3]>| ProductCreate {
        embedding: embedding.map(|e| Vector(e.to_vec())),
        ..ProductCreate::new(id, category, sku, name, description, price, stock, specs)
    };
    db.product()
        .create_many(vec![
            product(
                1,
                2,
                "B-M6",
                "Steel bolt M6",
                "Zinc plated hex bolt for wood and metal.",
                25,
                100,
                specs(12, Some("silver"), &[("thread", "M6x1.0")]),
                Some([1.0, 0.0, 0.0]),
            ),
            product(
                2,
                2,
                "S-440",
                "Wood screw 4x40",
                "Countersunk screw for timber.",
                8,
                500,
                specs(4, None, &[]),
                Some([0.9, 0.1, 0.0]),
            ),
            product(
                3,
                3,
                "H-CLAW",
                "Claw hammer",
                "Steel hammer with a hickory handle.",
                1500,
                10,
                specs(600, Some("black"), &[]),
                Some([0.0, 1.0, 0.0]),
            ),
            product(
                4,
                3,
                "D-18V",
                "Cordless drill",
                "Drill with two batteries.",
                8900,
                3,
                specs(1500, None, &[]),
                None,
            ),
        ])
        .await?;
    show("products", [db.product().count(Cond::default()).await?]);
    // `thread` is not a declared spec: the `[attribute] Text` line of Specs lets it in.
    let bolt = db
        .product()
        .find_one(&1)
        .await?
        .ok_or_else(|| rt::Error::other("no bolt"))?;
    show("bolt thread", bolt.specs.attribute.get("thread"));
    let bad = product(9, 2, "X", "x", "x", 1, 1, specs(0, None, &[]), None);
    show("bad specs", [refused(db.product().create(bad).await)]);

    // Customers with a typed JSON address; tier and created_at are database defaults.
    for (id, name, city) in [
        (1, "Ann", "Pune"),
        (2, "Bob", "Lisbon"),
        (3, "Cy", "Austin"),
    ] {
        let email = format!("{}@example.com", name.to_lowercase());
        db.customer()
            .create(CustomerCreate::new(id, email, name, address(city)))
            .await?;
    }
    // Edges: who follows whom, who wants what, what goes with what, who supplies what.
    for (follower, followee) in [(1, 2), (2, 3)] {
        db.follows()
            .create(FollowsCreate::new(follower, followee))
            .await?;
    }
    for (customer, product) in [(1, 3), (1, 4), (3, 4)] {
        db.wishes()
            .create(WishesCreate::new(customer, product))
            .await?;
    }
    for (base, add_on) in [(3, 1), (1, 2)] {
        db.pairs().create(PairsCreate::new(base, add_on)).await?;
    }
    for (id, name) in [(1, "Acme"), (2, "Forge")] {
        db.supplier().create(SupplierCreate::new(id, name)).await?;
    }
    for (supplier, product, lead_days) in [(1, 1, 7), (1, 2, 7), (2, 1, 3), (2, 3, 5)] {
        db.supplies()
            .create(SuppliesCreate::new(supplier, product, lead_days))
            .await?;
    }
    let customers = db
        .customer()
        .find_many(Query::new().order_by(customer::ID.asc()))
        .await?;
    show(
        "customers",
        customers.iter().map(|c| format!("{} {}", c.name, c.tier)),
    );

    // An order: the keepOrderTotal trigger keeps its total, and orderTotal computes the same.
    db.order().create(OrderCreate::new(100, 1)).await?;
    for (product, qty, unit_price) in [(1, 10, 25), (3, 1, 1500)] {
        db.order_item()
            .create(OrderItemCreate::new(100, product, qty, unit_price))
            .await?;
    }
    let order = || async {
        let found = db.order().find_one(&100).await?;
        found.ok_or_else(|| rt::Error::other("no order 100"))
    };
    show("order total from trigger", [order().await?.total]);
    show("order total from function", db.order_total(100).await?);
    // Made by the database with objectId() from the crypto plugin: 24 hex digits.
    let reference = order().await?.r#ref;
    let hex = reference
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    show("order ref", [reference.len().to_string(), hex.to_string()]);

    // A procedure that refuses a bad amount; the auditStock trigger records each change.
    db.restock(1, 50).await?;
    show("restock 0", [refused(db.restock(1, 0).await)]);

    // Paying takes stock and promotes the customer through two more triggers.
    db.pay_order(100).await?;
    show("order 100", [order().await?.status]);
    let stock = db
        .product()
        .find_many(
            Query::new()
                .filter(product::ID.in_list([1, 3]))
                .order_by(product::ID.asc()),
        )
        .await?;
    show(
        "stock",
        stock.iter().map(|p| format!("{} {}", p.name, p.stock)),
    );
    let events = db
        .stock_event()
        .find_many(Query::new().order_by(stock_event::DELTA.asc()))
        .await?;
    show("stock events", events.iter().map(|e| e.delta));
    let ann = db
        .customer()
        .find_one(&1)
        .await?
        .ok_or_else(|| rt::Error::other("no ann"))?;
    show("ann tier", [ann.tier]);
    show("pay again", [refused(db.pay_order(100).await)]);

    // The checkRating trigger.
    let review = |id: i64, customer: i64, rating: i64, body: &str| {
        ReviewCreate::new(id, 3, customer, rating, body)
    };
    show(
        "rating 7",
        [refused(db.review().create(review(1, 1, 7, "great")).await)],
    );
    db.review().create(review(1, 1, 5, "great")).await?;
    let reviews = db
        .review()
        .count(where_review_product(product::NAME.eq("Claw hammer")))
        .await?;
    show("reviews", [reviews]);

    // Search and similarity.
    let hits = db
        .product()
        .search("product_text", "hammer or bolt", 5)
        .await?;
    show("search", hits.iter().map(|h| &h.record.name));
    let near = db
        .product()
        .nearest(
            product::EMBEDDING,
            Vector(vec![1.0, 0.0, 0.0]),
            Metric::Cosine,
            2,
            Cond::default(),
        )
        .await?;
    show(
        "nearest",
        near.iter()
            .map(|n| format!("{} {:.3}", n.record.name, n.distance)),
    );

    // The graph, through traversal fields: one method per field, a hop count each.
    let who = |found: Vec<Customer>| found.into_iter().map(|c| c.name);
    let what = |found: Vec<Product>| found.into_iter().map(|p| p.name);
    show(
        "ann follows",
        who(db.reach_customer_following(&1, 1).await?),
    );
    show(
        "ann reaches",
        who(db.reach_customer_following(&1, 2).await?),
    );
    show(
        "cy followers within 2",
        who(db.reach_customer_followers(&3, 2).await?),
    );
    show(
        "ann wishlist",
        what(db.reach_customer_wishlist(&1, 1).await?),
    );
    show(
        "drill wished by",
        who(db.reach_product_wished_by(&4, 1).await?),
    );
    show(
        "wishlist 2 steps refused",
        [db.reach_customer_wishlist(&1, 2).await.is_err()],
    );
    show(
        "hammer add-ons within 2",
        what(db.reach_product_add_ons(&3, 2).await?),
    );
    show(
        "screw is an add-on for",
        what(db.reach_product_add_on_for(&2, 1).await?),
    );
    show(
        "acme supplies",
        what(db.reach_supplier_supplies(&1, 1).await?),
    );
    let suppliers = db.reach_product_suppliers(&1, 1).await?;
    show("bolt suppliers", suppliers.iter().map(|s| &s.name));
    // An edge is a table too: its own columns are read like any model's.
    let leads = db
        .supplies()
        .find_many(
            Query::new()
                .filter(supplies::PRODUCT_ID.eq(1))
                .order_by(supplies::LEAD_DAYS.asc()),
        )
        .await?;
    show("bolt lead days", leads.iter().map(|s| s.lead_days));

    // Relations both ways.
    let mut anns = vec![ann];
    db.load_customer_orders(&mut anns).await?;
    db.load_order_items(&mut anns[0].orders).await?;
    show(
        "ann orders",
        anns[0]
            .orders
            .iter()
            .map(|o| format!("{} with {} items", o.id, o.items.len())),
    );
    let tools = db
        .product()
        .find_many(
            Query::new()
                .filter(where_product_category(category::NAME.eq("Tools")))
                .order_by(product::ID.asc()),
        )
        .await?;
    show("tools", tools.iter().map(|p| &p.name));

    // Access: run as a customer, a request sees and changes only what the schema's rules
    // allow for that customer's role. Only the id is passed: the role is read from the row.
    let as_ann = || Auth { user_id: 1 };
    let by_id = || Query::new().order_by(order::ID.asc());
    let ids = |found: Vec<Order>| found.into_iter().map(|o| o.id);
    let seen = db
        .run_as(
            as_ann(),
            |tx| async move { tx.order().find_many(by_id()).await },
        )
        .await?;
    show("ann sees orders", ids(seen));
    let for_bob = db
        .run_as(as_ann(), |tx| async move {
            tx.order().create(OrderCreate::new(101, 2)).await
        })
        .await;
    show(
        "order for bob as ann refused",
        [refused(for_bob) != "accepted"],
    );
    db.run_as(as_ann(), |tx| async move {
        tx.order().create(OrderCreate::new(101, 1)).await
    })
    .await?;
    let seen = db
        .run_as(as_ann(), |tx| async move {
            tx.customer().find_many(Query::new()).await
        })
        .await?;
    show("ann sees customers", seen.iter().map(|c| &c.name));
    let cost = db
        .run_as(as_ann(), |tx| async move {
            tx.product().find_many(Query::new()).await
        })
        .await;
    show("cost hidden from ann", [refused(cost) != "accepted"]);
    let admin = CustomerCreate {
        role: Some(CustomerRole::Admin),
        ..CustomerCreate::new(4, "dee@example.com", "Dee", address("Oslo"))
    };
    db.customer().create(admin).await?;
    let as_dee = || Auth { user_id: 4 };
    let seen = db
        .run_as(
            as_dee(),
            |tx| async move { tx.order().find_many(by_id()).await },
        )
        .await?;
    show("admin sees orders", ids(seen));
    // The role column is denied to staff, and so to admin, which inherits staff.
    let promoted = db
        .run_as(as_dee(), |tx| async move {
            tx.customer()
                .update(
                    customer::ID.eq(1),
                    [customer::ROLE.set(CustomerRole::Admin)],
                )
                .await
        })
        .await;
    show(
        "admin makes ann an admin refused",
        [refused(promoted) != "accepted"],
    );
    let reviewed = |id: i64, customer: i64| {
        let db = db.clone();
        async move {
            let input = ReviewCreate::new(id, 3, customer, 4, "solid");
            refused(
                db.run_as(
                    as_ann(),
                    |tx| async move { tx.review().create(input).await },
                )
                .await,
            )
        }
    };
    show("ann reviews claw hammer", [reviewed(2, 1).await]);
    show(
        "ann reviews as bob refused",
        [reviewed(3, 2).await != "accepted"],
    );
    let unknown = db
        .run_as(Auth { user_id: 99 }, |tx| async move {
            tx.order().find_many(by_id()).await
        })
        .await;
    show("unknown customer refused", [refused(unknown) != "accepted"]);

    // A transaction that fails changes nothing.
    let _: rt::Result<()> = db
        .tx(|tx| async move {
            tx.product()
                .update(product::ID.eq(1), [product::PRICE.set(1)])
                .await?;
            Err(rt::Error::other("changed my mind"))
        })
        .await;
    show(
        "price after rollback",
        db.product().find_one(&1).await?.map(|p| p.price),
    );

    // An action: a named operation the schema declares, run in the database in one call.
    show("ann orders by action", ids(db.orders_of(1).await?));
    Ok(())
}
