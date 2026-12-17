# Editor support

VS Code and Zed get syntax highlighting from their extension and everything else from one language server, `udb lsp`, which is built into the `udb` binary. The server checks files with the parser `udb validate` uses and formats with the code `udb format` uses, so an editor cannot disagree with the command line.

Experimental, like the rest. The extensions are not on the VS Code Marketplace, Open VSX or the Zed extension registry yet. From the release after 0.1.0 on, the VS Code extension is attached to each GitHub release as a `.vsix` (install it with `code --install-extension FILE.vsix`); otherwise both are installed from a checkout.

## What is in `editors/`

| Directory | What it is |
| --- | --- |
| `editors/vscode` | VS Code extension: a TextMate grammar, language configuration and a launcher for `udb lsp`. Also loads in Cursor. |
| `editors/zed` | Zed extension: language configuration, tree-sitter queries and a launcher compiled to WebAssembly. |
| `editors/tree-sitter-udb` | The tree-sitter grammar and highlight queries. Zed uses it; the directory's README says it is usable by Neovim and Helix, and no configuration for those is shipped. |
| `editors/icons` | The `.udb` file icon. Each extension ships its own copy. |

The extensions hold no language logic. They colour text and start `udb lsp`, which speaks the Language Server Protocol on standard input and output.

## Install

Everything is installed from the repository checkout. Run the scripts again after pulling or changing the code.

```sh
./install.sh                       # the udb command, which is also the language server
./install.sh --editors             # udb, then both extensions
editors/vscode/dev-install.sh      # VS Code only; `dev-install.sh code cursor` for Cursor too
editors/zed/dev-install.sh         # Zed only; --restart quits and reopens Zed
```

`install.sh` runs `cargo install --locked --force` for `crates/udb` into `~/.cargo/bin` and warns when that directory is not on `PATH`, or when another `udb` is found first.

Keep the installed `udb` current. An older `udb` rejects newer schema syntax, and both editors then report errors in valid files, because that binary is their language server.

### VS Code

`editors/vscode/dev-install.sh` needs Node with npm. It packages the extension with `vsce` and installs the `.vsix` into each editor command you name (default `code`), then asks you to run "Developer: Reload Window".

By hand:

```sh
cd editors/vscode
npm install
npx @vscode/vsce package --allow-missing-repository
code --install-extension unified-db-schema-0.1.0.vsix
```

The extension finds the server in this order:

1. the `unifiedDb.serverPath` setting, when it is not empty (it must name a file);
2. `udb` on `PATH`;
3. a release download, which is switched off (see below).

If none is found an error message says to install `udb` or set the setting; highlighting still works. A VS Code started from the Dock may not see your shell's `PATH`; set `unifiedDb.serverPath` to the absolute path of `udb` then. The setting is ignored in an untrusted workspace, so a workspace cannot choose the executable until you trust it. Reload the window after changing it.

### Zed

`editors/zed/dev-install.sh` needs Rust through rustup and the tree-sitter CLI (`cargo install tree-sitter-cli`); `jq` is optional. It:

1. installs the current `udb`;
2. builds the launcher into `extension.wasm` (target `wasm32-wasip2`);
3. generates and tests the grammar, builds it from the working tree into `grammars/udb.wasm`, and checks that the queries name only nodes the grammar has;
4. pins `rev` in `extension.toml` to the last commit that changed the grammar;
5. with `jq`, writes a copy of each installed icon theme with the `.udb` icon added;
6. with `--restart`, quits and reopens Zed.

The first time only, link the extension in Zed: run `zed: install dev extension` and choose `editors/zed`.

Zed builds a grammar from a git repository at a commit, so `[grammars.udb]` in `extension.toml` must point `repository` at a checkout (`file:///absolute/path/to/unified-db`) and `rev` at a commit that contains `editors/tree-sitter-udb`. The script as written uses `sed -i ''`, `osascript` and `open -a`, which are macOS forms; on Linux those steps need doing by hand.

Zed takes file icons only from the active icon theme. Pick the generated copy named like your theme with ` + UDB` after it, or **Unified DB Icons** when you use no other icon theme. The copies are generated, not committed; rerun the script after an icon theme updates.

The Zed launcher looks for `udb` on the worktree's `PATH`. There is no setting for the path.

### Release downloads are off

Both launchers contain code to download a `udb` binary from a GitHub release when none is found. It is disabled: `RELEASE_REPO` is empty in `editors/vscode/extension.js` and `editors/zed/src/lib.rs`, so neither touches the network, and no such release exists. If it is ever enabled, the download is trusted on HTTPS alone; there is no checksum or signature check.

## Syntax highlighting

Highlighting works without the `udb` binary.

- **VS Code** uses the TextMate grammar `syntaxes/udb.tmLanguage.json` (scope `source.udb`), with `//` comment toggling, bracket pairing, auto-closing of `{`, `[`, `(` and `"`, and indentation after `{`.
- **Zed** uses the tree-sitter grammar with five query files: highlights, brackets, indents, an outline, and overrides. Two-space soft tabs and `// ` line comments are set for the language.
- `editors/tree-sitter-udb/queries/highlights.scm` marks comments, keywords, types, attributes, properties, functions and built-ins, parameters and variables, strings and escapes, numbers, booleans, constants, operators and punctuation. Zed's copy of that file is identical.

The server does not send semantic tokens; colour comes only from these grammars.

## The language server

`udb lsp` holds documents in memory as the editor sends them (full-document sync). It reads from disk only to resolve a file's imports, and writes nothing. A message larger than 8 MiB is a framing error; a schema source is at most 1 MiB.

These are the capabilities the server announces, which is the complete list:

| Feature | LSP request | What it does |
| --- | --- | --- |
| Diagnostics | `publishDiagnostics` on open and change | The parser's error, or advice when the file parses |
| Completion | `textDocument/completion` | Triggered by `@`, `(`, `[`, `:`, `,` and space |
| Hover | `textDocument/hover` | Declarations, attributes, keywords and built-ins, with `///` documentation |
| Go to definition, declaration | `textDocument/definition`, `declaration` | Where a name is declared, in this file or the imported one |
| Go to type definition | `textDocument/typeDefinition` | The type a name holds |
| Go to implementation | `textDocument/implementation` | A model's triggers |
| Find references | `textDocument/references` | Every place in the document that names the same thing |
| Document highlight | `textDocument/documentHighlight` | The same places, marked as declaration or use |
| Call hierarchy | `prepareCallHierarchy`, `incomingCalls`, `outgoingCalls` | Who calls a routine and what it calls |
| Outline | `textDocument/documentSymbol` | Declarations as a tree |
| Formatting | `textDocument/formatting` | The whole document, as `udb format` |

**Not implemented:** rename, code actions, signature help, semantic tokens, range formatting, workspace symbols, inlay hints. A request the server does not know is answered with "unsupported method".

Diagnostics and formatting need a file that parses. Completion, hover, navigation and the outline read tokens rather than the parse, so they keep working while the file has an error, which is the normal state while typing. They find declarations by line shape, so a model written entirely on one line lists only its first field.

### Diagnostics

- **Errors.** The parser stops at the first error, so a file shows one problem at a time, at its line and column. A file the editor names by path has its imports resolved from disk. This includes the capability errors: a model that asks for what its datasource does not support is flagged at the model.
- **Advice**, only when the file parses:
  - warning: a name imported from a built-in plugin (`udb:…`) that the file never uses;
  - warning, shown as deprecated: the older routine keywords (`function`, `procedure`, `trigger`, `action`), with the `fn` form that replaces each;
  - information: a relation whose foreign-key fields no index starts with, with the `@@index` to add;
  - hint: an edge model that no model walks.

### Completion

- At the top level: `model`, `type`, `enum`, `fn`, `@procedure`, `@trigger`, `@action`, `generator`, `datasource`, `role`, `auth`, `policy`.
- Types: scalars, and the file's models, types and enums, imported ones included.
- `@` and `@@` attributes, and argument names not yet written.
- Field names inside `fields`, `references`, `@@id`, `@@unique`, `@@index` and `@@search` lists; in `@edge(`, the edge ends a traversal can walk; `onDelete` actions; `@@storage` values; fields and periods for `@@partition`; fields after `@@shard(key:`.
- `@default(` offers what fits the field: an enum's values, `now()` on a timestamp, `uuid()` on a Uuid, a literal, and functions without parameters that return the field's type.
- In a generator block: `kind`, `provider`, `output`, `package`, `adapters`, `datasources`. In a datasource block: `provider`, `version`, `url`, `rules`, `outbox`. After `model Name in`: the file's datasources.
- Access rules: in `@@allow(` and `@deny(`, operations, then roles, then `where:` and `check:` with the model's fields and the `auth` values; the same on a policy block's lines; roles after `inherits`; models after `policy name on`.
- In a routine: statements, built-ins, functions and procedures, variables, `new` and `old` in a trigger, models after `insert`, `update`, `delete` and `in`, and a model's fields after `new.`, `old.`, a row variable or `Model.`.

Each item carries a one-line detail and the documentation its hover shows. Snippets with placeholders are sent only to an editor that says it supports them.

### Hover

Attributes; a field's declaration wherever it is named; models, enums, types and the `auth` block as declared (up to 24 lines), imported ones with the file they come from; a routine's signature at its declaration and at calls; a variable and what it holds; generator and datasource settings; the routine language's keywords and built-ins with a signature and an example; enum values; roles.

A declaration's documentation is its `///` comment: the `///` lines right above it, or a `///` comment at the end of its line.

### Navigation

One pass over a document's tokens decides what each name refers to: a model, type, enum, routine or generator; a field of a model or type; an enum value; or a parameter or variable of one routine. Every request is then a lookup.

- **Definition** and **declaration** give the same answer. A name imported from another file leads to that file.
- **Type definition**: a field's model, type or enum; a row variable's model; a function's enum result.
- **Implementation**: on a model, its triggers; on anything else, its declaration.
- **References** and **highlights** cover the open document only. They do not search other files.
- **Call hierarchy**: callers are routines and models whose fields default to the routine (`@default(name())`).

### Outline

Models and types with their fields, enums with their values, routines, generator blocks, roles and policies.

### Formatting

One declaration per line, two-space indentation, at most one blank line between neighbours; comments and declaration order are kept. Field names, types and attributes line up in columns within each run of fields. Routine bodies are re-indented and spaced around operators; their line breaks are kept.

Only spacing changes. The formatter parses its own output and writes it only if it parses to the same schema; a file that does not parse is left untouched. `udb format FILE` does the same from the command line and rewrites the file in place.

## Limits

- One error at a time: the parser stops at the first.
- References, highlights and the call hierarchy do not cross files.
- No rename.
- The extensions are unpublished. `publisher`, the repository URLs and the grammar commit in `editors/vscode/package.json` and `editors/zed/extension.toml` are placeholders, and the workspace has no licence file, which both registries expect.
- Some hover texts in the server are behind the code they describe; see the language pages ([Datasources](/docs/language/datasources)) for what a redis datasource supports.
