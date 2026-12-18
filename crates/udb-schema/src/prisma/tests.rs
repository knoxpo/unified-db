use super::*;

const SCHEMA: &str = include_str!("../../../udb/tests/fixtures/prisma/schema.prisma");
const DOMAIN: &str = include_str!("../../../udb/tests/fixtures/prisma/domain.prisma");

const DS: &str = "datasource db {\n  provider = \"postgresql\"\n}\n";

fn fixture() -> Import {
    import(&[
        ("schema.prisma".into(), SCHEMA.into()),
        ("domain.prisma".into(), DOMAIN.into()),
    ])
    .unwrap_or_else(|e| panic!("{}", e.join("\n")))
}

fn one(text: &str) -> Result<Import, Vec<String>> {
    import(&[("s.prisma".into(), text.into())])
}

/// A model `M` with an `id` key and `body`, after the datasource.
fn model(body: &str) -> String {
    format!("{DS}model M {{\n  id Int @id\n{body}\n}}\n")
}

/// `line:col` of the first `needle` in `text`.
fn at(text: &str, needle: &str) -> String {
    let offset = text
        .find(needle)
        .unwrap_or_else(|| panic!("{needle} not in {text}"));
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let col = before.len() - before.rfind('\n').map_or(0, |n| n + 1) + 1;
    format!("{line}:{col}")
}

/// The text is refused with `message` at the first `needle`.
fn refused(text: &str, needle: &str, message: &str) {
    let errors = one(text).expect_err(text);
    let place = format!("s.prisma:{}: ", at(text, needle));
    assert!(
        errors
            .iter()
            .any(|e| e.starts_with(&place) && e.contains(message)),
        "wanted {place}…{message}\ngot {errors:#?}"
    );
}

/// Lines with their spacing collapsed, so alignment does not matter.
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn a_prisma_schema_in_two_files_converts_to_udb_text_that_parses() {
    let done = fixture();
    let schema = crate::parse(&done.schema).unwrap();
    schema.validate().unwrap();
    let got = lines(&done.schema);
    for line in [
        "/// What a member may do.",
        "enum Role {",
        "/// A person.",
        "model User {",
        "id Uuid @id @default(uuid())",
        "email Varchar(320) @unique",
        "handle Text",
        "role Role @default(MEMBER)",
        "name Text @default(\"\")",
        "age Int? @db(Int16)",
        "visits Int @db(Int32) @default(0)",
        "points Int @default(0)",
        "score Float @db(Float32) @default(0.0)",
        "ratio Float @default(1.5)",
        "balance Decimal(12, 2) @default(sql: \"0\")",
        "active Bool @default(true)",
        "avatar Bytes?",
        "settings Json @default(sql: \"'{}'::jsonb\")",
        "tags Text[]",
        "seenAt Timestamp @default(now())",
        "bornOn Date?",
        "wakeAt Time(0)?",
        "localAt Timestamp(3)? @db(NoTimeZone)",
        "/// When the row was made.",
        "createdAt Timestamp(3) @db(NoTimeZone) @default(now()) @map(\"created_at\")",
        "updatedAt Timestamp(3) @db(NoTimeZone) @default(now()) @updatedAt @map(\"updated_at\")",
        "managerId Uuid? @map(\"manager_id\")",
        "manager User? @relation(\"management\", fields: [managerId], references: [id], onDelete: SetNull)",
        "reports User[] @relation(\"management\")",
        "posts Post[]",
        "profile Profile?",
        "@@index([handle], name: \"users_handle_unique\", unique: true)",
        "@@index([role, createdAt])",
        "@@map(\"users\")",
        "user User @relation(fields: [userId], references: [id], onDelete: Cascade)",
        "@@id([orgId, id])",
        "@@unique([orgId, name])",
        "team Team @relation(fields: [orgId, teamId], references: [orgId, id], onDelete: Cascade)",
        "user User @relation(fields: [userId], references: [id], onDelete: Restrict)",
        "@@id([orgId, teamId, userId])",
        "id Int @db(Int32) @id @default(autoincrement())",
        "number Int @db(Int32) @default(sequence: \"post_number_seq\")",
        "slug Text @default(sql: \"'p_'::text || md5((random())::text)\")",
        "status Status @default(open)",
        "@@generated(column: \"search_document\", type: \"tsvector\", sql: \"to_tsvector('simple'::regconfig, ((title || ' '::text) || body))\")",
        "@@index([authorId, slug], name: \"posts_one_slug\", unique: true)",
        "@@index([labels], type: Gin)",
        "@@index([data], name: \"posts_data_path\", type: Gin, ops: [data: \"jsonb_path_ops\"])",
        "@@index(expressions: [\"search_document\"], name: \"posts_search\", type: Gin)",
        "@@index([authorId], name: \"posts_published\", where: \"(published_at IS NOT NULL)\")",
        "@@index([status], type: Hash)",
    ] {
        assert!(
            got.iter().any(|l| l == line),
            "missing `{line}` in\n{}",
            done.schema
        );
    }
    // The generated column is the database's, not a field; nothing else is lost.
    let post = schema.models.iter().find(|m| m.name == "Post").unwrap();
    assert!(post.scalar("search").is_none());
    assert_eq!(post.generated[0].column, "search_document");
    let names: Vec<&str> = schema.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["User", "Profile", "Team", "Membership", "Post"]);
    // The dropped onUpdate and the list columns' nullability are said, at their place.
    let notes = done.notes.join("\n");
    let place = |needle: &str| format!("domain.prisma:{}: note:", at(DOMAIN, needle));
    assert!(
        notes.contains(&format!(
            "{} `Membership.team`: onUpdate: NoAction",
            place("NoAction")
        )),
        "{notes}"
    );
    assert!(
        notes.contains(&format!("{} `User.tags`", place("tags  "))),
        "{notes}"
    );
    assert!(notes.contains("`Post.labels`"), "{notes}");
}

#[test]
fn a_conversion_is_deterministic_formatted_and_prints_back_to_itself() {
    let (first, second) = (fixture(), fixture());
    assert_eq!(first, second);
    assert_eq!(crate::format(&first.schema).unwrap(), first.schema);
    let schema = crate::parse(&first.schema).unwrap();
    assert_eq!(crate::parse(&crate::print(&schema)).unwrap(), schema);
    // A file named with its directory gives the same text.
    let elsewhere = import(&[
        ("prisma/schema.prisma".into(), SCHEMA.into()),
        ("prisma/domain.prisma".into(), DOMAIN.into()),
    ])
    .unwrap();
    assert_eq!(elsewhere.schema, first.schema);
}

#[test]
fn defaults_and_names_prisma_already_shares_with_udb_stay_plain() {
    let text = format!(
        "{DS}model T {{\n  id   String @id @default(uuid())\n  code String @unique(map: \"t_code_key\")\n  at   DateTime @db.Timestamp(6)\n  n    Int @default(dbgenerated(\"nextval('t_n_seq'::regclass)\"))\n  f    Float @default(-2)\n  @@index([code], map: \"t_code_idx\")\n  @@unique([id, code], map: \"t_id_code_key\")\n  @@schema(\"app\")\n  @@map(\"t\")\n}}\n"
    );
    let done = one(&text).unwrap();
    let got = lines(&done.schema);
    for line in [
        "id Text @id @default(sql: \"gen_random_uuid()::text\")",
        "code Text @unique",
        "at Timestamp @db(NoTimeZone)",
        "n Int @db(Int32) @default(sequence: \"t_n_seq\")",
        "f Float @default(-2.0)",
        "@@index([code])",
        "@@unique([id, code])",
        "@@namespace(\"app\")",
    ] {
        assert!(
            got.iter().any(|l| l == line),
            "missing `{line}` in\n{}",
            done.schema
        );
    }
}

#[test]
fn ids_prismas_client_makes_become_a_note_not_a_default() {
    let text = model("  key String @default(cuid())\n  other String @default(nanoid())");
    let done = one(&text).unwrap();
    assert!(lines(&done.schema).iter().any(|l| l == "key Text"));
    assert_eq!(done.notes.len(), 2, "{:?}", done.notes);
    assert!(done.notes[0].starts_with(&format!(
        "s.prisma:{}: note: `M.key`: cuid()",
        at(&text, "cuid")
    )));
    let updated = one(&model("  at DateTime @updatedAt")).unwrap();
    assert!(
        updated.notes[0].contains("sets it on update only"),
        "{:?}",
        updated.notes
    );
}

#[test]
fn operator_classes_take_postgresqls_names() {
    for (prisma, pg) in [
        ("JsonbPathOps", "jsonb_path_ops"),
        ("JsonbOps", "jsonb_ops"),
        ("ArrayOps", "array_ops"),
        ("Int4BloomOps", "int4_bloom_ops"),
        ("TextMinMaxOps", "text_minmax_ops"),
        ("TimestampTzMinMaxMultiOps", "timestamptz_minmax_multi_ops"),
        ("TimeTzBloomOps", "timetz_bloom_ops"),
        ("InetInclusionOps", "inet_inclusion_ops"),
    ] {
        assert_eq!(snake(prisma), pg);
    }
}

#[test]
fn every_construct_udb_cannot_hold_is_refused_at_its_place() {
    let mysql = "datasource db {\n  provider = \"mysql\"\n}\n";
    refused(mysql, "\"mysql\"", "provider must be \"postgresql\"");
    let mode = "datasource db {\n  provider = \"postgresql\"\n  relationMode = \"prisma\"\n}\n";
    refused(mode, "relationMode", "keeps no foreign keys");
    refused(
        &format!("{DS}view V {{\n  id Int @unique\n}}\n"),
        "view",
        "udb has no views",
    );
    refused(
        &format!("{DS}type A {{\n  s String\n}}\n"),
        "type A",
        "MongoDB",
    );
    let enums =
        format!("{DS}enum E {{\n  A @map(\"a\")\n  B\n  @@map(\"e\")\n  @@schema(\"s\")\n}}\n");
    refused(&enums, "@map", "@map on an enum value");
    refused(&enums, "@@map", "@@map on an enum");
    refused(&enums, "@@schema", "@@schema on an enum");

    let cases: &[(&str, &str, &str)] = &[
        (
            "  x String @db.Char(3)",
            "@db.Char",
            "udb has no such text type",
        ),
        ("  x String @db.VarChar", "@db.VarChar", "unlimited varchar"),
        ("  x Decimal", "Decimal", "decimal(65,30)"),
        (
            "  x Decimal @db.Decimal(65, 30)",
            "@db.Decimal",
            "precision of 1 to 38",
        ),
        (
            "  x Decimal @db.Decimal",
            "@db.Decimal",
            "unconstrained numeric",
        ),
        ("  x Json @db.Json", "@db.Json", "jsonb"),
        ("  x DateTime @db.Timetz", "@db.Timetz", "no such storage"),
        (
            "  x DateTime @db.Timestamptz(7)",
            "@db.Timestamptz",
            "a precision is 0 to 6",
        ),
        ("  x Int @db.Oid", "@db.Oid", "no such storage"),
        (
            "  x Unsupported(\"tsvector\")?",
            "Unsupported",
            "without @default(dbgenerated",
        ),
        (
            "  x Unsupported(\"tsvector\") @default(dbgenerated(\"to_tsvector('simple', 'a')\"))",
            "Unsupported",
            "a required Unsupported",
        ),
        (
            "  x String[] @default([now()])",
            "[now()]",
            "a list default holds",
        ),
        (
            "  x String @db.Uuid @default(uuid(7))",
            "uuid(7)",
            "version 7",
        ),
        (
            "  x Int @default(dbgenerated())",
            "dbgenerated",
            "without its SQL",
        ),
        (
            "  x DateTime @default(\"2020-01-01T00:00:00Z\")",
            "\"2020",
            "a string default on a DateTime field",
        ),
        (
            "  x String @default(\"a\nb\")",
            "\"a",
            "unterminated string",
        ),
        ("  x String @default(\"a\\nb\")", "\"a", "line break"),
        ("  x String @ignore", "@ignore", "@ignore"),
        (
            "  x String @unique(sort: Desc)",
            "sort",
            "`sort:` has no udb equivalent",
        ),
        ("  x String\n  @@ignore", "@@ignore", "@@ignore"),
        ("  x String\n  @@fulltext([x])", "@@fulltext", "@@fulltext"),
        (
            "  x String\n  @@index([x], type: SpGist)",
            "SpGist",
            "SP-GiST",
        ),
        (
            "  x String\n  @@index([x(sort: Desc)])",
            "sort:",
            "descending",
        ),
        ("  x String\n  @@index([x(length: 10)])", "length:", "MySQL"),
        (
            "  x String\n  @@index([x], where: { x: \"a\" })",
            "{ x",
            "expected a value",
        ),
        (
            "  x String\n  @@index([x], clustered: true)",
            "true",
            "SQL Server",
        ),
        (
            "  x String\n  @@unique([x], where: raw(\"x <> ''\"), length: 3)",
            "length",
            "`length:` has no udb equivalent",
        ),
    ];
    for (body, needle, message) in cases {
        let text = model(body);
        refused(&text, needle, message);
    }

    let two_generated = model(
        "  a Unsupported(\"tsvector\")? @default(dbgenerated(\"to_tsvector('simple', 'a')\"))\n  b Unsupported(\"tsvector\")? @default(dbgenerated(\"to_tsvector('simple', 'b')\"))",
    );
    refused(&two_generated, "model M", "one @@generated per model");
    refused(
        &format!("{DS}model K {{\n  x Int\n}}\n"),
        "model K",
        "needs a primary key",
    );
    let long = format!(
        "{DS}model T {{\n  id Int @id\n  {} Int @unique\n}}\n",
        "c".repeat(60)
    );
    refused(&long, "@unique", "longer than PostgreSQL's 63 bytes");
}

#[test]
fn relations_udb_cannot_hold_are_refused() {
    let pair = |owner: &str, back: &str| {
        format!(
            "{DS}model A {{\n  id Int @id\n{back}\n}}\nmodel B {{\n  id Int @id\n  aId Int?\n{owner}\n}}\n"
        )
    };
    let text = pair(
        "  a A? @relation(fields: [aId], references: [id], onDelete: SetDefault)",
        "  bs B[]",
    );
    refused(
        &text,
        "SetDefault",
        "udb takes Cascade, Restrict, SetNull and NoAction",
    );
    let mapped = pair(
        "  a A? @relation(fields: [aId], references: [id], map: \"b_a\")",
        "  bs B[]",
    );
    refused(
        &mapped,
        "\"b_a\"",
        "udb names this foreign key `B_aId_fkey`",
    );
    // The default name, spelled out, is accepted.
    let named = pair(
        "  a A? @relation(fields: [aId], references: [id], map: \"B_aId_fkey\")",
        "  bs B[]",
    );
    let done = one(&named).unwrap();
    assert!(
        lines(&done.schema)
            .iter()
            .any(|l| l == "a A? @relation(fields: [aId], references: [id], onDelete: SetNull)"),
        "{}",
        done.schema
    );
    let implicit = format!(
        "{DS}model A {{\n  id Int @id\n  bs B[]\n}}\nmodel B {{\n  id Int @id\n  as A[]\n}}\n"
    );
    refused(&implicit, "bs", "declare the join model");
    let own = format!(
        "{DS}model A {{\n  id Int @id\n  friends A[] @relation(\"f\")\n  of A[] @relation(\"f\")\n}}\n"
    );
    refused(&own, "friends", "implicit many-to-many");
}

#[test]
fn every_refusal_of_every_file_is_reported_and_nothing_is_produced() {
    let first = format!("{DS}model A {{\n  id Int @id\n  x String @db.Char(2)\n}}\n");
    let second = "model B {\n  id Int @id\n  y Decimal\n  @@fulltext([y])\n}\n";
    let errors = import(&[
        ("one.prisma".into(), first.clone()),
        ("two.prisma".into(), second.into()),
    ])
    .unwrap_err();
    assert_eq!(errors.len(), 3, "{errors:#?}");
    assert!(errors[0].starts_with(&format!("one.prisma:{}: ", at(&first, "@db.Char"))));
    assert!(errors[1].starts_with(&format!("two.prisma:{}: ", at(second, "Decimal"))));
    assert!(errors[2].starts_with(&format!("two.prisma:{}: ", at(second, "@@fulltext"))));
    // A syntax error stops its file at the place.
    let broken = "model A {\n  id Int @id(\n}\n";
    let errors = one(broken).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("s.prisma:3:1: "), "{errors:?}");
}

#[test]
fn no_action_list_defaults_and_other_sequences_convert_exactly() {
    let text = format!(
        "{DS}model A {{\n  id Int @id\n  tags String[] @default([\"a\", \"b'c\"])\n  days Int[] @default([1, 2])\n  rank Float @default(dbgenerated(\"nextval('ranks'::regclass)\"))\n  bs B[]\n}}\nmodel B {{\n  id Int @id\n  aId Int\n  a A @relation(fields: [aId], references: [id], onDelete: NoAction)\n}}\n"
    );
    let schema = one(&text).unwrap().schema;
    for part in [
        "@default(sql: \"'{\\\"a\\\",\\\"b''c\\\"}'\")",
        "@default(sql: \"'{1,2}'\")",
        "@default(sql: \"nextval('ranks'::regclass)\")",
        "onDelete: NoAction",
    ] {
        assert!(schema.contains(part), "{part}\n{schema}");
    }
}
