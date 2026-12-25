# Xtended runtime subset

Kepler builds these library sources directly. A checkout of the upstream repository is not required. The source revision is [0a81d6b](https://github.com/TacFlow/xtended_agent/commit/0a81d6b44b3d34d28f951572aa49b600d2a713e7) from TacFlow. The upstream workspace declares MIT in its package metadata. See [REVISION](REVISION) for the full ID.

- The production Rust modules come from `crates/xt-domain`, `xt-runtime`, `xt-storage`, `xt-platform` and `xt-failpoint`. The workspace and crate manifests are reduced to Kepler's dependencies. Upstream CLI binaries, test harnesses, inline test modules, test-only helpers, in-memory test doubles, development dependencies and examples are omitted.
- Kepler uses only the `Secret` value type from `xt-model/src/credentials.rs`. Its local library exports just that type. No provider or inference configuration is copied.
- The [Rust SDK](sdk/rust) and [Windows identity helper](sdk/winsec) come from the same commit under `integrations/tacflow/third_party/tacdb/sdk`. The storage project's [license](sdk/LICENSE) and [notice](sdk/NOTICE) are from its pinned base commit `092a2f9ffa0568a8a9c903384c107497237a4ca7`.
- [Windows standard I/O changes](windows/stdio.patch) contain the production Go changes from upstream integration patches 0001 and 0002, combined against the original [tree](windows/CORE_TREE). The SDK already includes the corresponding Rust changes. The Go engine itself remains separate.

When updating, extract only the listed components from one reviewed revision, preserve their notices, update the revision and Cargo lockfile, and test both platforms. Never copy a developer's working tree or local configuration.

From the Kepler root, check the Rust libraries without building the Go engine.

```sh
cargo check --locked -p xt-domain -p xt-model -p xt-storage -p xt-platform -p xt-runtime -p xt-failpoint
```
