# Dependency audit and release security evidence

The patched workspace passed a real RustSec dependency check on 19 November 2026. This establishes the result for the recorded lockfile and advisory database, not an independent security approval of the database or a permanent absence of vulnerabilities.

## Audit inputs and result

| Input | Observed value |
| --- | --- |
| Tool | `cargo-audit 0.23.0` |
| Advisory database | RustSec, commit `074ea9a7ed619f511b5b7374c7a97e98d1e98be4`, 1,550 advisories |
| Advisory database update | `2026-11-19T17:35:07+01:00`, reported by the initial fetched audit |
| Audit scope | Exact workspace `Cargo.lock`, no architecture/OS filter, no ignored advisories, `--deny warnings` |
| Initial lockfile SHA-256 | `7f6ea6d92dea4681a14da1362f5c4d793075084c1360ad3b0ec3aada63bd01f4` |
| Initial result | 93 locked entries reported; five vulnerability advisories and one denied maintenance warning; failing exit status |
| Patched lockfile SHA-256 | `6bac40a5eb3f1bddff9160dca2df369453ae18a4b03b71cc85addf5dda77bcfc` |
| Patched result | 92 locked entries reported; zero vulnerability advisories, zero RustSec warnings; exit status 0 |

The initial findings were not waived based on feature reachability. The exact `rustls` pin changed from `0.23.44` to `0.23.46`, preserving the existing `ring`, `std`, and `tls12` feature selection. Client/server PEM loading and integration fixtures migrated from `rustls-pemfile` to the maintained `rustls::pki_types::pem::PemObject` API. The obsolete dependency was removed from the lockfile.

| Advisory | Initial finding | Resolution |
| --- | --- | --- |
| [RUSTSEC-2026-0285](https://github.com/RustSec/advisory-db/blob/074ea9a7ed619f511b5b7374c7a97e98d1e98be4/crates/rustls/RUSTSEC-2026-0285.md) | TLS 1.3 handshake messages accepted at an incorrect encryption boundary | Upgrade to `rustls 0.23.46`; advisory requires at least `0.23.45` |
| [RUSTSEC-2026-0346](https://github.com/RustSec/advisory-db/blob/074ea9a7ed619f511b5b7374c7a97e98d1e98be4/crates/rustls/RUSTSEC-2026-0346.md) | Client session debug formatting could expose TLS secrets | Upgrade to `rustls 0.23.46`; no custom session-secret debug logging is used |
| [RUSTSEC-2026-0347](https://github.com/RustSec/advisory-db/blob/074ea9a7ed619f511b5b7374c7a97e98d1e98be4/crates/rustls/RUSTSEC-2026-0347.md) | Rejected ECH could send buffered application data to an outer server | Upgrade to `rustls 0.23.46`; this SDK does not enable ECH or send application data before its handshake completes |
| [RUSTSEC-2026-0348](https://github.com/RustSec/advisory-db/blob/074ea9a7ed619f511b5b7374c7a97e98d1e98be4/crates/rustls/RUSTSEC-2026-0348.md) | Optional Brotli certificate decompression could allocate excessive memory before authentication | Upgrade to `rustls 0.23.46`; the optional Brotli feature is disabled |
| [RUSTSEC-2026-0349](https://github.com/RustSec/advisory-db/blob/074ea9a7ed619f511b5b7374c7a97e98d1e98be4/crates/rustls/RUSTSEC-2026-0349.md) | An unauthenticated server message could influence later key-share predictions | Upgrade to `rustls 0.23.46`; no post-quantum confidentiality claim is made |
| [RUSTSEC-2025-0134](https://github.com/RustSec/advisory-db/blob/074ea9a7ed619f511b5b7374c7a97e98d1e98be4/crates/rustls-pemfile/RUSTSEC-2025-0134.md) | `rustls-pemfile 2.2.0` is unmaintained | Remove it and use the existing reexported `PemObject` parser |

Raw reports are generated under `target/security`: `audit-before.json` records the initial run, `audit-after.json` the immediate patched run, and `audit.json` the reproducible script's latest run. `summary.json` records the lock hash, database commit, tool versions, counts, and SBOM hashes. These are generated evidence files, not checked-in claims that remain valid after dependencies change.

## Linux-validation follow-up

The 20 November 2026 local follow-up added the existing `sha2` dependency as a
direct simulator development dependency for independent fixture hashes. No
locked package versions changed. The new lockfile SHA-256 is
`7fa0fd04854511317a0e35e804c142d04be59fbca9c557f05733b361834fe16a`.
The audit and all six SBOMs were regenerated for that hash at
`2026-11-19T19:25:35Z` using the same tools and RustSec database commit above:
92 entries, zero vulnerabilities, zero RustSec warnings, exit status 0.
The existing license metadata and temporary-generator findings remain open.
Compact reports and SBOMs are retained in
[evidence](evidence/linux-validation-2026-11-20/security-followup/summary.json);
the original generated directory is `target/security-linux-followup`.

## Reproduce the dependency and SBOM checks

The automatic local-start workflow added `rcgen 0.14.10` for Rust certificate
generation and reuses the existing server and SDK crates. The follow-up for
lockfile SHA-256 `2e52c096953571e0acec8f81061a9b3e3cc7d5efc29d613f2212971e397b75e6`
completed with 133 audited entries, zero vulnerabilities, zero RustSec warnings,
and exit status 0. Its six SBOMs, audit report, and summary are under
`target/security-local-cli`. This run also used `AUDIT_NO_FETCH=1` with the
recorded RustSec commit, rather than fetching a fresh advisory database.
Additional named-license metadata warnings for `asn1-rs-impl`, `minimal-lexical`,
and `rusticata-macros` are recorded in that summary. They remain review items.

The Rust terminal-workbench follow-up on 20 November 2026 added `crossterm 0.29.0`
and moved security-summary generation into the Rust `security-evidence` binary.
For lockfile SHA-256 `e71e430a508ab1b15d35984441fa7fd86280f4fe8c8ad151376ecfe367fecc4a`,
the script completed with 105 audited entries, zero vulnerabilities, zero RustSec
warnings, and exit status 0. Six CycloneDX inventories and the Rust-generated
summary are under `target/security-rust-ui`. This run reused the recorded RustSec
commit above with `AUDIT_NO_FETCH=1`; it was not a fresh advisory-database update.
The license-warning list additionally includes `signal-hook`. Existing license,
tool-supply-chain, and independent runtime-review limitations remain open.

Install tools into a temporary directory rather than a global user tool directory. This run used the installed Rust `1.96.0` toolchain for the tools; runtime workspace toolchain validation is separate.

```sh
cargo +1.96.0 install cargo-audit --version 0.23.0 --locked --root /tmp/unified-db-audit-tools
cargo +1.96.0 install cargo-cyclonedx --version 0.5.10 --locked --root /tmp/unified-db-audit-tools
CARGO_AUDIT_BIN=/tmp/unified-db-audit-tools/bin/cargo-audit \
CARGO_CYCLONEDX_BIN=/tmp/unified-db-audit-tools/bin/cargo-cyclonedx \
RUSTSEC_DB=/tmp/unified-db-rustsec-db \
scripts/security-check.sh
```

Network access is needed for fresh tool installation, advisory updates, registry yanked checks, and uncached Cargo metadata. `AUDIT_NO_FETCH=1` reuses an already fetched advisory database and records its Git commit; do not use it to present a stale database as current. The script does not allow stale databases or ignore advisories. It returns the audit's nonzero status when vulnerabilities or denied warnings are found, even if SBOM generation succeeds.

The SBOM generator is `cargo-cyclonedx 0.5.10`. It generated six real CycloneDX 1.6 JSON inventories, one for each workspace crate, covering all target platforms and all enabled features. Its default graph excludes development dependency edges; the RustSec audit separately checks the complete lockfile. The script uses a disposable source copy so the generator cannot scatter SBOM files beside tracked manifests, and rejects any metadata resolution that changes the copied lockfile.

The generator emits named-license warnings for legacy `MIT/Apache-2.0` metadata on `fs2`, `version_check`, `winapi`, its two GNU target packages, and `ctrlc`. Those are recorded in `sbom.log` and `summary.json`, not silently rewritten into approved SPDX expressions. Workspace `UNLICENSED` is retained as a named license, not converted into a distribution license. License clearance remains a release review task.

The generator's own locked installation warned that its build dependency `xml-rs 0.8.19` is yanked. That temporary tool dependency is not part of the database's `Cargo.lock` or runtime artifacts. Formal release tooling review must resolve that warning or approve a maintained generator build; a clean runtime dependency audit does not clear the tool supply chain.

## Remaining release decisions

- 23 November 2026: `regex 1.13.1` was added for SQL regular expressions, with `regex-automata 0.4.18`, `regex-syntax 0.8.11` and `aho-corasick 1.1.5` (`memchr` was already present). The packages came from the local cargo cache, not a fresh download. The resulting `Cargo.lock` is unaudited like the previous one; no advisory or license check was run for the additions.
- 21 November 2026: `rust-stemmers 1.2.0` and `unicode-normalization 0.1.26` were added for search analyzers, with their transitive packages. The resulting `Cargo.lock` is unaudited like the previous one; no advisory or license check was run for the additions.
- As of 20 November 2026 the checked-out `Cargo.lock` (SHA-256 `95820d8b98ef0d93ee183532d8a3b27eeee95e4a9f7143345bacdf2a08ea8c76`) matches none of the audited hashes above. The current dependency set is unaudited; dedicated security checks remain paused at the user's request.
- Re-run the script whenever `Cargo.lock`, enabled features, target platforms, or release artifacts change. Do not carry the recorded clean result forward to another lock hash.
- Independently review core authorization, provenance, storage format, cryptographic nonce allocation, key lifecycle, and the supported Linux deployment profile. Passing dependency checks does not prove these implementations correct.
- Continue coverage-guided parser/protocol fuzzing and adversarial runtime tests. Keep all acknowledged-durability and unauthorized-disclosure defects release-blocking.
- Verify final binary provenance, resolve license and tooling findings, and sign release binaries plus their matching SBOMs through the chosen release process. Artifact signing and release publication have not been performed here.

The dependency-advisory subgate passes for the patched inputs above. The complete runtime security gate remains pending independent review and release evidence.

## User-authorized evaluation follow-up (26 November 2026)

The new evaluation explicitly authorized fresh dependency/security checks. Its
recorded before/after audit removes eight vulnerability advisories by dropping
the S3 SDK's legacy TLS feature and updating the compatible URL parser. The
post-fix graph still has **two denied warnings** and audit exit **1**; this is
not a full security pass. SBOM inventory validation now uses actual Cargo
workspace membership rather than a fixed count of six. Nine inventories and
fresh reports are retained under `evidence/evaluation-2026-11-26/`. Exact inputs,
remaining warnings and toolchain compatibility limits are recorded in
[evaluation findings](evaluation-findings.md).
