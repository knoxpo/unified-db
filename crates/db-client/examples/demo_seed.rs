//! Demo data: three databases on one running server, then timed queries against them.
//!
//! ```text
//! demo_seed CLIENT_JSON seed     create shop, social and auth; load rows; verify them
//! demo_seed CLIENT_JSON bench    time the demo queries: plan, p50 and p95 per query
//! demo_seed CLIENT_JSON all      both
//! demo_seed CLIENT_JSON sql DATABASE STATEMENT    one statement in one of the databases
//! ```
//!
//! `shop` is an e-commerce catalogue with orders, `social` a Twitter-like feed with a follow
//! graph, `auth` an authentication server whose sessions and rate limits live in memory-only
//! tables with a time to live. The data is generated from a fixed seed, so every run loads
//! the same rows. `seed` refuses to run when one of the databases already exists.
//! Development evidence only; no performance promise.
use db_client::{Client, ClientConfig, request_id};
use db_core::{
    Row, SearchFacet, SearchFilter, SearchRequest, Value,
    wire::{Operation, Output},
};
use serde_json::json;
use std::{
    collections::BTreeSet,
    error::Error,
    time::{Duration, Instant},
};

type Outcome<T> = Result<T, Box<dyn Error>>;

const DATABASES: [&str; 3] = ["shop", "social", "auth"];
const BATCH: usize = 1000;
/// Each query runs this many times, or until its time budget is spent.
const RUNS: usize = 200;
const BUDGET: Duration = Duration::from_secs(3);
/// 2026-01-01 00:00:00 UTC, in seconds.
const EPOCH: i64 = 1_767_225_600;
const HOUR_MS: u64 = 3_600_000;

const CUSTOMERS: usize = 2000;
const PRODUCTS: usize = 5000;
const ORDERS: usize = 10_000;
const REVIEWS: usize = 8000;
const CARTS: usize = 500;
const USERS: usize = 2000;
const POSTS: usize = 20_000;
const FOLLOWS: usize = 20_000;
const LIKES: usize = 40_000;
const TIMELINES: usize = 50;
const ACCOUNTS: usize = 1000;
const REFRESH_TOKENS: usize = 3000;
const AUDIT_EVENTS: usize = 5000;
const SESSIONS: usize = 2000;
const RATE_LIMITS: usize = 500;

const FIRST: &[&str] = &[
    "Ava", "Noah", "Mia", "Liam", "Zoe", "Ethan", "Ivy", "Lucas", "Nora", "Owen", "Ruby", "Felix",
    "Lena", "Hugo", "Maya", "Jonas", "Elsa", "Tariq", "Priya", "Kenji",
];
const LAST: &[&str] = &[
    "Reed",
    "Stone",
    "Vega",
    "Marsh",
    "Okafor",
    "Lindqvist",
    "Tanaka",
    "Moreau",
    "Silva",
    "Novak",
    "Hale",
    "Brandt",
    "Castillo",
    "Iyer",
    "Quinn",
    "Fischer",
    "Abara",
    "Dunn",
    "Petrov",
    "Ward",
];
const COUNTRIES: &[&str] = &["US", "GB", "DE", "FR", "IN", "JP", "BR", "CA", "AU", "NL"];
const ROOTS: &[&str] = &["Electronics", "Home", "Clothing", "Sports", "Books", "Toys"];
const LEAVES: &[&str] = &[
    "Headphones",
    "Kitchen",
    "Jackets",
    "Cycling",
    "Fiction",
    "Puzzles",
    "Laptops",
    "Lighting",
    "Shoes",
    "Running",
    "Cookbooks",
    "Board games",
    "Cameras",
    "Furniture",
    "Knitwear",
    "Camping",
    "Travel guides",
    "Building sets",
];
const BRANDS: &[&str] = &[
    "Northwind",
    "Lumen",
    "Kestrel",
    "Aldera",
    "Brightwell",
    "Corvid",
    "Fennel",
    "Halcyon",
    "Juniper",
    "Meridian",
    "Oakline",
    "Solace",
];
const ADJECTIVES: &[&str] = &[
    "wireless",
    "compact",
    "waterproof",
    "lightweight",
    "ergonomic",
    "foldable",
    "rechargeable",
    "insulated",
    "classic",
    "premium",
    "portable",
    "durable",
    "quiet",
    "adjustable",
    "organic",
    "modular",
];
const NOUNS: &[&str] = &[
    "headphones",
    "kettle",
    "jacket",
    "helmet",
    "notebook",
    "puzzle",
    "laptop stand",
    "desk lamp",
    "sneakers",
    "water bottle",
    "backpack",
    "speaker",
    "camera bag",
    "armchair",
    "sweater",
    "tent",
    "keyboard",
    "blender",
    "yoga mat",
    "travel mug",
];
const MATERIALS: &[&str] = &[
    "aluminium",
    "cotton",
    "bamboo",
    "steel",
    "leather",
    "wool",
    "glass",
    "recycled plastic",
];
const COLORS: &[&str] = &["black", "white", "navy", "olive", "sand", "red", "teal"];
const USES: &[&str] = &[
    "daily commuting",
    "long trips",
    "small kitchens",
    "home offices",
    "cold mornings",
    "weekend hikes",
    "busy families",
    "quiet evenings",
];
const OPINIONS: &[&str] = &[
    "Works exactly as described and arrived quickly.",
    "Battery life is shorter than I expected.",
    "Great value, I would buy this again.",
    "The stitching came loose after a month.",
    "Feels sturdy and looks better than the photos.",
    "Too heavy for travel but fine at home.",
    "Excellent quality, the whole family uses it.",
    "Setup was confusing and the manual did not help.",
    "Comfortable, quiet and easy to clean.",
    "Stopped working after two weeks, returning it.",
];
const STATUSES: &[&str] = &["pending", "paid", "shipped", "delivered", "cancelled"];
const TOPICS: &[&str] = &[
    "rust",
    "databases",
    "coffee",
    "cycling",
    "travel",
    "music",
    "design",
    "startups",
    "gardening",
    "cooking",
    "books",
    "running",
    "photography",
    "football",
    "movies",
    "ai",
    "climate",
    "gaming",
    "parenting",
    "history",
    "space",
    "finance",
    "fitness",
    "art",
    "weather",
    "trains",
    "birds",
    "chess",
    "sleep",
    "bread",
    "linux",
    "typography",
    "podcasts",
    "hiking",
    "tea",
    "maps",
    "robots",
    "oceans",
    "cities",
    "languages",
];
const SUFFIXES: &[&str] = &["", "tips", "news", "life", "2026"];
const OPENERS: &[&str] = &[
    "Hot take:",
    "Reminder that",
    "Just learned that",
    "Unpopular opinion:",
    "Today I realised",
    "Honest question:",
    "Spent the weekend on this and",
    "Nobody told me that",
];
const CLAIMS: &[&str] = &[
    "is harder than it looks",
    "gets better with practice",
    "is underrated",
    "changed how I work",
    "deserves more attention",
    "is not what the tutorials say",
    "saved my week",
    "needs better tooling",
];
const CLOSERS: &[&str] = &[
    "Thoughts?",
    "Thread below.",
    "Would recommend.",
    "Still thinking about it.",
    "Tell me I am wrong.",
    "More soon.",
];
const ROLES: &[&str] = &["user", "support", "billing", "moderator", "admin"];
const EVENTS: &[&str] = &[
    "login_ok",
    "login_failed",
    "logout",
    "password_changed",
    "token_refreshed",
    "mfa_challenge",
];

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
    /// Long-tailed: low numbers are common, high numbers rare.
    fn skewed(&mut self, limit: usize) -> usize {
        let unit = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        ((limit as f64).powf(unit) as usize).clamp(1, limit) - 1
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

fn int(value: usize) -> Value {
    Value::Int(value as i64)
}
fn text(value: impl Into<String>) -> Value {
    Value::Text(value.into())
}
fn money(cents: usize) -> Value {
    Value::Decimal {
        coefficient: cents as i128,
        scale: 2,
    }
}
fn stamp(seconds: usize) -> Value {
    Value::Timestamp((EPOCH + seconds as i64) * 1_000_000)
}
fn row<const N: usize>(fields: [(&str, Value); N]) -> Row {
    fields
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// The auth account at `index`: its identifier and email, the same in `seed` and `bench`.
fn account(index: usize) -> (Value, String) {
    let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ (index as u64 + 1).wrapping_mul(0xbf58_476d));
    let mut id = [0; 16];
    id[..8].copy_from_slice(&random.next().to_be_bytes());
    id[8..].copy_from_slice(&random.next().to_be_bytes());
    (Value::Uuid(id), format!("account{index}@example.com"))
}
fn token(kind: &str, index: usize) -> String {
    let mut random = Random(0x51ed_270b ^ (index as u64 + 1).wrapping_mul(0x9e37_79b9));
    format!("{kind}_{:016x}{:016x}", random.next(), random.next())
}
fn tag(index: usize) -> String {
    format!(
        "{}{}",
        TOPICS[index % TOPICS.len()],
        SUFFIXES[index / TOPICS.len()]
    )
}

struct Db {
    client: Client,
    name: &'static str,
}
impl Db {
    fn op(&mut self, operation: Operation) -> Outcome<Output> {
        let label = format!("{operation:?}");
        self.client
            .execute(None, request_id(), operation)
            .map_err(|error| format!("{}: {error:?}", &label[..label.len().min(120)]).into())
    }
    fn open(&mut self, name: &'static str, create: bool) -> Outcome<()> {
        if create {
            self.op(Operation::DatabaseCreate { name: name.into() })?;
        }
        self.op(Operation::DatabaseSelect { name: name.into() })?;
        self.name = name;
        Ok(())
    }
    fn rows(&mut self, sql: &str, params: Vec<Value>) -> Outcome<Vec<Vec<Value>>> {
        match self.client.sql(None, sql, params) {
            Ok(Output::Rows { rows, .. }) => Ok(rows),
            Ok(other) => Err(format!("{sql}: expected rows, got {other:?}").into()),
            Err(error) => Err(format!("{sql}: {error:?}").into()),
        }
    }
    fn run(&mut self, statements: &[&str]) -> Outcome<()> {
        for sql in statements {
            self.client
                .sql(None, *sql, vec![])
                .map_err(|error| format!("{sql}: {error:?}"))?;
        }
        Ok(())
    }
    fn load(&mut self, table: &str, rows: &[Row]) -> Outcome<()> {
        let started = Instant::now();
        for chunk in rows.chunks(BATCH) {
            let operations = chunk
                .iter()
                .map(|row| Operation::Insert {
                    table: table.into(),
                    row: row.clone(),
                })
                .collect();
            self.client
                .atomic_batch(request_id(), operations)
                .map_err(|error| format!("load {table}: {error:?}"))?;
        }
        eprintln!(
            "loaded  {}.{table}: {} rows in {:.2}s",
            self.name,
            rows.len(),
            started.elapsed().as_secs_f64()
        );
        self.expect(
            table,
            &format!("SELECT COUNT(*) AS n FROM {table}"),
            rows.len(),
        )
    }
    fn put(&mut self, table: &str, key: Value, row: Row, ttl_ms: u64) -> Outcome<()> {
        self.op(Operation::Put {
            table: table.into(),
            row,
        })?;
        self.expire(table, key, ttl_ms)
    }
    fn expire(&mut self, table: &str, key: Value, ttl_ms: u64) -> Outcome<()> {
        self.op(Operation::Expire {
            table: table.into(),
            key: vec![key],
            ttl_ms: Some(ttl_ms),
        })?;
        Ok(())
    }
    fn get(&mut self, table: &str, key: Value) -> Outcome<usize> {
        match self.op(Operation::Get {
            table: table.into(),
            key: vec![key],
        })? {
            Output::Record { row, .. } => Ok(row.is_some() as usize),
            other => Err(format!("get {table}: {other:?}").into()),
        }
    }
    /// The single number a counting query returns must be `want`.
    fn expect(&mut self, what: &str, sql: &str, want: usize) -> Outcome<()> {
        let rows = self.rows(sql, vec![])?;
        match rows.first().and_then(|row| row.first()) {
            Some(Value::Int(found)) if *found == want as i64 => Ok(()),
            found => Err(format!("{}.{what}: expected {want}, found {found:?}", self.name).into()),
        }
    }
    /// A write that breaks a constraint must fail.
    fn rejects(&mut self, what: &str, sql: &str, params: Vec<Value>) -> Outcome<()> {
        match self.client.sql(None, sql, params) {
            Err(_) => Ok(()),
            Ok(_) => Err(format!("{}: {what} was accepted", self.name).into()),
        }
    }
    fn time(
        &mut self,
        label: &str,
        plan: &str,
        mut call: impl FnMut(&mut Self) -> Outcome<usize>,
    ) -> Outcome<()> {
        let mut micros = Vec::with_capacity(RUNS);
        let mut rows = 0;
        let began = Instant::now();
        while micros.len() < RUNS && (micros.len() < 3 || began.elapsed() < BUDGET) {
            let started = Instant::now();
            rows = call(self)?;
            micros.push(started.elapsed().as_secs_f64() * 1e6);
        }
        micros.sort_by(f64::total_cmp);
        let at = |quantile: f64| micros[((micros.len() - 1) as f64 * quantile) as usize];
        println!(
            "{:<7}{label:<42}{rows:>6}{:>6}{:>10.0}{:>10.0}  {plan}",
            self.name,
            micros.len(),
            at(0.5),
            at(0.95)
        );
        Ok(())
    }
    /// Times one SQL query and shows the plan `EXPLAIN` reports for it, where it has one.
    fn query(&mut self, label: &str, sql: &str, params: Vec<Value>) -> Outcome<()> {
        let plan = match self.rows(&format!("EXPLAIN {sql}"), params.clone()) {
            Ok(rows) => match rows.first().and_then(|row| row.first()) {
                Some(Value::Text(plan)) => plan.clone(),
                _ => "-".into(),
            },
            Err(_) => "(EXPLAIN does not cover this shape)".into(),
        };
        self.time(label, &plan, |db| Ok(db.rows(sql, params.clone())?.len()))
    }
    fn search(&mut self, request: SearchRequest) -> Outcome<usize> {
        let label = format!("search {}.{}", request.table, request.index);
        let response = self
            .client
            .search(None, request)
            .map_err(|error| format!("{label}: {error:?}"))?;
        Ok(response.total as usize)
    }
}

const TOP_SELLERS: &str = "SELECT s.product_id AS id, p.name AS product, s.sold AS sold FROM (SELECT product_id, SUM(qty) AS sold FROM order_items GROUP BY product_id ORDER BY sold DESC, product_id LIMIT 10) s JOIN products p ON p.id = s.product_id ORDER BY sold DESC, id";
const TIMELINE: &str = "SELECT p.id AS id, p.body AS body, p.created_at AS created_at FROM posts p JOIN follows f ON p.author_id = f.followee WHERE f.follower = $1 ORDER BY created_at DESC LIMIT 20";
const PRODUCT_SEARCH: &str = "SELECT id, name FROM products WHERE SEARCH_MATCH('products', 'product_text', id, $1) ORDER BY SEARCH_SCORE('products', 'product_text', id, $1) DESC, id LIMIT 20";
const POST_SEARCH: &str = "SELECT id, body FROM posts WHERE SEARCH_MATCH('posts', 'post_text', id, $1) ORDER BY SEARCH_SCORE('posts', 'post_text', id, $1) DESC, id LIMIT 20";

fn brand_search() -> SearchRequest {
    SearchRequest {
        table: "products".into(),
        index: "product_text".into(),
        query: "waterproof".into(),
        filters: vec![SearchFilter::Equals {
            field: "brand".into(),
            value: text(BRANDS[0]),
        }],
        facets: vec![SearchFacet::Terms {
            field: "brand".into(),
            size: 20,
        }],
        sort: None,
        offset: 0,
        limit: Some(20),
        after: None,
        highlight: Some(vec![]),
        snippets: None,
        distinct: None,
        stats: vec![],
    }
}

/// Stores the answer to an expensive query under a key that expires: the cache-aside pattern.
fn cache_top_sellers(db: &mut Db) -> Outcome<()> {
    let answer: Vec<_> = db
        .rows(TOP_SELLERS, vec![])?
        .into_iter()
        .map(|row| format!("{row:?}"))
        .collect();
    db.put(
        "query_cache",
        text("top_sellers"),
        row([
            ("cache_key", text("top_sellers")),
            ("value", Value::Json(json!(answer))),
        ]),
        HOUR_MS,
    )
}
fn cache_timeline(db: &mut Db, user: usize) -> Outcome<()> {
    let ids: Vec<_> = db
        .rows(TIMELINE, vec![int(user)])?
        .into_iter()
        .filter_map(|row| match row.first() {
            Some(Value::Int(id)) => Some(*id),
            _ => None,
        })
        .collect();
    db.put(
        "timeline_cache",
        int(user),
        row([
            ("user_id", int(user)),
            ("post_ids", Value::Json(json!(ids))),
        ]),
        HOUR_MS,
    )
}
fn session(index: usize) -> Row {
    let (id, email) = account(index % ACCOUNTS);
    let Value::Uuid(id) = id else { unreachable!() };
    row([
        ("token", text(token("sess", index))),
        (
            "value",
            Value::Json(json!({
                "user_id": id.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
                "email": email,
                "roles": [ROLES[0]],
                "ip": format!("10.0.{}.{}", index % 250, index % 199 + 1),
            })),
        ),
    ])
}

fn seed_shop(db: &mut Db) -> Outcome<()> {
    db.open("shop", true)?;
    db.run(&[
        "CREATE TYPE order_status AS ENUM ('pending', 'paid', 'shipped', 'delivered', 'cancelled')",
        "CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE, name TEXT NOT NULL, country TEXT NOT NULL, created_at TIMESTAMP NOT NULL)",
        "CREATE INDEX customers_email ON customers (email)",
        "CREATE TABLE categories (id INTEGER PRIMARY KEY, parent_id INTEGER, name TEXT NOT NULL)",
        "CREATE TABLE products (id INTEGER PRIMARY KEY, category_id INTEGER NOT NULL REFERENCES categories(id), sku TEXT NOT NULL UNIQUE, name TEXT NOT NULL, description TEXT NOT NULL, brand TEXT NOT NULL, price DECIMAL(10, 2) NOT NULL CHECK (price >= 0), stock INTEGER NOT NULL CHECK (stock >= 0), attributes JSON, created_at TIMESTAMP NOT NULL)",
        "CREATE INDEX categories_parent ON categories (parent_id)",
        "CREATE INDEX products_category ON products (category_id)",
        "CREATE INDEX products_brand ON products (brand)",
        "CREATE INDEX products_weight ON products (JSON_VALUE(attributes, '$.weight_g' RETURNING INTEGER))",
        "CREATE FULLTEXT INDEX product_text ON products (name WEIGHT 2, description) WITH (analyzer='english_v1')",
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id), status order_status NOT NULL, total DECIMAL(12, 2) NOT NULL, placed_at TIMESTAMP NOT NULL)",
        "CREATE INDEX orders_customer ON orders (customer_id)",
        "CREATE INDEX orders_status ON orders (status)",
        "CREATE TABLE order_items (order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE, product_id INTEGER NOT NULL REFERENCES products(id), qty INTEGER NOT NULL CHECK (qty > 0), unit_price DECIMAL(10, 2) NOT NULL, PRIMARY KEY (order_id, product_id))",
        "CREATE INDEX order_items_product ON order_items (product_id)",
        "CREATE TABLE reviews (id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL REFERENCES products(id) ON DELETE CASCADE, customer_id INTEGER NOT NULL REFERENCES customers(id), rating INTEGER NOT NULL CHECK (rating >= 1 AND rating <= 5), body TEXT NOT NULL, created_at TIMESTAMP NOT NULL)",
        "CREATE INDEX reviews_product ON reviews (product_id)",
        "CREATE FULLTEXT INDEX review_text ON reviews (body) WITH (analyzer='english_v1')",
        "CREATE TABLE carts (customer_id INTEGER PRIMARY KEY, items JSON NOT NULL, updated_at TIMESTAMP NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
        "CREATE TABLE query_cache (cache_key TEXT PRIMARY KEY, value JSON NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
    ])?;
    let mut random = Random(11);

    let customers: Vec<Row> = (1..=CUSTOMERS)
        .map(|id| {
            let (first, last) = (random.pick(FIRST), random.pick(LAST));
            row([
                ("id", int(id)),
                (
                    "email",
                    text(format!("{}.{}{id}@example.com", first, last).to_lowercase()),
                ),
                ("name", text(format!("{first} {last}"))),
                ("country", text(random.pick(COUNTRIES))),
                ("created_at", stamp(random.below(200 * 86_400))),
            ])
        })
        .collect();
    db.load("customers", &customers)?;

    let categories: Vec<Row> = (0..ROOTS.len() + LEAVES.len())
        .map(|index| {
            let (parent, name) = match index.checked_sub(ROOTS.len()) {
                None => (Value::Null, ROOTS[index]),
                Some(leaf) => (int(leaf % ROOTS.len() + 1), LEAVES[leaf]),
            };
            row([
                ("id", int(index + 1)),
                ("parent_id", parent),
                ("name", text(name)),
            ])
        })
        .collect();
    db.load("categories", &categories)?;

    let mut prices = vec![0; PRODUCTS + 1];
    let products: Vec<Row> = (1..=PRODUCTS)
        .map(|id| {
            let (brand, noun) = (random.pick(BRANDS), random.pick(NOUNS));
            let (first, second) = (random.pick(ADJECTIVES), random.pick(ADJECTIVES));
            let (material, color) = (random.pick(MATERIALS), random.pick(COLORS));
            prices[id] = 499 + random.below(40_000);
            row([
                ("id", int(id)),
                (
                    "category_id",
                    int(ROOTS.len() + 1 + random.below(LEAVES.len())),
                ),
                ("sku", text(format!("SKU-{id:05}"))),
                ("name", text(format!("{brand} {first} {noun}"))),
                (
                    "description",
                    text(format!(
                        "A {first} and {second} {noun} in {color} {material}, made for {}.",
                        random.pick(USES)
                    )),
                ),
                ("brand", text(brand)),
                ("price", money(prices[id])),
                ("stock", int(random.below(500))),
                (
                    "attributes",
                    Value::Json(json!({
                        "weight_g": 100 + random.below(40) * 50,
                        "color": color,
                        "material": material,
                    })),
                ),
                ("created_at", stamp(random.below(200 * 86_400))),
            ])
        })
        .collect();
    db.load("products", &products)?;

    let (mut orders, mut items) = (Vec::with_capacity(ORDERS), Vec::new());
    for id in 1..=ORDERS {
        let chosen: BTreeSet<usize> = (0..1 + random.below(5))
            .map(|_| 1 + random.skewed(PRODUCTS))
            .collect();
        let mut total = 0;
        for product in chosen {
            let qty = 1 + random.below(4);
            total += qty * prices[product];
            items.push(row([
                ("order_id", int(id)),
                ("product_id", int(product)),
                ("qty", int(qty)),
                ("unit_price", money(prices[product])),
            ]));
        }
        orders.push(row([
            ("id", int(id)),
            ("customer_id", int(1 + random.skewed(CUSTOMERS))),
            ("status", text(random.pick(STATUSES))),
            ("total", money(total)),
            ("placed_at", stamp(200 * 86_400 + id * 600)),
        ]));
    }
    db.load("orders", &orders)?;
    db.load("order_items", &items)?;

    let reviews: Vec<Row> = (1..=REVIEWS)
        .map(|id| {
            row([
                ("id", int(id)),
                ("product_id", int(1 + random.skewed(PRODUCTS))),
                ("customer_id", int(1 + random.below(CUSTOMERS))),
                ("rating", int(1 + random.below(5))),
                (
                    "body",
                    text(format!(
                        "{} {}",
                        random.pick(OPINIONS),
                        random.pick(OPINIONS)
                    )),
                ),
                ("created_at", stamp(210 * 86_400 + id * 900)),
            ])
        })
        .collect();
    db.load("reviews", &reviews)?;

    let carts: Vec<Row> = (1..=CARTS)
        .map(|customer| {
            let lines: Vec<_> = (0..1 + random.below(3))
                .map(|_| json!({"product_id": 1 + random.below(PRODUCTS), "qty": 1 + random.below(3)}))
                .collect();
            row([
                ("customer_id", int(customer)),
                ("items", Value::Json(json!(lines))),
                ("updated_at", stamp(300 * 86_400 + customer * 60)),
            ])
        })
        .collect();
    db.load("carts", &carts)?;
    for customer in 1..=CARTS {
        db.expire("carts", int(customer), 24 * HOUR_MS)?;
    }
    cache_top_sellers(db)?;

    db.expect(
        "order items joined to their order and product",
        "SELECT COUNT(*) AS n FROM order_items i JOIN (SELECT id FROM orders) o ON o.id = i.order_id JOIN (SELECT id FROM products) p ON p.id = i.product_id",
        items.len(),
    )?;
    db.expect(
        "orders joined to their customer",
        "SELECT COUNT(*) AS n FROM (SELECT customer_id FROM orders) o JOIN (SELECT id FROM customers) c ON c.id = o.customer_id",
        ORDERS,
    )?;
    db.expect(
        "products joined to a leaf category and its parent",
        "SELECT COUNT(*) AS n FROM (SELECT category_id FROM products) p JOIN categories c ON c.id = p.category_id JOIN categories r ON r.id = c.parent_id",
        PRODUCTS,
    )?;
    db.rejects(
        "a duplicate customer email",
        "INSERT INTO customers VALUES (999999, $1, 'Duplicate', 'US', TIMESTAMP '2026-01-01 00:00:00')",
        vec![customers[0]["email"].clone()],
    )?;
    db.rejects(
        "an order item without an order",
        "INSERT INTO order_items VALUES (999999, 1, 1, 9.99)",
        vec![],
    )?;
    db.rejects(
        "a rating of 6",
        "INSERT INTO reviews VALUES (999999, 1, 1, 6, 'too good', TIMESTAMP '2026-01-01 00:00:00')",
        vec![],
    )?;
    for (what, sql, word) in [
        ("product search", PRODUCT_SEARCH, "waterproof"),
        (
            "review search",
            "SELECT id FROM reviews WHERE SEARCH_MATCH('reviews', 'review_text', id, $1) LIMIT 5",
            "battery",
        ),
    ] {
        if db.rows(sql, vec![text(word)])?.is_empty() {
            return Err(format!("shop: {what} for `{word}` found nothing").into());
        }
    }
    Ok(())
}

fn seed_social(db: &mut Db) -> Outcome<()> {
    db.open("social", true)?;
    db.run(&[
        "CREATE TABLE users (id INTEGER PRIMARY KEY, handle TEXT NOT NULL UNIQUE, name TEXT NOT NULL, bio TEXT NOT NULL, verified BOOLEAN NOT NULL, created_at TIMESTAMP NOT NULL)",
        "CREATE TABLE posts (id INTEGER PRIMARY KEY, author_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE, reply_to INTEGER, body TEXT NOT NULL, created_at TIMESTAMP NOT NULL)",
        "CREATE INDEX users_handle ON users (handle)",
        "CREATE INDEX posts_author ON posts (author_id)",
        "CREATE INDEX posts_created ON posts (created_at)",
        "CREATE INDEX posts_reply ON posts (reply_to)",
        "CREATE FULLTEXT INDEX post_text ON posts (body) WITH (analyzer='english_v1')",
        "CREATE EDGE TYPE follows (id INTEGER PRIMARY KEY, follower INTEGER NOT NULL, followee INTEGER NOT NULL) FROM users(follower) TO users(followee) ON DELETE CASCADE",
        "CREATE TABLE likes (user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE, post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE, created_at TIMESTAMP NOT NULL, PRIMARY KEY (user_id, post_id))",
        "CREATE INDEX likes_post ON likes (post_id)",
        "CREATE TABLE hashtags (id INTEGER PRIMARY KEY, tag TEXT NOT NULL UNIQUE)",
        "CREATE TABLE post_hashtags (post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE, hashtag_id INTEGER NOT NULL REFERENCES hashtags(id) ON DELETE CASCADE, PRIMARY KEY (post_id, hashtag_id))",
        "CREATE INDEX post_hashtags_tag ON post_hashtags (hashtag_id)",
        "CREATE TABLE timeline_cache (user_id INTEGER PRIMARY KEY, post_ids JSON NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
    ])?;
    let mut random = Random(23);
    let tags = TOPICS.len() * SUFFIXES.len();

    let users: Vec<Row> = (1..=USERS)
        .map(|id| {
            let (first, last) = (random.pick(FIRST), random.pick(LAST));
            row([
                ("id", int(id)),
                ("handle", text(format!("{first}_{last}{id}").to_lowercase())),
                ("name", text(format!("{first} {last}"))),
                (
                    "bio",
                    text(format!(
                        "Into {} and {}. Based in {}.",
                        random.pick(TOPICS),
                        random.pick(TOPICS),
                        random.pick(COUNTRIES)
                    )),
                ),
                ("verified", Value::Bool(id <= 40)),
                ("created_at", stamp(random.below(100 * 86_400))),
            ])
        })
        .collect();
    db.load("users", &users)?;

    let hashtags: Vec<Row> = (0..tags)
        .map(|index| row([("id", int(index + 1)), ("tag", text(tag(index)))]))
        .collect();
    db.load("hashtags", &hashtags)?;

    let (mut posts, mut tagged) = (Vec::with_capacity(POSTS), Vec::new());
    for id in 1..=POSTS {
        let topic = random.below(tags);
        let mut body = format!(
            "{} {} {}. {}",
            random.pick(OPENERS),
            TOPICS[topic % TOPICS.len()],
            random.pick(CLAIMS),
            random.pick(CLOSERS)
        );
        if random.below(2) == 0 {
            body.push_str(&format!(" #{}", tag(topic)));
            tagged.push(row([("post_id", int(id)), ("hashtag_id", int(topic + 1))]));
        }
        let reply_to = if id > 1 && random.below(5) == 0 {
            int(1 + random.below(id - 1))
        } else {
            Value::Null
        };
        posts.push(row([
            ("id", int(id)),
            ("author_id", int(1 + random.skewed(USERS))),
            ("reply_to", reply_to),
            ("body", text(body)),
            ("created_at", stamp(100 * 86_400 + id * 600)),
        ]));
    }
    db.load("posts", &posts)?;
    db.load("post_hashtags", &tagged)?;

    let mut pairs = BTreeSet::new();
    while pairs.len() < FOLLOWS {
        let pair = (1 + random.below(USERS), 1 + random.skewed(USERS));
        if pair.0 != pair.1 {
            pairs.insert(pair);
        }
    }
    let follows: Vec<Row> = pairs
        .iter()
        .enumerate()
        .map(|(index, (follower, followee))| {
            row([
                ("id", int(index + 1)),
                ("follower", int(*follower)),
                ("followee", int(*followee)),
            ])
        })
        .collect();
    db.load("follows", &follows)?;

    let mut pairs = BTreeSet::new();
    while pairs.len() < LIKES {
        pairs.insert((1 + random.below(USERS), 1 + random.skewed(POSTS)));
    }
    let likes: Vec<Row> = pairs
        .iter()
        .map(|(user, post)| {
            row([
                ("user_id", int(*user)),
                ("post_id", int(*post)),
                ("created_at", stamp(100 * 86_400 + post * 600 + 60)),
            ])
        })
        .collect();
    db.load("likes", &likes)?;

    for user in 1..=TIMELINES {
        cache_timeline(db, user)?;
    }
    db.expect(
        "cached timelines",
        "SELECT COUNT(*) AS n FROM timeline_cache",
        TIMELINES,
    )?;
    db.expect(
        "posts joined to their author",
        "SELECT COUNT(*) AS n FROM (SELECT author_id FROM posts) p JOIN (SELECT id FROM users) u ON u.id = p.author_id",
        POSTS,
    )?;
    db.expect(
        "likes joined to their post and user",
        "SELECT COUNT(*) AS n FROM likes l JOIN (SELECT id FROM posts) p ON p.id = l.post_id JOIN (SELECT id FROM users) u ON u.id = l.user_id",
        LIKES,
    )?;
    db.expect(
        "tagged posts joined to their hashtag",
        "SELECT COUNT(*) AS n FROM post_hashtags t JOIN hashtags h ON h.id = t.hashtag_id",
        tagged.len(),
    )?;
    db.rejects(
        "a duplicate handle",
        "INSERT INTO users VALUES (999999, $1, 'Duplicate', '', false, TIMESTAMP '2026-01-01 00:00:00')",
        vec![users[0]["handle"].clone()],
    )?;
    db.rejects(
        "a post by a missing author",
        "INSERT INTO posts VALUES (999999, 999999, NULL, 'orphan', TIMESTAMP '2026-01-01 00:00:00')",
        vec![],
    )?;
    if db.rows(POST_SEARCH, vec![text("coffee")])?.is_empty() {
        return Err("social: post search for `coffee` found nothing".into());
    }
    Ok(())
}

fn seed_auth(db: &mut Db) -> Outcome<()> {
    db.open("auth", true)?;
    db.run(&[
        "CREATE TYPE account_status AS ENUM ('active', 'locked', 'pending')",
        "CREATE TABLE users (id UUID PRIMARY KEY, email TEXT NOT NULL UNIQUE, password_hash TEXT NOT NULL, status account_status NOT NULL, created_at TIMESTAMP NOT NULL)",
        "CREATE INDEX users_email ON users (email)",
        "CREATE TABLE roles (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE)",
        "CREATE TABLE user_roles (user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE, role_id INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE, PRIMARY KEY (user_id, role_id))",
        "CREATE TABLE refresh_tokens (id TEXT PRIMARY KEY, user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE, expires_at TIMESTAMP NOT NULL, revoked BOOLEAN NOT NULL)",
        "CREATE INDEX refresh_tokens_user ON refresh_tokens (user_id)",
        "CREATE TABLE audit_log (id INTEGER PRIMARY KEY, user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE, event TEXT NOT NULL, ip TEXT NOT NULL, at TIMESTAMP NOT NULL)",
        "CREATE INDEX audit_log_user ON audit_log (user_id)",
        "CREATE INDEX audit_log_at ON audit_log (at)",
        "CREATE TABLE sessions (token TEXT PRIMARY KEY, value JSON NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
        "CREATE TABLE rate_limits (bucket TEXT PRIMARY KEY, hits INTEGER NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
    ])?;
    let mut random = Random(37);

    let users: Vec<Row> = (0..ACCOUNTS)
        .map(|index| {
            let (id, email) = account(index);
            row([
                ("id", id),
                ("email", text(email)),
                // A placeholder, not a password hash: nothing can sign in with it.
                (
                    "password_hash",
                    text(format!("demo-placeholder-{:016x}", random.next())),
                ),
                (
                    "status",
                    text(match random.below(20) {
                        0 => "locked",
                        1 => "pending",
                        _ => "active",
                    }),
                ),
                ("created_at", stamp(random.below(300 * 86_400))),
            ])
        })
        .collect();
    db.load("users", &users)?;

    let roles: Vec<Row> = ROLES
        .iter()
        .enumerate()
        .map(|(index, name)| row([("id", int(index + 1)), ("name", text(*name))]))
        .collect();
    db.load("roles", &roles)?;

    let mut user_roles = Vec::new();
    for index in 0..ACCOUNTS {
        user_roles.push(row([("user_id", account(index).0), ("role_id", int(1))]));
        if random.below(2) == 0 {
            user_roles.push(row([
                ("user_id", account(index).0),
                ("role_id", int(2 + random.below(ROLES.len() - 1))),
            ]));
        }
    }
    db.load("user_roles", &user_roles)?;

    let refresh: Vec<Row> = (0..REFRESH_TOKENS)
        .map(|index| {
            row([
                ("id", text(token("refresh", index))),
                ("user_id", account(index % ACCOUNTS).0),
                (
                    "expires_at",
                    stamp(330 * 86_400 + random.below(60 * 86_400)),
                ),
                ("revoked", Value::Bool(random.below(10) == 0)),
            ])
        })
        .collect();
    db.load("refresh_tokens", &refresh)?;

    let audit: Vec<Row> = (1..=AUDIT_EVENTS)
        .map(|id| {
            row([
                ("id", int(id)),
                ("user_id", account(random.skewed(ACCOUNTS)).0),
                ("event", text(random.pick(EVENTS))),
                (
                    "ip",
                    text(format!(
                        "10.0.{}.{}",
                        random.below(250),
                        1 + random.below(250)
                    )),
                ),
                ("at", stamp(300 * 86_400 + id * 300)),
            ])
        })
        .collect();
    db.load("audit_log", &audit)?;

    let sessions: Vec<Row> = (0..SESSIONS).map(session).collect();
    db.load("sessions", &sessions)?;
    for index in 0..SESSIONS {
        db.expire("sessions", text(token("sess", index)), 12 * HOUR_MS)?;
    }
    let limits: Vec<Row> = (0..RATE_LIMITS)
        .map(|index| {
            row([
                (
                    "bucket",
                    text(format!("login:10.0.{}.{}", index % 250, index % 199 + 1)),
                ),
                ("hits", int(1 + random.below(5))),
            ])
        })
        .collect();
    db.load("rate_limits", &limits)?;
    for limit in &limits {
        db.expire("rate_limits", limit["bucket"].clone(), HOUR_MS)?;
    }

    db.expect(
        "role grants joined to their user and role",
        "SELECT COUNT(*) AS n FROM user_roles g JOIN users u ON u.id = g.user_id JOIN roles r ON r.id = g.role_id",
        user_roles.len(),
    )?;
    db.expect(
        "refresh tokens joined to their user",
        "SELECT COUNT(*) AS n FROM refresh_tokens t JOIN users u ON u.id = t.user_id",
        REFRESH_TOKENS,
    )?;
    db.rejects(
        "a duplicate account email",
        "INSERT INTO users VALUES ($1, $2, 'x', 'active', TIMESTAMP '2026-01-01 00:00:00')",
        vec![Value::Uuid([7; 16]), text(account(0).1)],
    )?;
    db.rejects(
        "a durable row copied from the memory-only sessions",
        "INSERT INTO refresh_tokens SELECT token, $1, TIMESTAMP '2027-01-01 00:00:00', false FROM sessions",
        vec![account(0).0],
    )?;
    match db.op(Operation::Ttl {
        table: "sessions".into(),
        key: vec![text(token("sess", 0))],
    })? {
        Output::Value(Value::Int(left)) if left > 0 => Ok(()),
        other => Err(format!("auth: session has no time to live: {other:?}").into()),
    }
}

fn bench_shop(db: &mut Db) -> Outcome<()> {
    db.open("shop", false)?;
    db.query(
        "order by primary key",
        "SELECT id, customer_id, status, total, placed_at FROM orders WHERE id = $1",
        vec![int(4242)],
    )?;
    db.query(
        "a customer's orders, items and products",
        "SELECT o.id AS order_id, o.placed_at AS placed_at, p.name AS product, i.qty AS qty, i.unit_price AS unit_price FROM orders o JOIN order_items i ON i.order_id = o.id JOIN products p ON p.id = i.product_id WHERE o.customer_id = $1 ORDER BY placed_at DESC",
        vec![int(3)],
    )?;
    db.query(
        "units sold by category",
        "SELECT c.name AS category, SUM(s.sold) AS sold FROM (SELECT product_id, SUM(qty) AS sold FROM order_items GROUP BY product_id) s JOIN (SELECT id, category_id FROM products) p ON p.id = s.product_id JOIN categories c ON c.id = p.category_id GROUP BY c.name ORDER BY sold DESC, category",
        vec![],
    )?;
    db.query("top 10 sellers, computed", TOP_SELLERS, vec![])?;
    cache_top_sellers(db)?;
    db.time("top 10 sellers, from query_cache", "Get by key", |db| {
        db.get("query_cache", text("top_sellers"))
    })?;
    db.query(
        "products of one brand",
        "SELECT id, name, price FROM products WHERE brand = $1 ORDER BY id LIMIT 50",
        vec![text(BRANDS[0])],
    )?;
    db.query(
        "products by JSON weight",
        "SELECT id, name FROM products WHERE JSON_VALUE(attributes, '$.weight_g' RETURNING INTEGER) = $1",
        vec![int(500)],
    )?;
    db.query(
        "product search, ranked",
        PRODUCT_SEARCH,
        vec![text("waterproof jacket")],
    )?;
    db.time(
        "product search, brand filter and counts",
        "SearchRequest",
        |db| db.search(brand_search()),
    )?;
    db.query(
        "rating of one product",
        "SELECT AVG(rating) AS rating, COUNT(*) AS reviews FROM reviews WHERE product_id = $1",
        vec![int(1)],
    )?;
    db.time("cart by customer (memory-only)", "Get by key", |db| {
        db.get("carts", int(7))
    })
}

fn bench_social(db: &mut Db) -> Outcome<()> {
    db.open("social", false)?;
    let handle = db.rows("SELECT handle FROM users WHERE id = 1", vec![])?;
    db.query(
        "profile by handle",
        "SELECT id, name, bio, verified FROM users WHERE handle = $1",
        handle.into_iter().flatten().collect(),
    )?;
    db.query(
        "a user's latest posts",
        "SELECT id, body, created_at FROM posts WHERE author_id = $1 ORDER BY created_at DESC LIMIT 20",
        vec![int(1)],
    )?;
    db.query("home timeline, computed", TIMELINE, vec![int(7)])?;
    cache_timeline(db, 7)?;
    db.time("home timeline, from timeline_cache", "Get by key", |db| {
        db.get("timeline_cache", int(7))
    })?;
    db.query(
        "like count of one post",
        "SELECT COUNT(*) AS likes FROM likes WHERE post_id = $1",
        vec![int(1)],
    )?;
    db.query(
        "top 10 hashtags",
        "SELECT h.tag AS tag, COUNT(*) AS uses FROM post_hashtags t JOIN hashtags h ON h.id = t.hashtag_id GROUP BY h.tag ORDER BY uses DESC, tag LIMIT 10",
        vec![],
    )?;
    db.query(
        "reply thread up to the root",
        "WITH RECURSIVE thread (id, reply_to) AS (SELECT id, reply_to FROM posts WHERE id = $1 UNION ALL SELECT p.id, p.reply_to FROM posts p JOIN thread t ON p.id = t.reply_to) SELECT id FROM thread",
        vec![int(POSTS - 4)],
    )?;
    for hops in [1, 2] {
        db.query(
            &format!("follows within {hops} hop(s)"),
            &format!("SELECT GRAPH_EXISTS('follows', $1, $2, {hops}) AS reachable"),
            vec![int(7), int(1)],
        )?;
    }
    db.query(
        "post search, ranked",
        POST_SEARCH,
        vec![text("coffee underrated")],
    )
}

fn bench_auth(db: &mut Db) -> Outcome<()> {
    db.open("auth", false)?;
    let (id, email) = account(42);
    db.query(
        "login: account by email",
        "SELECT id, password_hash, status FROM users WHERE email = $1",
        vec![text(email)],
    )?;
    db.query(
        "login: roles of the account",
        "SELECT r.name AS name FROM user_roles g JOIN roles r ON r.id = g.role_id WHERE g.user_id = $1",
        vec![id.clone()],
    )?;
    db.time(
        "session write with a 15 minute expiry",
        "Put + Expire",
        |db| {
            db.put(
                "sessions",
                text(token("sess", 42)),
                session(42),
                HOUR_MS / 4,
            )?;
            Ok(1)
        },
    )?;
    db.time("session by token (memory-only)", "Get by key", |db| {
        db.get("sessions", text(token("sess", 42)))
    })?;
    db.time("session time to live", "Ttl", |db| {
        db.op(Operation::Ttl {
            table: "sessions".into(),
            key: vec![text(token("sess", 42))],
        })?;
        Ok(1)
    })?;
    db.query(
        "refresh token check",
        "SELECT user_id, expires_at, revoked FROM refresh_tokens WHERE id = $1",
        vec![text(token("refresh", 42))],
    )?;
    db.time("rate limit counter (memory-only)", "Upsert", |db| {
        db.op(Operation::Sql {
            query: "INSERT INTO rate_limits VALUES ($1, 1) ON CONFLICT (bucket) DO UPDATE SET hits = rate_limits.hits + 1".into(),
            params: vec![text("login:bench")],
        })?;
        Ok(1)
    })?;
    db.expire("rate_limits", text("login:bench"), HOUR_MS)?;
    db.query(
        "recent audit events of an account",
        "SELECT event, ip, at FROM audit_log WHERE user_id = $1 ORDER BY at DESC LIMIT 20",
        vec![account(0).0],
    )
}

fn main() -> Outcome<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (path, mode) = match args.as_slice() {
        [path, mode] if ["seed", "bench", "all"].contains(&mode.as_str()) => (path, mode.as_str()),
        [path, mode, _, _] if mode == "sql" => (path, "sql"),
        _ => {
            return Err(
                "usage: demo_seed CLIENT_JSON seed|bench|all, or sql DATABASE STATEMENT".into(),
            );
        }
    };
    let config: ClientConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut db = Db {
        client: Client::connect(&config)?,
        name: "default",
    };
    if mode == "sql" {
        db.op(Operation::DatabaseSelect {
            name: args[2].clone(),
        })?;
        let started = Instant::now();
        let rows = db.rows(&args[3], vec![])?;
        let elapsed = started.elapsed();
        for row in &rows {
            println!("{}", serde_json::to_string(row)?);
        }
        eprintln!("{} rows in {elapsed:.2?}", rows.len());
        return Ok(());
    }
    if mode != "bench" {
        let Output::Databases(existing) = db.op(Operation::DatabaseList)? else {
            return Err("expected the database list".into());
        };
        if let Some(found) = existing
            .iter()
            .find(|database| DATABASES.contains(&database.name.as_str()))
        {
            return Err(format!(
                "database `{}` already exists; delete it in Studio to seed again",
                found.name
            )
            .into());
        }
        seed_shop(&mut db)?;
        seed_social(&mut db)?;
        seed_auth(&mut db)?;
        eprintln!("seeded and verified: {}", DATABASES.join(", "));
    }
    if mode != "seed" {
        println!(
            "{:<7}{:<42}{:>6}{:>6}{:>10}{:>10}  plan (one connection)",
            "db", "query", "rows", "runs", "p50 us", "p95 us"
        );
        bench_shop(&mut db)?;
        bench_social(&mut db)?;
        bench_auth(&mut db)?;
    }
    Ok(())
}
