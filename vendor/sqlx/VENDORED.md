# Vendored sqlx

This is the library source of sqlx 0.8.6 as published on crates.io, vendored
only so its Cargo dependency graph does not declare the unused MySQL or SQLite
drivers. Cargo's lockfile includes optional dependency packages even when their
features are off, so merely disabling sqlx's `mysql` and `sqlite` features
still leaves `sqlx-mysql` (and its `rsa` dependency) in the lockfile.

- Upstream: sqlx 0.8.6, .crate sha256
  `1fefb893899429669dcdd979aff487bd78f4064e5e7907e4269081e0ef7d97dc`
  (the checksum `Cargo.lock` had for the registry package).
- Differences from the published crate:
  - `Cargo.toml` declares only `sqlx-core`, `sqlx-macros` and `sqlx-postgres`;
    the optional `sqlx-mysql` and `sqlx-sqlite` dependency declarations are
    omitted.
  - Feature definitions keep only the dependency propagation this repository
    uses. The `mysql`, `sqlite`, `sqlite-unbundled`,
    `sqlite-preupdate-hook`, `any` and `_sqlite` feature names remain as empty
    features so cfg names are known; they are not supported by this vendored
    package and must not be enabled.
  - Upstream tests, benches, examples, changelogs and other non-build files
    are omitted. The library sources under `src/` are unchanged.
  - Both upstream licenses are retained.

Remove this directory and the `[patch.crates-io]` entry in the root
`Cargo.toml` once upstream sqlx no longer locks unused database drivers (or
once this repository no longer needs the lockfile to omit them).
