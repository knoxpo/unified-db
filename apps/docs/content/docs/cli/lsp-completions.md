# lsp, completions and help

`udb lsp` is the language server editors use for `.udb` files, `udb completions` prints a shell completion script, and `udb help` prints the help of any command. None of them reads a schema file from the command line or connects to a server.

## udb lsp

Serve the Language Server Protocol on stdin and stdout.

### Synopsis

```sh
udb lsp
```

### Description

Serves the Language Server Protocol on standard input and standard output until the client sends `exit`, or standard input closes. It is started by an editor, not by hand. The VS Code and Zed extensions in the repository's `editors/` directory only colour text and start this command; see [editors](/docs/editors).

It checks files with the same parser as [`udb validate`](/docs/cli/validate-format#udb-validate) and formats with the same code as [`udb format`](/docs/cli/validate-format#udb-format), so an editor cannot disagree with the command line. Completion, hover, definitions and the outline work on text that does not parse, which is the normal state while typing.

| Capability | LSP method family |
| --- | --- |
| Diagnostics | published as the document is opened and changed |
| Completion | `textDocument/completion`, triggered by `@`, `(`, `[`, `:`, `,` and space; snippets when the editor supports them |
| Hover | `textDocument/hover` |
| Go to definition, declaration, type definition, implementation | `textDocument/definition` and its siblings |
| References | `textDocument/references` |
| Document highlight | `textDocument/documentHighlight` |
| Call hierarchy | `textDocument/prepareCallHierarchy` |
| Outline | `textDocument/documentSymbol` |
| Formatting | `textDocument/formatting` |

Documents are synchronised whole (`textDocumentSync: 1`): the editor sends the full text on every change.

Any LSP client can run it: configure it to start `udb lsp` for files ending in `.udb`, over stdio. Because the editors run whichever `udb` is on `PATH`, an older `udb` rejects newer schema syntax and the editor shows that as errors. Reinstall `udb` after updating the repository; see [installation](/docs/installation).

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The client ended the session, or standard input closed. |
| `1` | An input or output error. |
| `2` | Usage error. |

### Examples

Started with nothing to read, it prints nothing and exits 0:

```sh
udb lsp < /dev/null
```

### See also

- [Editors](/docs/editors), [`udb validate`](/docs/cli/validate-format#udb-validate)

## udb completions

Print a shell completion script.

### Synopsis

```sh
udb completions bash|zsh|fish
```

### Description

Prints a completion script for the shell on standard output. The script completes commands, subcommands and flags from the same table the help pages are printed from, so the three cannot drift apart. Commands that take a file or a directory also complete paths.

| Argument | Shell |
| --- | --- |
| `bash` | bash, through `complete -F` |
| `zsh` | zsh, as a `#compdef` function |
| `fish` | fish, as `complete -c udb` lines |

`udb completions` with no shell prints the command's help. Start a new shell after installing, and run the command again after updating `udb`, so the script knows the new commands and flags.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The script (or the help) was printed. |
| `2` | Unknown shell. |

### Examples

Install:

```sh
udb completions zsh > "${fpath[1]}/_udb"
udb completions bash > ~/.local/share/bash-completion/completions/udb
udb completions fish > ~/.config/fish/completions/udb.fish
source <(udb completions zsh)       # this session only
```

The first lines of each script:

```sh
udb completions zsh | head -3
```

```text
#compdef udb
# zsh completion for udb. Install: udb completions zsh > "${fpath[1]}/_udb"
_udb() {
```

```sh
udb completions bash | head -3
```

```text
# bash completion for udb. Install: udb completions bash > ~/.local/share/bash-completion/completions/udb
_udb() {
    local cur=${COMP_WORDS[COMP_CWORD]} cmd="" sub="" skip=0 i w words=""
```

```sh
udb completions fish | head -3
```

```text
# fish completion for udb. Install: udb completions fish > ~/.config/fish/completions/udb.fish
complete -c udb -l url -r -d 'Connection URL; else the datasource\'s url env("NAME"), else DATABASE_URL'
complete -c udb -l datasource -r -d 'With several datasources: the one to cover (--url needs it)'
```

An unknown shell (exit 2):

```sh
udb completions tcsh
```

```text
error: unknown completions command 'tcsh' — did you mean 'bash'?
  run `udb --help` for usage
```

### See also

- [`udb help`](#udb-help)

## udb help

Show help for a command.

### Synopsis

```sh
udb help [command [subcommand]]
udb <command> [subcommand] --help
udb --help
udb --version
```

### Description

`udb help` and `udb --help` (or `-h`, or `udb` alone) print the top-level page: the commands, the global options, examples and the exit codes. `udb help COMMAND` prints one command's page: its usage, its subcommands, every flag, examples and notes. A subcommand is named after its command. A command that has subcommands (`migrate`, `outbox`, `cluster`, `completions`) prints its help when it is given none.

`--help` is recognised before the command and directly after the command or subcommand, not deeper in the line. Help goes to standard output.

`-V` or `--version` before the command prints `udb VERSION`.

Help pages and `udb`'s own `error:` line are coloured only when the stream is a terminal, `NO_COLOR` is not set and `TERM` is not `dumb`. Through a pipe they are plain text.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `-h`, `--help` | | | Show help: for `udb`, or for the command it follows directly. |
| `-V`, `--version` | | | Print the version. Before the command only. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The help or version was printed. |
| `2` | No such command. |

### Examples

```sh
udb help push              # the same as: udb push --help
```

```text

  udb push  Make the database match FILE in one transaction

  USAGE
    udb push [FILE] [--accept-data-loss] [--prune]

  FLAGS
    --accept-data-loss    Run a push that can lose data
    --prune               Also drop what the database has and FILE does not
    --no-cluster          Skip the datasource's cluster block: no check, no setting, no slot
    --tenant NAME         Cover one tenant as well as the shared tables
    --all-tenants         Cover every tenant as well as the shared tables
    -h, --help            Show this help

  EXAMPLES
    udb diff schema.udb
    udb push schema.udb
    udb push schema.udb --tenant acme

  --tenant NAME covers the shared tables and that tenant's @@tenant tables; --all-tenants the
  shared tables and every tenant in one transaction; neither, the shared tables only.
  Each datasource is its own database: one transaction and one history each.

  EXIT CODES
    0    Command completed
    1    Command failed: invalid schema, database error, refused data loss
    2    Usage error: unknown command, bad flag, missing value

```

A subcommand (first lines):

```sh
udb help migrate dev
```

```text

  udb migrate dev  Write the migration that takes the files to FILE, and apply it

  USAGE
    udb migrate dev [FILE] [--name NAME] [--create-only] [--accept-data-loss]

  FLAGS
    --name NAME           Name of the new migration (default migration)
    --create-only         Write the file without applying it
    --accept-data-loss    Write a migration that can lose data
    -h, --help            Show this help
```

```sh
udb --version
```

```text
udb 0.1.1
```

An unknown name (exit 2):

```sh
udb help nope
```

```text
error: no help for 'nope'
  run `udb --help` for usage
```

### See also

- [CLI reference](/docs/cli), [`udb completions`](#udb-completions)
