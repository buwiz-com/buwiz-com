# Vendored sqlx-macros-core

This is sqlx-macros-core 0.8.6 as published on crates.io, vendored only so its
Cargo dependency graph does not declare the unused MySQL or SQLite drivers.
`sqlx-macros` depends on this implementation crate, so patching `sqlx` alone
would still leave `sqlx-mysql` (and its `rsa` dependency) in the lockfile.

- Upstream: sqlx-macros-core 0.8.6, .crate sha256
  `19a9c1841124ac5a61741f96e1d9e2ec77424bf323962dd894bdb93f37d5219b`
  (the checksum `Cargo.lock` had for the registry package).
- Differences from the published crate:
  - `Cargo.toml` declares only `sqlx-core` and `sqlx-postgres`; the optional
    `sqlx-mysql` and `sqlx-sqlite` dependency declarations are omitted.
  - Feature definitions keep only the dependency propagation this repository
    uses. The `mysql`, `sqlite`, `sqlite-unbundled` and `_sqlite` feature
    names remain as empty features so cfg names are known; they are not
    supported by this vendored package and must not be enabled.
  - The vendored manifest declares the upstream internal cfgs
    (`sqlx_macros_unstable` and `procmacro2_semver_exempt`) as known and
    allows `unexpected_cfgs` for them. A registry dependency receives capped
    lints, while a vendored path dependency does not.
  - The library sources under `src/` are unchanged.
  - Both upstream licenses are retained.

Remove this directory and the `[patch.crates-io]` entry in the root
`Cargo.toml` once upstream sqlx no longer locks unused database drivers (or
once this repository no longer needs the lockfile to omit them).
