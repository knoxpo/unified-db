use super::*;
use crate::print;

const SHOP: &str = include_str!("../fixtures/shop.udb");
const SEEDS: [&str; 2] = [
    include_str!("../../../../fuzz/corpus/schema/seed-blog"),
    include_str!("../../../../fuzz/corpus/schema/seed-shop"),
];

/// Every attribute and named argument the editor offers, in one schema.
const EVERYTHING: &str = r#"
enum Role { ADMIN MEMBER }
type Contact {
  phone Text?
  roles Role[]
}
model User {
  id      Uuid @id @default(uuid())
  contact Contact?
  email   Text @unique @map("mail") @was("old_mail")
  role    Role @default(MEMBER)
  meta    Json?
  bossId  Uuid?
  boss    User? @relation("management", fields: [bossId], references: [id], onDelete: SetNull)
  reports User[] @relation("management")
  @@unique([email, role])
  @@index([role], name: "by_role", unique: true)
  @@jsonIndex(meta, "$.age", type: Int, name: "by_age")
  @@search(name: "user_text", fields: [email: 2.0], k1: 1.5, b: 0.5, analyzer: "unicode_v1", stopWords: ["the"], facets: [role], sort: [email: Desc], rank: [email: Asc], ranking: [Typo, Score], typo: true, prefix: Last, distinct: email, limit: 20, highlight: [email], attributeOrder: [email], snippets: [email: 30])
  @@check("LENGTH(mail) > 3")
  @@map("users")
  @@namespace("app")
  @@was("people")
}
model Follows {
  a Uuid
  b Uuid
  a_end User @edge(from, fields: [a], references: [id], onDelete: Cascade)
  b_end User @edge(to, fields: [b], references: [id], onDelete: Cascade)
  @@id([a, b])
}
model Cache {
  id Int @id
  @@storage(MemoryOnly)
}
model Doc {
  id Int @id
  embedding Vector(3)?
  @@vectorIndex(embedding, metric: cosine, name: "doc_embedding")
}
model Event {
  id Int
  at Timestamp
  @@id([id, at])
  @@partition(range: at, every: month, ahead: 2, keep: 12)
}
model Shop {
  id Int
  region Text
  @@id([id, region])
  @@partition(list: region, values: [eu: ["de", "fr"]])
}
model Hit {
  id Int @id
  secret Text @deny(read, reader)
  @@partition(hash: id, count: 4)
  @@allow([read, update], reader, where: id == auth.userId, check: id > 0)
}
model Note {
  id Int @id
  @@tenant
}
model Visit {
  id Int @id
  @@shard(key: id)
}
model Ledger {
  id Int @id @default(autoincrement()) @db(Int32)
  rank Int @default(sequence: "ledger_rank", start: 1024, step: 1024)
  code Text @default(sql: "gen_random_uuid()::text")
  tags Text[]
  touched Timestamp @updatedAt
  @@index([tags], type: Gin, ops: [tags: "array_ops"], where: "code <> ''")
  @@index(expressions: ["lower(code)"], name: "ledger_code_ci")
  @@search(name: "ledger_text", fields: [code], stored: "ledger_doc")
  @@generated(column: "ledger_words", type: "tsvector", sql: "to_tsvector('simple', code)")
}
role reader
auth {
  userId Int
}
"#;

/// What only a redis datasource takes; `EVERYTHING` is for PostgreSQL.
const KEYS: &str = "datasource cache {\n  provider \"redis\"\n}\nmodel Session {\n  id Int @id\n  @@ttl(60)\n  @@index([id])\n  @@paging(cursor, offset, max: 20)\n}\n";

#[test]
fn the_attribute_table_names_only_what_the_parser_accepts() {
    parse(EVERYTHING).unwrap();
    parse(KEYS).unwrap();
    for attribute in &ATTRIBUTES {
        let marker = if attribute.model { "@@" } else { " @" };
        assert!(
            [EVERYTHING, KEYS]
                .iter()
                .any(|text| text.contains(&format!("{marker}{}", attribute.name))),
            "{} is not exercised",
            attribute.name
        );
        for arg in attribute.args {
            let named = format!("{arg}: ");
            assert!(
                EVERYTHING.contains(&named) || KEYS.contains(&named),
                "{arg}"
            );
        }
        // The snippet itself, with its placeholders removed, starts with the attribute name.
        assert!(attribute.snippet.starts_with(attribute.name));
    }
    assert_eq!(TYPES.map(|(name, _)| name), SCALARS);
}

#[test]
fn formatting_keeps_comments_order_and_meaning() {
    let source = "// shop schema\n\n\n// roles\nenum Role { ADMIN // boss\n MEMBER }\nmodel   User{ // people\n\n  id   Uuid   @id   @default( uuid( ) )\n\n\n  // contact\n  email Text @unique // login\n  tags Text [ ] ?\n  price Decimal( 10 ,2 )\n  posts Post[]\n  @@index( [ email ] , name : \"e\" )\n  // tail\n}\nmodel Post { id Int @id\n authorId Uuid\n author User @relation(fields:[authorId],\n   // owner\n   references:[id],onDelete:Cascade) }\n// end";
    // Columns: names and types padded within each run of fields; a blank line starts a new
    // run, a comment does not.
    let expected = "// shop schema\n\n// roles\nenum Role {\n  ADMIN // boss\n  MEMBER\n}\n\nmodel User { // people\n  id Uuid @id @default(uuid())\n\n  // contact\n  email Text           @unique // login\n  tags  Text[]?\n  price Decimal(10, 2)\n  posts Post[]\n  @@index([email], name: \"e\")\n  // tail\n}\n\nmodel Post {\n  id       Int  @id\n  authorId Uuid\n  // owner\n  author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)\n}\n\n// end\n";
    assert_eq!(format(source).unwrap(), expected);

    for source in [source, SHOP, EVERYTHING, SEEDS[0], SEEDS[1], ""] {
        let formatted = format(source).unwrap();
        assert_eq!(parse(&formatted).unwrap(), parse(source).unwrap());
        assert_eq!(format(&formatted).unwrap(), formatted, "not a fixed point");
        for token in lex(source).iter().filter(|t| t.kind == Kind::Comment) {
            assert!(formatted.contains(token.text.trim_end()), "{}", token.text);
        }
    }
    // Canonical printer output is already formatted.
    let printed = print(&parse(SHOP).unwrap());
    assert_eq!(format(&printed).unwrap(), printed);
    // A file that does not parse is not touched.
    assert_eq!(format("model User {").unwrap_err().line, 1);
}

/// Completion labels at the `|` marker.
fn labels(marked: &str) -> Vec<String> {
    let offset = marked.find('|').expect("marker");
    let source = marked.replacen('|', "", 1);
    let line = marked[..offset].matches('\n').count();
    let col = marked[..offset]
        .rsplit('\n')
        .next()
        .unwrap()
        .chars()
        .count();
    complete(&source, line, col)
        .into_iter()
        .map(|entry| entry.label)
        .collect()
}
fn has(found: &[String], wanted: &[&str]) {
    for label in wanted {
        assert!(found.iter().any(|l| l == label), "{label} not in {found:?}");
    }
}

#[test]
fn completion_follows_the_position_in_the_file() {
    assert_eq!(
        labels("|"),
        [
            "model",
            "type",
            "enum",
            "fn",
            "@procedure",
            "@trigger",
            "@action",
            "generator",
            "datasource",
            "role",
            "auth",
            "policy"
        ]
    );
    assert_eq!(
        labels("model A {\n  id Int @id\n}\n|"),
        [
            "model",
            "type",
            "enum",
            "fn",
            "@procedure",
            "@trigger",
            "@action",
            "generator",
            "datasource",
            "role",
            "auth",
            "policy"
        ]
    );
    // Inside a type: only what a JSON schema can check, and no attributes.
    let shapes = "enum Role { A }\ntype Geo {\n  lat Float\n}\nmodel M {\n  id Int @id\n}\n";
    assert_eq!(
        labels(&format!("{shapes}type Address {{\n  geo |\n}}")),
        [
            "Bool", "Int", "Float", "Text", "Json", "Geo", "Address", "Role"
        ]
    );
    assert_eq!(
        labels(&format!("{shapes}type Address {{\n  geo Geo |\n}}")),
        ["@min", "@max", "@minItems", "@maxItems"]
    );
    assert_eq!(
        labels(&format!("{shapes}type Address {{\n  n Int @|\n}}")),
        ["min", "max", "minItems", "maxItems"]
    );
    assert!(labels(&format!("{shapes}type Address {{\n  |\n}}")).is_empty());
    has(
        &labels(&format!("{shapes}model N {{\n  id Int @id\n  at |\n}}")),
        &["Geo", "Role", "M", "Json"],
    );
    assert!(labels("model |").is_empty());
    assert!(labels("enum Role {\n  |\n}").is_empty());

    let base =
        "enum Role { ADMIN MEMBER }\nmodel Post {\n  id Int @id\n  slug Text\n  author User\n}\n";
    // Type position: scalar types, models and enums, also while a word is being typed.
    for text in ["model User {\n  id |\n}", "model User {\n  id Te|\n}"] {
        let found = labels(&format!("{base}{text}"));
        has(&found, &["Text", "Decimal", "Post", "User", "Role"]);
        assert!(!found.iter().any(|l| l.starts_with('@')));
    }
    // Attribute position, with and without the marker typed.
    let found = labels(&format!("{base}model User {{\n  id Uuid |\n}}"));
    has(&found, &["@id", "@default", "@relation"]);
    let found = labels(&format!("{base}model User {{\n  id Uuid @|\n}}"));
    has(
        &found,
        &[
            "id", "unique", "default", "map", "was", "db", "relation", "edge",
        ],
    );
    assert!(!found.contains(&"index".to_string()));
    let found = labels(&format!("{base}model User {{\n  id Uuid @id\n  @@|\n}}"));
    has(
        &found,
        &["id", "index", "jsonIndex", "search", "storage", "namespace"],
    );
    assert!(!found.contains(&"default".to_string()) && !found.contains(&"edge".to_string()));
    let found = labels(&format!("{base}model User {{\n  id Uuid @id\n  |\n}}"));
    has(&found, &["@@index", "@@map"]);

    // Argument names, without the ones already written.
    let found = labels(&format!(
        "{base}model User {{\n  post Post @relation(fields: [postId], |)\n}}"
    ));
    assert_eq!(found, ["references", "onDelete"]);
    let found = labels(&format!(
        "{base}model User {{\n  id Int @id\n  @@search(|)\n}}"
    ));
    assert_eq!(
        found,
        ATTRIBUTES.iter().find(|a| a.name == "search").unwrap().args
    );
    let search = |args: &str| {
        labels(&format!(
            "{base}model User {{\n  id Int @id\n  bio Text\n  @@search(name: \"s\", fields: [bio], {args}\n}}"
        ))
    };
    assert_eq!(search("facets: [|"), ["id", "bio"]);
    assert_eq!(search("sort: [|"), ["id", "bio"]);
    assert_eq!(search("distinct: |"), ["id", "bio"]);
    assert_eq!(search("prefix: |"), ["None", "Last", "All"]);
    assert_eq!(search("typo: |"), ["true", "false"]);
    let partition = |args: &str| {
        labels(&format!(
            "{base}model Event {{\n  id Int\n  at Timestamp\n  @@partition({args}\n}}"
        ))
    };
    assert_eq!(partition("range: |"), ["id", "at"]);
    assert_eq!(partition("range: at, every: |"), ["day", "month", "year"]);
    assert_eq!(
        search("ranking: [|"),
        ["Typo", "Attribute", "Proximity", "Exactness", "Score"]
    );

    // Field lists: own scalar fields, or the target's for `references`.
    let own = "model User {\n  id Uuid @id\n  postId Int\n  post Post";
    let found = labels(&format!("{base}{own} @relation(fields: [|\n}}"));
    assert_eq!(found, ["id", "postId"]);
    let found = labels(&format!(
        "{base}{own} @relation(fields: [postId], references: [|])\n}}"
    ));
    assert_eq!(found, ["id", "slug"]);
    let found = labels(&format!("{base}{own}\n  @@index([id, |])\n}}"));
    assert_eq!(found, ["id", "postId"]);
    let pin = "model Pin {\n  postId Int\n  userId Int\n  post Post";
    let found = labels(&format!("{base}{pin} @edge(to, fields: [|\n}}"));
    assert_eq!(found, ["postId", "userId"]);
    let found = labels(&format!(
        "{base}model User {{\n  id Int @id\n}}\n{pin} @edge(to, fields: [postId], references: [|])\n}}"
    ));
    assert_eq!(found, ["id", "slug"]);
    // An edge end or a traversal: other models' fields typed like this one.
    let found = labels(&format!(
        "{base}{pin} @edge(to, fields: [postId], references: [id])\n}}\nmodel User {{\n  id Int @id\n  pinned Post[] @edge(|)\n}}"
    ));
    assert_eq!(found, ["from", "to", "Pin.post"]);

    // Values.
    let found = labels(&format!(
        "{base}{own} @relation(fields: [postId], onDelete: |)\n}}"
    ));
    assert_eq!(found, ["Restrict", "Cascade", "SetNull", "NoAction"]);
    let found = labels(&format!(
        "{base}{pin} @edge(to, fields: [postId], references: [id], onDelete: |\n}}"
    ));
    assert_eq!(found, ["Restrict", "Cascade"]);
    let found = labels(&format!("{base}model User {{\n  role Role @default(|)\n}}"));
    // An enum field takes only its values.
    assert_eq!(found, ["ADMIN", "MEMBER"]);
    let found = labels(&format!(
        "{base}model User {{\n  id Int @id\n  @@storage(|)\n}}"
    ));
    assert_eq!(found, ["Durable", "MemoryOnly"]);
    let found = labels(&format!(
        "{base}{own}\n  @@jsonIndex(id, \"$.a\", type: |\n}}"
    ));
    assert_eq!(found, ["Int", "Text", "Bool"]);

    // Nothing inside text, comments or a type's own arguments.
    assert!(labels(&format!("{base}model User {{\n  id Int @map(\"a|\")\n}}")).is_empty());
    assert!(labels(&format!("{base}model User {{\n  id Int // note |\n}}")).is_empty());
    assert!(labels(&format!("{base}model User {{\n  price Decimal(|)\n}}")).is_empty());

    // A broken declaration elsewhere, and a model left open, do not stop it.
    let broken = format!("model Broken {{\n  id Int @@@ ((\n{base}model User {{\n  post |\n");
    has(&labels(&broken), &["Post", "Role", "Uuid"]);
}

fn frame(message: &Json) -> Vec<u8> {
    let body = message.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}
/// Runs a session and returns every message the server sent.
fn session(messages: &[Json]) -> Vec<Json> {
    let input: Vec<u8> = messages.iter().flat_map(frame).collect();
    let mut output = Vec::new();
    serve(input.as_slice(), &mut output).unwrap();
    let mut replies = Vec::new();
    let mut rest = output.as_slice();
    while let Some(body) = read_message(&mut rest).unwrap() {
        replies.push(serde_json::from_slice(&body).unwrap());
    }
    replies
}
fn request(id: u64, method: &str, params: Json) -> Json {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}
fn notify(method: &str, params: Json) -> Json {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}
fn at(line: u64, character: u64) -> Json {
    json!({"textDocument": {"uri": "file:///s.udb"}, "position": {"line": line, "character": character}})
}

#[test]
fn a_session_lints_formats_and_navigates() {
    let document = json!({"textDocument": {"uri": "file:///s.udb"}});
    let broken = "model User {\n  id Uuid @id\n  name Txt\n}\n";
    let fixed = "model  User {\n  id Uuid @id\n  name Text\n  posts Post[]\n}\nmodel Post {\n  id Int @id\n  userId Uuid\n  user User @relation(fields: [userId], references: [id])\n}\n";
    let snippets = json!({"capabilities": {"textDocument": {"completion": {"completionItem": {"snippetSupport": true}}}}});
    let replies = session(&[
        request(1, "initialize", snippets),
        notify("initialized", json!({})),
        notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": "file:///s.udb", "text": broken}}),
        ),
        request(2, "textDocument/formatting", document.clone()),
        notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": "file:///s.udb"}, "contentChanges": [{"text": fixed}]}),
        ),
        request(3, "textDocument/formatting", document.clone()),
        request(4, "textDocument/completion", at(1, 10)),
        request(5, "textDocument/hover", at(8, 14)),
        request(6, "textDocument/definition", at(3, 9)),
        request(7, "textDocument/documentSymbol", document.clone()),
        request(8, "workspace/unknown", json!({})),
        notify("$/unknown", json!({})),
        notify("textDocument/didClose", document.clone()),
        request(9, "textDocument/hover", at(0, 0)),
        request(10, "shutdown", Json::Null),
        notify("exit", Json::Null),
        request(11, "textDocument/hover", at(0, 0)),
    ]);
    let reply = |id: u64| {
        replies
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("no reply {id}"))
    };
    let published: Vec<&Json> = replies
        .iter()
        .filter(|r| r["method"] == "textDocument/publishDiagnostics")
        .map(|r| &r["params"]["diagnostics"])
        .collect();

    let capabilities = &reply(1)["result"]["capabilities"];
    assert_eq!(capabilities["textDocumentSync"], 1);
    assert_eq!(capabilities["documentFormattingProvider"], true);

    // The unknown type is reported on its field, by the same parser the CLI uses.
    assert_eq!(published.len(), 3);
    assert_eq!(
        published[0][0]["message"],
        parse(broken).unwrap_err().message
    );
    assert_eq!(
        published[0][0]["range"],
        json!({"start": {"line": 2, "character": 2}, "end": {"line": 2, "character": 6}})
    );
    // Fixed, the file has no errors; the unindexed foreign key is only advice.
    for fixed in &published[1..] {
        let all = fixed.as_array().unwrap();
        assert!(all.iter().all(|d| d["severity"] == 3), "{fixed}");
    }

    // A file with an error is left alone; a valid one becomes its formatted text.
    assert_eq!(reply(2)["result"], Json::Null);
    let edit = &reply(3)["result"][0];
    assert_eq!(edit["newText"], format(fixed).unwrap());
    assert_eq!(
        edit["range"],
        json!({"start": {"line": 0, "character": 0}, "end": {"line": 10, "character": 0}})
    );

    let items = reply(4)["result"].as_array().unwrap();
    let default = items.iter().find(|i| i["label"] == "@default").unwrap();
    assert_eq!(default["insertText"], "@default($1)");
    assert_eq!(default["insertTextFormat"], 2);

    let hover = reply(5)["result"]["contents"]["value"].as_str().unwrap();
    assert!(hover.starts_with("`@relation`"), "{hover}");
    assert_eq!(
        reply(6)["result"],
        json!({"uri": "file:///s.udb", "range": {"start": {"line": 5, "character": 6}, "end": {"line": 5, "character": 10}}})
    );
    let symbols = reply(7)["result"].as_array().unwrap();
    assert_eq!(symbols.len(), 2);
    assert_eq!(symbols[0]["name"], "User");
    assert_eq!(symbols[0]["range"]["end"]["line"], 4);
    let fields: Vec<&Json> = symbols[1]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["name"])
        .collect();
    assert_eq!(fields, ["id", "userId", "user"]);

    assert_eq!(reply(8)["error"]["code"], -32601);
    // Closed documents are forgotten, and nothing is answered after `exit`.
    assert_eq!(reply(9)["result"], Json::Null);
    assert_eq!(reply(10)["result"], Json::Null);
    assert!(!replies.iter().any(|r| r["id"] == 11));
}

#[test]
fn positions_count_utf16_units_and_survive_being_out_of_range() {
    // A character outside the Basic Multilingual Plane is two units.
    let source = "// 😀\nmodel User {\n  id Int @id // 😀😀\n  name Text @map(\"😀\") @bad\n}\n";
    let found = diagnostics(source, None);
    assert_eq!(
        found[0]["range"]["start"],
        json!({"line": 3, "character": 24})
    );
    let document = Document::new(source);
    assert_eq!(
        document.cursor(&json!({"line": 3, "character": 24})),
        (3, 23)
    );
    for position in [
        json!({"line": 99, "character": 0}),
        json!({"line": 2, "character": 9999}),
        json!({"line": -1, "character": "x"}),
        Json::Null,
    ] {
        let _ = hover(source, None, &position);
        let _ = definition(source, &Json::Null, &position);
        let _ = completion(source, None, &position, true);
    }
}

#[test]
fn damaged_frames_and_sources_never_panic() {
    // Framing failures end the session with an error instead of guessing at a boundary.
    for input in [
        "Content-Type: x\r\n\r\n{}".to_string(),
        "Content-Length: 99999999999\r\n\r\n".to_string(),
        "Content-Length: 10\r\n\r\n{}".to_string(),
        format!("{}\r\n\r\n", "x".repeat(5000)),
    ] {
        assert!(serve(input.as_bytes(), Vec::new()).is_err(), "{input:.40}");
    }
    assert!(serve(&b""[..], Vec::new()).is_ok());
    // A well-framed body that is not JSON is answered and the session goes on.
    let mut input = b"Content-Length: 3\r\n\r\n{]}".to_vec();
    input.extend(frame(&request(1, "shutdown", Json::Null)));
    let mut output = Vec::new();
    serve(input.as_slice(), &mut output).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("-32700") && text.contains("\"id\":1"));
    // Requests of the wrong shape are answered with nothing rather than a crash.
    let replies = session(&[
        request(1, "textDocument/hover", json!([1, 2])),
        request(2, "textDocument/formatting", json!({"textDocument": 5})),
        notify("textDocument/didOpen", json!({"textDocument": {"uri": 7}})),
        notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": "u"}, "contentChanges": 3}),
        ),
    ]);
    assert_eq!(replies[0]["result"], Json::Null);
    assert_eq!(replies[1]["result"], Json::Null);

    // Deterministic mutations of real schemas: every feature at every tenth position.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound.max(1) as u64) as usize
    };
    let pieces = [
        "@",
        "@@",
        "(",
        ")",
        "[",
        "]",
        "{",
        "}",
        "\"",
        "//",
        "\n",
        ":",
        ",",
        "😀",
        "model X {",
        "?",
    ];
    let mut formatted = 0;
    for round in 0..600 {
        let base = [SHOP, EVERYTHING, SEEDS[0], SEEDS[1]][round % 4];
        let mut chars: Vec<char> = base.chars().collect();
        for _ in 0..=next(3) {
            let i = next(chars.len());
            match if chars.is_empty() { 2 } else { next(3) } {
                0 => drop(chars.remove(i)),
                1 => chars.truncate(i),
                _ => drop(chars.splice(i..i, pieces[next(pieces.len())].chars())),
            }
        }
        let source: String = chars.into_iter().collect();
        let _ = diagnostics(&source, None);
        let _ = symbols(&source);
        if let Ok(text) = format(&source) {
            formatted += 1;
            assert_eq!(parse(&text).unwrap(), parse(&source).unwrap(), "{source}");
            assert_eq!(format(&text).unwrap(), text, "{source}");
        }
        let lines: Vec<&str> = source.split('\n').collect();
        for (line, text) in lines.iter().enumerate().step_by(3) {
            for character in (0..=text.len()).step_by(10) {
                let position = json!({"line": line, "character": character});
                let _ = completion(&source, None, &position, true);
                let _ = hover(&source, None, &position);
                let _ = definition(&source, &Json::Null, &position);
            }
        }
    }
    assert!(
        formatted > 20,
        "only {formatted} mutated sources still parsed"
    );
}

#[test]
fn type_blocks_format_and_describe_like_models() {
    let source = "type  Geo{lat Float\n lon   Float ? }\nmodel M { id Int @id\n at Geo }";
    let formatted =
        "type Geo {\n  lat Float\n  lon Float?\n}\n\nmodel M {\n  id Int @id\n  at Geo\n}\n";
    assert_eq!(format(source).unwrap(), formatted);
    let position = json!({"line": 7, "character": 6});
    let text = hover(formatted, None, &position)["contents"]["value"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.starts_with(
            "```udb\ntype Geo {\n  lat Float\n  lon Float?\n}\n```\ntype with 2 fields"
        ),
        "{text}"
    );
    let outline = symbols(formatted);
    assert_eq!(outline[0]["kind"], 23);
    assert_eq!(outline[0]["children"][1]["name"], "lon");
}

/// Completion labels where `‸` marks the cursor. Files with routines hold `||`, so they
/// cannot use the `|` marker that `labels` takes.
fn store_labels(marked: &str) -> Vec<String> {
    let offset = marked.find('‸').expect("marker");
    let line = marked[..offset].matches('\n').count();
    let col = marked[..offset]
        .rsplit('\n')
        .next()
        .unwrap()
        .chars()
        .count();
    let source = marked.replacen('‸', "", 1);
    complete(&source, line, col)
        .into_iter()
        .map(|entry| entry.label)
        .collect()
}
/// Hover text where `‸` marks the cursor.
fn hover_at(marked: &str) -> String {
    let offset = marked.find('‸').expect("marker");
    let source = marked.replacen('‸', "", 1);
    let line = marked[..offset].matches('\n').count();
    let col = marked[..offset]
        .rsplit('\n')
        .next()
        .unwrap()
        .chars()
        .count();
    let found = hover(&source, None, &json!({"line": line, "character": col}));
    found["contents"]["value"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// The store example's files joined into one document, without their imports of each other.
static STORE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let files = [
        include_str!("../../../../examples/store/types.udb"),
        include_str!("../../../../examples/store/access.udb"),
        include_str!("../../../../examples/store/models.udb"),
        include_str!("../../../../examples/store/storage.udb"),
        include_str!("../../../../examples/store/logic.udb"),
        include_str!("../../../../examples/store/schema.udb"),
    ];
    let mut text = String::from("import { objectId } from \"udb:crypto\"\n");
    for line in files.iter().flat_map(|f| f.lines()) {
        if !line.starts_with("import ") {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
});
const STORE_MODELS: &str = include_str!("../../../../examples/store/models.udb");

#[test]
fn routines_and_generators_get_hover_completion_definition_and_outline() {
    let marked = |at: &str, offset: usize| {
        let i = STORE.find(at).unwrap_or_else(|| panic!("{at}")) + offset;
        format!("{}‸{}", &STORE[..i], &STORE[i..])
    };
    // Fields, wherever they are named; the routine's own names; keywords; generator settings.
    let cases = [
        (
            "  id        Int          @id",
            3,
            "field of model `Customer`",
        ),
        ("@@index([categoryId]", 10, "categoryId  Int"),
        (
            "(item) => item.qty * item.unitPrice",
            15,
            "field of model `OrderItem`",
        ),
        ("new.stock - old.stock", 6, "field of model `Product`"),
        ("order.status != ", 7, "status     OrderStatus"),
        (
            "  let order = findOne",
            7,
            "a row of `Order`, in `payOrder`",
        ),
        ("fn orderTotal", 5, "fn orderTotal(orderId: Int): Int"),
        (
            "total: orderTotal(orderId)",
            9,
            "fn orderTotal(orderId: Int): Int",
        ),
        // A lambda's row is a row of the model its call is about.
        ("each(items, (item) =>", 14, "a row of `OrderItem`"),
        (
            "(product) => { stock: product.stock - ",
            2,
            "a row of `Product`",
        ),
        (
            "@trigger(after, [update], on: Product, when:",
            2,
            "once per changed row",
        ),
        ("@action\nfn signIn", 2, "a routine a client runs"),
        (
            "fn signOut",
            4,
            "@action(in: store) fn signOut(token: Text)",
        ),
        (
            "set(SessionCache",
            1,
            "writes the whole row of a redis model",
        ),
        ("afterCommit(() => set", 3, "after the database commits"),
        ("fn restock", 1, "One that returns a value is a function"),
        (
            "  output   \"./typescript\"",
            3,
            "relative to this schema file",
        ),
        ("generator go", 11, "datasources \"store\""),
        ("raise(\"no such order\")", 2, "rolls back"),
        ("@@vectorIndex", 3, "Nearest-neighbour index"),
    ];
    for (at, offset, expected) in cases {
        let text = hover_at(&marked(at, offset));
        assert!(text.contains(expected), "{at}: {text}");
    }

    // After `new.`, `row.` and `Model.`: that model's scalar fields; after `insert`: models.
    let fields = store_labels(&marked("productId: new.id", 15));
    has(&fields, &["id", "stock", "updatedAt"]);
    assert!(
        !fields.contains(&"category".to_string()),
        "a relation is not a value: {fields:?}"
    );
    has(
        &store_labels(&marked("item.productId }", 5)),
        &["qty", "unitPrice"],
    );
    has(
        &store_labels(&marked("(order) => order.total", 17)),
        &["customerId", "total"],
    );
    has(
        &store_labels(&marked("insert(StockEvent", 7)),
        &["StockEvent", "Product"],
    );
    // Anywhere else in a body: statements, the function forms, built-ins, routines,
    // variables, models.
    let body = store_labels(&marked(
        "  update(Order, { id: orderId }, { status: \"paid\" })",
        2,
    ));
    has(
        &body,
        &[
            "let",
            "raise",
            "findOne",
            "findMany",
            "each",
            "batch",
            "chunk",
            "afterCommit",
            "count",
            "coalesce",
            "orderTotal",
            "restock",
            "order",
            "item",
            "Product",
        ],
    );
    has(
        &store_labels(&marked("  output   \"./typescript\"", 2)),
        &["provider", "output", "package", "adapters", "datasources"],
    );

    let nothing = definition(
        &STORE,
        &json!("file:///s.udb"),
        &json!({"line": 0, "character": 0}),
    );
    assert_eq!(nothing, Json::Null);
    let call = STORE.find("total: orderTotal(orderId)").unwrap() + 9;
    let line = STORE[..call].matches('\n').count();
    let col = STORE[..call].rsplit('\n').next().unwrap().chars().count();
    let found = definition(
        &STORE,
        &json!("file:///s.udb"),
        &json!({"line": line, "character": col}),
    );
    let declared = STORE[..STORE.find("fn orderTotal").unwrap()]
        .matches('\n')
        .count();
    assert_eq!(found["range"]["start"]["line"], declared);

    let names: Vec<String> = symbols(&STORE)
        .as_array()
        .unwrap()
        .iter()
        .map(|s| format!("{}:{}", s["kind"], s["name"].as_str().unwrap()))
        .collect();
    for wanted in [
        "5:Product",
        "12:orderTotal",
        "12:payOrder",
        "12:auditStock",
        "2:typescript",
        "2:go",
    ] {
        assert!(
            names.contains(&wanted.to_string()),
            "{wanted} not in {names:?}"
        );
    }
}

#[test]
fn imported_names_hover_jump_and_complete_across_files() {
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    std::fs::create_dir(&lib).unwrap();
    std::fs::write(
        lib.join("billing.udb"),
        "type Money {\n  amount Int\n}\nmodel Account {\n  id Int @id\n  balance Money\n}\nfn cents(amount: Int): Int {\n  return amount * 100\n}\n",
    )
    .unwrap();
    let main = dir.path().join("main.udb");
    let source = "import { Money, cents } from \"./lib/billing.udb\"\nimport { nanoid } from \"udb:crypto\"\nmodel Order {\n  id Text @id @default(nanoid())\n  total Money\n}\nfn charge(amount: Int): Int {\n  return cents(amount)\n}\n";
    std::fs::write(&main, source).unwrap();
    let uri = format!("file://{}", main.display().to_string().replace(' ', "%20"));
    let at = |needle: &str, offset: usize| {
        let i = source.find(needle).unwrap() + offset;
        let line = source[..i].matches('\n').count();
        let character = source[..i].rsplit('\n').next().unwrap().chars().count();
        (line, character)
    };
    let hover_text = |needle: &str, offset: usize| {
        let (line, character) = at(needle, offset);
        hover(
            source,
            Some(&uri),
            &json!({"line": line, "character": character}),
        )["contents"]["value"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    assert!(
        hover_text("  total Money", 9)
            .contains("```udb\ntype Money {\n  amount Int\n}\n```\ntype with 1 field: a JSON value the database checks\n\nfrom \"./lib/billing.udb\"")
    );
    assert!(hover_text("return cents", 8).contains("fn cents(amount: Int): Int"));
    assert!(hover_text("@default(nanoid", 10).contains("from \"udb:crypto\""));

    let (line, character) = at("return cents", 8);
    let found = definition(
        source,
        &json!(uri),
        &json!({"line": line, "character": character}),
    );
    assert!(
        found["uri"].as_str().unwrap().ends_with("/lib/billing.udb"),
        "{found}"
    );
    assert_eq!(found["range"]["start"]["line"], 7);
    // A built-in plugin has no file to open.
    let (line, character) = at("@default(nanoid", 10);
    assert_eq!(
        definition(
            source,
            &json!(uri),
            &json!({"line": line, "character": character})
        ),
        Json::Null
    );

    // Inside the braces: what the file declares and the import does not name yet.
    let (line, col) = at("import { Money", 9);
    let names: Vec<String> = complete_in(source, file_path(&uri), line, col)
        .into_iter()
        .map(|e| e.label)
        .collect();
    assert_eq!(names, ["Account"]);
    // Diagnostics read the import from disk; a missing name is an error at the import.
    assert_eq!(diagnostics(source, Some(&uri)), json!([]));
    let wrong = source.replace("Money, cents", "Money, nothing");
    assert!(
        diagnostics(&wrong, Some(&uri))[0]["message"]
            .as_str()
            .unwrap()
            .contains("`nothing` is not declared")
    );
}

#[test]
fn navigation_resolves_fields_types_routines_and_calls() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("types.udb"),
        "type Address {\n  street Text\n  city Text\n}\nenum Tier {\n  standard\n  gold\n}\n",
    )
    .unwrap();
    let main = dir.path().join("main.udb");
    let source = "import { Address, Tier } from \"./types.udb\"\n\nmodel Customer {\n  id Int @id\n  tier Tier @default(standard)\n  address Address\n  orders Order[]\n}\n\nmodel Category {\n  id Int @id\n  parentId Int?\n  parent Category? @relation(\"tree\", fields: [parentId], references: [id], onDelete: SetNull)\n  children Category[] @relation(\"tree\")\n  @@index([parentId], name: \"by_parent\")\n}\n\nmodel Order {\n  id Int @id\n  customerId Int\n  total Int\n  customer Customer @relation(fields: [customerId], references: [id], onDelete: Cascade)\n}\n\nfunction orderTotal(orderId: Int): Int {\n  let order = one(Order where id == orderId)\n  if (order == null) {\n    return 0\n  }\n  return order.total + double(orderId)\n}\n\nfunction double(n: Int): Int {\n  return n * 2\n}\n\nprocedure settle(orderId: Int) {\n  update Order set { total: orderTotal(orderId) } where id == orderId\n}\n\ntrigger keep after update on Order {\n  update Customer set { tier: \"gold\" } where id == new.customerId\n}\n";
    std::fs::write(&main, source).unwrap();
    let uri = json!(format!("file://{}", main.display()));
    let document = Document::new(source).at(file_path(uri.as_str().unwrap()));
    // The cursor `offset` characters into the n-th occurrence of `needle`.
    let at = |needle: &str, n: usize, offset: usize| {
        let i = source
            .match_indices(needle)
            .nth(n)
            .unwrap_or_else(|| panic!("{needle}"))
            .0
            + offset;
        let line = source[..i].matches('\n').count();
        (
            line,
            source[..i].rsplit('\n').next().unwrap().chars().count(),
        )
    };
    let line_of = |json: &Json| json["range"]["start"]["line"].as_u64().unwrap() as usize;
    let decl_line = |needle: &str| source[..source.find(needle).unwrap()].matches('\n').count();
    let def = |needle: &str, n: usize, offset: usize| {
        let (l, c) = at(needle, n, offset);
        navigate::definition(&document, &uri, l, c)
    };

    // Field names, wherever they are named, go to the field.
    assert_eq!(
        line_of(&def("fields: [parentId]", 0, 10)),
        decl_line("  parentId Int?")
    );
    assert_eq!(
        line_of(&def("@@index([parentId]", 0, 10)),
        decl_line("  parentId Int?")
    );
    // `references:` names fields of the related model.
    assert_eq!(
        line_of(&def("references: [id], onDelete: Cascade", 0, 13)),
        decl_line("model Customer {\n  id") + 1
    );
    assert_eq!(line_of(&def("order.total", 0, 7)), decl_line("  total Int"));
    assert_eq!(
        line_of(&def("where id == new.customerId", 0, 17)),
        decl_line("  customerId Int")
    );
    // A bare name in a query is a field of the queried model; a variable wins over it.
    assert_eq!(
        line_of(&def("where id == orderId)", 0, 6)),
        decl_line("model Order {\n  id") + 1
    );
    assert_eq!(
        line_of(&def("where id == orderId)", 0, 13)),
        decl_line("function orderTotal")
    );
    assert_eq!(
        line_of(&def("set { total:", 0, 7)),
        decl_line("  total Int")
    );
    // Types, routines and enum values; imported names open their file.
    assert_eq!(
        line_of(&def("children Category[]", 0, 10)),
        decl_line("model Category {")
    );
    assert_eq!(
        line_of(&def("double(orderId)", 0, 2)),
        decl_line("function double")
    );
    let address = def("  address Address", 0, 11);
    assert!(
        address["uri"].as_str().unwrap().ends_with("/types.udb") && line_of(&address) == 0,
        "{address}"
    );
    let value = def("@default(standard)", 0, 10);
    assert!(
        value["uri"].as_str().unwrap().ends_with("/types.udb") && line_of(&value) == 5,
        "{value}"
    );

    // Type definition: a field's type, a row variable's model, a function's result.
    let (l, c) = at("  children Category[]", 0, 3);
    assert_eq!(
        line_of(&navigate::type_definition(&document, &uri, l, c)),
        decl_line("model Category {")
    );
    let (l, c) = at("  address Address", 0, 3);
    assert!(
        navigate::type_definition(&document, &uri, l, c)["uri"]
            .as_str()
            .unwrap()
            .ends_with("/types.udb")
    );
    let (l, c) = at("order.total", 0, 2);
    assert_eq!(
        line_of(&navigate::type_definition(&document, &uri, l, c)),
        decl_line("model Order {")
    );

    // References: every place that names `Order.total`, with and without its declaration.
    let (l, c) = at("  total Int", 0, 3);
    let lines =
        |found: Json| -> Vec<usize> { found.as_array().unwrap().iter().map(line_of).collect() };
    assert_eq!(
        lines(navigate::references(&document, &uri, l, c, true)),
        [
            decl_line("order.total"),
            decl_line("set { total:"),
            decl_line("  total Int")
        ]
    );
    assert_eq!(
        lines(navigate::references(&document, &uri, l, c, false)).len(),
        2
    );
    // Implementation of a model: its triggers.
    let (l, c) = at("model Order {", 0, 7);
    assert_eq!(
        lines(navigate::implementation(&document, &uri, l, c)),
        [decl_line("trigger keep")]
    );

    // Call hierarchy: orderTotal calls double, and settle calls orderTotal.
    let (l, c) = at("function orderTotal", 0, 10);
    let item = navigate::prepare_call_hierarchy(&document, &uri, l, c);
    assert_eq!(item[0]["name"], "orderTotal");
    let outgoing = navigate::outgoing_calls(&document, &uri, "orderTotal");
    assert_eq!(outgoing[0]["to"]["name"], "double");
    let incoming = navigate::incoming_calls(&document, &uri, "orderTotal");
    assert_eq!(incoming[0]["from"]["name"], "settle");
}

/// Line and column of the `‸` marker, and the text without it.
fn at_marker(marked: &str) -> (String, usize, usize) {
    let offset = marked.find('‸').expect("marker");
    let line = marked[..offset].matches('\n').count();
    let col = marked[..offset]
        .rsplit('\n')
        .next()
        .unwrap()
        .chars()
        .count();
    (marked.replacen('‸', "", 1), line, col)
}

#[test]
fn defaults_complete_by_the_field_type_and_imports_count() {
    let labels = |marked: &str, path: Option<&str>| {
        let (source, line, col) = at_marker(marked);
        let path = path.map(|p| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(p));
        complete_in(&source, path, line, col)
            .into_iter()
            .map(|e| e.label)
            .collect::<Vec<_>>()
    };
    let schema = |field: &str| {
        format!(
            "import {{ objectId }} from \"udb:crypto\"\nenum Tier {{\n  basic\n  gold\n}}\nfunction stamp(): Timestamp {{\n  return now()\n}}\nmodel A {{\n  id Int @id\n  {field}\n}}"
        )
    };
    // Only what fits: an enum's values, a timestamp's now() and functions returning one,
    // a text literal and Text functions, imported or declared here.
    assert_eq!(
        labels(&schema("t Tier @default(‸)"), None),
        ["basic", "gold"]
    );
    assert_eq!(
        labels(&schema("t Tier @default(go‸)"), None),
        ["basic", "gold"]
    );
    assert_eq!(
        labels(&schema("at Timestamp @default(‸)"), None),
        ["now()", "stamp()"]
    );
    assert_eq!(
        labels(&schema("ref Text @default(‸)"), None),
        ["\"\"", "objectId()"]
    );
    assert_eq!(
        labels(&schema("ok Bool @default(‸)"), None),
        ["true", "false"]
    );
    assert_eq!(labels(&schema("n Int @default(‸)"), None), ["0"]);
    assert_eq!(labels(&schema("u Uuid @default(‸)"), None), ["uuid()"]);

    // An enum imported from a file, and imported names in type position.
    let store = "../../examples/store/models.udb";
    let tier = STORE_MODELS.replace("@default(standard)", "@default(‸)");
    assert_eq!(labels(&tier, Some(store)), ["standard", "gold"]);
    let typed = STORE_MODELS.replacen("  address   Address", "  address   Ad‸", 1);
    let found = labels(&typed, Some(store));
    for name in [
        "Address",
        "Specs",
        "OrderStatus",
        "Tier",
        "Customer",
        "Text",
    ] {
        assert!(found.iter().any(|l| l == name), "{name}: {found:?}");
    }
}

#[test]
fn triple_slash_comments_document_what_they_sit_on() {
    let source = "/// People who buy.\nmodel User {\n  id Int @id\n  /// Where receipts go.\n  /// Unique per user.\n  email Text @unique\n  tier Tier /// Billing level.\n  // not documentation\n  name Text\n}\n\nenum Tier {\n  /// Pays nothing.\n  free\n  paid\n}\n";
    let hover_at = |word: &str, nth: usize| {
        let offset = source.match_indices(word).nth(nth).unwrap().0 + 1;
        let line = source[..offset].matches('\n').count();
        let col = source[..offset]
            .rsplit('\n')
            .next()
            .unwrap()
            .chars()
            .count();
        let found = hover(source, None, &json!({"line": line, "character": col}));
        found["contents"]["value"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    assert!(hover_at("email", 0).contains("Where receipts go.\nUnique per user."));
    // The comment is documentation, not part of the declaration shown.
    let tier = hover_at("tier", 0);
    assert!(
        tier.contains("Billing level.") && !tier.contains("tier Tier ///"),
        "{tier}"
    );
    assert!(!hover_at("name", 0).contains("not documentation"));
    assert!(hover_at("User", 0).contains("People who buy."));
    assert!(
        hover_at("free", 0).contains("value of enum `Tier`")
            && hover_at("free", 0).contains("Pays nothing.")
    );
    assert!(!hover_at("paid", 0).contains("Pays nothing."));

    // From a plugin: its functions are documented with `///`.
    let plugin =
        "import { nanoid } from \"udb:crypto\"\nmodel A {\n  id Text @id @default(nanoid())\n}\n";
    let offset = plugin.find("{ nanoid").unwrap() + 3;
    let found = hover(plugin, None, &json!({"line": 0, "character": offset}));
    assert!(
        found["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("21 characters")
    );
}

#[test]
fn a_file_that_parses_gets_warnings_and_hints() {
    let messages = |source: &str| {
        diagnostics(source, None)
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["severity"].as_u64().unwrap(),
                    d["message"].as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>()
    };
    let source = "import { nanoid, objectId } from \"udb:crypto\"\nmodel U {\n  id Text @id @default(objectId())\n  posts P[]\n}\nmodel P {\n  id Int @id\n  uId Text\n  u U @relation(fields: [uId], references: [id])\n}\nmodel F {\n  a Text\n  b Text\n  x U @edge(from, fields: [a], references: [id])\n  y U @edge(to, fields: [b], references: [id])\n  @@id([a, b])\n}\n";
    let found = messages(source);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found[0].0 == 2 && found[0].1.contains("`nanoid` is imported but not used"));
    // A root file imports from other files to include them: nothing there is "unused".
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/store/schema.udb");
    let root = root.canonicalize().unwrap();
    let uri = format!("file://{}", root.display());
    let text = std::fs::read_to_string(&root).unwrap();
    let flagged = diagnostics(&text, Some(&uri));
    assert!(
        !flagged.to_string().contains("imported but not used"),
        "{flagged}"
    );
    assert!(found[1].0 == 3 && found[1].1.contains("add @@index([uId])"));
    assert!(found[2].0 == 4 && found[2].1.contains("no model walks `F`"));
    // Each goes away once it is dealt with: the composite key covers `a`.
    let fixed = source
        .replace("nanoid, ", "")
        .replace("  u U @relation", "  @@index([uId])\n  u U @relation")
        .replace("  posts P[]", "  posts P[]\n  out U[] @edge(F.y)");
    assert_eq!(messages(&fixed), [], "{fixed}");
    // The example has none.
    assert_eq!(
        messages(
            STORE
                .replace("from \"./types.udb\"", "from \"udb:crypto\"")
                .as_str()
        )
        .iter()
        .filter(|m| m.0 > 2)
        .count(),
        0
    );
}

const ACCESS: &str = r#"role customer
role staff
role admin inherits staff

/// Set by the app for each request.
auth {
  userId Int
}

model Order {
  id         Int  @id
  customerId Int
  note       Text @deny(read, customer)
  @@allow(read, customer, where: customerId == auth.userId)
}

policy staffOrders on Order {
  roles staff
  allow all
}
"#;

fn access_labels(marked: &str) -> Vec<String> {
    let (source, line, col) = at_marker(marked);
    complete(&source, line, col)
        .into_iter()
        .map(|e| e.label)
        .collect()
}

#[test]
fn roles_auth_and_rules_complete_hover_jump_and_format() {
    parse(ACCESS).unwrap();
    let with = |from: &str, to: &str| ACCESS.replacen(from, to, 1);
    // Top level: the access keywords; `inherits` and `on` know what follows them.
    has(
        &access_labels(&with("model Order", "‸\nmodel Order")),
        &["role", "auth", "policy", "model"],
    );
    has(
        &access_labels(&with("inherits staff", "inherits ‸")),
        &["customer", "staff", "admin"],
    );
    has(
        &access_labels(&with(
            "policy staffOrders on Order",
            "policy staffOrders on ‸",
        )),
        &["Order"],
    );
    // In `auth from Model {`: `role` starts a line, and the model's columns follow `=`.
    let user = "model User {\n  id   Int  @id\n  kind Text\n}\n\nauth from User {\n";
    has(
        &access_labels(&format!("{user}  userId = ‸\n}}\n")),
        &["id", "kind"],
    );
    assert_eq!(access_labels(&format!("{user}  ‸\n}}\n")), ["role"]);
    // The formatter aligns the `=` of its lines and is stable.
    let written = format!("{user}  userId = id\n  role = kind\n}}\n");
    let formatted = crate::format(&written).unwrap();
    assert!(
        formatted.contains("auth from User {\n  userId = id\n  role   = kind\n}"),
        "{formatted}"
    );
    assert_eq!(crate::format(&formatted).unwrap(), formatted);
    // In `@@allow(`: operations, then roles, then `where`/`check`, then the condition.
    let allow = |rest: &str| {
        access_labels(&with(
            "@@allow(read, customer, where: customerId == auth.userId)",
            rest,
        ))
    };
    has(
        &allow("@@allow(‸"),
        &["read", "create", "update", "delete", "all"],
    );
    has(&allow("@@allow(read, ‸"), &["customer", "staff", "admin"]);
    has(&allow("@@allow(read, customer, ‸"), &["where", "check"]);
    has(
        &allow("@@allow(read, customer, where: ‸"),
        &["customerId", "auth"],
    );
    assert_eq!(
        allow("@@allow(read, customer, where: customerId == auth.‸"),
        ["userId"]
    );
    // `@deny(` offers what a column can be denied.
    assert_eq!(
        access_labels(&with("@deny(read, customer)", "@deny(‸")),
        ["read", "update"]
    );
    // A policy block: its keys, then what each takes.
    has(
        &access_labels(&with("  allow all\n", "  allow all\n  ‸\n")),
        &["where", "check"],
    );
    assert!(
        !access_labels(&with("  allow all\n", "  allow all\n  ‸\n")).contains(&"roles".to_string())
    );
    has(
        &access_labels(&with("roles staff", "roles ‸")),
        &["customer", "staff"],
    );
    has(
        &access_labels(&with("allow all", "allow ‸")),
        &["read", "all"],
    );
    // In `auth`: scalar types.
    has(
        &access_labels(&with("userId Int", "userId ‸")),
        &["Int", "Uuid", "Text"],
    );

    // Hover: a role where it is used, with its `///` docs; the auth block.
    assert!(hover_at(&with("roles staff", "roles st‸aff")).contains("role staff"));
    assert!(hover_at(&with("auth.userId)", "au‸th.userId)")).contains("values the client sets"));
    assert!(hover_at(&with("@@allow(", "@@al‸low(")).contains("row-level security"));

    // Definition: a role used in a rule leads to its declaration.
    let (source, line, col) = at_marker(&with("roles staff", "roles st‸aff"));
    let found = definition(
        &source,
        &Json::Null,
        &json!({"line": line, "character": col}),
    );
    assert_eq!(found["range"]["start"]["line"], 1, "{found}");

    // Outline: roles, auth and policies are listed.
    let outline = symbols(ACCESS).to_string();
    for name in ["\"customer\"", "\"admin\"", "\"auth\"", "\"staffOrders\""] {
        assert!(outline.contains(name), "{name}: {outline}");
    }

    // Formatting: role lines stay together, the auth block aligns, the policy keeps its lines.
    let messy = "role  customer\n\n\nrole staff\nrole admin inherits   staff ,customer\nauth {\nuserId Int\n  region   Text?\n}\nmodel Order {\n  id Int @id\n  customerId Int\n  @@allow( read,customer , where:customerId==auth.userId )\n}\npolicy p on Order {\nroles   staff\n   allow read ,update\nwhere id>1\n}\n";
    let formatted = format(messy).unwrap();
    assert_eq!(
        formatted,
        "role customer\nrole staff\nrole admin inherits staff, customer\n\nauth {\n  userId Int\n  region Text?\n}\n\nmodel Order {\n  id         Int @id\n  customerId Int\n  @@allow(read, customer, where: customerId == auth.userId)\n}\n\npolicy p on Order {\n  roles staff\n  allow read, update\n  where id > 1\n}\n"
    );
    assert_eq!(format(&formatted).unwrap(), formatted);
}

/// After `model Name in`, the file's datasources are offered; a model asking for what its
/// datasource cannot do is flagged at the model.
#[test]
fn a_model_is_placed_in_a_datasource_and_checked_against_it() {
    let source = "datasource main {\n  provider \"postgresql\"\n}\ndatasource cache {\n  provider \"redis\"\n}\nmodel A in main {\n  id Int @id\n}\nmodel S in cache {\n  id Int @id\n  @@tenant\n}\n";
    assert_eq!(
        labels(&source.replace("model S in cache", "model S in |")),
        ["main", "cache"]
    );
    has(
        &labels(&source.replace("  @@tenant", "  @@|")),
        &["ttl", "paging"],
    );
    assert_eq!(
        diagnostics(
            &source.replace(
                "  @@tenant",
                "  @@index([id])\n  @@paging(cursor, offset, max: 20)"
            ),
            None
        ),
        json!([])
    );
    let found = diagnostics(source, None);
    assert_eq!(
        found[0]["message"],
        "model `S`: @@tenant is not supported on datasource `cache` (redis)"
    );
    assert_eq!(found[0]["range"]["start"]["line"], 9);
    assert_eq!(
        diagnostics(&source.replace("  @@tenant", "  @@ttl(30)"), None),
        json!([])
    );
}

#[test]
fn hover_and_completion_show_declarations_and_documented_builtins() {
    let source = "enum Tier {\n  free // cheap\n  gold\n}\n\n/// What a customer buys.\nmodel Order {\n  id Int @id\n  total Int // cents\n  tier Tier\n}\n\ndatasource db {\n  provider \"postgresql\"\n  url env(\"DATABASE_URL\")\n}\n\nfunction orderTotal(orderId: Int): Int {\n  let total = sum(Order.total where Order.id == orderId)\n  return coalesce(total, 0)\n}\n";
    let mark = |needle: &str, offset: usize| {
        let i = source.find(needle).unwrap() + offset;
        format!("{}‸{}", &source[..i], &source[i..])
    };
    // A model reads as declared, its comments left out, and its `///` documentation after.
    let order = hover_at(&mark("  tier Tier", 8));
    assert_eq!(
        order, "```udb\nenum Tier {\n  free\n  gold\n}\n```\nenum with 2 values",
        "{order}"
    );
    let order = hover_at(&mark("Order.total", 2));
    assert!(
        order.starts_with(
            "```udb\nmodel Order {\n  id Int @id\n  total Int\n  tier Tier\n}\n```\nmodel with 3 fields"
        ) && order.ends_with("What a customer buys."),
        "{order}"
    );
    // Built-in functions show their signature as code, then an example.
    let sum = hover_at(&mark("sum(", 1));
    assert!(
        sum.starts_with(
            "```udb\nsum(Model, { field: value }, (row) => row.field)\n```\nthe sum over"
        ) && sum.contains("**Example**\n```udb\nlet total = sum("),
        "{sum}"
    );
    let env = hover_at(&mark("env(", 1));
    assert!(
        env.starts_with("```udb\nenv(\"NAME\")\n```") && env.contains("**Example**"),
        "{env}"
    );

    // Completion: the same text as documentation, and a one-line detail.
    let at = source.find("  return").unwrap() + 2;
    let line = source[..at].matches('\n').count();
    let items = completion(source, None, &json!({"line": line, "character": 2}), true);
    let item = |label: &str| {
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["label"] == label)
            .unwrap_or_else(|| panic!("{label}: {items}"))
            .clone()
    };
    assert_eq!(
        item("sum")["detail"],
        "sum(Model, { field: value }, (row) => row.field)"
    );
    assert!(
        item("sum")["documentation"]["value"]
            .as_str()
            .unwrap()
            .contains("**Example**")
    );
    assert_eq!(item("Order")["detail"], "model Order");
    assert!(
        item("Order")["documentation"]["value"]
            .as_str()
            .unwrap()
            .starts_with("```udb\nmodel Order {")
    );
    assert_eq!(
        item("orderTotal")["detail"],
        "function orderTotal(orderId: Int): Int"
    );

    // A long model ends in `…` before its closing brace.
    let fields: String = (0..40).map(|i| format!("  f{i} Int\n")).collect();
    let long = format!("model Big {{\n  id Int @id\n{fields}}}\n");
    let shown = hover_at(&format!("model B‸{}", &long["model B".len()..]));
    assert!(
        shown.contains("  f19 Int\n  …\n}\n```") && !shown.contains("f20"),
        "{shown}"
    );
}

/// The keyword forms parse and are flagged as deprecated, each at its own word; the
/// function forms are not flagged.
#[test]
fn keyword_forms_are_deprecation_warnings_and_function_forms_are_not() {
    let models = "model Order {\n  id Int @id\n  total Int\n}\n";
    let old = format!(
        "{models}function total(key: Int): Int {{\n  let order = one(Order where id == key)\n  return coalesce(sum(Order.total where Order.id == key), order.total)\n}}\nprocedure clear(id: Int) {{\n  for (o in Order where Order.id == id) {{\n    update Order set {{ total: 0 }} where Order.id == o.id\n  }}\n  for (i in 0..id) {{\n    delete Order where Order.id == i\n  }}\n  if (id < 0) {{\n    raise \"no\"\n  }}\n}}\ntrigger t before insert on Order {{\n  new.total = 0\n}}\n"
    );
    let found = diagnostics(&old, None);
    let found = found.as_array().unwrap();
    let at: Vec<(u64, String)> = found
        .iter()
        .map(|d| {
            assert_eq!(
                (&d["severity"], &d["tags"]),
                (&json!(2), &json!([2])),
                "{d}"
            );
            let message = d["message"].as_str().unwrap();
            let word = message.split('`').nth(1).unwrap().to_string();
            (d["range"]["start"]["line"].as_u64().unwrap(), word)
        })
        .collect();
    let expected = [
        (4, "function"),
        (5, "one"),
        (5, "where"),
        (6, "where"),
        (8, "procedure"),
        (9, "for"),
        (9, "where"),
        (10, "update"),
        (10, "where"),
        (13, "delete"),
        (13, "where"),
        (16, "raise"),
        (19, "trigger"),
    ];
    let expected: Vec<(u64, String)> = expected.iter().map(|(l, w)| (*l, w.to_string())).collect();
    assert_eq!(at, expected);

    let new = format!(
        "{models}fn total(id: Int): Int {{\n  let order = findOne(Order, {{ id: id }})\n  return coalesce(sum(Order, {{ id: id }}, (o) => o.total), order.total)\n}}\nfn clear(id: Int) {{\n  each(findMany(Order, {{ id: id }}), (o) => {{\n    update(Order, {{ id: o.id }}, {{ total: 0 }})\n  }})\n  for (i in 0..id) {{\n    delete(Order, {{ id: i }})\n  }}\n  if (id < 0) {{\n    raise(\"no\")\n  }}\n}}\n@trigger(before, [insert], on: Order)\nfn t(new: Order?) {{\n  new.total = 0\n}}\n"
    );
    assert_eq!(diagnostics(&new, None), json!([]));
    // An error in a function form is a diagnostic at its place.
    let wrong = new.replace(
        "delete(Order, { id: i })",
        "batch(findMany(Order), (o) => {\n    })",
    );
    let found = diagnostics(&wrong, None);
    assert_eq!(
        (&found[0]["severity"], &found[0]["range"]["start"]["line"]),
        (&json!(1), &json!(13))
    );
    assert!(
        found[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("`batch` needs a datasource")
    );
}

/// Formatting lays the function forms out and keeps their meaning.
#[test]
fn function_forms_format_to_themselves() {
    let source = include_str!("../../../../examples/store/logic.udb");
    let routines = &source[source.find("// The total of an order").unwrap()..];
    let crowded = routines
        .replace("\n  ", "\n      ")
        .replace(" => ", "=>")
        .replace(", {", ",{");
    assert_ne!(crowded, routines);
    for text in [routines, crowded.as_str()] {
        let tidy: Vec<String> = text.split("\n\n").map(format_routine).collect();
        assert_eq!(tidy.join("\n\n"), routines.trim_end());
    }
}
