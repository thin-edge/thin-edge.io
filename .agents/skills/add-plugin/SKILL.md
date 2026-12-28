---
name: add-plugin
description: Add a new plugin binary to thin-edge.io. Use when creating a new extension of built-in operations supported by tedge-agent.
---

# Add a plugin

Copy the layout of `plugins/tedge_file_log_plugin/`: a `lib.rs`, a `bin.rs` with the clap CLI and `run()`,
and a `main.rs` that is used only by integration tests.

Two steps are easy to miss:

1. **Add the crate to the workspace `members` in the root `Cargo.toml`.**
   Plugins are listed one by one; unlike `crates/extensions/*`, they are not matched by a glob.
2. **Wire the plugin into the `tedge` multicall binary.**
   Installed plugins run through `tedge`, not through their own `main.rs`.
   Add the crate as a dependency of `crates/core/tedge`
   and dispatch to its `run()` from `crates/core/tedge/src/main.rs`,
   next to the existing plugins.

`plugins/tedge_apt_plugin/src/lib.rs` shows the library-only variant, with `run_and_exit()`.
