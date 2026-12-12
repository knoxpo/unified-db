# Editor support for `.udb` schema files

Experimental. Highlighting, completion, hover, go to definition, outline, diagnostics
and formatting for the [schema language](../specs/schema-language.md) in VS Code and Zed.

All language behaviour is the Rust language server built into the database binary:

```sh
udb lsp      # Language Server Protocol on standard input and output
```

It checks files with the same parser as `udb validate` and formats with the
same code as `udb format`, so an editor cannot disagree with the command
line. The packages here only colour text and start that command.

| Directory | What it is |
| --- | --- |
| `tree-sitter-udb/` | Tree-sitter grammar and highlight queries (used by Zed; usable by Neovim and Helix) |
| `zed/` | Zed extension: language configuration, queries, launcher compiled to WebAssembly |
| `vscode/` | VS Code extension: TextMate grammar, language configuration, launcher (also loads in Cursor) |
| `icons/` | The `.udb` file icon (`udb.svg`); `vscode/icons/` and `zed/icons/` hold copies, since each package ships its own files |

VS Code shows the icon on `.udb` files with any file icon theme that leaves the language
without one of its own. Zed takes file icons only from the active icon theme, so `zed/dev-install.sh` (needs `jq`)
also writes a copy of each installed icon theme with the `.udb` icon added: pick the one
named like yours with ` + UDB` after it (`icon theme selector: toggle`), such as **Catppuccin
Mocha + UDB**. The copies are generated, not committed; rerun the script after an icon theme
updates. Without another icon theme, pick **Unified DB Icons**.

## What the server does

- **Diagnostics**: the parser's error, at its position. The parser stops at the first
  error, so a file shows one problem at a time. A file that parses gets advice instead: a
  warning on an imported name it never uses, information on foreign key fields no index
  starts with, and a hint on an edge model no model walks.
- **Formatting**: one declaration per line, two-space indentation, at most one blank line;
  comments and declaration order are kept. Field names, types and attributes line up in
  columns within each run of fields (a blank line or an `@@` line starts a new run), as do
  `[key]` lines and generator settings. Routine bodies are re-indented and spaced around
  operators; their line breaks are kept. A file that does not parse is left untouched.
- **Completion**: `model`/`type`/`enum`/`function`/`procedure`/`trigger`/`generator`/`datasource`/`role`/`auth`/`policy`;
  types (scalars, models, types and enums, imported ones included); `@` and `@@` attributes; argument names not yet written;
  field names inside `fields`, `references`, `@@id`, `@@unique`, `@@index` and `@@search`
  lists; in `@edge(`, `from`, `to` and the edge ends a traversal can walk; `onDelete`
  actions, `@@storage` values, fields after `@@partition(range:`, `list:` or `hash:`, `every:`
  periods and fields after `@@shard(key:`. `@default(` offers what fits the field: an enum's values
  (imported enums too), `now()` on a timestamp, `uuid()` on a Uuid, a literal, and functions
  without parameters that return the field's type. In a generator block: `kind`, `provider`,
  `output`, `package`, `adapters`, `datasources`; in a datasource block: `provider`, `version`, `url`, `rules`;
  after `model Name in`, the file's datasources. A model that asks for what its datasource
  does not support is flagged at the model. In `@@allow(` and `@deny(`: operations, then roles, then `where:`/`check:` and the
  model's fields and `auth`, with the `auth` values after `auth.`; the same on a policy
  block's `roles`, `allow`, `where` and `check` lines; roles after `inherits`; models after
  `policy name on`; in `auth from Model {`, `role` at the start of a line and the model's columns
  after `=`. In a routine: statements,
  built-ins, functions and procedures, variables, `new`/`old` in a trigger, models after
  `insert`/`update`/`delete`/`in`, and a model's fields after `new.`, `old.`, a row
  variable or `Model.`. Each item carries a one-line detail (a built-in's signature, a
  model's or routine's first line) and the same documentation hover shows.
- **Hover**: attributes; a field's declaration wherever it is named (in its model, in an
  attribute list, as `Model.field`, `new.field` or `row.field`); models, enums, types and
  the `auth` block as declared, imported ones with the file they come from; a routine's
  signature at its declaration and at calls; a variable and what it holds; generator blocks
  and settings; the routine language's keywords and built-ins, with their signature and an
  example (`sum`, `coalesce`, `env`, …); an enum
  value where it is declared or used; a role and the `auth` block. Each shows its `///` documentation: the `///` lines
  right above the declaration, or a `///` comment at the end of its line.
- **Go to definition** for models, enums, types, routines and generators; **outline** with
  models, enums, types, routines, generators, roles, the `auth` block and policies; a role
  used in a rule leads to its declaration.

Completion, definition and outline work on files that do not currently parse. They find
declarations by line shape, so a model written entirely on one line lists only its first
field.

## Install from this checkout

Three scripts do everything below; run them again after pulling or changing the code:

```sh
./install.sh                       # the udb command (also the editors' language server)
./install.sh --editors             # udb, then both extensions
editors/zed/dev-install.sh         # Zed only; --restart quits and reopens Zed
editors/vscode/dev-install.sh      # VS Code only; add `cursor` to install into Cursor too
```

An installed `udb` older than the checkout rejects newer syntax, and both editors report that
as errors in valid files, because `udb lsp` is their language server.

By hand: put `udb` on `PATH` first (`cargo install --locked --force --path crates/udb --bin udb`).

**VS Code**

```sh
cd editors/vscode
npm install
npx @vscode/vsce package --allow-missing-repository
code --install-extension unified-db-schema-0.1.0.vsix
```

A VS Code started from the Dock may not see your shell's `PATH`; set
`unifiedDb.serverPath` to the absolute path of `udb` in that case.

**Zed**

Zed builds the grammar from a git repository at a commit, so the grammar must be
committed. In `editors/zed/extension.toml` set, under `[grammars.udb]`:

```toml
repository = "file:///absolute/path/to/unified-db"
rev = "<commit that contains editors/tree-sitter-udb>"
```

Then run `zed: install dev extension` and choose `editors/zed`. Zed needs Rust installed
through rustup; it adds the `wasm32-wasip2` target and downloads the WASI SDK itself.

After any grammar or server change, run `editors/zed/dev-install.sh` (add `--restart` to
quit and reopen Zed). It installs `udb`, builds the launcher that starts it, builds the grammar from the working tree
into the extension, checks its queries against it, and pins `rev` to the last commit that
changed the grammar. Doing it by hand: commit the grammar, set `rev` to that commit, and rebuild the extension
(Extensions page, the dev extension's Rebuild button). Zed keeps the grammar it compiled
until then; if the queries name a node the old grammar lacks, the log shows
`failed to load language Unified DB Schema … Invalid node type` and the file is shown as
plain text. After a server change, reinstall `udb` and restart the language server
(`editor: restart language server`).

## Before publishing

Values only the owner can supply. Each is a marked placeholder, none is guessed:

| Value | Where |
| --- | --- |
| Public repository URL | `vscode/package.json` `repository.url`; `zed/extension.toml` `repository` and `[grammars.udb] repository` |
| Grammar commit | `zed/extension.toml` `[grammars.udb] rev` |
| VS Code publisher ID | `vscode/package.json` `publisher` (also remove `"private": true`) |
| Release repository, `owner/repo` | `RELEASE_REPO` in `vscode/extension.js` and `zed/src/lib.rs` |
| Licence | The workspace is `UNLICENSED` and has no licence file. The Zed registry requires an accepted open-source licence file inside `editors/zed/`; the VS Code Marketplace expects one too. |

While `RELEASE_REPO` is empty the launchers never download anything: they use
`unifiedDb.serverPath` (VS Code) or `udb` on `PATH`. When it is set they fetch,
from the repository's latest release, an uncompressed executable named:

```
udb-darwin-arm64    udb-darwin-x64
udb-linux-arm64     udb-linux-x64
udb-win32-x64.exe
```

The download is trusted on HTTPS alone; there is no checksum or signature check yet.

Release steps: tag, build `udb` per platform and attach the files above to the
release, then `npx @vscode/vsce publish` in `vscode/`, and open a pull request adding the
extension to `zed-industries/extensions`.

## Regenerating the grammar

```sh
cargo install tree-sitter-cli --locked
cd editors/tree-sitter-udb
tree-sitter generate && tree-sitter test
```

`zed/languages/udb/highlights.scm` is a copy of `tree-sitter-udb/queries/highlights.scm`.
