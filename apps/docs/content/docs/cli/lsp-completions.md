# lsp, completions and help

`udb lsp` is the language server editors use for `.udb` files, `udb completions` prints a shell completion script, and `udb help` prints the help of any command. None of them reads a schema file from the command line or connects to a server.

## udb lsp

```text
udb lsp
```

Serves the Language Server Protocol on standard input and standard output until the client sends `exit`. It takes no arguments and no flags, and is started by an editor, not by hand. The VS Code and Zed extensions in the repository's `editors/` directory only colour text and start this command; see [editors](/docs/editors).

It checks files with the same parser as [`udb validate`](/docs/cli/validate-format#udb-validate) and formats with the same code as [`udb format`](/docs/cli/validate-format#udb-format), so an editor cannot disagree with the command line. Completion, hover, definitions and the outline work on text that does not parse, which is the normal state while typing.

### What it offers

The capabilities the server announces:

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

### Using it from another editor

Any LSP client can run it. Configure the client to start `udb lsp` for files ending in `.udb`, over stdio.

Because the editors run whichever `udb` is on `PATH`, an older `udb` rejects newer schema syntax and the editor shows that as errors. Reinstall `udb` after updating the repository; see [installation](/docs/installation).

### Exit

`0` when the client ended the session. `1` on an input or output error.

## udb completions

```text
udb completions bash|zsh|fish
```

Prints a completion script for the shell on standard output. The script completes commands, subcommands and flags from the same table the help pages are printed from, so the three cannot drift apart. Commands that take a file or a directory also complete paths.

### Install

```sh
udb completions zsh > "${fpath[1]}/_udb"
udb completions bash > ~/.local/share/bash-completion/completions/udb
udb completions fish > ~/.config/fish/completions/udb.fish
```

Start a new shell afterwards. To load it for one session only:

```sh
source <(udb completions zsh)
```

Run the command again after updating `udb`, so the script knows the new commands and flags.

### Shells

| Argument | Shell |
| --- | --- |
| `bash` | bash, through `complete -F` |
| `zsh` | zsh, as a `#compdef` function |
| `fish` | fish, as `complete -c udb` lines |

Any other name is a usage error:

```text
error: unknown completions command 'tcsh' — did you mean 'bash'?
```

`udb completions` with no shell prints the command's help.

### Exit

`0` when the script was printed, `2` for an unknown shell.

## udb help

```text
udb help [command]
udb <command> --help
udb --help
```

`udb help` and `udb --help` (or `-h`, or `udb` alone) print the top-level page: the commands, the global options, examples and the exit codes. `udb help COMMAND` prints one command's page: its usage, its subcommands, every flag, examples and notes. A subcommand is named after its command:

```sh
udb help push
udb help migrate
udb help migrate dev
udb help outbox drain
udb push --help              # the same as: udb help push
udb migrate deploy -h
```

A command that has subcommands (`migrate`, `outbox`, `cluster`, `completions`) prints its help when it is given none.

`--help` is recognised before the command and directly after the command or subcommand, not deeper in the line.

Help goes to standard output and exits `0`. An unknown name is a usage error (exit 2):

```text
error: no help for 'nope'
  run `udb --help` for usage
```

### Version

```sh
udb --version
udb -V
```

```text
udb 0.1.1
```

### Colour

Help pages and `udb`'s own `error:` line are coloured only when the stream is a terminal, `NO_COLOR` is not set and `TERM` is not `dumb`. Through a pipe they are plain text.
