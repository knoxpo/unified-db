# Unified DB Schema

Editor support for Unified DB schema files (`.udb`). Experimental, like the database.

- Syntax highlighting, `//` comment toggling, bracket pairing and indentation come
  from this extension.
- Diagnostics, completion, hover, formatting, go to definition and symbols come from
  the language server built into the `unified-db` binary. The extension starts
  `unified-db schema lsp` and talks to it over standard input and output. It contains
  no language logic of its own.

## Requirements

A `unified-db` binary that has the `schema lsp` command. The extension looks for it in
this order:

1. the `unifiedDb.serverPath` setting, when it is not empty;
2. `unified-db` on `PATH`;
3. a release download, only when the owner has enabled it (see below).

If none is found, an error message says to install `unified-db` or set the setting.
Highlighting works without the binary.

## Settings

| Setting | Default | Meaning |
| --- | --- | --- |
| `unifiedDb.serverPath` | `""` | Path to the `unified-db` executable. Ignored in an untrusted workspace. Reload the window after changing it. |

## Values the owner must set before publishing

| Where | Placeholder | Set it to |
| --- | --- | --- |
| `package.json` `publisher` | `REPLACE-WITH-PUBLISHER-ID` | the Marketplace publisher ID |
| `package.json` `repository.url` | `https://example.invalid/REPLACE-WITH-REPOSITORY-URL` | the public repository URL |
| `extension.js` `RELEASE_REPO` | `""` | optional: GitHub `owner/repo` for binary downloads |

Also remove `"private": true` from `package.json` if the Marketplace rejects it.
The package declares `"license": "UNLICENSED"` and ships no licence file, matching
the workspace. Choosing a licence is the owner's decision.

## Release download (off by default)

While `RELEASE_REPO` in `extension.js` is empty, the extension never touches the
network. When it is set to `owner/repo` and no binary is found, the extension asks
before downloading

```
https://github.com/<owner>/<repo>/releases/latest/download/<asset>
```

into its global storage directory and reuses that file afterwards. Delete the file to
fetch a newer release. The asset is the bare executable, not an archive, named
`unified-db-<process.platform>-<process.arch>`, with `.exe` on Windows:

| Platform | Asset |
| --- | --- |
| macOS, Apple silicon | `unified-db-darwin-arm64` |
| macOS, Intel | `unified-db-darwin-x64` |
| Linux, x86-64 | `unified-db-linux-x64` |
| Linux, ARM64 | `unified-db-linux-arm64` |
| Windows, x86-64 | `unified-db-win32-x64.exe` |
| Windows, ARM64 | `unified-db-win32-arm64.exe` |

The download is not checksummed and no such release exists yet.

## Build the package

There is no build step. From this directory:

```sh
npm install
npx @vscode/vsce package --allow-missing-repository
```

This writes `unified-db-schema-0.1.0.vsix`. Install it locally with
`code --install-extension unified-db-schema-0.1.0.vsix`.
