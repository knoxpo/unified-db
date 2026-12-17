# Releasing

Every artifact carries the workspace version in `Cargo.toml`. A release produces:

| Channel         | Artifacts                                                                                           |
| --------------- | --------------------------------------------------------------------------------------------------- |
| GitHub Releases | `udb-<version>-<target>.tar.gz` (`.zip` for Windows) per platform, `install.sh` and `SHA256SUMS`     |
| npm (later)     | the `@knoxpo/udb` launcher and five platform packages: built and dry-run, published when switched on |
| crates.io       | `udb-schema` and `udb`: not published yet, see below                                                |

Targets: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`,
`aarch64-unknown-linux-gnu` and `x86_64-pc-windows-msvc`. The Linux binaries are built on
Ubuntu 24.04 and need its glibc or a newer one.

The TypeScript and Go clients are not packages: `udb generate` writes them, with their runtime,
into the project that uses them. `clients/typescript` and `clients/go` are the runtime's
sources and tests. A project gets a client by installing `udb`.

## One-time setup

1. **npm, when it is switched on.** Set the repository variable `PUBLISH_NPM` to `true`. The `@knoxpo` scope must belong to the publishing account. Add an automation token
   with publish rights as the `NPM_TOKEN` secret.
2. **GitHub.** Create a `release` environment under Settings › Environments with required
   reviewers, and store `NPM_TOKEN` there rather than as a repository secret.

## Build and check locally

```sh
scripts/release.sh check      # the launcher's versions agree with Cargo.toml
scripts/release.sh native     # this host's archive and npm platform package
scripts/release.sh npm        # the launcher tarball
scripts/release.sh sums       # install.sh and SHA256SUMS beside the archives
scripts/release.sh smoke      # install the archive with install.sh and run udb --version
scripts/release.sh publish    # dry run of every npm publish
```

Artifacts land in `dist/release/`.

## Cut a release

Set the version in `Cargo.toml` (`[workspace.package]` and the `udb-schema` dependency of
`crates/udb`), and in `npm/cli/package.json` (`version` and every `optionalDependencies`
entry); `scripts/release.sh check` refuses a mismatch. Then:

```sh
git commit -am "release: 0.1.0"
git tag v0.1.0
git push origin main v0.1.0
```

The tag starts `.github/workflows/release.yml`: `native` builds each target, `assemble` checks
the tag against the manifests, writes `SHA256SUMS`, installs the Linux archive with
`install.sh` and dry-runs the npm publish. `publish` waits for approval on the `release`
environment, then makes a **draft** GitHub release with every asset and, when `PUBLISH_NPM` is `true`, publishes the npm
packages with provenance. Review the draft and publish it: `install.sh` reads
`releases/latest`, which a draft is not.

To rehearse without a tag, run the workflow from the Actions tab. It stops after `assemble`
and leaves the artifacts attached to the run.

## crates.io: what stands in the way

`scripts/release.sh crates` dry-runs `cargo publish --workspace`. It is not in the workflow,
because three things must be settled first:

1. **The name `udb` is taken** on crates.io by an unrelated project. The command-line crate
   needs another package name; its library and binary can stay `udb`.
2. **The license.** The manifests say `UNLICENSED`, which is not an SPDX expression; crates.io
   takes an SPDX expression or a `license-file`.
3. **Files outside the crates.** `crates/udb-schema/src/owned.rs` and
   `crates/udb/src/go_redis.rs` include the client runtime from `clients/` with
   `include_str!`. A packaged crate holds only its own directory, so the packaged build fails.

## What a released binary lacks

`udb studio` serves the web interface from `studio/` of the checkout the binary was built in,
or from `UDB_STUDIO_DIR`. A released binary has neither: clone the repository and set
`UDB_STUDIO_DIR` to its `studio` directory.
