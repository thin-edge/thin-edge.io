---
name: add-actor
description: Create a new actor, or a new actor-based extension of tedge-agent or tedge-mapper, in the thin-edge.io actor framework. Use when implementing a concurrent component that processes messages.
---

# Create an actor

Copy the structure of an existing actor rather than starting from the trait list:

- `crates/extensions/tedge_timer_ext/` — request/response actor (`ServerMessageBox`),
  split into `actor.rs`, `builder.rs`, `messages.rs` and `tests.rs`.
  Use this layout for a new extension crate.
- `crates/extensions/tedge_signal_ext/src/lib.rs` — minimal event-driven actor (`SimpleMessageBox`).
- `crates/core/tedge_actors/src/lib.rs` — framework docs, including the `fan_in_message_type!` macro
  for actors that accept several input message types.
- `design/thin-edge-actors-design.md` — design rationale.

## Wiring

An actor does nothing until its builder is connected and handed to the runtime.
Register a new extension where its process assembles its actors:

- tedge-agent: `crates/core/tedge_agent/src/agent.rs`
- tedge-mapper: the cloud's mapper in `crates/core/tedge_mapper/src/<cloud>/mapper.rs`

New crates under `crates/extensions/` join the workspace automatically (`crates/extensions/*`).

Test the actor by injecting messages through its message box,
as `tedge_timer_ext/src/tests.rs` does.
