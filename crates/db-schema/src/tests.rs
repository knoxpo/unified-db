use crate::*;
use db_core::{Database, ReferentialAction, StoragePolicy};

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

  @@id([followerId, followeeId])
  @@edge(from: User, fromFields: [followerId], to: User, toFields: [followeeId], onDelete: Cascade)
}

model Session {
  token Text @id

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
        ("table A { }", "expected `model` or `enum`"),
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

/// Lowered tables are accepted by the real engine in declaration order when parents come
/// first, and the catalog introspects back to tables that lower identically.
#[test]
fn the_engine_accepts_lowered_tables_and_introspection_inverts_lowering() {
    let schema = parse(BLOG).unwrap();
    let mut tables = lower(&schema).unwrap();
    let db = Database::memory().unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_namespace("blog").unwrap();
    // The self-reference cannot exist before its own table does.
    let deferred = std::mem::take(&mut tables[0].foreign_keys);
    assert_eq!(deferred.len(), 1);
    for table in &tables {
        tx.create_table(table.clone()).unwrap();
    }
    let catalog = tx.admin_catalog().unwrap();
    let (pulled, notes) = introspect(&catalog).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(parse(&print(&pulled)).unwrap(), pulled);
    let again = lower(&pulled).unwrap();
    let normal = |mut tables: Vec<db_core::Table>| {
        for t in &mut tables {
            (t.id, t.version) = (0, 0);
            t.unique.sort();
        }
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        tables
    };
    let mut expected = normal(tables);
    // The engine records a unique index in the unique list as well.
    for t in &mut expected {
        let from_indexes: Vec<_> = t
            .indexes
            .iter()
            .filter(|i| i.unique)
            .map(|i| i.columns.clone())
            .collect();
        t.unique.retain(|u| !from_indexes.contains(u));
    }
    assert_eq!(normal(again), expected);
    assert_eq!(pulled.enums[0].values, ["ADMIN", "MEMBER"]);
}

mod planning {
    use crate::{
        diff::{Options, Plan, plan},
        parse,
    };
    use db_core::{Database, Error, Row, Transaction, Value, wire::Operation};

    /// Runs a plan the way a client would, through the same engine entry points.
    fn run(tx: &mut Transaction, plan: &Plan) -> db_core::Result<()> {
        for operation in plan.operations.clone() {
            match operation {
                Operation::NamespaceCreate { name } => tx.create_namespace(&name)?,
                Operation::DropIndex { table, name } => tx.drop_index(&table, &name)?,
                Operation::CreateTable(table) => tx.create_table(table)?,
                Operation::ApplyMigration(migration) => drop(tx.apply_migration(&migration)?),
                Operation::CreateIndex { table, index } => tx.create_index(&table, index)?,
                Operation::CreateJsonIndex { table, index } => {
                    tx.create_json_index(&table, index)?
                }
                Operation::CreateSearchIndex { table, index } => {
                    tx.create_search_index(&table, index)?
                }
                other => panic!("unplanned operation {other:?}"),
            }
        }
        Ok(())
    }
    fn push(db: &Database, source: &str, options: Options) -> Plan {
        let schema = parse(source).unwrap();
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        let planned = plan(&schema, &tx.admin_catalog().unwrap(), options).unwrap();
        run(&mut tx, &planned).unwrap_or_else(|e| panic!("{e:?}\n{:#?}", planned.summary));
        if !planned.is_empty() {
            tx.commit(format!("push-{}", source.len())).unwrap();
        }
        let tx = db.begin(&session).unwrap();
        let again = plan(&schema, &tx.admin_catalog().unwrap(), options).unwrap();
        assert!(
            again.is_empty(),
            "a pushed schema plans nothing: {:#?}",
            again.summary
        );
        planned
    }
    fn database() -> (tempfile::TempDir, Database) {
        let directory = tempfile::tempdir().unwrap();
        let db = Database::open(directory.path(), [7; 32]).unwrap();
        (directory, db)
    }
    fn row(fields: &[(&str, Value)]) -> Row {
        fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }
    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    #[test]
    fn pushing_a_schema_to_an_empty_database_converges() {
        let (_directory, db) = database();
        let planned = push(&db, super::BLOG, Options::default());
        assert!(planned.destructive.is_empty());
        assert!(planned.summary.iter().any(|s| s == "create namespace blog"));
        // Self-references, cross-namespace keys and graph endpoints all arrived.
        let session = db.admin_session("tenant");
        let catalog = db.begin(&session).unwrap().admin_catalog().unwrap();
        let table = |name: &str| catalog.tables.iter().find(|t| t.name == name).unwrap();
        assert_eq!(table("users").foreign_keys[0].parent_table, "users");
        assert_eq!(table("blog.Post").foreign_keys[0].parent_table, "users");
        assert!(table("Follows").edge.is_some());
    }

    const V1: &str = r#"
        enum Status { OPEN CLOSED }
        model Customer {
          id    Int  @id
          email Text
          nick  Text?
          old   Text?
          @@index([email])
        }
        model Ticket {
          id     Int    @id
          owner  Int
          status Status
          customer Customer @relation(fields: [owner], references: [id])
        }
    "#;
    const V2: &str = r#"
        enum Status { OPEN CLOSED ARCHIVED }
        model Account {
          id       Int  @id
          email    Text @unique
          nickname Text @was("nick")
          plan     Text @default("free")
          joined   Timestamp @default(now())
          tickets  Ticket[]
          notes    Note[]
          @@was("Customer")
          @@index([nickname], name: "by_nick")
        }
        model Ticket {
          id      Int    @id
          ownerId Int    @was("owner")
          status  Status
          account Account @relation(fields: [ownerId], references: [id], onDelete: Cascade)
        }
        model Note {
          id      Int @id
          account Int
          body    Text
          of      Account @relation(fields: [account], references: [id])
          @@search(name: "note_text", fields: [body])
        }
    "#;

    #[test]
    fn evolving_a_populated_schema_keeps_rows_and_converges() {
        let (_directory, db) = database();
        push(&db, V1, Options::default());
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        tx.insert(
            "Customer",
            row(&[
                ("id", Value::Int(1)),
                ("email", text("a@x")),
                ("nick", text("ann")),
                ("old", Value::Null),
            ]),
        )
        .unwrap();
        tx.insert(
            "Ticket",
            row(&[
                ("id", Value::Int(7)),
                ("owner", Value::Int(1)),
                ("status", text("OPEN")),
            ]),
        )
        .unwrap();
        tx.commit("rows").unwrap();

        let schema = parse(V2).unwrap();
        let tx = db.begin(&session).unwrap();
        let options = Options {
            prune: false,
            now_micros: 42,
        };
        let planned = plan(&schema, &tx.admin_catalog().unwrap(), options).unwrap();
        assert_eq!(planned.destructive, ["drop Account.old and its values"]);
        assert!(
            planned
                .summary
                .contains(&"rename collection Customer to Account".to_string())
        );
        drop(tx);
        push(&db, V2, options);

        let mut tx = db.begin(&session).unwrap();
        let account = tx.get("Account", &vec![Value::Int(1)]).unwrap().unwrap();
        let account = account.values();
        assert_eq!(account["nickname"], text("ann"));
        assert_eq!(account["plan"], text("free"));
        assert_eq!(account["joined"], Value::Timestamp(42));
        assert!(!account.contains_key("old"));
        let ticket = tx.get("Ticket", &vec![Value::Int(7)]).unwrap().unwrap();
        assert_eq!(ticket.values()["ownerId"], Value::Int(1));
        // The widened enum accepts its new value and the new unique set is enforced.
        tx.insert(
            "Ticket",
            row(&[
                ("id", Value::Int(8)),
                ("ownerId", Value::Int(1)),
                ("status", text("ARCHIVED")),
            ]),
        )
        .unwrap();
        let duplicate = row(&[
            ("id", Value::Int(2)),
            ("email", text("a@x")),
            ("nickname", text("bob")),
            ("plan", text("free")),
            ("joined", Value::Timestamp(1)),
        ]);
        assert_eq!(
            tx.insert("Account", duplicate).unwrap_err(),
            Error::Constraint
        );
    }

    #[test]
    fn changes_the_engine_cannot_make_safely_are_refused() {
        let (_directory, db) = database();
        push(&db, V1, Options::default());
        let session = db.admin_session("tenant");
        let catalog = db.begin(&session).unwrap().admin_catalog().unwrap();
        let planning = |source: &str| plan(&parse(source).unwrap(), &catalog, Options::default());

        let required = planning(
            "model Customer { id Int @id email Text nick Text? old Text? must Uuid @default(uuid()) @@index([email]) }",
        );
        assert!(
            required
                .unwrap_err()
                .message
                .contains("needs a literal or now() @default")
        );
        let storage = planning(
            "model Customer { id Int @id email Text nick Text? old Text? @@index([email]) @@storage(MemoryOnly) }",
        );
        assert!(storage.unwrap_err().message.contains("storage policy"));

        // Undeclared collections survive unless pruning was asked for, and pruning is destructive.
        let only_customer =
            "model Customer { id Int @id email Text nick Text? old Text? @@index([email]) }";
        let kept = planning(only_customer).unwrap();
        assert!(kept.is_empty() && kept.notes[0].contains("Ticket"));
        let pruned = plan(
            &parse(only_customer).unwrap(),
            &catalog,
            Options {
                prune: true,
                now_micros: 0,
            },
        )
        .unwrap();
        assert_eq!(pruned.destructive, ["drop collection Ticket and its rows"]);

        // A text value that is not an integer fails validation instead of being coerced.
        let mut tx = db.begin(&session).unwrap();
        tx.insert(
            "Customer",
            row(&[
                ("id", Value::Int(1)),
                ("email", text("a@x")),
                ("nick", Value::Null),
                ("old", Value::Null),
            ]),
        )
        .unwrap();
        let retype = plan(
            &parse("model Customer { id Int @id email Int nick Text? old Text? }").unwrap(),
            &tx.admin_catalog().unwrap(),
            Options::default(),
        )
        .unwrap();
        assert!(
            retype
                .notes
                .iter()
                .any(|n| n.contains("without converting"))
        );
        assert!(run(&mut tx, &retype).is_err());
    }

    #[test]
    fn a_plan_made_against_an_older_catalog_conflicts() {
        let (_directory, db) = database();
        push(&db, V1, Options::default());
        let session = db.admin_session("tenant");
        let stale = db.begin(&session).unwrap().admin_catalog().unwrap();
        let mut other = db.begin(&session).unwrap();
        other.create_namespace("elsewhere").unwrap();
        other.commit("other").unwrap();
        let planned = plan(&parse(V2).unwrap(), &stale, Options::default()).unwrap();
        let mut tx = db.begin(&session).unwrap();
        assert_eq!(run(&mut tx, &planned).unwrap_err(), Error::Conflict);
    }
}

/// Deterministic mutation smoke test: no input panics, and whatever still parses keeps the
/// print/parse identity and lowers. Not a substitute for the coverage-guided `schema` target.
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
                assert_eq!(lower(&schema).unwrap().len(), schema.models.len());
                let _ = crate::generate::rust(&schema);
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
