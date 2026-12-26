# Contributing to Kepler

Our goal is an open desktop agent whose behavior people can inspect, test and improve. Please include a small reproducible example for each bug. For changes to how the agent acts, show the result on disk, what the chat records and what the inference service receives.

## Start with public dependencies

The [privacy crate](crates/kepler-privacy) is the same Rust code used by the desktop app. It has its own lockfile and workspace. You can work on credential filtering and local name matching with Rust 1.100, a normal crates.io connection and no service key. It works outside the rest of the checkout.

```sh
cd crates/kepler-privacy
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Use invented credentials, generated signals and small fixtures. Add a negative case as well as a positive one. For example, verify that a filter removes a sensitive value while keeping ordinary source code intact. The audio matcher estimates similarity. It cannot authenticate a speaker.

## Desktop development

The [runtime libraries](vendor/xtended) are included. Check them with `cargo check --locked -p xt-domain -p xt-model -p xt-storage -p xt-platform -p xt-runtime -p xt-failpoint`. The full app currently requires access to the separate storage engine source. See [macOS](README.md#build-on-macos) or [Windows](README.md#build-on-windows). Keep changes to dependencies explicit in the manifests and lockfiles. Do not copy upstream source, local certificates, credentials or user data into a contribution.

The default tests use temporary workspaces and a loopback service. They exercise real file and process operations. Run them under a development account. Leave live tests disabled unless you explicitly intend to send synthetic requests to the configured endpoint.

- Run `cargo fmt --check`, `cargo clippy --workspace --locked --all-targets -- -D warnings` and `cargo test --workspace --locked` from the repository root.
- Check packaging with `rustfmt --edition 2024 --check packaging/macos.rs`.
- Run `cargo test --locked agent::tests::regressions` for cancellation, truncation, recovery and credential handling.
- Include the OS and `kepler-362c --version` in a bug report. Remove personal data and secrets from logs and screenshots.

## Continuous integration

The public jobs in [quality.yml](.github/workflows/quality.yml) check the privacy crate and runtime libraries on pull requests, including forks. Full macOS and Windows jobs need repository variable `KEPLER_FULL_CI=true` and read access to the storage repository. For restricted repositories, configure the Actions secret `KEPLER_DEPENDENCIES_READ` with read-only contents access limited to the storage repository. Checkout credentials are not persisted. Desktop jobs skip fork pull requests. No job needs an inference key or signing identity.
