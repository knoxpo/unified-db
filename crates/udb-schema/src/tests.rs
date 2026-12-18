use crate::*;

pub(crate) const BLOG: &str = r#"
// A schema that touches every construct.
enum Role {
  ADMIN
  MEMBER
}

model User {
  id        Uuid      @id @default(uuid())
  email     Varchar(120) @unique
  name      Text
  role      Role      @default(MEMBER)
  profile   Json?
  score     Decimal(10, 2)?
  tags      Text[]
  createdAt Timestamp @default(now()) @map("created_at")
  managerId Uuid?
  manager   User?     @relation("management", fields: [managerId], references: [id], onDelete: SetNull)
  reports   User[]    @relation("management")
  posts     Post[]
  following User[]    @edge(Follows.followee)
  followers User[]    @edge(Follows.follower)

  @@map("users")
  @@index([role, createdAt])
  @@index([name], name: "users_by_name", unique: true)
  @@jsonIndex(profile, "$.city", type: Text, name: "users_city")
  @@search(name: "users_text", fields: [name: 2.0], stopWords: ["the"])
}

model Post {
  id       Int  @id
  authorId Uuid
  title    Text @default("untitled")
  views    Int  @default(0)
  draft    Bool @default(true)
  author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)

  @@namespace("blog")
  @@unique([authorId, title])
}

model Follows {
  followerId Uuid
  followeeId Uuid
  since      Timestamp
  follower User @edge(from, fields: [followerId], references: [id], onDelete: Cascade)
  followee User @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)

  @@id([followerId, followeeId])
}

model Session {
  token Text @id
  seen  Timestamp(3) @default(now())
  slot  Time(0)?

  @@storage(MemoryOnly)
}
"#;

#[test]
fn printing_then_parsing_returns_the_same_schema() {
    let schema = parse(BLOG).unwrap();
    let text = print(&schema);
    assert_eq!(parse(&text).unwrap(), schema, "{text}");
    assert_eq!(print(&parse(&text).unwrap()), text, "printing is canonical");
    // The model survives its JSON form, which is what other generators consume.
    let json = serde_json::to_string(&schema).unwrap();
    assert_eq!(serde_json::from_str::<Schema>(&json).unwrap(), schema);
}

#[test]
fn attributes_reach_the_model() {
    let schema = parse(BLOG).unwrap();
    let user = schema.model("User").unwrap();
    assert_eq!(
        (user.table.as_str(), user.canonical().as_str()),
        ("users", "users")
    );
    assert_eq!(user.scalar("createdAt").unwrap().column, "created_at");
    assert_eq!(user.scalar("email").unwrap().ty, Type::Varchar(120));
    assert_eq!(user.indexes[0].name, "users_role_created_at_idx");
    let post = schema.model("Post").unwrap();
    assert_eq!(post.canonical(), "blog.Post");
    let (_, author) = post.relations().next().unwrap();
    assert_eq!(author.on_delete, ReferentialAction::Cascade);
    let (_, posts) = user.relations().find(|(n, _)| *n == "posts").unwrap();
    assert_eq!(schema.owner(user, posts).unwrap().0, "author");
    assert_eq!(
        schema.model("Session").unwrap().storage,
        StoragePolicy::MemoryOnly
    );
}

#[test]
fn unsupported_constructs_are_rejected_with_a_position() {
    for (source, expected) in [
        ("model A { id Int }", "primary key"),
        ("model A { id Int @id @nope }", "unknown field attribute"),
        (
            "model A { id Int @id @@nope(1) }",
            "unknown model attribute",
        ),
        ("model A { id Int @id(1) }", "unexpected argument"),
        ("model A { id Int? @id }", "primary key"),
        ("model A { id Money @id }", "unknown type"),
        ("model A { id Int @id x Decimal(40, 2) }", "precision"),
        ("model A { id Int @id x Timestamp(6) }", "0 to 5"),
        ("model A { id Int @id x Time(1, 2) }", "Time(digits)"),
        ("model A { id Int @id x Date(1) }", "takes no arguments"),
        (
            "model A { id Int @id @default(uuid()) }",
            "@default does not fit",
        ),
        (
            "model A { id Int @id b B[] } model B { id Int @id }",
            "exactly one matching",
        ),
        (
            "model A { id Int @id } model B { id Int @id aId Text a A @relation(fields: [aId], references: [id]) }",
            "differ in type",
        ),
        (
            "model A { id Int @id } model B { id Int @id aId Int a A? @relation(fields: [aId], references: [id]) }",
            "optional exactly when",
        ),
        (
            "model A { id Int @id @@storage(MemoryOnly) } model B { id Int @id aId Int a A @relation(fields: [aId], references: [id]) }",
            "same storage",
        ),
        (
            "model A { id Int @id } model A { id Int @id }",
            "declared twice",
        ),
        ("model Int { id Int @id }", "not a usable type name"),
        (
            "table A { }",
            "expected `model`, `type`, `enum`, `function`",
        ),
        ("model A { id Int @id @map(\"a\\n\") }", "string escapes"),
        (
            "model A { id Int @id name Text @@search(name: \"s\", fields: [id]) }",
            "search index",
        ),
    ] {
        let error = parse(source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
    assert!(parse(&"x".repeat(MAX_SOURCE_BYTES + 1)).is_err());
}

const TYPED: &str = r#"
enum Kind {
  HOME
  WORK
}

type Geo {
  lat Float
  lon Float
}

type Address {
  street Text
  kind   Kind?
  geo    Geo?
  lines  Text[] @minItems(1) @maxItems(4)
  extra  Json
  floor  Int?   @min(-2) @max(40)
  score  Float  @min(0.5)
}

model Person {
  id      Int       @id
  name    Text
  joined  Timestamp
  address Address
  history Address[]

  @@search(name: "person_text", fields: [name: 1.0], facets: [name, joined: 86400000000], sort: [joined: Desc], rank: [name: Asc], ranking: [Attribute, Score], typo: true, prefix: All, distinct: name, limit: 10, highlight: [name], attributeOrder: [name], snippets: [name: 12])
}
"#;

#[test]
fn types_and_search_settings_print_and_parse_back() {
    let schema = parse(TYPED).unwrap();
    assert_eq!(print(&schema).trim(), TYPED.trim(), "printing is canonical");
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let json = serde_json::to_string(&schema).unwrap();
    assert_eq!(serde_json::from_str::<Schema>(&json).unwrap(), schema);
    // A schema model written before types existed still loads.
    let mut old: serde_json::Value = serde_json::from_str(&json).unwrap();
    old.as_object_mut().unwrap().remove("types");
    assert!(
        serde_json::from_value::<Schema>(old)
            .unwrap()
            .types
            .is_empty()
    );
    for (source, expected) in [
        (
            "type A { a A } model M { id Int @id }",
            "refer to themselves",
        ),
        (
            "type A { id Uuid } model M { id Int @id }",
            "cannot be checked inside JSON",
        ),
        (
            "type A { } model M { id Int @id }",
            "needs a field or a `[key] Type` line",
        ),
        (
            "type A { a Int @id } model M { id Int @id }",
            "takes only @min",
        ),
        (
            "type A { a Int @@map(\"x\") } model M { id Int @id }",
            "fields only",
        ),
        ("type A { a Int a Int } model M { id Int @id }", "repeated"),
        (
            "type A { a Text @min(1) } model M { id Int @id }",
            "bound an Int or Float",
        ),
        (
            "type A { a Int @min(1.5) } model M { id Int @id }",
            "whole for Int",
        ),
        (
            "type A { a Int @min(3) @max(2) } model M { id Int @id }",
            "min <= max",
        ),
        (
            "type A { a Int @maxItems(2) } model M { id Int @id }",
            "bound a list member",
        ),
        (
            "type A { a Int @min() } model M { id Int @id }",
            "needs `value`",
        ),
        ("type A { a Int } model A { id Int @id }", "declared twice"),
        (
            "type A { a Int } model M { id Int @id a A @default(1) }",
            "@default does not fit",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], facets: [nope]) }",
            "facets",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], facets: [t: 5]) }",
            "facets",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], sort: [id, t]) }",
            "sort names one field",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], highlight: [id]) }",
            "name its `fields`",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], ranking: [Best]) }",
            "ranking rules",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], prefix: Some) }",
            "prefix is",
        ),
    ] {
        let error = parse(source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
}

/// Deterministic mutation smoke test: no input panics, and whatever still parses keeps the
/// print/parse identity. Not a substitute for the coverage-guided `schema` target.
#[test]
fn mutated_schema_sources_never_panic_and_accepted_ones_round_trip() {
    let seeds = [
        BLOG,
        "model A { id Int @id }",
        "enum E { A B } model M { id Uuid @id e E[] }",
    ];
    let alphabet: Vec<char> = "{}()[],:?@\" \n_0aZ-.eE/\\".chars().collect();
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound.max(1) as u64) as usize
    };
    let (mut accepted, mut rejected) = (0, 0);
    for round in 0..4000 {
        let mut chars: Vec<char> = seeds[round % seeds.len()].chars().collect();
        for _ in 0..=next(4) {
            let at = next(chars.len());
            match next(4) {
                0 if !chars.is_empty() => drop(chars.remove(at)),
                1 => chars.insert(at, alphabet[next(alphabet.len())]),
                2 if !chars.is_empty() => chars[at] = alphabet[next(alphabet.len())],
                _ => {
                    let end = (at + next(40)).min(chars.len());
                    let copy: Vec<char> = chars[at..end].to_vec();
                    let to = next(chars.len());
                    chars.splice(to..to, copy);
                }
            }
        }
        let source: String = chars.into_iter().collect();
        match parse(&source) {
            Ok(schema) => {
                accepted += 1;
                let printed = print(&schema);
                assert_eq!(
                    parse(&printed).as_ref(),
                    Ok(&schema),
                    "{source}\n---\n{printed}"
                );
                let _ = crate::generate::typescript(&schema);
            }
            Err(error) => {
                rejected += 1;
                assert!(!error.message.is_empty());
            }
        }
    }
    assert!(
        accepted > 100 && rejected > 100,
        "accepted {accepted}, rejected {rejected}"
    );
}

#[test]
fn declared_checks_are_parsed_and_checked() {
    let source = r#"
model Person {
  id       Int   @id
  age      Int
  nickName Text? @map("nick")

  @@check("age >= 0 AND age < 150")
  @@check("nick IS NULL OR LENGTH(nick) > 1")
}
"#;
    let schema = parse(source).unwrap();
    assert_eq!(print(&schema).trim(), source.trim());
    for (bad, expected) in [
        ("@@check(\"nope > 1\")", "@@check `nope > 1`"),
        ("@@check(\"age >\")", "@@check `age >`"),
        ("@@check(\"age > 0, age < 9\")", "more than one expression"),
        (
            "@@check(\"age > (SELECT 1)\")",
            "names only this model's columns",
        ),
        (
            "@@check(\"other.age > 0\")",
            "names only this model's columns",
        ),
    ] {
        let error = parse(&source.replace("@@check(\"age >= 0 AND age < 150\")", bad)).unwrap_err();
        assert!(error.message.contains(expected), "{error}");
        assert!(error.line >= 1);
    }
}

#[test]
fn vector_fields_round_trip() {
    let source = "model Doc {\n  id Int @id\n  embedding Vector(3)?\n  @@vectorIndex(embedding, metric: l2, name: \"doc_embedding\")\n}\n";
    let schema = parse(source).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let index = &schema.models[0].vector_indexes[0];
    assert_eq!(
        (index.field.as_str(), index.metric.as_str()),
        ("embedding", "l2")
    );

    for wrong in [
        source.replace("Vector(3)", "Vector(0)"),
        source.replace("metric: l2", "metric: manhattan"),
        source.replace("@@vectorIndex(embedding", "@@vectorIndex(id"),
    ] {
        assert!(parse(&wrong).is_err(), "{wrong}");
    }
    // A schema without vector indexes serializes as before, so embedded schemas do not change.
    let plain = parse("model T {\n  id Int @id\n}\n").unwrap();
    assert!(!serde_json::to_string(&plain).unwrap().contains("vector"));
}

mod logic {
    use crate::{logic::*, *};

    const MODELS: &str = "enum Status {
  pending
  paid
}
model Product {
  id Int @id
  name Text
  stock Int
  updatedAt Timestamp
}
model StockEvent {
  id Uuid @id @default(uuid())
  productId Int
  delta Int
}
model Order {
  id Int @id
  status Status @default(pending)
  total Int @default(0)
}
model OrderItem {
  orderId Int
  productId Int
  qty Int
  unitPrice Int
  @@id([orderId, productId])
}
";
    const ROUTINES: &str = "function orderTotal(orderId: Int): Int {
  // The sum is null when the order has no items.
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise \"amount must be positive\"
  }
  update Product set { stock: stock + amount } where id == productId
}

procedure settle(orderId: Int) {
  let order = one(Order where id == orderId)
  if (order == null || order.status == \"paid\") {
    return;
  }
  let paid: Int = 0
  for (item in OrderItem where OrderItem.orderId == orderId) {
    paid = paid + item.qty * item.unitPrice
    restock(item.productId, -1 * item.qty)
  }
  update Order set { status: \"paid\", total: paid } where id == orderId
  delete StockEvent where delta == 0 && !exists(Product where Product.id == 0 - 1)
}

trigger touchProduct before insert, update on Product {
  new.updatedAt = now()
}

trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}
";

    fn source(routines: &str) -> String {
        format!("{MODELS}\n{routines}")
    }

    #[test]
    fn routines_parse_to_a_tree_that_prints_and_parses_back_the_same() {
        let schema = parse(&source(ROUTINES)).unwrap();
        let names: Vec<&str> = schema.routines.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "orderTotal",
                "restock",
                "settle",
                "touchProduct",
                "auditStock"
            ]
        );
        assert_eq!(parse(&print(&schema)).unwrap(), schema);

        // A bare field of the queried model and `Model.field` are the same column; a
        // parameter of the same name is the parameter.
        let Stmt::Let { ty, value, .. } = &schema.routines[0].body[0] else {
            panic!("expected a let");
        };
        assert_eq!(*ty, Type::Int);
        let Expr::Query {
            filter: Some(filter),
            ..
        } = value
        else {
            panic!("expected a query");
        };
        let expected = Expr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(Expr::Column {
                model: "OrderItem".into(),
                field: "orderId".into(),
            }),
            right: Box::new(Expr::Var("orderId".into())),
        };
        assert_eq!(**filter, expected);
        // `a - b * c` keeps its grouping, and `(a - b) * c` keeps its parentheses.
        for (text, printed) in [
            ("1 - 2 * 3", "1 - 2 * 3"),
            ("(1 - 2) * 3", "(1 - 2) * 3"),
            ("1 - (2 - 3)", "1 - (2 - 3)"),
            ("1 -2", "1 - 2"),
        ] {
            let routine = format!("function f(): Int {{\n  return {text}\n}}");
            let schema = parse(&source(&routine)).unwrap();
            assert!(
                print(&schema).contains(&format!("return {printed}\n")),
                "{}",
                print(&schema)
            );
        }
    }

    #[test]
    fn every_mistake_is_an_error_at_its_place() {
        // The routine starts on line 28 of the source, after the models.
        let cases: [(&str, &str, usize); 26] = [
            (
                "function f(): Int {\n  return missing\n}",
                "unknown name `missing`",
                2,
            ),
            (
                "function f(): Int {\n  return count(Nothing)\n}",
                "unknown model `Nothing`",
                2,
            ),
            (
                "function f(): Int {\n  return count(Product where Product.price > 1)\n}",
                "`Product` has no field `price`",
                2,
            ),
            (
                "function f(): Int {\n  return nope(1)\n}",
                "unknown function `nope`",
                2,
            ),
            (
                "function f(a: Int): Int {\n  return f(1, 2)\n}",
                "takes 1 argument(s), found 2",
                2,
            ),
            (
                "function f(a: Int): Int {\n  return f(\"x\")\n}",
                "the parameter is Int, but the value is Text",
                2,
            ),
            (
                "function f(): Int {\n  return \"text\"\n}",
                "the function's result is Int, but the value is Text",
                2,
            ),
            (
                "function f(): Int {\n  let x: Int = 1\n  x = true\n  return x\n}",
                "`x` is Int, but the value is Bool",
                3,
            ),
            (
                "function f(): Bool {\n  return 1 == \"one\"\n}",
                "two values of one comparable type",
                2,
            ),
            (
                "function f(): Int {\n  if (1) {\n    return 1\n  }\n  return 2\n}",
                "a condition is Bool, found Int",
                2,
            ),
            (
                "procedure p() {\n  insert StockEvent { productId: 1 }\n}",
                "`StockEvent.delta` is required and has no default",
                2,
            ),
            (
                "procedure p() {\n  insert StockEvent { productId: 1, delta: 2, extra: 3 }\n}",
                "`StockEvent` has no field `extra`",
                2,
            ),
            (
                "function f(a: Int): Int {\n  if (a > 0) {\n    return 1\n  }\n}",
                "can end without returning a value",
                1,
            ),
            (
                "function f(): Int {\n  return;\n}",
                "`return` needs a value in a function",
                2,
            ),
            (
                "procedure p() {\n  return 1\n}",
                "only a function returns a value",
                2,
            ),
            (
                "trigger t after delete on Product {\n  insert StockEvent { productId: new.id, delta: 0 }\n}",
                "no `new` row in a trigger that runs only on delete",
                2,
            ),
            (
                "trigger t after insert on Product {\n  insert StockEvent { productId: old.id, delta: 0 }\n}",
                "no `old` row in a trigger that runs only on insert",
                2,
            ),
            (
                "trigger t after update on Product {\n  new.stock = 1\n}",
                "`new` can be changed only in a `before` trigger",
                2,
            ),
            (
                "trigger t before update on Product {\n  old.stock = 1\n}",
                "`old` cannot be changed",
                2,
            ),
            (
                "procedure p(id: Int) {\n  delete Product where id == id\n}",
                "the condition uses no field of `Product`",
                2,
            ),
            ("procedure p() {\n  let x = 1\n}", "`x` is never used", 2),
            (
                "procedure p(a: Int) {\n  let a = 1\n}",
                "`a` is declared twice",
                2,
            ),
            (
                "procedure p() {\n  update Order set { status: \"shipped\" } where id == 1\n}",
                "`shipped` is not a value of `Status`",
                2,
            ),
            (
                "function f(): Int {\n  return 1 < 2 < 3\n}",
                "comparisons cannot be chained",
                2,
            ),
            ("procedure p() {\n  let x = null\n}", "`x` needs a type", 2),
            (
                "trigger t after insert, update on Product when (old.stock > 0) {\n  restock(new.id, 1)\n}",
                "`when` may use `old` only without insert",
                1,
            ),
        ];
        let first = MODELS.lines().count() + 1;
        for (routine, message, line) in cases {
            let helper = "procedure restock(productId: Int, amount: Int) {\n  update Product set { stock: stock + amount } where id == productId\n}";
            let error = parse(&format!("{MODELS}\n{routine}\n{helper}")).expect_err(routine);
            assert!(error.message.contains(message), "{routine}\n-> {error}");
            assert_eq!(error.line, first + line, "{routine}\n-> {error}");
        }
        // Two routines cannot share a name, and a keyword cannot be a variable.
        let twice = "procedure p() {\n  return;\n}\nfunction p(): Int {\n  return 1\n}";
        assert!(
            parse(&source(twice))
                .unwrap_err()
                .message
                .contains("declared twice")
        );
        // PostgreSQL cannot run a query in a trigger's WHEN, so the checker refuses it first.
        let when = "trigger t after update on Product when (exists(Product where Product.id == new.id)) {\n  new.stock = 1\n}";
        assert!(
            parse(&source(when))
                .unwrap_err()
                .message
                .contains("cannot query")
        );
        let keyword = "procedure p() {\n  let where = 1\n}";
        assert!(
            parse(&source(keyword))
                .unwrap_err()
                .message
                .contains("keyword")
        );
    }

    #[test]
    fn routines_and_generators_format_print_and_stay_out_of_the_embedded_model() {
        let generators = "generator typescript {\noutput   \"./ts\"\n}\ngenerator   backend { provider \"go\"\n output \"./go/store\"\n  package \"store\" }\n";
        let text = format!("{}\n{generators}", source(ROUTINES));
        let schema = parse(&text).unwrap();
        assert_eq!(schema.generators.len(), 2);
        let backend = &schema.generators[1];
        assert_eq!(
            (
                backend.name.as_str(),
                backend.provider.as_str(),
                backend.output.as_str()
            ),
            ("backend", "go", "./go/store")
        );
        assert_eq!(backend.options["package"], "store");
        assert_eq!(schema.generators[0].provider, "typescript");
        assert_eq!(parse(&print(&schema)).unwrap(), schema);
        for wrong in [
            "generator go {\n}",
            "generator go {\n  output \"a\"\n  output \"b\"\n}",
        ] {
            assert!(parse(&format!("{MODELS}\n{wrong}")).is_err(), "{wrong}");
        }

        // Formatting keeps a routine's text, comment included, lays out the rest, and is stable.
        let formatted = format(&text).unwrap();
        assert!(formatted.contains(ROUTINES.trim_end()), "{formatted}");
        assert!(formatted.contains("generator backend {\n  provider \"go\"\n  output   \"./go/store\"\n  package  \"store\"\n}"), "{formatted}");
        assert_eq!(format(&formatted).unwrap(), formatted);
        assert_eq!(parse(&formatted).unwrap(), schema);

        let json = serde_json::to_string(&schema).unwrap();
        assert!(
            !json.contains("routines")
                && !json.contains("generators")
                && !json.contains("orderTotal")
        );
    }
}

#[test]
fn a_key_line_lets_a_type_take_other_keys_of_one_type() {
    let source = "type Labels {\n  env Text\n  owner Text?\n  [key] Text\n}\ntype Scores {\n  [player] Int? @min(0)\n}\nmodel Server {\n  id Int @id\n  labels Labels\n  scores Scores?\n}\n";
    let schema = parse(source).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let extra = schema.types[0].extra.as_ref().unwrap();
    assert_eq!(
        (extra.name.as_str(), &extra.ty, extra.nullable),
        ("key", &Type::Text, false)
    );
    assert!(
        schema.types[1].fields.is_empty()
            && schema.types[1].extra.as_ref().unwrap().min == Some(0.0)
    );

    // Formatting lays the line out like a field, and is stable.
    let messy = "type Labels { env  Text\n[ key ]   Text }\nmodel Server {\n  id Int @id\n  labels Labels\n}\n";
    let formatted = format(messy).unwrap();
    assert!(formatted.contains("\n  [key] Text\n"), "{formatted}");
    assert_eq!(format(&formatted).unwrap(), formatted);

    // TypeScript: an index signature every declared member fits.
    let ts = generate::typescript(&schema).unwrap();
    assert!(
        ts.contains("  [key: string]: string | null | undefined;"),
        "{ts}"
    );

    for (wrong, message) in [
        (
            "model M {\n  id Int @id\n  [key] Text\n}",
            "only a `type` takes other keys",
        ),
        (
            "type T {\n  [a] Text\n  [b] Int\n}\nmodel M {\n  id Int @id\n  t T\n}",
            "one `[key] Type` line",
        ),
        (
            "type T {\n}\nmodel M {\n  id Int @id\n  t T\n}",
            "needs a field or a `[key] Type` line",
        ),
        // A type reached again through its own `[key]` line would never end.
        (
            "type T {\n  [k] T\n}\nmodel M {\n  id Int @id\n  t T\n}",
            "refer to themselves",
        ),
        (
            "type A {\n  [k] B[]\n}\ntype B {\n  a A?\n}\nmodel M {\n  id Int @id\n  t A\n}",
            "refer to themselves",
        ),
    ] {
        let error = parse(wrong).unwrap_err();
        assert!(error.message.contains(message), "{wrong}: {error}");
    }
}

mod imports {
    use crate::*;
    use std::fs;

    fn write(dir: &std::path::Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    const BILLING: &str = "enum Currency {\n  EUR\n  USD\n}\ntype Money {\n  amount Int\n  currency Currency\n}\nmodel Account {\n  id Int @id\n  balance Money\n}\nmodel Secret {\n  id Int @id\n}\ngenerator go {\n  output \"./ignored\"\n}\nfunction cents(amount: Int): Int {\n  return amount * 100\n}\nfunction priceOf(amount: Int): Int {\n  return cents(amount) + 1\n}\n";

    #[test]
    fn named_declarations_join_the_schema_and_routines_bring_what_they_call() {
        let dir = tempfile::tempdir().unwrap();
        let main = "import { Currency, Money, Account, priceOf } from \"./lib/billing.udb\"\n\nmodel Order {\n  id Int @id\n  total Money\n  currency Currency\n  accountId Int\n  account Account @relation(fields: [accountId], references: [id], onDelete: Restrict)\n}\n\nfunction charge(amount: Int): Int {\n  return priceOf(amount) * 2\n}\n";
        write(
            dir.path(),
            &[("lib/billing.udb", BILLING), ("main.udb", main)],
        );
        let schema = parse_file(&dir.path().join("main.udb")).unwrap();
        let names = |items: Vec<&str>| items.join(",");
        assert_eq!(
            names(schema.models.iter().map(|m| m.name.as_str()).collect()),
            "Account,Order"
        );
        assert_eq!(
            names(schema.types.iter().map(|t| t.name.as_str()).collect()),
            "Money"
        );
        assert_eq!(
            names(schema.enums.iter().map(|e| e.name.as_str()).collect()),
            "Currency"
        );
        // `cents` comes with `priceOf`, which calls it; only the importing file's generators count.
        let mut routines: Vec<&str> = schema.routines.iter().map(|r| r.name.as_str()).collect();
        routines.sort_unstable();
        assert_eq!(routines, ["cents", "charge", "priceOf"]);
        assert!(schema.generators.is_empty());

        // The same file read as text has no location to find the import from.
        assert!(
            parse(main)
                .unwrap_err()
                .message
                .contains("without a file location")
        );
        // Formatting keeps the import as written and is stable.
        let formatted = format_at(main, &dir.path().join("main.udb")).unwrap();
        assert!(
            formatted.starts_with(
                "import { Currency, Money, Account, priceOf } from \"./lib/billing.udb\"\n"
            ),
            "{formatted}"
        );
        // Consecutive imports stay together, with a blank line after them, and it is stable.
        let two = format!("import {{ cents }} from \"./lib/billing.udb\"\n{main}");
        let formatted = format_at(&two, &dir.path().join("main.udb")).unwrap();
        assert!(
            formatted.starts_with("import { cents } from \"./lib/billing.udb\"\nimport { Currency"),
            "{formatted}"
        );
        assert!(
            formatted.contains("priceOf } from \"./lib/billing.udb\"\n\nmodel Order {"),
            "{formatted}"
        );
        assert_eq!(
            format_at(&formatted, &dir.path().join("main.udb")).unwrap(),
            formatted
        );
    }

    #[test]
    fn import_mistakes_are_errors_at_the_import() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            &[
                ("billing.udb", BILLING),
                ("broken.udb", "model A {\n  id Int @id\n  b Nope\n}\n"),
                (
                    "a.udb",
                    "import { B } from \"./b.udb\"\nmodel A {\n  id Int @id\n}\n",
                ),
                (
                    "b.udb",
                    "import { A } from \"./a.udb\"\nmodel B {\n  id Int @id\n}\n",
                ),
            ],
        );
        let cases = [
            (
                "import { Missing } from \"./billing.udb\"\n",
                "`Missing` is not declared in \"./billing.udb\"",
                1,
                10,
            ),
            (
                "import { Account } from \"./nowhere.udb\"\n",
                "\"./nowhere.udb\"",
                1,
                1,
            ),
            (
                "\nimport { A } from \"./broken.udb\"\n",
                "in \"./broken.udb\": 3:3: unknown type `Nope`",
                2,
                1,
            ),
            ("import { A } from \"./a.udb\"\n", "import cycle", 1, 1),
            (
                "import { Account } from \"./billing.udb\"\nmodel Account {\n  id Int @id\n}\n",
                "`Account` is declared twice",
                1,
                10,
            ),
            (
                "import { Account, Account } from \"./billing.udb\"\n",
                "`Account` is declared twice",
                1,
                19,
            ),
            (
                "import { cents } from \"udb:nothing\"\n",
                "no built-in plugin",
                1,
                1,
            ),
            (
                "import {} from \"./billing.udb\"\n",
                "name what to import",
                1,
                1,
            ),
        ];
        for (main, message, line, column) in cases {
            fs::write(dir.path().join("main.udb"), main).unwrap();
            let error = parse_file(&dir.path().join("main.udb")).unwrap_err();
            assert!(error.message.contains(message), "{main}-> {error}");
            assert_eq!(
                (error.line, error.column),
                (line, column),
                "{main}-> {error}"
            );
        }
        // A model brought along by an import clashes with one declared here.
        let orders = "model Customer {\n  id Int @id\n  orders Order[]\n}\nmodel Order {\n  id Int @id\n  customerId Int\n  customer Customer @relation(fields: [customerId], references: [id], onDelete: Cascade)\n}\n";
        let clash = "import { Order } from \"./orders.udb\"\nmodel Customer {\n  id Int @id\n}\n";
        write(dir.path(), &[("orders.udb", orders), ("main.udb", clash)]);
        let error = parse_file(&dir.path().join("main.udb")).unwrap_err();
        assert_eq!(
            (error.line, error.column, error.message.as_str()),
            (
                1,
                1,
                "`Customer` comes with this import and is declared here too"
            )
        );
    }

    /// Importing a model brings what it needs to be valid: its types and enums, the models it
    /// reaches, the roles and `auth` its rules use, and the functions its defaults call, even
    /// ones its file imported. The same declaration reached twice is taken once.
    #[test]
    fn imported_models_bring_what_they_need() {
        let dir = tempfile::tempdir().unwrap();
        let types =
            "enum Tier {\n  basic\n  gold\n}\ntype Address {\n  city Text\n  tier Tier\n}\n";
        let access = "role reader\nrole admin inherits reader\nauth {\n  userId Int\n}\n";
        let models = "import { Address } from \"./types.udb\"\nimport { admin } from \"./access.udb\"\nimport { auth } from \"./access.udb\"\nimport { objectId } from \"udb:crypto\"\n\nmodel Customer {\n  id Int @id\n  address Address\n  orders Order[]\n  following Customer[] @edge(Follows.followee)\n\n  @@allow(read, admin, where: id == auth.userId)\n}\nmodel Order {\n  id Int @id\n  ref Text @default(objectId())\n  customerId Int\n  customer Customer @relation(fields: [customerId], references: [id], onDelete: Cascade)\n}\nmodel Follows {\n  followerId Int\n  followeeId Int\n  follower Customer @edge(from, fields: [followerId], references: [id], onDelete: Cascade)\n  followee Customer @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)\n\n  @@id([followerId, followeeId])\n}\n";
        let main = "import { Order } from \"./models.udb\"\nimport { Tier } from \"./types.udb\"\n";
        write(
            dir.path(),
            &[
                ("types.udb", types),
                ("access.udb", access),
                ("models.udb", models),
                ("main.udb", main),
            ],
        );
        let schema = parse_file(&dir.path().join("main.udb")).unwrap();
        let mut names: Vec<&str> = schema.models.iter().map(|m| m.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Customer", "Follows", "Order"]);
        assert_eq!(schema.types.len(), 1);
        // `Tier` reached through `Address` and named directly is one enum.
        assert_eq!(schema.enums.len(), 1);
        let mut roles: Vec<&str> = schema.roles.iter().map(|r| r.name.as_str()).collect();
        roles.sort_unstable();
        assert_eq!(roles, ["admin", "reader"]);
        assert_eq!(schema.auth.len(), 1);
        assert!(schema.routines.iter().any(|r| r.name == "objectId"));
        // The schema joined from three files equals the same declarations in one.
        let one = parse(&format!(
            "import {{ objectId }} from \"udb:crypto\"\n{}{access}{}",
            types,
            models.lines().skip(4).collect::<Vec<_>>().join("\n")
        ))
        .unwrap();
        let sorted = |s: &Schema| {
            let mut m = s.models.clone();
            m.sort_by(|a, b| a.name.cmp(&b.name));
            m
        };
        assert_eq!(sorted(&schema), sorted(&one));

        // `auth` may be named; one declared here must be the same.
        let cases = [
            (
                "import { auth } from \"./access.udb\"\nauth {\n  userId Int\n}\n",
                None,
            ),
            (
                "import { auth } from \"./access.udb\"\nauth {\n  userId Text\n}\n",
                Some("the imported `auth` differs from the one declared here"),
            ),
            (
                "import { auth } from \"./types.udb\"\n",
                Some("`auth` is not declared in \"./types.udb\""),
            ),
            (
                "import { Customer } from \"./models.udb\"\nrole reader\n",
                Some("`reader` comes with this import and is declared here too"),
            ),
        ];
        for (main, expected) in cases {
            fs::write(dir.path().join("main.udb"), main).unwrap();
            match (parse_file(&dir.path().join("main.udb")), expected) {
                (Ok(_), None) => {}
                (Err(e), Some(message)) => assert_eq!(e.message, message, "{main}"),
                (result, _) => panic!("{main} -> {result:?}"),
            }
        }
    }
}

mod import_limits {
    use crate::*;
    use std::fs;

    #[test]
    fn shared_imports_are_read_once_and_reads_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        // Each level imports both files of the next: a ladder of diamonds, 2^24 paths deep.
        let levels = 24;
        for level in 0..levels {
            for side in ["a", "b"] {
                let text = match level + 1 == levels {
                    true => format!("model M{level}{side} {{\n  id Int @id\n}}\n"),
                    false => {
                        let next = level + 1;
                        format!(
                            "import {{ M{next}a }} from \"./{next}a.udb\"\nimport {{ M{next}b }} from \"./{next}b.udb\"\nmodel M{level}{side} {{\n  id Int @id\n}}\n"
                        )
                    }
                };
                fs::write(dir.path().join(format!("{level}{side}.udb")), text).unwrap();
            }
        }
        fs::write(
            dir.path().join("main.udb"),
            "import { M0a } from \"./0a.udb\"\n",
        )
        .unwrap();
        let started = std::time::Instant::now();
        let schema = parse_file(&dir.path().join("main.udb")).unwrap();
        assert_eq!(schema.models.len(), 1);
        assert!(
            started.elapsed().as_secs() < 5,
            "imports were parsed more than once"
        );

        fs::create_dir(dir.path().join("folder")).unwrap();
        fs::write(dir.path().join("big.udb"), "x".repeat(MAX_SOURCE_BYTES + 1)).unwrap();
        for (import, message) in [
            ("./folder", "not a regular file"),
            ("./big.udb", "larger than 1 MiB"),
        ] {
            fs::write(
                dir.path().join("main.udb"),
                format!("import {{ X }} from \"{import}\"\n"),
            )
            .unwrap();
            let error = parse_file(&dir.path().join("main.udb")).unwrap_err();
            assert!(error.message.contains(message), "{import}: {error}");
        }
    }
}

#[test]
fn function_defaults_ranges_and_byte_builtins_are_checked() {
    let base = "function code(): Text {\n  let bytes = randomBytes(4)\n  let out = \"\"\n  for (i in 0..4) {\n    out = concat(out, padStart(toHex(byteAt(bytes, i)), 2, \"0\"))\n  }\n  return concat(substring(out, 0, 6), hex(randomBytes(1)), toHex(epochSeconds()))\n}\nprocedure touch() {\n  return;\n}\nfunction count2(n: Int): Int {\n  return n\n}\n";
    let ok = format!(
        "{base}model Item {{\n  id Text @id @default(code())\n  label Varchar(40) @default(code())\n}}\n"
    );
    let schema = parse(&ok).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert_eq!(
        schema.models[0].scalar("id").unwrap().default,
        Some(DefaultValue::Call("code".into()))
    );
    for (field, message) in [
        ("id Text @id @default(nope())", "no function `nope`"),
        (
            "id Text @id @default(touch())",
            "needs a function without parameters",
        ),
        (
            "id Int @id @default(count2())",
            "needs a function without parameters",
        ),
        (
            "id Int @id @default(code())",
            "returns Text, not the field's Int",
        ),
    ] {
        let source = format!("{base}model Item {{\n  {field}\n}}\n");
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(message), "{field}: {error}");
    }
    for (body, message) in [
        (
            "for (i in 0..\"x\") {\n    touch()\n  }",
            "a range bound is Int",
        ),
        (
            "for (i in 0..3) {\n    i = 1\n  }",
            "`i` cannot be assigned",
        ),
        ("let b = byteAt(\"x\", 1)\n  touch()", "needs Bytes"),
        ("let t = substring(\"x\", \"0\", 1)\n  touch()", "needs Int"),
    ] {
        let source = format!("{base}procedure p() {{\n  {body}\n}}\n");
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(message), "{body}: {error}");
    }
}

/// An edge model names its two ends as fields; other models walk it through traversal fields.
/// Every way of getting either wrong is refused with a position.
#[test]
fn edge_ends_and_traversals_are_checked() {
    let base = "model U { id Int @id\n following U[] @edge(F.b) followers U[] @edge(F.a) }\n";
    let edge = |ends: &str| format!("{base}model F {{ x Int y Int {ends} @@id([x, y]) }}");
    let good = edge(
        "a U @edge(from, fields: [x], references: [id]) b U @edge(to, fields: [y], references: [id])",
    );
    let schema = parse(&good).unwrap();
    let e = schema.model("F").unwrap().edge.clone().unwrap();
    assert_eq!((e.from_name.as_str(), e.to_name.as_str()), ("a", "b"));
    let following = &schema.model("U").unwrap().traversals[0];
    assert!(!following.inbound(&e) && schema.model("U").unwrap().traversals[1].inbound(&e));
    assert_eq!(parse(&print(&schema)).unwrap(), schema);

    let cases = [
        (good.replace("references: [id])", "references: [x])"), "primary key"),
        (good.replace("@edge(to,", "@edge(from,"), "one `@edge(from, …)` field"),
        (good.replace(" b U @edge(to, fields: [y], references: [id])", ""), "one `@edge(from, …)` field"),
        (good.replace("@edge(to, fields: [y], references: [id])", "@edge(to, fields: [y], references: [id], onDelete: Cascade)"), "same onDelete"),
        (good.replace("@edge(from,", "@edge(out,"), "`from` or `to`"),
        (good.replace("a U @edge", "a U? @edge"), "an edge end is `Model`"),
        (good.replace("following U[]", "following U"), "a traversal is `Model[]`"),
        (good.replace("@edge(F.b)", "@edge(F.c)"), "has ends `a` and `b`"),
        (good.replace("@edge(F.b)", "@edge(U.b)"), "not an edge model"),
        (good.replace("a U @edge(from, fields: [x], references: [id])", "a U @edge(from, fields: [x], references: [id]) @unique"), "only attribute"),
        (format!("{good}\nmodel V {{ id Int @id us U[] @edge(F.b) }}"), "declare it on `U`"),
        (good.replace("followers U[]", "following U[]"), "repeated"),
        ("model U { id Int @id } model F { x Int y Int @@id([x, y]) @@edge(from: U, fromFields: [x], to: U, toFields: [y]) }".to_string(), "ends are fields"),
    ];
    for (source, expected) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
}

/// `@@partition` round-trips, and every rule PostgreSQL would enforce at push time is refused
/// here with a position. A schema without it serializes exactly as before.
#[test]
fn partitions_are_checked_before_they_reach_postgresql() {
    let good = "enum R { eu us }\n\
        model E { id Int at Timestamp @@id([id, at]) @@partition(range: at, every: month, ahead: 2, keep: 12) }\n\
        model S { id Int r R @@id([id, r]) @@partition(list: r, values: [europe: [\"eu\"], america: [\"us\"]]) }\n\
        model H { id Int @id @@partition(hash: id, count: 4) }";
    let schema = parse(good).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert!(matches!(
        schema.model("E").unwrap().partition.as_ref().unwrap().by,
        PartitionBy::Range {
            every: Period::Month,
            ahead: 2,
            keep: Some(12)
        }
    ));
    assert!(
        !serde_json::to_string(&parse("model A { id Int @id }").unwrap())
            .unwrap()
            .contains("partition")
    );

    let range = |rest: &str| format!("model E {{ id Int at Timestamp {rest} }}");
    let cases = [
        (
            range("@@id([id]) @@partition(range: at, every: month)"),
            "primary key must include `at`",
        ),
        (
            range("@@id([id, at]) @@unique([id]) @@partition(range: at, every: month)"),
            "unique [id] must include `at`",
        ),
        (
            range(
                "@@id([id, at]) @@index([id], unique: true) @@partition(range: at, every: month)",
            ),
            "unique [id] must include `at`",
        ),
        (
            range("@@id([id, at]) @@partition(range: at)"),
            "needs every",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, every: week)"),
            "day, month or year",
        ),
        (
            range("@@id([id, at]) @@partition(range: id, every: month)"),
            "Timestamp or Date",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, every: month, ahead: 500)"),
            "ahead is 0 to 120",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, every: month, keep: 0)"),
            "keep is 1 to 10000",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, hash: id, every: month)"),
            "takes one of",
        ),
        (
            range("@@id([id, at]) @@partition(range: nope, every: month)"),
            "not a scalar field",
        ),
        (
            range("@@id([id, at]) @@storage(MemoryOnly) @@partition(range: at, every: month)"),
            "MemoryOnly",
        ),
        (
            "model E { id Int at Timestamp? @@id([id]) @@partition(range: at, every: month) }"
                .into(),
            "must not be optional",
        ),
        (
            "model H { id Int @id @@partition(hash: id, count: 1) }".into(),
            "count: 2 to 256",
        ),
        (
            "model H { id Int @id @@partition(hash: id) }".into(),
            "needs count",
        ),
        (
            "model S { r Text @id @@partition(list: r, values: [a: [\"x\"], b: [\"x\"]]) }".into(),
            "no other group has",
        ),
        (
            "model S { r Text @id @@partition(list: r, values: [default: [\"x\"]]) }".into(),
            "invalid or repeated",
        ),
        (
            "model S { r Int @id @@partition(list: r, values: [a: [\"1\"]]) }".into(),
            "Text, Varchar or enum",
        ),
        (
            "enum R { eu } model S { r R @id @@partition(list: r, values: [a: [\"us\"]]) }".into(),
            "not a value of `R`",
        ),
        (
            "model S { r Text @id @@partition(list: r) }".into(),
            "needs values",
        ),
    ];
    for (source, expected) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
}

/// `@@tenant` round-trips, and every way a shared table could reach into one tenant's table
/// is refused, as are names that would make a tenant table resolve to a shared one.
#[test]
fn tenant_models_stay_out_of_shared_tables() {
    let good = "model Plan { id Int @id orders Order[] }\n\
        model Order { id Int @id planId Int plan Plan @relation(fields: [planId], references: [id]) @@tenant }";
    let schema = parse(good).unwrap();
    assert!(schema.model("Order").unwrap().tenant && !schema.model("Plan").unwrap().tenant);
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert!(
        !serde_json::to_string(schema.model("Plan").unwrap())
            .unwrap()
            .contains("tenant")
    );
    let cases = [
        (
            "model A { id Int @id @@tenant @@namespace(\"x\") }",
            "remove @@namespace",
        ),
        (
            "model A { id Int @id @@namespace(\"t_acme\") }",
            "reserved for tenant schemas",
        ),
        ("model A { id Int @id @@tenant(1) }", "unexpected argument"),
        (
            "model A { id Int @id } model B { id Int @id @@map(\"A\") @@tenant }",
            "has the name of shared model `A`",
        ),
        (
            "model T { id Int @id s S[] @@tenant } model S { id Int @id tId Int t T @relation(fields: [tId], references: [id]) }",
            "cannot hold a key into tenant model `T`",
        ),
        (
            "model T { id Int @id @@tenant } model U { id Int @id } model E { a Int b Int x T @edge(from, fields: [a], references: [id]) y U @edge(to, fields: [b], references: [id]) @@id([a, b]) }",
            "shared edge cannot end at tenant model `T`",
        ),
    ];
    for (source, expected) in cases {
        let error = parse(source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
    }
}

#[test]
fn sharded_models_join_on_their_shard_key() {
    let good = "model Country { code Text @id @@shard(reference) }\n\
        model Customer { id Int @id orders Order[] @@shard(key: id) }\n\
        model Order { customerId Int id Int country Text\n\
          customer Customer @relation(fields: [customerId], references: [id])\n\
          land Country @relation(fields: [country], references: [code])\n\
          @@id([customerId, id]) @@shard(key: customerId) }\n\
        model Likes { a Int b Text x Customer @edge(from, fields: [a], references: [id])\n\
          y Country @edge(to, fields: [b], references: [code]) @@id([a, b]) @@shard(key: a) }";
    let schema = parse(good).unwrap();
    assert_eq!(
        schema.model("Order").unwrap().shard,
        Some(Shard::Key("customerId".into()))
    );
    assert_eq!(
        schema.model("Country").unwrap().shard,
        Some(Shard::Reference)
    );
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let customer = "model Customer { id Int @id @@shard(key: id) }\n";
    let cases = [
        (
            "model A { id Int @id @@shard(key: nope) }",
            "not a scalar field",
        ),
        (
            "model A { id Int @id @@shard(everywhere) }",
            "key: field or reference",
        ),
        (
            "model A { id Int @id n Int? @@unique([n]) @@shard(key: n) }",
            "must not be optional",
        ),
        ("model A { id Float @id @@shard(key: id) }", "needs an Int"),
        (
            "model A { id Int @id t Int @@shard(key: t) }",
            "unique [id] must include `t`",
        ),
        (
            "model A { id Int @id @@shard(key: id) @@tenant }",
            "use one",
        ),
        (
            "model A { id Int @id @@shard(key: id) @@storage(MemoryOnly) }",
            "MemoryOnly",
        ),
        (
            "model A { id Int @id n Int @@shard(key: id) } trigger t after update on A { }",
            "Citus does not run triggers",
        ),
        // Unsharded to sharded, either way round.
        (
            "model O { id Int @id cId Int c Customer @relation(fields: [cId], references: [id]) }",
            "`Customer` is sharded, so this model must be too",
        ),
        (
            "model P { id Int @id } model O { id Int @id pId Int p P @relation(fields: [pId], references: [id]) @@shard(key: id) }",
            "`P` is not sharded",
        ),
        (
            "model R { id Int @id cId Int c Customer @relation(fields: [cId], references: [id]) @@shard(reference) }",
            "reference table cannot hold a key into distributed `Customer`",
        ),
        // Distributed to distributed must join key to key.
        (
            "model O { id Int @id cId Int c Customer @relation(fields: [cId], references: [id]) @@shard(key: id) }",
            "must join `id` to `Customer.id`",
        ),
        (
            "model E { a Int b Int x Customer @edge(from, fields: [a], references: [id]) y Customer @edge(to, fields: [b], references: [id]) @@id([a, b]) @@shard(key: b) }",
            "`x`: a key between distributed tables",
        ),
    ];
    for (source, expected) in cases {
        let source = if source.contains("Customer") {
            format!("{customer}{source}")
        } else {
            source.to_string()
        };
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
    }
}

const ACCESS: &str = r#"
role customer
role staff
role admin inherits staff

auth {
  userId Int
  region Text?
}

model Customer {
  id    Int  @id
  email Text @deny(read, customer)
  @@allow(read, customer, where: id == auth.userId)
  @@allow(all, staff)
}

model Order {
  id         Int  @id
  customerId Int
  total      Int
  note       Text @deny([read, update], [customer, staff])
  @@allow(read, customer, where: customerId == auth.userId && exists(Customer where Customer.id == Order.customerId))
  @@allow(create, customer, check: customerId == auth.userId && total > 0)
  @@allow(all, staff)
}

policy bigOrders on Order {
  roles customer, staff
  allow read, update
  where total >= 100
  check total >= 100
}
"#;

#[test]
fn roles_auth_and_rules_round_trip_in_both_forms() {
    let schema = parse(ACCESS).unwrap();
    assert_eq!(schema.roles.len(), 3);
    assert_eq!(schema.roles[2].parents, ["staff"]);
    assert_eq!(schema.auth[1].ty, Type::Text);
    let order = schema.model("Order").unwrap();
    assert_eq!(order.rules.len(), 4);
    assert_eq!(order.rules[2].ops, Op::ALL);
    assert_eq!(order.rules[3].name.as_deref(), Some("bigOrders"));
    assert_eq!(
        order.scalar("note").unwrap().deny[0].ops,
        [Op::Read, Op::Update]
    );
    let printed = print(&schema);
    assert_eq!(parse(&printed).unwrap(), schema, "{printed}");
    // Each form prints as written.
    assert!(printed.contains("@@allow(read, customer, where: customerId == auth.userId && exists(Customer where Customer.id == Order.customerId))"), "{printed}");
    assert!(printed.contains("policy bigOrders on Order {"), "{printed}");
    // A schema without access serializes as before: nothing new reaches the clients.
    let json = serde_json::to_string(&parse("model A { id Int @id }").unwrap()).unwrap();
    assert!(!json.contains("roles") && !json.contains("auth") && !json.contains("rules"));
}

#[test]
fn access_rules_are_checked_with_a_position() {
    let cases = [
        (
            ACCESS.replace("role admin inherits staff", "role admin inherits boss"),
            "unknown role `boss`",
            (0, 0),
        ),
        (
            ACCESS.replace("role staff", "role staff inherits admin"),
            "inherits itself",
            (0, 0),
        ),
        (
            ACCESS.replace("role customer", "role customer\nrole postgres"),
            "reserved",
            (0, 0),
        ),
        (
            ACCESS.replace(
                "@@allow(all, staff)\n}\n\nmodel Order",
                "@@allow(all, staf)\n}\n\nmodel Order",
            ),
            "unknown role `staf`",
            (15, 16),
        ),
        (
            ACCESS.replace(
                "@@allow(create, customer, check:",
                "@@allow(create, customer, where:",
            ),
            "`create` has no existing row",
            (24, 5),
        ),
        (
            ACCESS.replace("where total >= 100", "where total"),
            "a condition is Bool",
            (31, 9),
        ),
        (
            ACCESS.replace("allow read, update", "allow read, delete"),
            "`check` limits rows written",
            (28, 8),
        ),
        (
            ACCESS.replace("auth.userId && total", "auth.user && total"),
            "`auth` has no value `user`",
            (24, 55),
        ),
        (
            ACCESS.replace("where: id == auth.userId", "where: idd == auth.userId"),
            "unknown name `idd`",
            (14, 34),
        ),
        (
            ACCESS.replace(
                "@@allow(read, customer, where: id",
                "@@allow(write, customer, where: id",
            ),
            "an operation is",
            (14, 11),
        ),
        (
            ACCESS.replace(
                "id    Int  @id\n  email",
                "id    Int  @id @deny(read, customer)\n  email",
            ),
            "part of the primary key",
            (12, 19),
        ),
        (
            ACCESS.replace("@deny(read, customer)", "@deny(create, customer)"),
            "`@deny` takes read and update",
            (13, 15),
        ),
        (
            ACCESS.replace("auth {\n  userId Int\n  region Text?\n}\n", ""),
            "declare `auth",
            (10, 40),
        ),
        (
            ACCESS.replace("region Text?", "userid Text?"),
            "repeated",
            (8, 3),
        ),
        (
            ACCESS.replace("roles customer, staff\n", ""),
            "needs `roles` and `allow`",
            (28, 8),
        ),
        (
            format!("{ACCESS}\npolicy bigOrders on Order {{ roles staff allow read }}"),
            "declared twice",
            (0, 0),
        ),
        (
            ACCESS.replace("total >= 100\n}", "total >= 100\n  where total > 1\n}"),
            "`where` is set twice",
            (33, 3),
        ),
    ];
    for (source, expected, (line, column)) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
        if line > 0 {
            assert_eq!(
                (error.line, error.column),
                (line, column),
                "{expected}: {error}"
            );
        }
    }
}

const IDENTITY: &str = r#"
role member
role owner inherits member

enum Kind {
  member
  owner
}

auth from User {
  userId = id
  orgId  = orgId
  role   = kind
}

model User {
  id    Int  @id
  orgId Int?
  kind  Kind
  @@allow(read, member, where: id == auth.userId || orgId == auth.orgId)
}
"#;

/// `auth from Model`: the values take their columns' types, the primary key's value is the
/// key a client passes, and the form survives printing.
#[test]
fn auth_from_a_model_reads_values_and_the_role_from_its_row() {
    let schema = parse(IDENTITY).unwrap();
    let id = schema.identity.as_ref().unwrap();
    assert_eq!(
        (id.model.as_str(), id.key.as_str(), id.role.as_deref()),
        ("User", "userId", Some("kind"))
    );
    let values: Vec<(&str, &Type, bool)> = schema
        .auth
        .iter()
        .map(|a| (a.name.as_str(), &a.ty, a.nullable))
        .collect();
    assert_eq!(
        values,
        [("userId", &Type::Int, false), ("orgId", &Type::Int, true)]
    );
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert!(
        print(&schema)
            .contains("auth from User {\n  userId = id\n  orgId  = orgId\n  role   = kind\n}")
    );
    // The client-supplied form has no identity.
    assert!(parse(ACCESS).unwrap().identity.is_none());

    let cases = [
        (
            IDENTITY.replace("userId = id", "userId = orgId"),
            "read the primary key into one value, such as `userId = id`",
        ),
        (
            IDENTITY.replace("orgId  = orgId", "orgId  = org"),
            "`org` is not a column of `User`",
        ),
        (
            IDENTITY.replace("auth from User", "auth from Person"),
            "auth from `Person`: no such model",
        ),
        (
            IDENTITY.replace("  owner\n}", "  owner\n  guest\n}"),
            "`kind` may hold `guest`, which is not a declared role",
        ),
        (
            IDENTITY.replace("  kind  Kind", "  kind  Int"),
            "`kind` holds the role: an enum of role names or Text",
        ),
        (
            IDENTITY.replace("  orgId  = orgId\n", "  orgId  = orgId\n  orgId  = id\n"),
            "`orgId` is set twice",
        ),
        (
            IDENTITY.replace("userId = id", "userId id"),
            "expected `userId = field` of `User`",
        ),
        (
            ACCESS.replace("  region Text?", "  role Text"),
            "`role` names the role a request runs as",
        ),
        // A role that may update the role column could promote itself.
        (
            IDENTITY.replace("  @@allow(read", "  @@allow(all, member)\n  @@allow(read"),
            "role `member` may update `User`.`kind` and so change its own role: add `@deny(update, member)` to `kind`",
        ),
    ];
    for (source, expected) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
    // Denied that column, the role may update the rest of the row.
    assert!(
        parse(
            &IDENTITY
                .replace("  @@allow(read", "  @@allow(all, member)\n  @@allow(read")
                .replace("  kind  Kind", "  kind  Kind @deny(update, member)")
        )
        .is_ok()
    );
    // A `Text` role column is accepted; the client refuses a value that is no role.
    assert!(parse(&IDENTITY.replace("  kind  Kind", "  kind  Text")).is_ok());
}

/// Importing `auth from Model` brings the model and every role its role column may hold, even
/// a role no rule names.
#[test]
fn imported_identity_brings_its_model_and_roles() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("id.udb"), IDENTITY).unwrap();
    std::fs::write(
        dir.path().join("main.udb"),
        "import { auth } from \"./id.udb\"\n",
    )
    .unwrap();
    let schema = parse_file(&dir.path().join("main.udb")).unwrap();
    assert!(schema.model("User").is_some());
    let mut roles: Vec<&str> = schema.roles.iter().map(|r| r.name.as_str()).collect();
    roles.sort_unstable();
    assert_eq!(roles, ["member", "owner"]);
    assert_eq!(schema.identity, parse(IDENTITY).unwrap().identity);
}

/// A datasource names the database, the major versions a schema may be applied to and the
/// variable holding the URL; it survives printing, and a model written without `in` does not
/// bring its file's datasource along.
#[test]
fn a_datasource_names_the_database_its_versions_and_url_variable() {
    let source = "datasource db {\n  provider \"postgresql\"\n  version  \"17, 19\"\n  url      env(\"STORE_DB\")\n}\n\nmodel A {\n  id Int @id\n}\n";
    let schema = parse(source).unwrap();
    let d = schema.datasource().unwrap();
    assert_eq!(
        (
            d.provider.as_str(),
            d.versions.as_slice(),
            d.url_env.as_deref()
        ),
        ("postgresql", &[17, 19][..], Some("STORE_DB"))
    );
    assert_eq!(d.rules, RulesAt::Database);
    for (written, rules) in [("client", RulesAt::Client), ("both", RulesAt::Both)] {
        let text = source.replace(
            "}\n\nmodel",
            &format!("  rules    \"{written}\"\n}}\n\nmodel"),
        );
        let parsed = parse(&text).unwrap();
        assert_eq!(parsed.datasource().unwrap().rules, rules);
        assert_eq!(parse(&print(&parsed)).unwrap(), parsed);
    }
    let printed = print(&schema);
    assert!(printed.starts_with("datasource db {\n  provider \"postgresql\"\n  version  \"17, 19\"\n  url      env(\"STORE_DB\")\n}"), "{printed}");
    assert_eq!(parse(&printed).unwrap(), schema);
    // Clients see where rules are checked, never the URL variable.
    let json = serde_json::to_string(&schema).unwrap();
    assert!(
        json.contains("\"datasource\"") && !json.contains("STORE_DB"),
        "{json}"
    );

    let with = |line: &str| source.replace("  version  \"17, 19\"\n", &format!("{line}\n"));
    let cases = [
        (
            source.replace("\"postgresql\"", "\"mysql\""),
            "provider `mysql`: use \"postgresql\" or \"redis\"",
        ),
        (
            with("  version \"16\""),
            "version `16`: list PostgreSQL major versions, 17 or later",
        ),
        (with("  version \"seventeen\""), "version `seventeen`"),
        (
            source.replace("env(\"STORE_DB\")", "\"postgres://u:p@h/db\""),
            "write `url env(\"NAME\")`",
        ),
        (
            with("  rules \"everywhere\""),
            "rules `everywhere`: use \"database\", \"client\" or \"both\"",
        ),
        (
            with("  host \"x\""),
            "a datasource takes provider, version, url, rules, outbox and cluster, not `host`",
        ),
        (
            with("  version \"17\"\n  version \"19\""),
            "`version` is set twice",
        ),
        (
            source.replace("  provider \"postgresql\"\n", ""),
            "a datasource needs `provider \"postgresql\"`",
        ),
        (
            format!("{source}datasource other {{\n  provider \"postgresql\"\n}}\n"),
            "model `A`: the schema has several datasources; write `model A in NAME`",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.udb"), source).unwrap();
    std::fs::write(
        dir.path().join("main.udb"),
        "import { A } from \"./lib.udb\"\n",
    )
    .unwrap();
    assert!(
        parse_file(&dir.path().join("main.udb"))
            .unwrap()
            .datasource()
            .is_none()
    );
}

/// `kind` says what a generator makes; its provider must be one of that kind.
#[test]
fn a_generator_kind_must_match_its_provider() {
    let block = |kind: &str, provider: &str| {
        format!(
            "generator out {{\n  kind     \"{kind}\"\n  provider \"{provider}\"\n  output   \"./out\"\n}}\n"
        )
    };
    for (kind, provider) in [
        ("client", "typescript"),
        ("client", "go"),
        ("client", "rust"),
        ("diagram", "mermaid"),
        ("diagram", "drawio"),
    ] {
        let schema = parse(&block(kind, provider)).unwrap();
        assert_eq!(schema.generators[0].options["kind"], kind);
        assert_eq!(parse(&print(&schema)).unwrap(), schema);
    }
    let cases = [
        (
            block("client", "mermaid"),
            "a client generator's provider is typescript, go, rust; `mermaid` is not one",
        ),
        (
            block("diagram", "go"),
            "a diagram generator's provider is mermaid, drawio; `go` is not one",
        ),
        (
            block("library", "go"),
            "generator kind `library`: use \"client\" or \"diagram\"",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
    // Without `kind`, a block works as before.
    assert!(parse("generator go {\n  output \"./db\"\n}\n").is_ok());
}

#[test]
fn typescript_clients_get_as_and_an_auth_type_only_with_roles() {
    let with = crate::generate::typescript(&parse(ACCESS).unwrap()).unwrap();
    assert!(with.contains(
        "export type Auth = { role: \"customer\" | \"staff\" | \"admin\"; userId: rt.IntInput; region?: string | null };"
    ), "{with}");
    assert!(with.contains("as<T>(auth: Auth, work: (tx: UnifiedDb) => Promise<T>, options: { read?: boolean } = {}): Promise<T> {"));
    let without =
        crate::generate::typescript(&parse("model A {\n  id Int @id\n}\n").unwrap()).unwrap();
    assert!(!without.contains("as<T>") && !without.contains("type Auth"));
}

const TWO_SOURCES: &str = "datasource main {\n  provider \"postgresql\"\n  version \"17\"\n  url env(\"MAIN_DB\")\n}\n\ndatasource cache {\n  provider \"redis\"\n  url env(\"CACHE_URL\")\n}\n\nenum Tier {\n  standard\n  gold\n}\n\nmodel Customer in main {\n  id Int @id\n  tier Tier\n  orders Order[]\n}\n\nmodel Order in main {\n  id Int @id\n  customerId Int\n  customer Customer @relation(fields: [customerId], references: [id])\n}\n\nmodel Session in cache {\n  token Text @id\n  customerId Int\n  tier Tier\n\n  @@ttl(3600)\n}\n";

/// A schema may declare several datasources. Each model says which one holds it with `in`,
/// that survives printing, and `narrow` gives one datasource its models with the enums and
/// types all of them share.
#[test]
fn models_are_placed_in_one_of_several_datasources() {
    let schema = parse(TWO_SOURCES).unwrap();
    assert_eq!(schema.datasources.len(), 2);
    assert!(schema.datasource().is_none());
    let of = |model: &str| {
        let m = schema.model(model).unwrap();
        schema.datasource_of(m).unwrap().name.as_str()
    };
    assert_eq!(
        (of("Customer"), of("Order"), of("Session")),
        ("main", "main", "cache")
    );
    assert_eq!(schema.model("Session").unwrap().ttl, Some(3600));
    assert_eq!(parse(&print(&schema)).unwrap(), schema);

    let names = |s: &Schema| s.models.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
    let (main, cache) = (schema.narrow("main"), schema.narrow("cache"));
    assert_eq!(names(&main), ["Customer", "Order"]);
    assert_eq!(names(&cache), ["Session"]);
    assert_eq!(main.datasource().unwrap().provider, Provider::Postgresql);
    assert_eq!(cache.datasource().unwrap().provider, Provider::Redis);
    assert_eq!((main.enums.len(), cache.enums.len()), (1, 1));
    main.validate().unwrap();
    cache.validate().unwrap();
    // A narrowed schema embeds its one datasource; the whole one embeds none.
    assert!(
        serde_json::to_string(&cache)
            .unwrap()
            .contains("\"provider\":\"redis\"")
    );
    assert!(
        !serde_json::to_string(&schema)
            .unwrap()
            .contains("\"datasource\"")
    );

    // With one datasource a model need not name it, as before.
    let one = parse("datasource db {\n  provider \"postgresql\"\n}\nmodel A {\n  id Int @id\n}\n")
        .unwrap();
    assert_eq!(one.datasource_of(&one.models[0]).unwrap().name, "db");
    assert_eq!(one.narrow("db"), one);
}

/// A model must be in a declared datasource, and what it refers to must be in the same one:
/// no statement or transaction spans two databases.
#[test]
fn a_model_and_what_it_reaches_stay_in_one_datasource() {
    let cases = [
        (
            TWO_SOURCES.replace("model Order in main", "model Order"),
            "model `Order`: the schema has several datasources; write `model Order in NAME`",
        ),
        (
            TWO_SOURCES.replace("model Order in main", "model Order in archive"),
            "model `Order`: datasource `archive` is not declared",
        ),
        (
            TWO_SOURCES
                .replace(
                    "datasource cache {\n  provider \"redis\"",
                    "datasource cache {\n  provider \"postgresql\"",
                )
                .replace(
                    "  @@ttl(3600)\n",
                    "  customer Customer @relation(fields: [customerId], references: [id])\n",
                )
                .replace(
                    "  orders Order[]\n",
                    "  orders Order[]\n  sessions Session[]\n",
                ),
            "`Session` is in datasource `cache`; a relation, edge or rule stays inside one datasource, and this model is in `main`",
        ),
        (
            format!("{TWO_SOURCES}type Note in main {{\n  text Text\n}}\n"),
            "a type is in no datasource",
        ),
        (
            TWO_SOURCES.replace(
                "provider \"redis\"",
                "provider \"redis\"\n  rules \"client\"",
            ),
            "a redis datasource has no access rules, so it takes no `rules`",
        ),
        (
            TWO_SOURCES.replace("provider \"redis\"", "provider \"redis\"\n  version \"6\""),
            "version `6`: list Redis major versions, 7 or later",
        ),
        (
            TWO_SOURCES.replace("datasource cache", "datasource main"),
            "`main` is declared twice",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
    // The refusal points at the model.
    let error = parse(&TWO_SOURCES.replace("model Order in main", "model Order")).unwrap_err();
    assert_eq!(error.line, 23, "{error}");
}

/// `outbox` on a redis datasource picks what versions the writes actions queue for it
/// carry: the clock (the default) or a counter. The datasource whose actions write it is
/// told, and a counter is one database's.
#[test]
fn outbox_versions_are_picked_per_redis_datasource() {
    let action = "action touch(token: Text) in main {\n  set Session { token: token, customerId: 1, tier: \"gold\" }\n}\n";
    let counted = format!("{TWO_SOURCES}{action}").replace(
        "  provider \"redis\"\n",
        "  provider \"redis\"\n  outbox \"counter\"\n",
    );
    let schema = parse(&counted).unwrap();
    let outbox = |s: &Schema| s.datasources.iter().map(|d| d.outbox).collect::<Vec<_>>();
    assert_eq!(
        outbox(&schema),
        [OutboxVersions::Clock, OutboxVersions::Counter]
    );
    let printed = print(&schema);
    let line = |l: &str| l.split_whitespace().eq(["outbox", "\"counter\""]);
    assert!(printed.lines().any(line), "{printed}");
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    // The part that queues the writes knows; the default says nothing anywhere.
    assert_eq!(schema.narrow("main").outbox_counters, ["cache"]);
    assert!(schema.narrow("cache").outbox_counters.is_empty());
    let clock = parse(&counted.replace("counter", "clock")).unwrap();
    assert_eq!(outbox(&clock), [OutboxVersions::Clock; 2]);
    assert!(clock.narrow("main").outbox_counters.is_empty() && !print(&clock).contains("outbox"));
    // A counter datasource no action writes asks nothing of the other.
    let unwritten = parse(&counted.replace(action, "")).unwrap();
    assert!(unwritten.narrow("main").outbox_counters.is_empty());

    let second = "datasource other {\n  provider \"postgresql\"\n  url env(\"OTHER_DB\")\n}\n\nmodel Audit in other {\n  id Int @id\n}\n\naction audit(token: Text) in other {\n  set Session { token: token, customerId: 2, tier: \"gold\" }\n}\n";
    let cases = [
        (
            counted.replace("\"counter\"", "\"lamport\""),
            "outbox `lamport`: use \"clock\" or \"counter\"".to_string(),
        ),
        (
            TWO_SOURCES.replace("  version \"17\"\n", "  version \"17\"\n  outbox \"counter\"\n"),
            "a postgresql datasource takes no `outbox`".to_string(),
        ),
        (
            // Two databases would keep two counters, whose numbers say nothing of each other.
            format!("{counted}{second}"),
            "datasource `cache`: `outbox \"counter\"` keeps one counter, in one database, and actions of `main` and `other` both write it".to_string(),
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(&expected), "{expected}: {error}");
    }
    // The clock needs no such thing: two databases may write one redis datasource.
    parse(&format!("{counted}{second}").replace("counter", "clock")).unwrap();
}

/// `chunk` takes a redis loop a number of rows a call. Both forms parse to the same loop,
/// it prints as written, and it is refused wherever a call could not stop and go on: in
/// PostgreSQL, beside another statement, in a function, with a `return`, or called by a
/// routine.
#[test]
fn chunk_bounds_a_redis_loop_and_is_refused_elsewhere() {
    let indexed = TWO_SOURCES.replace(
        "  @@ttl(3600)\n",
        "  @@ttl(3600)\n  @@index([customerId])\n",
    );
    let with = |routine: &str| format!("{indexed}{routine}");
    let keyword = "procedure expire(customerId: Int) {\n  for (s in Session where Session.customerId == customerId chunk 500) {\n    delete Session where Session.token == s.token\n  }\n}\n";
    let function = "fn expire(customerId: Int) {\n  chunk(500, findMany(Session, { customerId: customerId }), (s) => {\n    delete(Session, { token: s.token })\n  })\n}\n";
    let schema = parse(&with(keyword)).unwrap();
    let routine = &schema.routines[0];
    assert_eq!(crate::logic::chunked(routine), Some(500));
    assert_eq!(
        parse(&with(function)).unwrap().routines[0].body,
        routine.body
    );
    assert!(
        print(&schema).contains("chunk 500) {"),
        "{}",
        print(&schema)
    );
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    // A loop without it is as before.
    let plain = parse(&with(&keyword.replace(" chunk 500", ""))).unwrap();
    assert_eq!(crate::logic::chunked(&plain.routines[0]), None);

    let whole = "a loop with `chunk` is the whole body of a procedure";
    let cases = [
        (
            with(&keyword.replace("chunk 500", "chunk 0")),
            "`chunk` takes how many rows a call handles",
        ),
        (
            with(&keyword.replace("chunk 500", "chunk many")),
            "`chunk` takes how many rows a call handles",
        ),
        (
            with(&function.replace("chunk(500, ", "chunk(")),
            "`chunk` takes how many rows a call handles first",
        ),
        (
            with(
                "procedure paid(customerId: Int) {\n  for (o in Order where Order.customerId == customerId chunk 10) {\n    delete Order where Order.id == o.id\n  }\n}\n",
            ),
            "routine `paid`: `chunk` is for a loop over the rows of a redis model",
        ),
        (
            with(&keyword.replace(
                "procedure expire(customerId: Int) {\n",
                "procedure expire(customerId: Int) {\n  delete Session where Session.token == \"x\"\n",
            )),
            whole,
        ),
        (
            with(
                "function expired(customerId: Int): Int {\n  for (s in Session where Session.customerId == customerId chunk 5) {\n    delete Session where Session.token == s.token\n  }\n  return 1\n}\n",
            ),
            whole,
        ),
        (
            with(&keyword.replace(
                "    delete Session where Session.token == s.token\n",
                "    if (s.token == \"\") {\n      return\n    }\n",
            )),
            "a loop with `chunk` takes no `return`",
        ),
        (
            with(&format!("{keyword}procedure sweep() {{\n  expire(1)\n}}\n")),
            "routine `sweep`: `expire` runs in chunks that a client repeats",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
}

/// `@@paging` picks how a redis model's queries are paged: by a cursor, by an offset with a
/// cap, or both. It prints as written, is embedded for the clients, and is refused where it
/// cannot be honoured.
#[test]
fn paging_is_picked_per_model_on_redis() {
    let with = |line: &str| {
        TWO_SOURCES.replace(
            "  @@ttl(3600)\n",
            &format!("  @@ttl(3600)\n  @@index([customerId])\n{line}\n"),
        )
    };
    let of = |line: &str| parse(&with(line)).unwrap().model("Session").unwrap().paging;
    let paging = |cursor, offset, max| {
        Some(Paging {
            cursor,
            offset,
            max,
        })
    };
    assert_eq!(of("  @@paging(cursor)"), paging(true, false, 1000));
    assert_eq!(of("  @@paging(offset)"), paging(false, true, 1000));
    assert_eq!(
        of("  @@paging(offset, cursor, max: 50)"),
        paging(true, true, 50)
    );
    assert_eq!(
        parse(TWO_SOURCES).unwrap().model("Session").unwrap().paging,
        None
    );
    for line in ["  @@paging(cursor)", "  @@paging(cursor, offset, max: 50)"] {
        let schema = parse(&with(line)).unwrap();
        assert!(print(&schema).contains(line), "{}", print(&schema));
        assert_eq!(parse(&print(&schema)).unwrap(), schema);
    }
    // A client reads the choice from the model it embeds.
    let embedded = serde_json::to_string(
        &parse(&with("  @@paging(offset, max: 50)"))
            .unwrap()
            .narrow("cache"),
    )
    .unwrap();
    assert!(
        embedded.contains("\"paging\":{\"cursor\":false,\"offset\":true,\"max\":50}"),
        "{embedded}"
    );
    let cases = [
        (with("  @@paging"), "@@paging takes cursor, offset or both"),
        (
            with("  @@paging()"),
            "@@paging takes cursor, offset or both",
        ),
        (
            with("  @@paging(keyset)"),
            "@@paging takes cursor, offset or both",
        ),
        (
            with("  @@paging(offset, max: 0)"),
            "max is the largest skip + take of @@paging(offset)",
        ),
        (
            with("  @@paging(cursor, max: 5)"),
            "max is the largest skip + take of @@paging(offset)",
        ),
        (
            with("  @@paging(cursor, size: 5)"),
            "unexpected argument to `paging`",
        ),
        (
            TWO_SOURCES.replace("  @@ttl(3600)\n", "  @@paging(cursor)\n"),
            "model `Session`: @@paging pages the rows of an index, and `Session` has no `@@index`",
        ),
        (
            TWO_SOURCES.replace(
                "model Order in main {\n  id Int @id\n",
                "model Order in main {\n  id Int @id\n\n  @@paging(offset)\n",
            ),
            "model `Order`: @@paging is not supported on datasource `main` (postgresql)",
        ),
        (
            "model A {\n  id Int @id\n\n  @@paging(cursor)\n}\n".to_string(),
            "model `A`: @@paging needs a redis datasource",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
}

/// A model asks only for what its datasource can do: a redis model is one hash found by its
/// key, with an optional expiry, and `@@ttl` is refused anywhere else.
#[test]
fn a_model_uses_only_what_its_datasource_supports() {
    let session =
        |line: &str| TWO_SOURCES.replace("  @@ttl(3600)\n", &format!("  @@ttl(3600)\n{line}\n"));
    let field = |line: &str| {
        TWO_SOURCES.replace("  token Text @id\n", &format!("  token Text @id\n{line}\n"))
    };
    let on_cache = |what: &str| {
        format!("model `Session`: {what} is not supported on datasource `cache` (redis)")
    };
    let cases = [
        (
            session("  @@index([score])").replace("  tier Tier\n", "  tier Tier\n  score Float\n"),
            "model `Session`: `score` is in @@index; on datasource `cache` (redis) that takes Bool, Int, Text, Varchar, Uuid, Timestamp, Date, Time or an enum".to_string(),
        ),
        (session("  @@check(\"token IS NOT NULL\")"), on_cache("@@check")),
        (session("  @@tenant"), on_cache("@@tenant")),
        (
            // A row is stored at `prefix:key`: a prefix without `:` ends at the first one,
            // so no key of one redis model can be read as another model's.
            session("  @@map(\"session:live\")"),
            "model `Session`: collection and namespace names are ASCII identifiers".to_string(),
        ),
        (session("  @@storage(MemoryOnly)"), on_cache("@@storage(MemoryOnly)")),
        (session("  @@namespace(\"web\")"), on_cache("@@namespace")),
        (field("  embedding Vector(3)"), on_cache("a Vector or File column")),
        (
            // A row with @@ttl vanishes without its onDelete running, so nothing points at one.
            format!("{TWO_SOURCES}model Visit in cache {{\n  id Int @id\n  token Text\n  session Session @relation(fields: [token], references: [token])\n\n  @@index([token])\n}}\n"),
            "model `Visit`: relation `session` is to `Session`, which has @@ttl".to_string(),
        ),
        (
            format!("{TWO_SOURCES}model Team in cache {{\n  id Int @id\n}}\nmodel Member in cache {{\n  id Int @id\n  teamId Int\n  team Team @relation(fields: [teamId], references: [id])\n}}\n"),
            "model `Member`: relation `team` needs `@@index([teamId])` on datasource `cache` (redis)".to_string(),
        ),
        (
            TWO_SOURCES.replace("model Order in main {\n  id Int @id\n", "model Order in main {\n  id Int @id\n\n  @@ttl(60)\n"),
            "model `Order`: @@ttl is not supported on datasource `main` (postgresql)".to_string(),
        ),
        (
            "model A {\n  id Int @id\n\n  @@ttl(60)\n}\n".to_string(),
            "model `A`: @@ttl needs a redis datasource".to_string(),
        ),
        (
            "model A {\n  id Int @id\n\n  @@ttl(0)\n}\n".to_string(),
            "@@ttl takes whole seconds, 1 or more".to_string(),
        ),
        (
            format!("{TWO_SOURCES}trigger stamp before insert on Session {{\n  new.customerId = 1\n}}\n"),
            "routine `stamp`: a trigger is not supported on datasource `cache` (redis)".to_string(),
        ),
        (
            // A query is answered by the key or an index, never by walking every row.
            format!("{TWO_SOURCES}function gold(): Int {{\n  return count(Session where Session.tier == \"gold\")\n}}\n"),
            "routine `gold`: `Session.tier` has no index on datasource `cache` (redis); add `@@index([tier])` or query by `token`".to_string(),
        ),
        (
            // Redis does not undo a write, so nothing may fail after one.
            format!("{TWO_SOURCES}procedure drop(token: Text) {{\n  delete Session where Session.token == token\n  raise \"gone\"\n}}\n"),
            "routine `drop`: this `raise` can fail after a write was made".to_string(),
        ),
        (
            format!("{TWO_SOURCES}function half(x: Float): Int {{\n  return count(Session where Session.token == \"a\")\n}}\n"),
            "routine `half`: parameter `x` is Float; a routine on datasource `cache` (redis) computes with".to_string(),
        ),
        (
            format!("{TWO_SOURCES}function both(): Int {{\n  return count(Order) + count(Session)\n}}\n"),
            "routine `both`: uses models of datasources `cache` and `main`; a routine runs inside one database".to_string(),
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(&expected), "{expected}: {error}");
    }
    // What the function library keeps for a redis model parses: unique values, indexes, a
    // key of several fields, defaults, and a routine that checks before it writes.
    for text in [
        session("  @@index([customerId])"),
        session("  @@unique([customerId, tier])"),
        session("  @@id([token, customerId])").replace("token Text @id", "token Text"),
        field("  seen Timestamp @default(now())"),
        format!(
            "{TWO_SOURCES}procedure drop(token: Text) {{\n  if (token == \"\") {{\n    raise \"no token\"\n  }}\n  delete Session where Session.token == token\n}}\n"
        ),
    ] {
        parse(&text).unwrap();
    }
}

/// Importing a model written `in source` brings that datasource; a datasource can be named in
/// an import too, and two different ones of one name are refused.
#[test]
fn an_imported_model_brings_the_datasource_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write(
        "sources.udb",
        "datasource main {\n  provider \"postgresql\"\n}\ndatasource cache {\n  provider \"redis\"\n}\n",
    );
    write(
        "cache.udb",
        "import { cache } from \"./sources.udb\"\nmodel Session in cache {\n  token Text @id\n}\n",
    );
    write(
        "main.udb",
        "import { Session } from \"./cache.udb\"\nimport { main } from \"./sources.udb\"\nmodel Customer in main {\n  id Int @id\n}\n",
    );
    let schema = parse_file(&dir.path().join("main.udb")).unwrap();
    let mut names: Vec<&str> = schema.datasources.iter().map(|d| d.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["cache", "main"]);
    assert_eq!(schema.narrow("cache").models[0].name, "Session");

    write(
        "other.udb",
        "datasource cache {\n  provider \"redis\"\n  version \"8\"\n}\nmodel Token in cache {\n  id Text @id\n}\n",
    );
    write(
        "clash.udb",
        "import { Session } from \"./cache.udb\"\nimport { Token } from \"./other.udb\"\n",
    );
    let error = parse_file(&dir.path().join("clash.udb")).unwrap_err();
    assert!(
        error
            .message
            .contains("`cache` comes with this import and differs from one imported already"),
        "{error}"
    );
}

const ACTIONS: &str = "action signIn(customerId: Int, token: Text): Customer {\n  let c = one(Customer where id == customerId)\n  if (c == null) {\n    raise \"no such customer\"\n  }\n  set Session { token: token, customerId: customerId, tier: c.tier }\n  return c\n}\naction orders(customerId: Int): Order[] {\n  return all(Order where Order.customerId == customerId)\n}\naction signOut(token: Text) {\n  delete Session where token == token\n}\n";

/// An action runs in one postgresql datasource and may `set` and `delete` rows of a redis
/// model. It prints and parses back the same, goes to its postgresql datasource's part with
/// the redis models it writes beside it, and never to the redis part.
#[test]
fn an_action_spans_one_postgresql_and_one_redis_datasource() {
    use crate::logic::{Returns, RoutineKind, Stmt, action_host};
    let schema = parse(&format!("{TWO_SOURCES}{ACTIONS}")).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let kinds: Vec<&RoutineKind> = schema.routines.iter().map(|r| &r.kind).collect();
    assert_eq!(
        kinds,
        [
            &RoutineKind::Action {
                returns: Some(Returns::Row("Customer".into())),
                source: None
            },
            &RoutineKind::Action {
                returns: Some(Returns::Rows("Order".into())),
                source: None
            },
            &RoutineKind::Action {
                returns: None,
                source: None
            },
        ]
    );
    assert!(
        matches!(&schema.routines[0].body[2], Stmt::Set { model, values } if model == "Session" && values.len() == 3)
    );
    assert!(
        matches!(&schema.routines[2].body[0], Stmt::Delete { model, .. } if model == "Session")
    );
    for routine in &schema.routines {
        assert_eq!(action_host(&schema, routine), Some("main"));
    }

    let (main, cache) = (schema.narrow("main"), schema.narrow("cache"));
    assert_eq!(main.routines.len(), 3);
    let written: Vec<&str> = main.action_models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(written, ["Session"]);
    assert!(cache.routines.is_empty() && cache.action_models.is_empty());
    // The embedded model carries neither.
    let json = serde_json::to_string(&main).unwrap();
    assert!(
        !json.contains("action_models") && !json.contains("signIn"),
        "{json}"
    );

    // With several postgresql datasources, one that names no postgresql model says where it
    // runs; it goes to that part, with the redis model it writes.
    let named = format!(
        "{TWO_SOURCES}datasource other {{\n  provider \"postgresql\"\n}}\n\nmodel Audit in other {{\n  id Int @id\n}}\n\naction signOut(token: Text) in other {{\n  delete Session where token == token\n}}\n"
    );
    let named = parse(&named).unwrap();
    assert_eq!(parse(&print(&named)).unwrap(), named);
    assert_eq!(action_host(&named, &named.routines[0]), Some("other"));
    assert!(named.narrow("main").routines.is_empty());
    let other = named.narrow("other");
    assert_eq!(
        (other.routines.len(), other.action_models[0].name.as_str()),
        (1, "Session")
    );

    // Without a datasource the schema's one database runs the action.
    let plain = "model A {\n  id Int @id\n}\naction ids(): A[] {\n  return all(A)\n}\n";
    let plain = parse(plain).unwrap();
    assert_eq!(action_host(&plain, &plain.routines[0]), None);
}

/// What an action cannot do exactly is refused where it is written.
#[test]
fn an_action_is_refused_at_the_word_that_cannot_be_honored() {
    let other = format!(
        "{TWO_SOURCES}datasource other {{\n  provider \"postgresql\"\n}}\n\nmodel Audit in other {{\n  id Int @id\n}}\n\nmodel Blob in cache {{\n  k Text @id\n  v Json\n}}\n"
    );
    let redis_only =
        "datasource cache {\n  provider \"redis\"\n}\n\nmodel S in cache {\n  k Text @id\n}\n";
    let two = TWO_SOURCES;
    // (what precedes the action, the action, the message, the line within the action)
    let cases: [(&str, &str, &str, usize); 19] = [
        (
            &other,
            "action a(k: Text) in nowhere {\n  delete Blob where k == k\n}",
            "datasource `nowhere` is not declared",
            1,
        ),
        (
            &other,
            "action a(k: Text) in cache {\n  delete Blob where k == k\n}",
            "datasource `cache` is redis; an action runs in a postgresql one",
            1,
        ),
        (
            &other,
            "action a(): Int in other {\n  return count(Customer)\n}",
            "`Customer` is in datasource `main` and this action already uses `other`; an action runs in one postgresql database",
            2,
        ),
        (
            two,
            "action a(): Int {\n  return count(Session)\n}",
            "`Session` is in redis datasource `cache`; an action can only `set` it or `delete` it by its key",
            2,
        ),
        (
            two,
            "procedure p() {\n  set Session { token: \"x\", customerId: 1, tier: \"gold\" }\n}",
            "`set` exists only in an action",
            2,
        ),
        (
            two,
            "action a() {\n  set Order { id: 1, customerId: 1 }\n}",
            "`set` writes a redis model; use `insert` or `update` for `Order`",
            2,
        ),
        (
            two,
            "action a() {\n  set Session { token: \"x\", tier: \"gold\" }\n}",
            "`Session.customerId` is required: `set` writes every column",
            2,
        ),
        (
            two,
            "action a() {\n  set Session { token: \"x\", customerId: 1, tier: \"silver\" }\n}",
            "`silver` is not a value of `Tier`",
            2,
        ),
        (
            two,
            "action a() {\n  delete Session where customerId == 1\n}",
            "a redis row is deleted by its key: `delete Session where token == value`",
            2,
        ),
        (
            two,
            "action a() {\n  return;\n}\nprocedure p() {\n  a()\n}",
            "`a` is an action; a client calls it",
            5,
        ),
        (
            two,
            "action a() {\n  return;\n}\nfunction f(): Int {\n  return a()\n}",
            "`a` is an action; a client calls it",
            5,
        ),
        (
            two,
            "action a(): Order[] {\n  return all(Customer)\n}",
            "this action returns Order[]",
            2,
        ),
        (
            two,
            "action a(): Customer {\n  let o = one(Order where id == 1)\n  return o\n}",
            "this action returns a Customer row",
            3,
        ),
        (
            two,
            "action a(): Int {\n  if (true) {\n    return 1\n  }\n}",
            "action `a` can end without returning a value",
            1,
        ),
        (
            two,
            "action a() {\n  return;\n}\nprocedure a() {\n  return;\n}",
            "`a` is declared twice",
            4,
        ),
        (
            &other,
            "action a(): Int {\n  return count(Customer) +\n    count(Audit)\n}",
            "`Audit` is in datasource `other` and this action already uses `main`; an action runs in one postgresql database",
            3,
        ),
        (
            &other,
            "action a(): Int {\n  return 1\n}",
            "action `a` uses no postgresql model, so which postgresql datasource runs it is unknown",
            1,
        ),
        (
            &other,
            "action a() {\n  set Blob { k: \"x\" }\n}",
            "`Blob.v` is Json; an action cannot write it to redis yet",
            2,
        ),
        (
            redis_only,
            "action a() {\n  set S { k: \"x\" }\n}",
            "action `a` needs a postgresql datasource to run in",
            1,
        ),
    ];
    for (before, action, message, line) in cases {
        let error = parse(&format!("{before}{action}\n")).expect_err(action);
        assert!(error.message.contains(message), "{action}\n-> {error}");
        assert_eq!(
            error.line,
            before.lines().count() + line,
            "{action}\n-> {error}"
        );
        assert!(error.column > 0, "{action}\n-> {error}");
    }
}

/// The clients the TypeScript action tests run are what the generator writes today: an
/// export per action, `name(db, { param: value })`, the older `action` member that calls
/// it, and a postgresql client that is handed the redis adapter. With
/// `UDB_UPDATE_FIXTURES` set, the test writes them instead.
#[test]
fn the_typescript_action_test_clients_are_current() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../clients/typescript/test/action");
    let schema = parse_file(&dir.join("shop.udb")).unwrap();
    let parts = [schema.narrow("main"), schema.narrow("cache")];
    let files = crate::generate::typescript_files(&parts, "../../runtime").unwrap();
    assert_eq!(files.len(), 3);
    for (name, text) in files {
        if std::env::var_os("UDB_UPDATE_FIXTURES").is_some() {
            std::fs::write(dir.join(&name), &text).unwrap();
        }
        let held = std::fs::read_to_string(dir.join(&name)).unwrap();
        assert!(
            held == text,
            "{name} is stale: regenerate it from test/action/shop.udb"
        );
    }
    let main = std::fs::read_to_string(dir.join("unified_db_main.ts")).unwrap();
    assert!(main.contains(
        "export async function signOut(db: UnifiedDb, args: { token: string }): Promise<void> {"
    ));
    assert!(main.contains(
        "export async function orders(db: UnifiedDb, args: { customerId: rt.IntInput }): Promise<Order[]> {"
    ));
    // The older positional members pass their values on by name.
    assert!(main.contains(
        "    signOut: (token: string): Promise<void> => signOut(this, { token: token }),"
    ));
    assert!(main.contains("  /** @deprecated Each action is an export of this module"));
    // Only an action that writes redis drains the outbox after its commit. The client
    // holds nothing about the redis models: the library in the server does.
    assert!(main.contains("{ rows: \"Order\" })) as Order[]"));
    assert!(main.contains("null, true)) as void"));
    assert!(!main.contains("asession"));
}

/// The store example's routines in the function forms mean what they meant in the keyword
/// forms, statement for statement; the one difference is that a redis write now sits in
/// `afterCommit`.
#[test]
fn function_forms_mean_what_the_keyword_forms_meant() {
    use crate::logic::Stmt;
    let store = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/store");
    let modern = crate::parse_file(&store.join("schema.udb")).unwrap();
    let dir = std::env::temp_dir().join(format!("udb-keyword-forms-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(&store).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "udb") {
            std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
        }
    }
    let keywords = include_str!("testdata/store-logic-keywords.udb");
    std::fs::write(dir.join("logic.udb"), keywords).unwrap();
    let old = crate::parse_file(&dir.join("schema.udb"));
    std::fs::remove_dir_all(&dir).unwrap();
    let old = old.unwrap();
    fn flat(body: &[Stmt]) -> Vec<Stmt> {
        body.iter()
            .flat_map(|stmt| match stmt {
                Stmt::AfterCommit(inner) => inner.clone(),
                other => vec![other.clone()],
            })
            .collect()
    }
    assert_eq!(modern.routines.len(), old.routines.len());
    for (new, old) in modern.routines.iter().zip(&old.routines) {
        assert_eq!((&new.name, &new.kind), (&old.name, &old.kind));
        assert_eq!(new.params, old.params, "{}", new.name);
        assert_eq!(flat(&new.body), old.body, "{}", new.name);
    }
    let wrapped = |name: &str| {
        let routine = modern.routines.iter().find(|r| r.name == name).unwrap();
        routine
            .body
            .iter()
            .any(|s| matches!(s, Stmt::AfterCommit(_)))
    };
    assert!(wrapped("signIn") && wrapped("signOut"));
    assert_eq!(
        parse(&print(&modern)).unwrap(),
        modern,
        "printing keeps afterCommit"
    );
}

mod function_forms {
    use super::*;
    use crate::logic::{Event, Returns, RoutineKind, Stmt};

    fn other() -> String {
        format!(
            "{TWO_SOURCES}datasource other {{\n  provider \"postgresql\"\n}}\n\nmodel Audit in other {{\n  id Int @id\n}}\n"
        )
    }
    /// The error `routine` gets after `before`: its message, and its line and column within
    /// the routine.
    fn refused(before: &str, routine: &str) -> (String, usize, usize) {
        let error = parse(&format!("{before}{routine}\n")).unwrap_err();
        let lines = before.matches('\n').count();
        (error.message, error.line - lines, error.column)
    }

    /// `fn` declares every routine: what it returns and its attribute say which kind.
    #[test]
    fn an_attribute_and_the_return_type_say_what_a_fn_is() {
        let source = format!(
            "{TWO_SOURCES}
fn total(id: Int): Int {{
  return count(Order, {{ customerId: id }})
}}

fn plain(id: Int) {{
  delete(Order, {{ id: id }})
}}

@procedure
fn marked(id: Int) {{
  plain(id)
}}

@trigger(before, [insert, update], on: Order, when: new.customerId > 0)
fn guard(new: Order?) {{
  if (new.id < 0) {{
    raise(\"no\")
  }}
}}

@action(in: main)
fn signOut(token: Text) {{
  afterCommit(() => delete(Session, {{ token: token }}))
}}

@action
fn orders(id: Int): Order[] {{
  let rows = findMany(Order, (o) => o.customerId == id && o.id > 0)
  return rows
}}
"
        );
        let schema = parse(&source).unwrap();
        let kind = |name: &str| {
            &schema
                .routines
                .iter()
                .find(|r| r.name == name)
                .unwrap()
                .kind
        };
        assert_eq!(kind("total"), &RoutineKind::Function { returns: Type::Int });
        assert_eq!(kind("plain"), &RoutineKind::Procedure);
        assert_eq!(kind("marked"), &RoutineKind::Procedure);
        let RoutineKind::Trigger {
            before,
            events,
            model,
            when,
        } = kind("guard")
        else {
            panic!("guard is a trigger");
        };
        assert!(*before && model == "Order" && when.is_some());
        assert_eq!(events, &[Event::Insert, Event::Update]);
        assert_eq!(
            kind("signOut"),
            &RoutineKind::Action {
                returns: None,
                source: Some("main".into())
            }
        );
        assert_eq!(
            kind("orders"),
            &RoutineKind::Action {
                returns: Some(Returns::Rows("Order".into())),
                source: None
            }
        );
        assert_eq!(parse(&print(&schema)).unwrap(), schema);

        // The same routines in the keyword forms give the same tree, `afterCommit` aside.
        let keywords = format!(
            "{TWO_SOURCES}
function total(id: Int): Int {{
  return count(Order where customerId == id)
}}

procedure plain(id: Int) {{
  delete Order where Order.id == id
}}

procedure marked(id: Int) {{
  plain(id)
}}

trigger guard before insert, update on Order when (new.customerId > 0) {{
  if (new.id < 0) {{
    raise \"no\"
  }}
}}

action signOut(token: Text) in main {{
  delete Session where token == token
}}

action orders(id: Int): Order[] {{
  return all(Order where customerId == id && Order.id > 0)
}}
"
        );
        let keywords = parse(&keywords).unwrap();
        for (new, old) in schema.routines.iter().zip(&keywords.routines) {
            assert_eq!((&new.name, &new.kind), (&old.name, &old.kind));
            match new.body.as_slice() {
                [Stmt::AfterCommit(inner)] => assert_eq!(inner, &old.body),
                body => assert_eq!(body, old.body),
            }
        }
    }

    /// A batch names its datasource and holds only that datasource's models; a valid one
    /// is kept as a batch, not as a loop.
    #[test]
    fn a_batch_names_its_datasource_and_stays_in_it() {
        let before = other();
        let sources =
            "this schema has `main` (postgresql) and `cache` (redis) and `other` (postgresql)";
        let cases = [
            (
                "fn p(id: Int) {\n  batch(findMany(Order, { customerId: id }), (o) => {\n  })\n}",
                format!("`batch` needs a datasource: write `batch(NAME, rows, (row) => {{ … }})`; {sources}"),
                (2, 3),
            ),
            (
                "fn p(id: Int) {\n  let rows = findMany(Order, { customerId: id })\n  batch(rows, (o) => {\n  })\n}",
                format!("`batch` needs a datasource: write `batch(NAME, rows, (row) => {{ … }})`; {sources}"),
                (3, 3),
            ),
            (
                "fn p() {\n  batch(mian, findMany(Order), (o) => {\n  })\n}",
                format!("`mian` is not a datasource; {sources}"),
                (2, 9),
            ),
            (
                "fn p() {\n  batch(main, findMany(Order), (o) => {\n    delete(Audit, { id: o.id })\n  })\n}",
                "`Audit` is on datasource `other` (postgresql); this is `batch main` (postgresql). Every model in a `batch` must belong to the datasource it names".into(),
                (3, 12),
            ),
            (
                "fn p() {\n  batch(main, findMany(Audit), (a) => {\n  })\n}",
                "`Audit` is on datasource `other` (postgresql); this is `batch main` (postgresql). Every model in a `batch` must belong to the datasource it names".into(),
                (2, 24),
            ),
            (
                "fn p() {\n  let rows = findMany(Audit)\n  batch(main, rows, (a) => {\n  })\n}",
                "`Audit` is on datasource `other` (postgresql); this is `batch main` (postgresql). Every model in a `batch` must belong to the datasource it names".into(),
                (3, 15),
            ),
            (
                "@action\nfn p() {\n  batch(main, findMany(Order), (o) => {\n    afterCommit(() => delete(Session, { token: \"t\" }))\n  })\n}",
                "`afterCommit` writes redis and this is `batch main` (postgresql). Every model in a `batch` must belong to the datasource it names; move the redis write out of it".into(),
                (4, 5),
            ),
            (
                "fn p() {\n  batch(cache, findMany(Order), (o) => {\n  })\n}",
                "`batch` over redis datasource `cache` is not supported yet: a redis loop is one function call already".into(),
                (2, 9),
            ),
            (
                "fn p() {\n  batch(main, findMany(Order), (o) => {\n    batch(main, findMany(Customer), (c) => {\n    })\n  })\n}",
                "a `batch` inside a `batch` is refused".into(),
                (3, 5),
            ),
        ];
        for (routine, message, place) in cases {
            let (found, line, column) = refused(&before, routine);
            assert_eq!(
                (found.as_str(), (line, column)),
                (message.as_str(), place),
                "{routine}"
            );
        }

        let valid = format!(
            "{before}fn p(id: Int) {{\n  batch(main, findMany(Customer, {{ id: id }}), (c) => {{\n    update(Order, {{ id: c.id }}, {{ customerId: c.id }})\n  }})\n}}\n"
        );
        let schema = parse(&valid).unwrap();
        let [
            Stmt::Batch {
                source,
                row,
                model,
                filter,
                body,
            },
        ] = schema.routines[0].body.as_slice()
        else {
            panic!("{:?}", schema.routines[0].body);
        };
        assert_eq!(
            (source.as_str(), row.as_str(), model.as_str()),
            ("main", "c", "Customer")
        );
        assert!(filter.is_some() && matches!(body.as_slice(), [Stmt::Update { .. }]));
        assert_eq!(parse(&print(&schema)).unwrap(), schema);
    }

    const STOCK: &str = "datasource main {\n  provider \"postgresql\"\n}\n\nmodel Product in main {\n  id Int @id\n  stock Int\n}\n\nmodel Item in main {\n  orderId Int\n  productId Int\n  qty Int\n\n  @@id([orderId, productId])\n}\n\nmodel Loose in main {\n  id Int @id\n  orderId Int\n  productId Int\n  qty Int\n}\n\nmodel Log in main {\n  productId Int @id\n  qty Int\n}\n\nfn total(orderId: Int): Int {\n  return count(Item, { orderId: orderId })\n}\n\n";

    /// A `batch` is accepted only when the schema's keys show that no run reads or rewrites
    /// what another run wrote; anything else is refused at the `batch`, with the reason.
    #[test]
    fn a_batch_is_set_based_only_when_its_runs_are_shown_independent() {
        // The store's loop: the items of one order name distinct products, by the item's key.
        let ship = "fn ship(orderId: Int) {\n  batch(main, findMany(Item, { orderId: orderId }), (item) => {\n    let product = findOne(Product, { id: item.productId })\n    if (product == null) {\n      raise(\"no such product\")\n    }\n    if (product.stock < item.qty) {\n      raise(\"not enough stock\")\n    }\n    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })\n    insert(Log, { productId: item.productId, qty: item.qty })\n  })\n}";
        let schema = parse(&format!("{STOCK}{ship}\n")).unwrap();
        let Stmt::Batch {
            row,
            model,
            filter,
            body,
            ..
        } = &schema.routines[1].body[0]
        else {
            panic!("ship holds a batch");
        };
        let plan = crate::batch::plan(&schema, row, model, filter.as_ref(), body).unwrap();
        assert_eq!(
            (plan.joins.len(), plan.checks.len(), plan.writes.len()),
            (1, 2, 2)
        );
        assert_eq!(parse(&print(&schema)).unwrap(), schema);

        let body = |source: &str, statements: &str| {
            format!(
                "fn p(orderId: Int) {{\n  batch(main, {source}, (item) => {{\n{statements}\n  }})\n}}"
            )
        };
        let items = "findMany(Item, { orderId: orderId })";
        let take =
            "    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })";
        let cases = [
            // Without a key over (orderId, productId), two rows may name one product.
            (
                body("findMany(Loose, { orderId: orderId })", take),
                "two rows of `Loose` may name the same `Product`: (productId) is not unique among the rows looped over. Add `@@unique([orderId, productId])` to `Loose` if it is",
            ),
            // Nor are the items of every order distinct by product.
            (
                body("findMany(Item)", take),
                "two rows of `Item` may name the same `Product`: (productId) is not unique among the rows looped over",
            ),
            (
                body(
                    items,
                    "    update(Product, { id: orderId }, { stock: item.qty })",
                ),
                "two rows of `Item` may name the same `Product`: (no field of the row) is not unique",
            ),
            (
                body(
                    items,
                    "    update(Product, { stock: item.qty }, { stock: 0 })",
                ),
                "`update(Product, …)` may match several `Product` rows: (stock) is not the key or a unique index of `Product`",
            ),
            (
                body(
                    items,
                    "    update(Product, (p) => p.id > item.productId, { stock: 0 })",
                ),
                "`update(Product, …)` must name its `Product` row by equality on a key",
            ),
            (
                body(
                    items,
                    "    update(Product, { id: item.productId }, { id: item.qty })",
                ),
                "`update(Product, …)` changes `id`, which is how it finds its row",
            ),
            (
                body(
                    items,
                    &format!(
                        "{take}\n    update(Product, {{ id: item.productId }}, {{ stock: 0 }})"
                    ),
                ),
                "`Product` is written twice; a `batch` writes a model once",
            ),
            (
                body(
                    items,
                    "    delete(Item, { orderId: item.orderId, productId: item.productId })",
                ),
                "`delete(Item, …)` writes `Item`, the model the `batch` loops over",
            ),
            (
                body(
                    items,
                    &format!("{take}\n    if (item.qty < 0) {{\n      raise(\"no\")\n    }}"),
                ),
                "a check comes after a write; in a `batch`, reads and checks come before the writes",
            ),
            (
                body(
                    items,
                    &format!(
                        "{take}\n    let product = findOne(Product, {{ id: item.productId }})\n    insert(Log, {{ productId: product.id, qty: 1 }})"
                    ),
                ),
                "`let product` comes after a write",
            ),
            (
                body(
                    items,
                    &format!(
                        "    let product = findOne(Product, {{ id: item.productId }})\n{take}\n    insert(Log, {{ productId: item.productId, qty: product.stock }})"
                    ),
                ),
                "`insert(Log, …)` uses `product`, a row of `Product`, after the `batch` wrote `Product`",
            ),
            (
                body(
                    items,
                    "    update(Product, { id: item.productId }, { stock: total(item.orderId) })",
                ),
                "`update(Product, …)` calls `total`, which may read what another row wrote",
            ),
            (
                body(
                    items,
                    "    update(Product, { id: item.productId }, { stock: count(Item, { productId: item.productId }) })",
                ),
                "`update(Product, …)` queries `Item`, which is read again for every row",
            ),
            (
                body(items, "    each(findMany(Log), (l) => {\n    })"),
                "it holds a loop inside it",
            ),
            (
                body(
                    items,
                    "    if (item.qty > 0) {\n      delete(Log, { productId: item.productId })\n    }",
                ),
                "it holds an `if` that does more than `raise`",
            ),
            (
                body(
                    "findMany(Item, (i) => i.orderId == orderId && exists(Product, { id: orderId }))",
                    take,
                ),
                "the rows looped over are chosen by a query of `Product`, which the `batch` writes",
            ),
        ];
        for (routine, reason) in cases {
            let (found, line, column) = refused(STOCK, &routine);
            assert!(
                found.starts_with("this `batch` cannot run as set-based statements: ")
                    && found.contains(reason)
                    && found.ends_with("; use `each` to run it row by row"),
                "{routine}\n-> {found}"
            );
            assert_eq!((line, column), (2, 3), "{routine}");
            // The same body is accepted row by row.
            let each = routine.replacen("batch(main, ", "each(", 1);
            if !routine.contains("each(findMany(Log)") {
                parse(&format!("{STOCK}{each}\n")).unwrap_or_else(|e| panic!("{each}\n-> {e:?}"));
            }
        }

        // A trigger the writes fire must not write what the batch reads: that needs every
        // routine, so it is found once the schema is whole, at the routine.
        let trigger = "@trigger(after, [update], on: Product)\nfn restock(new: Product?) {\n  update(Item, { orderId: 0, productId: new.id }, { qty: 0 })\n}\n";
        let error = parse(&format!("{STOCK}{trigger}{ship}\n")).unwrap_err();
        assert_eq!(
            error.message,
            "the `batch` in `ship` cannot run as set-based statements: a trigger its writes fire writes `Item`, which the `batch` reads or writes; use `each` to run it row by row"
        );
        assert_eq!(
            error.line,
            STOCK.matches('\n').count() + trigger.matches('\n').count() + 1
        );
        // One that writes elsewhere is no obstacle.
        let harmless = trigger.replace(
            "update(Item, { orderId: 0, productId: new.id }, { qty: 0 })",
            "delete(Loose, { id: new.id })",
        );
        parse(&format!("{STOCK}{harmless}{ship}\n")).unwrap();
    }

    /// A redis write is not part of the action's transaction, and a `fn` has to say so.
    #[test]
    fn a_redis_write_outside_after_commit_is_refused() {
        let after = "a redis write is made after the action's database commits, not in its transaction: write `afterCommit(() => ";
        let cases = [
            (
                "@action\nfn a(t: Text) {\n  set(Session, { token: t, customerId: 1, tier: \"gold\" })\n}",
                format!("{after}set(…))`"),
                (3, 3),
            ),
            (
                "@action\nfn a(t: Text) {\n  delete(Session, { token: t })\n}",
                format!("{after}delete(…))`"),
                (3, 3),
            ),
            // The keyword forms inside a `fn` are held to the same rule.
            (
                "@action\nfn a(t: Text) {\n  set Session { token: t, customerId: 1, tier: \"gold\" }\n}",
                format!("{after}set(…))`"),
                (3, 3),
            ),
            (
                "@action\nfn a(t: Text) {\n  delete Session where token == t\n}",
                format!("{after}delete(…))`"),
                (3, 3),
            ),
            (
                "@action\nfn a(id: Int) {\n  afterCommit(() => delete(Order, { id: id }))\n}",
                "`afterCommit` holds only `set` and `delete` of redis models: nothing else can be made after the commit".into(),
                (3, 3),
            ),
            (
                "@action\nfn a(t: Text) {\n  afterCommit(() => {\n    afterCommit(() => delete(Session, { token: t }))\n  })\n}",
                "`afterCommit` inside `afterCommit`: one is enough".into(),
                (4, 5),
            ),
            (
                "fn p(t: Text) {\n  afterCommit(() => delete(Session, { token: t }))\n}",
                "`afterCommit` exists only in an action".into(),
                (2, 3),
            ),
            (
                "@action\nfn a(t: Text) {\n  afterCommit(() => delete(Session, { customerId: 1 }))\n}",
                "a redis row is deleted by its key: `delete(Session, { token: value })`".into(),
                (3, 37),
            ),
        ];
        for (routine, message, place) in cases {
            let (found, line, column) = refused(TWO_SOURCES, routine);
            assert_eq!(
                (found.as_str(), (line, column)),
                (message.as_str(), place),
                "{routine}"
            );
        }
        // Declared with the `action` keyword, the bare write still parses, as it did.
        let old =
            format!("{TWO_SOURCES}action a(t: Text) {{\n  delete Session where token == t\n}}\n");
        assert!(matches!(
            parse(&old).unwrap().routines[0].body[0],
            Stmt::Delete { .. }
        ));
        // Several writes share one `afterCommit`.
        let both = format!(
            "{TWO_SOURCES}@action\nfn a(t: Text) {{\n  afterCommit(() => {{\n    delete(Session, {{ token: t }})\n    set(Session, {{ token: t, customerId: 1, tier: \"gold\" }})\n  }})\n}}\n"
        );
        let schema = parse(&both).unwrap();
        assert!(
            matches!(&schema.routines[0].body[..], [Stmt::AfterCommit(inner)] if inner.len() == 2)
        );
        assert_eq!(parse(&print(&schema)).unwrap(), schema);
    }

    #[test]
    fn mistakes_in_the_function_forms_are_errors_at_their_place() {
        let cases = [
            (
                "@procedure\nfn f(): Int {\n  return 1\n}",
                "a procedure returns no value; without `@procedure`, a `fn` that returns one is a function",
                (2, 7),
            ),
            (
                "@index\nfn f() {\n}",
                "`@index` is not a routine attribute; there are `@procedure`, `@trigger(…)` and `@action`",
                (1, 2),
            ),
            (
                "@action\nprocedure f() {\n}",
                "an attribute is followed by `fn`",
                (2, 1),
            ),
            (
                "@action @procedure\nfn f() {\n}",
                "a routine takes one attribute",
                (1, 9),
            ),
            ("fn each() {\n}", "`each` cannot name a routine", (1, 4)),
            (
                "@trigger(after, [update], on: Order)\nfn t(row: Order?) {\n}",
                "a trigger on `Order` takes `new: Order?` and `old: Order?`, or either",
                (2, 6),
            ),
            (
                "@trigger(after, [update], on: Order)\nfn t(new: Customer?) {\n}",
                "a trigger on `Order` takes `new: Order?` and `old: Order?`, or either",
                (2, 11),
            ),
            (
                "@trigger(after, [update], on: Order)\nfn t(new: Order?) {\n  delete(Order, { id: old.id })\n}",
                "this trigger does not take `old`; declare it: `old: Order?`",
                (3, 23),
            ),
            (
                "@trigger(after, [update], on: Order, when: old.id > 0)\nfn t(new: Order?) {\n}",
                "this trigger does not take `old`; declare it: `old: Order?`",
                (1, 44),
            ),
            (
                "@trigger(sometimes, [update], on: Order)\nfn t() {\n}",
                "expected `before` or `after`",
                (1, 10),
            ),
            (
                "fn p(id: Int) {\n  delete(Order, {})\n}",
                "`{}` names no field and would mean every row; leave the argument out for that",
                (2, 17),
            ),
            (
                "fn p(id: Int) {\n  delete(Order, (o) => id > 0)\n}",
                "the condition uses no field of the `Order` row",
                (2, 17),
            ),
            (
                "fn p(id: Int) {\n  update(Order, { id: id }, { nope: 1 })\n}",
                "`Order` has no field `nope`",
                (2, 31),
            ),
            (
                "fn p(id: Int) {\n  update(Order, { id: \"x\" }, { customerId: 1 })\n}",
                "`id` is Int, but the value is Text",
                (2, 23),
            ),
            // Rows are read where they are used, so nothing may change them on the way.
            (
                "fn p(id: Int) {\n  let rows = findMany(Order, { customerId: id })\n  delete(Order, { id: id })\n  each(rows, (o) => {\n  })\n}",
                "the rows of `rows` are read here, not where it is declared, and a write or a loop lies between the two; write `findMany(…)` here",
                (4, 8),
            ),
            (
                "fn p(id: Int) {\n  let rows = findMany(Order, { customerId: id })\n  let n = rows\n}",
                "`rows` holds rows: pass it to `each` or `batch`, or return it from an action",
                (3, 11),
            ),
            (
                "fn p(id: Int) {\n  let rows = findMany(Order, { customerId: id })\n}",
                "`rows` is never used",
                (2, 7),
            ),
            (
                "fn f(id: Int): Int {\n  return sum(Order, { customerId: id }, (o) => id)\n}",
                "the value uses no field of the `Order` row",
                (2, 41),
            ),
        ];
        for (routine, message, place) in cases {
            let (found, line, column) = refused(TWO_SOURCES, routine);
            assert_eq!(
                (found.as_str(), (line, column)),
                (message, place),
                "{routine}"
            );
        }
    }
}

/// Every generated client the TypeScript tests run is what the generator writes today,
/// the embedded model's version included. With `UDB_UPDATE_FIXTURES` set, the test writes
/// them instead.
#[test]
fn the_typescript_test_clients_are_current() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tests = root.join("clients/typescript/test");
    // (the schema, where its clients are, the runtime as they import it)
    let sets = [
        ("crates/udb-schema/src/fixtures/shop.udb", "", "../runtime"),
        (
            "clients/typescript/test/kv/cache.udb",
            "kv",
            "../../runtime",
        ),
        (
            "clients/typescript/test/vector/docs.udb",
            "vector",
            "../../runtime",
        ),
    ];
    for (source, dir, runtime) in sets {
        let schema = parse_file(&root.join(source)).unwrap();
        let parts: Vec<Schema> = match schema.datasources.len() {
            0 | 1 => vec![schema.clone()],
            _ => (schema.datasources.iter())
                .map(|d| schema.narrow(&d.name))
                .collect(),
        };
        let files = match parts.as_slice() {
            [one] => vec![(
                "unified_db.ts".to_string(),
                crate::generate::typescript_at(one, runtime).unwrap(),
            )],
            parts => crate::generate::typescript_files(parts, runtime).unwrap(),
        };
        for (name, text) in files {
            let path = tests.join(dir).join(&name);
            if std::env::var_os("UDB_UPDATE_FIXTURES").is_some() {
                std::fs::write(&path, &text).unwrap();
            }
            let held = std::fs::read_to_string(&path).unwrap();
            assert!(
                held == text,
                "{dir}/{name} is stale: run this test with UDB_UPDATE_FIXTURES=1"
            );
            // The file that opens several clients together embeds no model.
            let opens = name == "unified_db.ts" && !text.contains("export const SCHEMA");
            assert!(opens || text.contains("export const SCHEMA = \"{\\\"version\\\":1,"));
        }
    }
}

/// No engine is a default. A provider the parser does not know is an error that lists the
/// ones it does, and one that is missing is an error too.
#[test]
fn an_unknown_or_missing_provider_is_refused_never_assumed() {
    let unknown = parse("datasource db {\n  provider \"mysql\"\n}\n").unwrap_err();
    assert_eq!(
        (unknown.message.as_str(), unknown.line, unknown.column),
        ("provider `mysql`: use \"postgresql\" or \"redis\"", 2, 3)
    );
    let missing = parse("datasource db {\n  version \"17\"\n}\n").unwrap_err();
    assert_eq!(
        missing.message,
        "a datasource needs `provider \"postgresql\"`"
    );
    for provider in Provider::ALL {
        assert_eq!(Provider::named(provider.as_str()), Some(provider));
        let source = format!("datasource db {{\n  provider \"{provider}\"\n}}\n");
        assert_eq!(parse(&source).unwrap().datasources[0].provider, provider);
    }
    assert_eq!(Provider::named("Postgresql"), None);
}

/// The embedded model says which version it is, and a model of another version is not read.
#[test]
fn the_embedded_model_carries_its_version() {
    let schema = parse("model A {\n  id Int @id\n}\n").unwrap();
    let json = serde_json::to_string(&schema).unwrap();
    assert!(
        json.starts_with(&format!("{{\"version\":{MODEL_VERSION},")),
        "{json}"
    );
    assert_eq!(serde_json::from_str::<Schema>(&json).unwrap(), schema);
    // One written before versions is the current one; any other number is refused.
    let unversioned = json.replacen(&format!("\"version\":{MODEL_VERSION},"), "", 1);
    assert_eq!(
        serde_json::from_str::<Schema>(&unversioned).unwrap(),
        schema
    );
    let newer = json.replacen(&format!("\"version\":{MODEL_VERSION}"), "\"version\":99", 1);
    let error = serde_json::from_str::<Schema>(&newer)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("schema model version 99; this udb reads version 1"),
        "{error}"
    );
}

mod cluster {
    use super::*;

    const MODELS: &str = "\nmodel Order in main {\n  id Int @id\n}\n\nmodel Line in main {\n  id Int @id\n  orderId Int\n}\n\nmodel Scratch in main {\n  id Int @id\n\n  @@storage(MemoryOnly)\n}\n";

    fn source(block: &str) -> String {
        format!(
            "datasource main {{\n  provider \"postgresql\"\n  version \"17\"\n  url env(\"DATABASE_URL\")\n\n  cluster {{\n{block}\n  }}\n}}\n{MODELS}"
        )
    }

    /// The block is read into the model, printed back as it is read, and embedded without
    /// the names of the variables that hold addresses.
    #[test]
    fn a_cluster_block_is_declared_printed_and_embedded_without_addresses() {
        let block = "    system {\n      wal_level \"logical\"\n      max_wal_senders \"10\"\n    }\n    database {\n      synchronous_commit \"remote_apply\"\n    }\n    synchronous \"any 1 (eu, us)\"\n    standby eu {\n      slot \"eu\"\n      lag \"5s\"\n      url env(\"DATABASE_EU_URL\")\n    }\n    standby us {\n      slot \"us\"\n      lag \"250ms\"\n    }\n    standby dr {\n      lag \"5min\"\n    }\n    reader env(\"DATABASE_READER_URL\")\n    publication orders_feed {\n      tables Order, Line\n    }\n    manage \"verify\"";
        let text = source(block);
        let schema = parse(&text).unwrap();
        let cluster = schema.datasources[0].cluster.as_ref().unwrap();
        assert_eq!(
            cluster.system[0],
            ("wal_level".to_string(), "logical".to_string())
        );
        assert_eq!(cluster.database.len(), 1);
        let sync = cluster.synchronous.as_ref().unwrap();
        assert_eq!(
            (sync.quorum, sync.count, sync.text().as_str()),
            (true, 1, "any 1 (eu, us)")
        );
        let standbys: Vec<_> = (cluster.standbys.iter())
            .map(|s| (s.name.as_str(), s.slot.as_deref(), s.lag_ms, s.routed))
            .collect();
        assert_eq!(
            standbys,
            [
                ("eu", Some("eu"), Some(5_000), true),
                ("us", Some("us"), Some(250), false),
                ("dr", None, Some(300_000), false)
            ]
        );
        assert!(cluster.reader && cluster.verify_only);
        assert_eq!(cluster.publications[0].tables, ["Order", "Line"]);
        // Printing is canonical, and the printed text is the source's own block.
        let printed = print(&schema);
        assert_eq!(parse(&printed).unwrap(), schema);
        assert!(
            printed.contains(&format!("\n  cluster {{\n{block}\n  }}\n}}")),
            "{printed}"
        );
        // A client gets what should exist, never where it is.
        let json = serde_json::to_string(&schema).unwrap();
        assert!(
            json.contains(
                "\"standbys\":[{\"name\":\"eu\",\"slot\":\"eu\",\"lag_ms\":5000,\"routed\":true}"
            ),
            "{json}"
        );
        assert!(
            !json.contains("DATABASE_")
                && !json.contains("url_env")
                && !json.contains("reader_env"),
            "{json}"
        );
        // Without the block nothing is added to the model.
        let plain = parse(&format!(
            "datasource main {{\n  provider \"postgresql\"\n}}\n{MODELS}"
        ))
        .unwrap();
        assert!(!serde_json::to_string(&plain).unwrap().contains("cluster"));
        // Formatting keeps the block.
        assert_eq!(parse(&crate::format(&text).unwrap()).unwrap(), schema);
    }

    /// What is wrong whatever the server is refused where it is written.
    #[test]
    fn a_cluster_mistake_is_an_error_at_its_place() {
        // (the block, the message, the line within the block)
        let cases = [
            ("", "an empty `cluster` declares nothing; leave it out", 0),
            ("    system {\n    }", "`system` sets nothing", 1),
            (
                "    system {\n      wal_level \"a\"\n      wal_level \"b\"\n    }",
                "`wal_level` is set twice",
                3,
            ),
            (
                "    system {\n      synchronous_standby_names \"eu\"\n    }",
                "`synchronous_standby_names` comes from the `synchronous` line; set that",
                2,
            ),
            (
                "    system {\n      primary_conninfo \"x\"\n    }",
                "`primary_conninfo` holds a connection string, which a schema file never does",
                2,
            ),
            (
                "    database {\n      archive_command \"scp %p postgres://u:p@h/x\"\n    }",
                "`archive_command` holds a connection string, which a schema file never does",
                2,
            ),
            (
                "    system {\n      archive_command \"cp %p /mnt/wal/%f\"\n    }",
                "`archive_command` is a command the server would run; set it on the server, not in a schema file",
                2,
            ),
            (
                "    system {\n      shared_preload_libraries \"evil\"\n    }",
                "`shared_preload_libraries` decides what code the server loads or who may connect; set it on the server, not in a schema file",
                2,
            ),
            (
                "    system {\n      Wal \"a\"\n    }",
                "`Wal` is not a parameter name",
                2,
            ),
            (
                "    synchronous \"any 1 (eu)\"",
                "`synchronous` names `eu`, which is not a standby declared here",
                1,
            ),
            (
                "    standby eu {\n    }\n    synchronous \"any 2 (eu)\"",
                "`synchronous` asks for 2 of 1 standbys",
                3,
            ),
            (
                "    synchronous \"most (eu)\"",
                "write `synchronous \"any 1 (eu, us)\"` or `\"first 1 (eu, us)\"`",
                1,
            ),
            (
                "    standby eu {\n    }\n    standby eu {\n    }",
                "standby `eu` is declared twice",
                3,
            ),
            (
                "    standby EU {\n    }",
                "`EU`: a standby is named by its application_name, in lowercase letters, digits and `_`",
                1,
            ),
            (
                "    standby eu {\n      lag \"soon\"\n    }",
                "lag `soon`: write a duration such as \"5s\", \"250ms\" or \"5min\"",
                2,
            ),
            (
                "    standby eu {\n      slot \"my slot\"\n    }",
                "slot `my slot`: use lowercase letters, digits and `_`",
                2,
            ),
            (
                "    standby eu {\n      url \"postgres://h\"\n    }",
                "write `url env(\"NAME\")`: the URL is read from that environment variable",
                2,
            ),
            (
                "    standby eu {\n      host \"h\"\n    }",
                "a standby takes slot, lag and url, not `host`",
                2,
            ),
            (
                "    standby eu {\n      slot \"a\"\n    }\n    standby us {\n      slot \"a\"\n    }",
                "slot `a` is given to two standbys",
                0,
            ),
            (
                "    reader \"postgres://h\"",
                "write `reader env(\"NAME\")`: the URL is read from that environment variable",
                1,
            ),
            (
                "    manage \"never\"",
                "manage `never`: use \"auto\" or \"verify\"",
                1,
            ),
            (
                "    manage \"auto\"\n    manage \"verify\"",
                "`manage` is set twice",
                2,
            ),
            (
                "    replicas \"3\"",
                "a cluster takes system, database, synchronous, standby, reader, publication, subscription and manage, not `replicas`",
                1,
            ),
            (
                "    subscription feed {\n    }",
                "subscription `feed` needs `from datasource.publication` and `connect env(\"NAME\")`",
                1,
            ),
            (
                "    publication feed {\n      tables Order, Order\n    }",
                "`Order` is listed twice",
                2,
            ),
            (
                "    publication feed {\n      tables Order\n    }\n    publication feed {\n      tables Line\n    }",
                "publication `feed` is declared twice",
                4,
            ),
        ];
        for (block, message, line) in cases {
            let error = parse(&source(block)).unwrap_err();
            assert_eq!(error.message, message, "{block}");
            assert_eq!(error.line, 6 + line, "{block}");
        }
        // With every model known: a publication names publishable models of its datasource.
        let whole = [
            (
                "tables Missing",
                "publication `feed`: `Missing` is not a model of datasource `main`",
            ),
            (
                "tables Scratch",
                "publication `feed`: `Scratch` is MemoryOnly, and an unlogged table is not published",
            ),
        ];
        for (tables, message) in whole {
            let error = parse(&source(&format!(
                "    publication feed {{\n      {tables}\n    }}"
            )))
            .unwrap_err();
            assert_eq!(
                (error.message.as_str(), error.line),
                (message, 1),
                "{tables}"
            );
        }
        let redis = parse("datasource cache {\n  provider \"redis\"\n  cluster {\n    reader env(\"R\")\n  }\n}\n").unwrap_err();
        assert_eq!(
            (redis.message.as_str(), redis.line),
            (
                "a redis datasource takes no `cluster`: it declares PostgreSQL's replication",
                3
            )
        );
        assert_eq!(
            crate::cluster::duration_text(crate::cluster::duration_ms("90s").unwrap()),
            "90s"
        );
        assert_eq!(
            crate::cluster::duration_text(crate::cluster::duration_ms("120s").unwrap()),
            "2min"
        );
    }
}

/// An action hands a redis row over by its one key column, so a model with a key of several
/// fields is refused where the action writes it.
#[test]
fn an_action_does_not_write_a_redis_model_with_a_key_of_several_fields() {
    let text = "datasource main {\n  provider \"postgresql\"\n  url env(\"A\")\n}\ndatasource cache {\n  provider \"redis\"\n  url env(\"B\")\n}\nmodel C in main {\n  id Int @id\n}\nmodel Pair in cache {\n  a Int\n  b Int\n\n  @@id([a, b])\n}\naction pair(id: Int) {\n  let c = one(C where C.id == id)\n  set Pair { a: c.id, b: 1 }\n}\n";
    let error = parse(text).unwrap_err();
    assert!(
        error
            .message
            .contains("`Pair` has a key of several fields; an action cannot write it to redis yet"),
        "{error}"
    );
    assert_eq!(error.line, 20, "{error}");
}

/// A function goes to a standby only when it provably writes nothing: no write of its own,
/// no procedure, only functions that themselves only read, and no `MemoryOnly` model, whose
/// table a standby does not have.
#[test]
fn a_function_is_read_only_only_when_nothing_it_reaches_writes() {
    let schema = parse(
        "model Note {\n  id Int @id\n  n Int\n}\nmodel Hit {\n  id Int @id\n\n  @@storage(MemoryOnly)\n}\n\
         function total(): Int {\n  return count(Note)\n}\n\
         function twice(): Int {\n  return total() + total()\n}\n\
         function bump(id: Int): Int {\n  update Note set { n: n + 1 } where Note.id == id\n  return 1\n}\n\
         function viaBump(): Int {\n  return bump(1)\n}\n\
         procedure clear() {\n  delete Note where Note.id > 0\n}\n\
         function viaClear(): Int {\n  clear()\n  return 0\n}\n\
         function hits(): Int {\n  return count(Hit)\n}\n",
    )
    .unwrap();
    let reads = |name: &str| {
        let routine = schema.routines.iter().find(|r| r.name == name).unwrap();
        crate::cluster::reads_only(&schema, routine)
    };
    assert!(reads("total") && reads("twice"));
    for writes in ["bump", "viaBump", "clear", "viaClear", "hits"] {
        assert!(!reads(writes), "{writes}");
    }
}

const SUBSCRIBED: &str = "datasource main {\n  provider \"postgresql\"\n  url env(\"A\")\n\n  cluster {\n    publication feed {\n      tables Customer, Order\n    }\n  }\n}\n\ndatasource reports {\n  provider \"postgresql\"\n  url env(\"B\")\n\n  cluster {\n    subscription feed {\n      from main.feed\n      connect env(\"A_FROM_B\")\n    }\n  }\n}\n\nmodel Customer in main {\n  id Int @id\n  name Text @default(\"x\")\n  orders Order[]\n}\n\nmodel Order in main {\n  id Int @id\n  customerId Int\n  customer Customer @relation(fields: [customerId], references: [id])\n\n  @@index([customerId])\n}\n\nmodel Audit in main {\n  id Int @id\n}\n\nmodel Report in reports {\n  id Int @id\n}\n\nfunction orders(): Int {\n  return count(Order)\n}\n";

/// A subscription makes the published models mirrors in the subscribing datasource: its
/// part holds them as plain tables, with their columns, key and indexes and without their
/// relations and defaults, and holds none of the publisher's routines. Printing keeps the
/// block; no variable name is embedded.
#[test]
fn a_subscription_mirrors_the_published_models_into_its_datasource() {
    let schema = parse(SUBSCRIBED).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let reports = schema.narrow("reports");
    let names: Vec<&str> = reports.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Report", "Customer", "Order"]);
    assert_eq!(reports.mirrors, ["Customer", "Order"]);
    reports.validate().unwrap();
    let order = reports.model("Order").unwrap();
    assert_eq!(order.relations().count(), 0);
    assert_eq!((order.primary_key.len(), order.indexes.len()), (1, 1));
    let customer = reports.model("Customer").unwrap();
    assert!(customer.scalars().all(|(_, s)| s.default.is_none()));
    assert!(
        reports.routines.is_empty(),
        "a routine runs where its models are written"
    );
    // The publisher's part is what it was: it mirrors nothing.
    let main = schema.narrow("main");
    assert!(main.mirrors.is_empty() && main.model("Order").unwrap().relations().count() == 1);
    let embedded = serde_json::to_string(&reports).unwrap();
    assert!(embedded.contains("\"mirrors\":[\"Customer\",\"Order\"]"));
    assert!(!embedded.contains("A_FROM_B") && !embedded.contains("connect_env"));

    let cases = [
        (
            SUBSCRIBED.replace("from main.feed", "from main.other"),
            "subscription `feed`: datasource `main` declares no publication `other`",
        ),
        (
            SUBSCRIBED.replace("from main.feed", "from feed"),
            "`from` takes `datasource.publication`",
        ),
        (
            SUBSCRIBED.replace("      connect env(\"A_FROM_B\")\n", ""),
            "subscription `feed` needs `from datasource.publication` and `connect env(\"NAME\")`",
        ),
        (
            SUBSCRIBED.replace("connect env(\"A_FROM_B\")", "connect \"postgres://h/db\""),
            "env(",
        ),
        (
            // Two tables of one name in one database.
            SUBSCRIBED.replace("model Report in reports", "model Order2 in reports {\n  id Int @id\n\n  @@map(\"Order\")\n}\n\nmodel Report in reports"),
            "subscription `feed`: `Order` would be mirrored into table `Order`, which a model of datasource `reports` already has",
        ),
        (
            SUBSCRIBED.replace("  cluster {\n    subscription feed {\n      from main.feed", "  cluster {\n    subscription feed {\n      from reports.feed"),
            "subscription `feed` is from its own datasource `reports`",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
}

/// Every engine has a dialect of its own, and what the parser and the checks ask goes
/// through it: its capabilities, the versions it takes, and what it refuses of a model.
#[test]
fn every_provider_answers_through_its_dialect() {
    for provider in Provider::ALL {
        let dialect = crate::dialect::of(provider);
        assert_eq!(dialect.provider(), provider);
        let source = format!("datasource d {{\n  provider \"{provider}\"\n}}\n");
        let parsed = parse(&source).unwrap();
        assert_eq!(crate::caps::of(&parsed.datasources[0]), dialect.caps());
        // The oldest version it names is accepted, the one before it refused in its name.
        let (floor, example, server) = dialect.versions();
        let listing = |major: u32| source.replace("}\n", &format!("  version \"{major}\"\n}}\n"));
        assert_eq!(
            parse(&listing(floor)).unwrap().datasources[0].versions,
            [floor]
        );
        let error = parse(&listing(floor - 1)).unwrap_err();
        let expected =
            format!("list {server} major versions, {floor} or later, such as \"{example}\"");
        assert!(error.message.contains(&expected), "{error}");
    }
    // What only one engine has is a capability the other lacks, never a guess.
    let (pg, redis) = (
        crate::dialect::of(Provider::Postgresql).caps(),
        crate::dialect::of(Provider::Redis).caps(),
    );
    assert_eq!(
        [pg.cluster, pg.actions, pg.outbox, pg.chunk, pg.paging],
        [true, true, false, false, false]
    );
    assert_eq!(
        [
            redis.cluster,
            redis.actions,
            redis.outbox,
            redis.chunk,
            redis.paging
        ],
        [false, false, true, true, true]
    );
    // A model's own check is the engine's: the same model, two answers.
    let model = "model Doc {\n  id Int @id\n  body Json\n\n  @@jsonIndex(body, \"$.a\", type: Int, name: \"by_a\")\n}\n";
    let on = |provider: &str| {
        parse(&format!(
            "datasource d {{\n  provider \"{provider}\"\n}}\n{model}"
        ))
    };
    on("postgresql").unwrap();
    let refused = on("redis").unwrap_err();
    assert!(
        refused
            .message
            .contains("@@jsonIndex is not supported on datasource `d` (redis)"),
        "{refused}"
    );
}

const SHAPED: &str = r#"
model Task {
  id        Int       @id
  state     Text
  dueDate   Date?
  email     Text
  labels    Text[]
  fields    Json
  @@index([state], name: "one_active", unique: true, where: "state = 'active'")
  @@index([dueDate], where: "due_date IS NOT NULL")
  @@index([labels], type: Gin)
  @@index([fields], type: Gin, ops: [fields: "jsonb_path_ops"])
  @@index(expressions: ["lower(email)"], name: "task_email_ci")
}
"#;

#[test]
fn shaped_indexes_parse_print_and_are_never_keys() {
    let s =
        parse(&SHAPED.replace("dueDate   Date?", "dueDate   Date? @map(\"due_date\")")).unwrap();
    let task = s.model("Task").unwrap();
    let by = |n: &str| task.indexes.iter().find(|i| i.name == n).unwrap();
    assert_eq!(
        by("one_active").predicate.as_deref(),
        Some("state = 'active'")
    );
    assert_eq!(by("Task_labels_idx").method, IndexMethod::Gin);
    assert_eq!(
        by("Task_fields_idx").ops,
        [("fields".to_string(), "jsonb_path_ops".to_string())]
    );
    assert_eq!(by("task_email_ci").expressions, ["lower(email)"]);
    // A partial unique index holds one row per value only among some rows: never a key.
    assert!(!task.is_unique(&["state".to_string()]));
    assert!(!crate::redis::uniques(task).contains(&vec!["state".to_string()]));
    // Printing keeps every argument, so the file means the same after a format.
    let printed = print(&s);
    assert_eq!(parse(&printed).unwrap(), s, "{printed}");
}

#[test]
fn shaped_indexes_postgres_would_refuse_are_refused_here() {
    let base = "model T {\n  id Int @id\n  name Text\n  tags Text[]\n  ATTR\n}\n";
    for (attr, message) in [
        ("@@index([name], type: Gin)", "needs `ops: [name:"),
        (
            "@@index([tags], type: Gin, unique: true)",
            "only a Btree index can be unique",
        ),
        (
            "@@index([name], ops: [tags: \"array_ops\"])",
            "`tags` is not one",
        ),
        (
            "@@index([name], ops: [name: \"Bad Class\"])",
            "lowercase letters",
        ),
        (
            "@@index([name], where: \"nope > 1\")",
            "unknown column `nope`",
        ),
        (
            "@@index([name], where: \"(SELECT 1) = 1\")",
            "names only this model's columns",
        ),
        ("@@index(expressions: [\"lower(name)\"])", "needs `name`"),
        (
            "@@index([name], expressions: [\"lower(name)\"], name: \"x\")",
            "fields or expressions, not both",
        ),
        (
            "@@index([name], type: Hashy)",
            "Btree, Hash, Gin, Gist or Brin",
        ),
    ] {
        let err = parse(&base.replace("ATTR", attr)).unwrap_err().to_string();
        assert!(err.contains(message), "{attr}: {err}");
    }
}

#[test]
fn storage_types_narrow_a_column_and_print_back() {
    let source = "model T {\n  id Int @id @db(Int32)\n  rank Int? @db(Int16)\n  ratio Float @db(Float32)\n  at Timestamp(3) @db(NoTimeZone)\n  counts Int[] @db(Int32)\n}\n";
    let s = parse(source).unwrap();
    let t = s.model("T").unwrap();
    assert_eq!(t.scalar("id").unwrap().db, Some(DbType::Int32));
    assert_eq!(t.scalar("at").unwrap().db, Some(DbType::NoTimeZone));
    assert_eq!(parse(&print(&s)).unwrap(), s);
    for (field, message) in [
        ("name Text @db(Int32)", "stores Int (Int32, Int16)"),
        ("at Timestamp @db(Int32)", "stores Int (Int32, Int16)"),
        ("n Int @db(Int64)", "Int32, Int16, Float32 or NoTimeZone"),
    ] {
        let file = format!("model T {{\n  id Int @id\n  {field}\n}}\n");
        let err = parse(&file).unwrap_err().to_string();
        assert!(err.contains(message), "{field}: {err}");
    }
    let redis = TWO_SOURCES.replace(
        "  tier Tier\n\n  @@ttl",
        "  tier Tier\n  n Int @db(Int32)\n\n  @@ttl",
    );
    let err = parse(&redis).unwrap_err().to_string();
    assert!(
        err.contains("@db is not supported on datasource `cache`"),
        "{err}"
    );
}

#[test]
fn database_defaults_parse_print_and_are_checked() {
    let source = "model T {\n  id Int @id @default(autoincrement())\n  rank Int @default(sequence: \"t_rank\", start: 1024, step: 1024)\n  code Text @default(sql: \"'run_' || replace(gen_random_uuid()::text, '-', '')\")\n}\n";
    let s = parse(source).unwrap();
    let t = s.model("T").unwrap();
    assert_eq!(
        t.scalar("rank").unwrap().default,
        Some(DefaultValue::Sequence {
            name: Some("t_rank".into()),
            start: 1024,
            step: 1024
        })
    );
    assert!(
        t.scalars()
            .all(|(_, s)| s.default.as_ref().unwrap().is_database())
    );
    assert_eq!(parse(&print(&s)).unwrap(), s);
    for (field, message) in [
        ("n Text @default(autoincrement())", "does not fit"),
        ("n Int @default(sequence: \"s\", step: 0)", "does not fit"),
        (
            "n Text @default(sql: \"upper(name)\")",
            "unknown column `name`",
        ),
        (
            "n Text @default(sql: \"1; DROP TABLE t\")",
            "more than one expression",
        ),
    ] {
        let file = format!("model T {{\n  id Int @id\n  {field}\n}}\n");
        let err = parse(&file).unwrap_err().to_string();
        assert!(err.contains(message), "{field}: {err}");
    }
}

#[test]
fn updated_at_marks_a_timestamp_and_prints_back() {
    let s = parse("model T {\n  id Int @id\n  at Timestamp(3) @updatedAt @db(NoTimeZone)\n}\n")
        .unwrap();
    assert!(s.model("T").unwrap().scalar("at").unwrap().updated_at);
    assert_eq!(parse(&print(&s)).unwrap(), s);
    let err = parse("model T {\n  id Int @id\n  at Text @updatedAt\n}\n").unwrap_err();
    assert!(
        err.to_string()
            .contains("@updatedAt needs a Timestamp field"),
        "{err}"
    );
}

#[test]
fn a_stored_search_names_a_new_column_and_prints_back() {
    let source = "model Task {\n  id Int @id\n  title Text\n  body Text?\n  @@search(name: \"task_text\", fields: [title: 2.0, body], stored: \"search_document\")\n}\n";
    let s = parse(source).unwrap();
    assert_eq!(
        s.model("Task").unwrap().search[0].stored.as_deref(),
        Some("search_document")
    );
    assert_eq!(parse(&print(&s)).unwrap(), s);
    let clash = source.replace("stored: \"search_document\"", "stored: \"title\"");
    let err = parse(&clash).unwrap_err().to_string();
    assert!(err.contains("`stored` names a new column"), "{err}");
}

#[test]
fn sql_blocks_keep_their_text_and_name_what_they_make() {
    let source = "model Task {\n  id Int @id\n  key Text\n  @@map(\"tasks\")\n}\n\nsql $$\nCREATE OR REPLACE FUNCTION next_key(prefix text) RETURNS text LANGUAGE plpgsql AS $body$\nBEGIN\n  RETURN prefix || '-' || (SELECT count(*) + 1 FROM tasks);\nEND $body$\n$$\n\nsql $t$ CREATE TRIGGER tasks_key BEFORE INSERT ON tasks FOR EACH ROW EXECUTE FUNCTION set_key() $t$\n";
    let s = parse(source).unwrap();
    assert_eq!(s.sql.len(), 2);
    assert_eq!(
        (s.sql[0].kind, s.sql[0].name.as_str()),
        (RawKind::Function, "next_key")
    );
    assert!(s.sql[0].text.contains("$body$\nBEGIN\n  RETURN prefix"));
    assert_eq!(s.sql[1].table, Some((None, "tasks".into())));
    assert_eq!(parse(&print(&s)).unwrap(), s);
    // Positions after a block that spans lines still point at the right line.
    let err = parse(&format!("{source}\nmodel Bad {{\n  id Nope @id\n}}\n")).unwrap_err();
    assert_eq!(err.line, 17, "{err}");
    let twice = format!(
        "{source}\nsql $$ CREATE OR REPLACE FUNCTION next_key() RETURNS int AS $b$ SELECT 1 $b$ $$\n"
    );
    assert!(
        parse(&twice)
            .unwrap_err()
            .to_string()
            .contains("made twice")
    );
    let not_create = "sql $$ DROP TABLE tasks $$\n";
    assert!(
        parse(not_create)
            .unwrap_err()
            .to_string()
            .contains("starts with CREATE")
    );
}

#[test]
fn generated_columns_are_named_typed_and_checked() {
    let source = "model Task {\n  id Int @id\n  title Text\n  body Text\n  @@generated(column: \"search_document\", type: \"tsvector\", sql: \"to_tsvector('simple', title || ' ' || body)\")\n  @@index(expressions: [\"search_document\"], name: \"task_search\", type: Gin)\n}\n";
    let s = parse(source).unwrap();
    assert_eq!(s.model("Task").unwrap().generated[0].ty, "tsvector");
    assert_eq!(parse(&print(&s)).unwrap(), s);
    for (from, to, message) in [
        (
            "column: \"search_document\"",
            "column: \"title\"",
            "needs a new column name",
        ),
        (
            "type: \"tsvector\"",
            "type: \"TSVECTOR; DROP\"",
            "needs a new column name",
        ),
        ("title || ' ' || body", "nope", "unknown column `nope`"),
    ] {
        let err = parse(&source.replace(from, to)).unwrap_err().to_string();
        assert!(err.contains(message), "{to}: {err}");
    }
}
