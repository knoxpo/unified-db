# The store example, before and after the proposal

Status: **a draft for Nayan's review. No code has changed.** Written 2026-12-11 against
`main` = `705ae9c`. It applies `docs/design/redis-semantics-and-efficiency.md` to every
`.udb` file under `examples/store`. Decision numbers are that document's.

- **Before** is each file exactly as it is in the repository today.
- **After** is the same file with every syntax change of the proposal that applies to it.
  Each changed spot carries a comment starting `CHANGED` or `ADDED` and the decision number.
- Nothing in **After** parses today. None of it was run through `udb`; it follows the
  design document's text, not a parser.

## What changes, in one table

| File | Change | Decision | Status of that decision |
| --- | --- | --- | --- |
| `schema.udb` | imports the new `restockMany` | 19 | recommended |
| `sources.udb` | opt-in `cluster` block on `store`: server parameters and one standby | 24, 35 | 24 recommended; 35 decided |
| `types.udb` | none | | |
| `access.udb` | none | | |
| `identity.udb` | none | | |
| `models.udb` | none | | |
| `storage.udb` | none | | |
| `logic.udb` | `payOrder`'s loop is inside `batch store { … }` | 17, 45 | decided |
| `logic.udb` | new `restockMany(productIds: Int[], amount: Int)` with a list loop in `batch store` | 19, 17, 45 | 19 recommended |
| `logic.udb` | `signIn`, `signOut`: the redis write is inside `after commit { … }` | 11, 13, 42 | decided |
| `logic.udb` | `signOut`: `token == token` becomes `SessionCache.token == token` | 4 | decided |
| `tasks.udb` | `Task`: `@default` on two fields, `@@index([kind, status])` | 1 | decided |
| `tasks.udb` | `SessionCache`: `@@index([customerId])` beside `@@ttl` | 1, 2 | 2 recommended |
| `tasks.udb` | `ProductCache`: a new `sku Text @unique` | 1 | decided |
| `tasks.udb` | `RateLimit`: composite `@@id([client, minute])`, `@default(0)` | 1 | decided |

Things to know before reading the two sides:

- **Decision 4 changes one line, not many.** It asks for `Model.field` only where a bare
  name is both a field of the queried model and a variable. In today's `logic.udb` that is
  true once, in `signOut`. `where id == productId` and the like are not ambiguous and stay.
  The new `restockMany` has a second case: its loop variable is called `id`.
- **`payOrder` passes as a batch with no model change.** `OrderItem` already has
  `@@id([orderId, productId])`, which is the uniqueness the set-based rewrite needs.
- **Three changes to `tasks.udb` change the models, not only their syntax**: the `sku`
  field, `RateLimit`'s key, and the two defaults. They are there to show `@unique`, a
  composite `@@id` and `@default` on redis. `examples/store/typescript/sources.ts:73-78`
  writes `ProductCache` and `RateLimit` and would have to follow. Drop them if the example
  should keep its shapes.
- **Not shown, because the syntax does not show it:** the row encoding (format 2), the
  outbox table, the per-row version, `udb explain`, and the `Provider` enum.
- **Not changed here:** `README.md`, `run.sh`, `expected*.txt`, the generated `typescript/`
  and `go/` directories and `diagrams/`. All of them would change with the schema.
- The request asked for an "object-oriented" store example. That word came through a voice
  call and its meaning here was not clear, so nothing was done for it. If it meant something
  specific (routines grouped under their model, for instance), that is not in the proposal
  and is not drawn here.

## `schema.udb`

### Before

```
// A small store on three databases. This file names the clients to generate and imports the
// rest; each imported declaration brings what it needs from its file, a model its datasource
// included. See README.md to run it.
//
//   sources.udb   the three datasources: identity (PostgreSQL 17), store (PostgreSQL 19)
//                 and tasks (Redis 8)
//   types.udb     enums and JSON shapes
//   access.udb    roles and the auth values a request carries
//   models.udb    the store's tables, their graph edges and who may see them
//   storage.udb   a partitioned history table
//   logic.udb     a function, procedures, triggers and actions
//   identity.udb  accounts and how they sign in
//   tasks.udb     background tasks and caches, as keys

import { Customer } from "./models.udb"
import { customer, staff, admin } from "./access.udb"
import { StockEvent } from "./storage.udb"
import { orderTotal, restock, payOrder } from "./logic.udb"
import { touchProduct, auditStock, keepOrderTotal, checkRating, promoteGold } from "./logic.udb"
import { signIn, signOut, ordersOf } from "./logic.udb"
import { Account } from "./identity.udb"
import { Task, SessionCache, ProductCache, RateLimit } from "./tasks.udb"

// A client of every datasource: unified_db_identity.ts, unified_db_store.ts and
// unified_db_tasks.ts, and unified_db.ts, which opens the three together.
// adapters: which drivers to write adapters for. They and runtime/ are written once and
// then belong to this project.
generator typescript {
  kind     "client"
  output   "./typescript"
  adapters "node-postgres, bun, node-redis"
}

// datasources: what this client holds. The Go client reads one PostgreSQL database.
generator go {
  kind        "client"
  output      "./go/store"
  package     "store"
  datasources "store"
}

// Diagrams of the whole schema. diagrams: which to draw (default: er, class, usecase, sequence).
generator mermaid {
  output "./diagrams"
}

generator drawio {
  output "./diagrams"
}
```

### After

```
// A small store on three databases. This file names the clients to generate and imports the
// rest; each imported declaration brings what it needs from its file, a model its datasource
// included. See README.md to run it.
//
//   sources.udb   the three datasources: identity (PostgreSQL 17), store (PostgreSQL 19)
//                 and tasks (Redis 8)
//   types.udb     enums and JSON shapes
//   access.udb    roles and the auth values a request carries
//   models.udb    the store's tables, their graph edges and who may see them
//   storage.udb   a partitioned history table
//   logic.udb     a function, procedures, triggers and actions
//   identity.udb  accounts and how they sign in
//   tasks.udb     background tasks and caches, as keys

import { Customer } from "./models.udb"
import { customer, staff, admin } from "./access.udb"
import { StockEvent } from "./storage.udb"
// CHANGED: restockMany is new (logic.udb).
import { orderTotal, restock, restockMany, payOrder } from "./logic.udb"
import { touchProduct, auditStock, keepOrderTotal, checkRating, promoteGold } from "./logic.udb"
import { signIn, signOut, ordersOf } from "./logic.udb"
import { Account } from "./identity.udb"
import { Task, SessionCache, ProductCache, RateLimit } from "./tasks.udb"

// A client of every datasource: unified_db_identity.ts, unified_db_store.ts and
// unified_db_tasks.ts, and unified_db.ts, which opens the three together.
// adapters: which drivers to write adapters for. They and runtime/ are written once and
// then belong to this project.
generator typescript {
  kind     "client"
  output   "./typescript"
  adapters "node-postgres, bun, node-redis"
}

// datasources: what this client holds. The Go client reads one PostgreSQL database.
generator go {
  kind        "client"
  output      "./go/store"
  package     "store"
  datasources "store"
}

// Diagrams of the whole schema. diagrams: which to draw (default: er, class, usecase, sequence).
generator mermaid {
  output "./diagrams"
}

generator drawio {
  output "./diagrams"
}
```

## `sources.udb`

### Before

```
// The three databases the store runs on. Each model says which one holds it with
// `model Name in source`; enums, types and roles are shared by all of them.

// Who can sign in: PostgreSQL 17.
datasource identity {
  provider "postgresql"
  version  "17"
  url      env("IDENTITY_DATABASE_URL")
}

// The store itself: PostgreSQL 19 with the pgvector extension.
datasource store {
  provider "postgresql"
  version  "19"
  url      env("STORE_DATABASE_URL")
}

// Background tasks and caches: Redis 8. A model here is one hash per row, found by its key.
datasource tasks {
  provider "redis"
  version  "8"
  url      env("TASKS_REDIS_URL")
}
```

### After

```
// The three databases the store runs on. Each model says which one holds it with
// `model Name in source`; enums, types and roles are shared by all of them.

// Who can sign in: PostgreSQL 17.
datasource identity {
  provider "postgresql"
  version  "17"
  url      env("IDENTITY_DATABASE_URL")
}

// The store itself: PostgreSQL 19 with the pgvector extension.
datasource store {
  provider "postgresql"
  version  "19"
  url      env("STORE_DATABASE_URL")

  // CHANGED, decisions 24 and 35. Opt-in: without this block the datasource is exactly
  // as before. 35 (apply where the role may, verify otherwise) is decided; the block's
  // syntax (24) is still a recommendation.
  cluster {
    // Server parameters. Applied by `ALTER SYSTEM` when the role may, verified otherwise.
    system {
      wal_level             "replica"
      max_wal_senders       "10"
      max_replication_slots "10"
    }

    // One physical standby. Infrastructure makes it; push creates its slot and verifies
    // that it is connected and within `lag`. With `url`, generated clients may read there.
    standby replica {
      slot "replica"
      lag  "5s"
      url  env("STORE_REPLICA_DATABASE_URL")
    }
  }
}

// Background tasks and caches: Redis 8. A model here is one hash per row, found by its key
// or, now, by a unique field or an index.
// Decision 1 (decided): the server must have Redis Functions (Redis 7.0+ or Valkey), and
// be one server, not a cluster. Where it runs in production is open (44).
datasource tasks {
  provider "redis"
  version  "8"
  url      env("TASKS_REDIS_URL")
}
```

## `types.udb`

No change. Before and after are the same text.

### Before and after

```
// Enums and JSON shapes the store's models use, kept apart and imported by schema.udb.

enum OrderStatus {
  pending
  paid
  cancelled
}

enum Tier {
  standard
  gold
}

// Shapes of JSON columns. PostgreSQL refuses a row whose JSON does not match.
type Address {
  street  Text
  city    Text
  country Text
  zip     Text?
}

// A product's fixed specs, and any number of other attributes, each a Text.
type Specs {
  weightG     Int   @min(1)
  color       Text?
  [attribute] Text
}
```

## `access.udb`

No change. Before and after are the same text.

### Before and after

```
// Who may see what. A request made through the clients' `as` runs as one of these roles; the
// program's own login is not restricted. Which role a request has is read from the customer
// it runs as (`auth from Customer` in models.udb), and the rules sit on the models they
// protect.

role customer
role staff
role admin inherits staff

// The column that holds each customer's role: its values are the roles above.
enum CustomerRole {
  customer
  staff
  admin
}
```

## `identity.udb`

No change. Before and after are the same text.

### Before and after

```
// The authentication database: who can sign in, and how.

import { identity } from "./sources.udb"

enum LoginMethod {
  password
  passkey
}

// `customerId` is the id of the store's Customer. It is a plain column: the customer lives
// in another database, so no key can reach it and nothing checks it.
model Account in identity {
  id         Uuid      @id @default(uuid())
  email      Text      @unique
  customerId Int       @map("customer_id")
  createdAt  Timestamp @default(now()) @map("created_at")
  logins     Login[]

  @@map("accounts")
}

// One way an account signs in; an account has at most one of each method.
model Login in identity {
  id         Uuid        @id @default(uuid())
  accountId  Uuid        @map("account_id")
  method     LoginMethod
  secretHash Text        @map("secret_hash")
  account    Account     @relation(fields: [accountId], references: [id], onDelete: Cascade)

  @@map("logins")
  @@unique([accountId, method])
}
```

## `models.udb`

No change. Before and after are the same text.

### Before and after

```
// The store's tables, the graph edges between them, and the access rules on each. They
// refer to one another, so they live in one file.

import { store } from "./sources.udb"
import { OrderStatus, Tier, Address, Specs } from "./types.udb"
import { customer, staff, admin, CustomerRole } from "./access.udb"
import { objectId } from "udb:crypto"

// Who a request runs as. A client passes only the customer's id, `db.as({ userId: 1 }, …)`;
// the role comes from that customer's row, read once when the transaction starts. Rules read
// the id as `auth.userId`. (Without `from`, `auth { userId Int }` has the client pass the role
// and every value itself.)
auth from Customer {
  userId = id
  role   = role
}

model Customer in store {
  id        Int          @id
  email     Text         @unique
  name      Text
  // Staff manage customers but may not change anyone's role, their own included: roles are
  // set by the program's own login.
  role      CustomerRole @default(customer) @deny(update, staff)
  tier      Tier         @default(standard)
  address   Address
  createdAt Timestamp    @default(now()) @map("created_at")
  orders    Order[]
  reviews   Review[]
  following Customer[]   @edge(Follows.followee)
  followers Customer[]   @edge(Follows.follower)
  wishlist  Product[]    @edge(Wishes.product)

  @@map("customers")
  @@allow(read, customer, where: id == auth.userId)
  @@allow(all, staff)
}

// A category tree: each category may have a parent.
model Category in store {
  id       Int        @id
  name     Text
  parentId Int?       @map("parent_id")
  parent   Category?  @relation("tree", fields: [parentId], references: [id], onDelete: SetNull)
  children Category[] @relation("tree")
  products Product[]

  @@map("categories")
  @@index([parentId], name: "categories_parent")
}

// Prices are whole cents.
model Product in store {
  id          Int         @id
  categoryId  Int         @map("category_id")
  sku         Text        @unique
  name        Text
  description Text
  price       Int
  stock       Int
  /// What the store paid: staff may read it, customers may not.
  cost        Int?        @deny(read, customer)
  specs       Specs
  embedding   Vector(3)?
  updatedAt   Timestamp?  @map("updated_at")
  category    Category    @relation(fields: [categoryId], references: [id], onDelete: Restrict)
  items       OrderItem[]
  reviews     Review[]
  wishedBy    Customer[]  @edge(Wishes.customer)
  addOns      Product[]   @edge(Pairs.addOn)
  addOnFor    Product[]   @edge(Pairs.base)
  suppliers   Supplier[]  @edge(Supplies.supplier)

  @@map("products")
  @@check("price >= 0 AND stock >= 0")
  @@index([categoryId], name: "products_category")
  @@jsonIndex(specs, "$.weightG", type: Int, name: "products_weight")
  @@search(name: "product_text", fields: [name: 2.0, description], analyzer: "english_v1")
  @@vectorIndex(embedding, metric: cosine, name: "products_embedding")
  @@allow(read, customer)
  @@allow(all, staff)
}

model Order in store {
  id         Int         @id
  customerId Int         @map("customer_id")
  status     OrderStatus @default(pending)
  total      Int         @default(0)
  // A time-ordered public reference, made by the database with the crypto plugin.
  ref        Text        @default(objectId())
  placedAt   Timestamp   @default(now()) @map("placed_at")
  customer   Customer    @relation(fields: [customerId], references: [id], onDelete: Cascade)
  items      OrderItem[]

  @@map("orders")
  @@index([customerId], name: "orders_customer")
  @@allow(read, customer, where: customerId == auth.userId)
  @@allow(create, customer, check: customerId == auth.userId && status == "pending")
  @@allow(all, staff)
}

model OrderItem in store {
  orderId   Int     @map("order_id")
  productId Int     @map("product_id")
  qty       Int
  unitPrice Int     @map("unit_price")
  order     Order   @relation(fields: [orderId], references: [id], onDelete: Cascade)
  product   Product @relation(fields: [productId], references: [id], onDelete: Restrict)

  @@id([orderId, productId])
  @@map("order_items")
  @@index([productId], name: "order_items_product")
}

model Review in store {
  id         Int      @id
  productId  Int      @map("product_id")
  customerId Int      @map("customer_id")
  rating     Int
  body       Text
  product    Product  @relation(fields: [productId], references: [id], onDelete: Cascade)
  customer   Customer @relation(fields: [customerId], references: [id], onDelete: Cascade)

  @@map("reviews")
  @@index([productId], name: "reviews_product")
  @@index([customerId], name: "reviews_customer")
}

// The same kind of rule, written apart from its model: anyone signed in reads reviews, and
// a customer writes only their own.
policy ownReviews on Review {
  roles customer
  allow create, update, delete
  where customerId == auth.userId
  check customerId == auth.userId && rating >= 1 && rating <= 5
}

policy readReviews on Review {
  roles customer, staff
  allow read
}

model Supplier in store {
  id       Int       @id
  name     Text
  supplies Product[] @edge(Supplies.product)

  @@map("suppliers")
}

// Graph edges. A relation is read by joining; an edge is walked, any number of steps, through
// the traversal fields on the models at its ends (Customer.following, Product.addOns, …).
// An edge model names its two ends with @edge(from, …) and @edge(to, …) and may carry columns
// of its own.

// One customer follows another.
model Follows in store {
  followerId Int       @map("follower")
  followeeId Int       @map("followee")
  since      Timestamp @default(now())
  follower   Customer  @edge(from, fields: [followerId], references: [id], onDelete: Cascade)
  followee   Customer  @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)

  @@id([followerId, followeeId])
  @@map("follows")
}

// A customer wants a product.
model Wishes in store {
  customerId Int       @map("customer_id")
  productId  Int       @map("product_id")
  addedAt    Timestamp @default(now()) @map("added_at")
  customer   Customer  @edge(from, fields: [customerId], references: [id], onDelete: Cascade)
  product    Product   @edge(to, fields: [productId], references: [id], onDelete: Cascade)

  @@id([customerId, productId])
  @@map("wishes")
}

// A product often bought with another: the base product leads to its add-on.
model Pairs in store {
  baseId  Int     @map("base_id")
  addOnId Int     @map("add_on_id")
  base    Product @edge(from, fields: [baseId], references: [id], onDelete: Cascade)
  addOn   Product @edge(to, fields: [addOnId], references: [id], onDelete: Cascade)

  @@id([baseId, addOnId])
  @@map("pairs")
}

// A supplier delivers a product within some days.
model Supplies in store {
  supplierId Int      @map("supplier_id")
  productId  Int      @map("product_id")
  leadDays   Int      @map("lead_days")
  supplier   Supplier @edge(from, fields: [supplierId], references: [id], onDelete: Cascade)
  product    Product  @edge(to, fields: [productId], references: [id], onDelete: Cascade)

  @@id([supplierId, productId])
  @@map("supplies")
  @@check("lead_days > 0")
}
```

## `storage.udb`

No change. Before and after are the same text.

### Before and after

```
// A table stored in a particular way. It refers to no other model.

import { store } from "./sources.udb"

// Written by the auditStock trigger. No foreign key: the history outlives a product.
// Stored one month per partition, three months made ahead; `udb partitions` drops months
// older than two years. A query on `at` reads only the months it names.
model StockEvent in store {
  id        Uuid      @default(uuid())
  productId Int       @map("product_id")
  delta     Int
  at        Timestamp @default(now())

  @@id([id, at])
  @@map("stock_events")
  @@partition(range: at, every: month, ahead: 3, keep: 24)
}
```

## `logic.udb`

### Before

```
// Database logic, compiled to PL/pgSQL by `udb push`. Importing the models brings the rest
// of them, and the types and roles they use.

import { Customer, Product, Order, OrderItem, Review } from "./models.udb"
import { StockEvent } from "./storage.udb"
import { SessionCache } from "./tasks.udb"

// The total of an order from its items; 0 when it has none.
function orderTotal(orderId: Int): Int {
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

// Adds stock. A non-positive amount is refused.
procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise "restock amount must be positive"
  }
  update Product set { stock: stock + amount } where id == productId
}

// Pays a pending order and takes its items out of stock, all or nothing.
procedure payOrder(orderId: Int) {
  let order = one(Order where id == orderId)
  if (order == null) {
    raise "no such order"
  }
  if (order.status != "pending") {
    raise "only a pending order can be paid"
  }
  for (item in OrderItem where OrderItem.orderId == orderId) {
    let product = one(Product where id == item.productId)
    if (product.stock < item.qty) {
      raise "not enough stock"
    }
    update Product set { stock: stock - item.qty } where id == item.productId
  }
  update Order set { status: "paid" } where id == orderId
}

trigger touchProduct before update on Product {
  new.updatedAt = now()
}

// Every stock change leaves a row in StockEvent.
trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}

// An order's total follows its items.
trigger keepOrderTotal after insert, update, delete on OrderItem {
  let orderId = coalesce(new.orderId, old.orderId)
  update Order set { total: orderTotal(orderId) } where id == orderId
}

trigger checkRating before insert, update on Review {
  if (new.rating < 1 || new.rating > 5) {
    raise "rating must be between 1 and 5"
  }
}

// A customer whose paid orders reach 1000 cents becomes gold.
trigger promoteGold after update on Order when (old.status != new.status) {
  let spent = sum(Order.total where Order.customerId == new.customerId && Order.status == "paid")
  if (spent != null && spent >= 1000) {
    update Customer set { tier: "gold" } where id == new.customerId
  }
}

// Actions are run by a client. Each runs in the store database; a `set` or `delete` of a
// redis model is queued, and the client makes it after the store commits. The two are not
// one transaction: a session that fails to write leaves the store as the action left it.
action signIn(customerId: Int, token: Text): Customer {
  let customer = one(Customer where id == customerId)
  if (customer == null) {
    raise "no such customer"
  }
  set SessionCache { token: token, customerId: customer.id }
  return customer
}

action signOut(token: Text) in store {
  delete SessionCache where token == token
}

// A read the model API could make too, kept in the schema under a name.
action ordersOf(customerId: Int): Order[] {
  return all(Order where Order.customerId == customerId)
}
```

### After

```
// Database logic, compiled to PL/pgSQL by `udb push`. Importing the models brings the rest
// of them, and the types and roles they use.

import { Customer, Product, Order, OrderItem, Review } from "./models.udb"
import { StockEvent } from "./storage.udb"
import { SessionCache } from "./tasks.udb"

// The total of an order from its items; 0 when it has none.
function orderTotal(orderId: Int): Int {
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

// Adds stock. A non-positive amount is refused.
procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise "restock amount must be positive"
  }
  // Unchanged: `id` is a field of Product and not a variable, `productId` is a variable and
  // not a field of Product. Nothing is ambiguous, so decision 4 asks for nothing here.
  update Product set { stock: stock + amount } where id == productId
}

// ADDED, decisions 19, 17 and 45. Restocks many products in one call and one statement:
// `UPDATE products SET stock = stock + $2 WHERE id = ANY($1)`. A client that looped over
// `restock` made one round trip per product.
// 19 (list parameters and loops over lists) is still a recommendation; 17 and 45 are decided.
procedure restockMany(productIds: Int[], amount: Int) {
  if (amount <= 0) {
    raise "restock amount must be positive"
  }
  // A list belongs to no datasource; the body is checked against the name on the block.
  batch store {
    for (id in productIds) {
      // Decision 4: here `id` is both the loop variable and a field of Product, so the
      // field must be written `Product.id`.
      update Product set { stock: stock + amount } where Product.id == id
    }
  }
}

// Pays a pending order and takes its items out of stock, all or nothing.
procedure payOrder(orderId: Int) {
  let order = one(Order where id == orderId)
  if (order == null) {
    raise "no such order"
  }
  if (order.status != "pending") {
    raise "only a pending order can be paid"
  }
  // CHANGED, decisions 17 and 45. The block names its datasource; every model in it is in
  // `store`; the loop must compile to set-based statements or the schema is refused.
  // It does compile: OrderItem's key is (orderId, productId), so for one order no two items
  // name the same product. Before: 1 + 2N statements for N items. After: one check and one
  // update, whatever N is.
  batch store {
    for (item in OrderItem where OrderItem.orderId == orderId) {
      let product = one(Product where id == item.productId)
      if (product.stock < item.qty) {
        raise "not enough stock"
      }
      update Product set { stock: stock - item.qty } where id == item.productId
    }
  }
  update Order set { status: "paid" } where id == orderId
}

trigger touchProduct before update on Product {
  new.updatedAt = now()
}

// Every stock change leaves a row in StockEvent.
trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}

// An order's total follows its items.
trigger keepOrderTotal after insert, update, delete on OrderItem {
  let orderId = coalesce(new.orderId, old.orderId)
  update Order set { total: orderTotal(orderId) } where id == orderId
}

trigger checkRating before insert, update on Review {
  if (new.rating < 1 || new.rating > 5) {
    raise "rating must be between 1 and 5"
  }
}

// A customer whose paid orders reach 1000 cents becomes gold.
trigger promoteGold after update on Order when (old.status != new.status) {
  let spent = sum(Order.total where Order.customerId == new.customerId && Order.status == "paid")
  if (spent != null && spent >= 1000) {
    update Customer set { tier: "gold" } where id == new.customerId
  }
}

// Actions are run by a client. Each runs in the store database.
// CHANGED, decisions 11, 13 and 42. A `set` or `delete` of a redis model is written inside
// `after commit { … }` and nowhere else. Its values are evaluated in the transaction; the
// write is a row in `udb.outbox`, committed with everything else in the action and applied
// to Redis afterwards, in order, with retry. If the store commits, the redis write is
// eventually made; a write that arrives late never overwrites a newer one (the row's
// version). Before, a failure between the commit and the redis write lost the write.
action signIn(customerId: Int, token: Text): Customer {
  let customer = one(Customer where id == customerId)
  if (customer == null) {
    raise "no such customer"
  }
  // CHANGED, decision 13.
  after commit {
    set SessionCache { token: token, customerId: customer.id }
  }
  return customer
}

action signOut(token: Text) in store {
  // CHANGED, decision 13.
  after commit {
    // CHANGED, decision 4. `token == token` named the field and the parameter with one
    // word and was accepted for redis only. It is now an error; the field is qualified.
    delete SessionCache where SessionCache.token == token
  }
}

// A read the model API could make too, kept in the schema under a name.
action ordersOf(customerId: Int): Order[] {
  return all(Order where Order.customerId == customerId)
}
```

## `tasks.udb`

### Before

```
// The tasks database: background jobs and caches of every kind, in Redis. Each row is one
// hash at `prefix:key`; `@@ttl` removes it that many seconds after it was last written.

import { tasks } from "./sources.udb"

enum TaskKind {
  email
  restock
  report
}

enum TaskStatus {
  queued
  running
  done
  failed
}

// A background job, kept until a worker deletes it.
model Task in tasks {
  id       Text       @id
  kind     TaskKind
  status   TaskStatus
  payload  Json
  attempts Int
  runAt    Timestamp?

  @@map("task")
}

// A signed-in session, gone half an hour after it was last written.
model SessionCache in tasks {
  token      Text @id
  customerId Int

  @@map("session")
  @@ttl(1800)
}

// A product as last shown, rebuilt from the store after five minutes.
model ProductCache in tasks {
  productId Int    @id
  name      Text
  price     Int
  tags      Text[]

  @@map("product")
  @@ttl(300)
}

// Requests counted per client, per minute.
model RateLimit in tasks {
  client Text @id
  hits   Int

  @@map("rate")
  @@ttl(60)
}
```

### After

```
// The tasks database: background jobs and caches of every kind, in Redis. Each row is one
// hash at `prefix:key`; `@@ttl` removes it that many seconds after it was last written.
// Stored values are plain text per field (format 2): `HGET session:abc customerId` is `7`.

import { tasks } from "./sources.udb"

enum TaskKind {
  email
  restock
  report
}

enum TaskStatus {
  queued
  running
  done
  failed
}

// A background job, kept until a worker deletes it.
model Task in tasks {
  id       Text       @id
  kind     TaskKind
  // CHANGED, decision 1: defaults are filled by the redis function, not by the client.
  status   TaskStatus @default(queued)
  payload  Json
  attempts Int        @default(0)
  // Decision 7 (decided): stored as integer microseconds.
  runAt    Timestamp?

  @@map("task")
  // CHANGED, decision 1: an index on a redis model. A worker asks for
  // `Task where Task.kind == "email" && Task.status == "queued"`; before, there was no way
  // to find a task except by its id.
  @@index([kind, status])
}

// A signed-in session, gone half an hour after it was last written.
model SessionCache in tasks {
  token      Text @id
  customerId Int

  @@map("session")
  @@ttl(1800)
  // CHANGED, decisions 1 and 2: "every session of a customer". An index on a model with
  // `@@ttl` depends on decision 2 (check on read and repair), which is still a
  // recommendation.
  @@index([customerId])
}

// A product as last shown, rebuilt from the store after five minutes.
model ProductCache in tasks {
  productId Int    @id
  // ADDED to show `@unique` on redis (decision 1): found by sku as well as by id, and two
  // cached products can never share one.
  sku       Text   @unique
  name      Text
  price     Int
  tags      Text[]

  @@map("product")
  @@ttl(300)
}

// Requests counted per client, per minute.
// CHANGED to show a composite `@@id` on redis (decision 1): the key was `client` alone and
// is now the client and the minute, `rate:<client>:<minute>`. `hits` starts at 0.
model RateLimit in tasks {
  client Text
  minute Int
  hits   Int  @default(0)

  @@id([client, minute])
  @@map("rate")
  @@ttl(60)
}
```

