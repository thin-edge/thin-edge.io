# Entity management API v2

* Date: __2026-11-23__
* Status: __Draft__

## Summary

Today the broker's retained messages are used as the entity registry.
The agent and the mappers each rebuild and validate it independently,
so they diverge, especially on updates since the mapper lacks persistence.
Entities or changes are also lost when the broker does not persist messages.

As per proposal, the agent becomes the single source of truth for entity metadata.
Retained messages on the entity topics become requests to the agent,
not the state of the system.
The agent validates every request against one rule set,
and publishes every accepted change as a lifecycle event
with a contiguous sequence number, on a channel it owns.
Over HTTP it serves a snapshot and the changes since any sequence number.

Mappers no longer read retained entity topics, validate, or auto-register.
They sync from the agent on every connect, follow the lifecycle events,
and re-sync when they detect a gap.
The c8y mapper persists only the last sequence it applied to the cloud,
buffers data that arrives before its entity's `created` event,
and holds data for a new entity until Cumulocity confirms the entity exists.
The mapper can no longer run without the agent.

An MQTT registration is a full declaration with core keys only
and a declaration that drops a previously set core key is rejected.
Inline twin data in registration payload is deprecated,
Partial updates and cascading deletion are available over HTTP only;
over MQTT, only a leaf entity can be deleted.

## Data model

This section records the decisions that shape the API.

### Why register an entity before publishing when the topic id is already unique?

The topic id identifies an entity, but it says nothing about what the entity is
or where it sits: its type, its parent, its health endpoint, its external id.
Consumers like mappers need those before the first data message,
so that cloud twin is created and placed in the hierarchy properly.

Registration also does two things data cannot do.
It also helps in centralising the validations to a single consumer (the agent),
instead of every consumer inferring it independently.

Auto-registration is the exception for the default topic scheme,
where all of this can be inferred from the topic id.

### Core metadata versus twin data

Core metadata is `@type`, `@id`, `@parent`, and `@health`.
Twin data is everything else.

The distinction is whether a thin-edge.io component interprets the value or not.
Core keys influence the entity topology both locally and in the cloud.
They also define inter-entity dependencies and hence must be validated.

Twin values are opaque, simply copied into the cloud twin,
and hence require no validation.
They get dedicated channels as different components could be responsible for
different twin aspects and hence can be owned separately.

`name` and `type` are also just copied, not interpreted, so they are twin data.

### Twin data in the registration message

Its value was covenience: one message instead of several:
a device registered with its initial `name` and `type` in one shot,
and the c8y mapper had both at hand for the SmartREST `101` message,
which needs them at creation.

Its cost is a second write channel for the same value.
The registration message is retained and re-ingested on every agent restart,
so a stale inline value is re-applied over a newer one set through the twin topic.
After an outage during which both channels changed,
the agent cannot tell which is newer,
and because the broker replays retained messages in no defined order,
consumers see the value flip between the two.
No merge rule removes this; it is inherent to two sources of truth.

### Auto-registration

Its value is a telemetry source with no registration logic at all.
It is kept, with two changes.

Only the agent auto-registers.
The mapper waits for the agent's event instead of creating entities on its own,
which removes one of the two places where defaults were chosen.

Mixing auto-registration with explicit registration is supported, not forbidden.
An explicit registration that arrives after an auto-registration is an update.
The entity is created with defaults and corrected,
which requires that every core key is correctable (parent and external id).
A short grace period before auto-registering, during which an explicit registration
can arrive, avoids the correction in the common case.
It is an optimization and does not replace it.

Auto-registration never sets `@id`. The mapper derives one.

### Responsibilities

| | Owns | Validates | Persists | Syncs |
|---|---|---|---|---|
| Client | Its requests: registration, twin, data | Nothing | Nothing | Waits for confirmation (recommended, not required) |
| Agent | Entity truth: core metadata and the twin view | Every request, one rule set | Registrations and the lifecycle event sequence, fsync per write | Serves the entity snapshot via HTTP; publishes ordered lifecycle events |
| Mapper | Cloud state: external ids, internal ids, confirmed cloud state | Cloud-specific rules, asynchronously | The last sequence applied to the cloud | Fetch entity snapshot on every connect; follows the lifecycle event channel; reconciles the cloud |

The agent never writes to a retained entity topic,
except to clear the topics of an entity it has deleted.
The mapper never reads the retained entity topics as state.

## Current behavior and failure cases

### How it works today

The broker plays three roles at once:
* the ingest channel any client writes to
* the persistence layer the mapper rebuilds from
* the queryable source of truth every consumer treats as the entity list

The agent and the mapper both subscribe to the retained entity topics
and validate the same messages independently.
The agent persists what it accepts in `entity_store.jsonl`; the mapper persists nothing.
This independent processing of messages from the broker,

### Failure catalogue

IDs are stable and are meant to be referenced from tests.
The letter names the category:
fresh registration (R), entity updates (U), entity deletion (D), twin data (T),
and persistence across restarts (P).

Twin failures that only show after a restart are filed under twin data,
because their cause is the duplicated twin channel, not the restart.
The persistence category holds the failures caused by relying on broker state
that does not survive an outage.

#### Fresh registration

| ID | What a user sees | Cause |
|---|---|---|
| R1 | A registration the agent refused stays on the broker and can be consumed by the mappers independently | No compensating publish by the agent; the broker and the agent never reconverge |
| R2 | Registration accepts invalid metadata (e.g: service as parent) that update would refuse | Registration validates almost nothing; update validates everything |
| R3 | An explicit registration the agent accepts is rejected by the mapper; the two diverge permanently | The mapper validates independently and may refuse an external id if there is conflict |
| R4 | Registering a child before its parent succeeds over MQTT and fails over HTTP | Deliberate: each API behaves as its shape allows. Immediate feedback is available over HTTP but not MQTT  |
| R5 | Data published right after a registration could be processed before it. This leads to premature auto-registration | No cross-topic ordering, no confirmation to wait on |
| R6 | MO created with default `name` and `type` instead of user provided ones | MO creation (`s/us`) and MO data (`s/us/<xid>`) go on different topics, and Cumulocity guarantees no ordering across topics. Data that wins the race auto-creates a first-level child with defaults, and the later `101` is ignored because the child already exists |
| R7 | A service that never started shows as `up` in the cloud | The mapper must supply a status in `102` message and and hardcodes `up` |

#### Entity updates

| ID | What a user sees | Cause |
|---|---|---|
| U1 | A working registration could be replaced by a broken one | The entity topic is writable by anyone and the agent never corrects a bad one that it rejects |
| U2 | Re-publishing a registration to change the parent wipes the external id | MQTT update is a full replace, not a merge |

#### Entity deletion

| ID | What a user sees | Cause |
|---|---|---|
| D1 | An accidental empty publish deletes a device and its subtree | Empty payload is overloaded as delete entity tree |

#### Twin data

| ID | What a user sees | Cause |
|---|---|---|
| T1 | Inline twin values in registration conflicts with `twin/` topic values | Inline twin creates a second copy that is never maintained |
| T2 | Invalid twin keys, rejected by twin APIS, are accepted in the registration payload | No key validation on the registration payload |
| T3 | An inline twin value updated using the twin API reverts to the older value after an agent restart | Two sources of truth for the twin value and the delievery order determines the winner, which can be either the new or the old value |
| T4 | A twin value flips between two values after an agent restart | Retained messages across topics replay in no defined order; the inline copy and the twin topic disagree |
| T5 | The main device's twin takes a value from a stale source after a restart | Three sources (inline, twin topic, `inventory.json`) and the arbitrary replay order could restore a stale value |

#### Persistence across restarts

| ID | What a user sees | Cause |
|---|---|---|
| P1 | Entities registered in one session are missing after a broker restart | mosquitto flushes retained state every 30 minutes by default, and these unflushed messages could be lost on an ungraceful shutdown. But the mapper rebuilds its state from it on every restart, diverging from its own previous state and the agent |
| P2 | Entity deletions or updates made while the mapper was down is not applied to the cloud | The mapper is stateless, so on restart it cannot tell an update from a new registration |
| P3 | A deletion made while the agent was down is lost | The empty retained message rides the broker's session queue, which a broker restart can drop |

## Proposed design

### Principles

1. The agent is the single source of truth.
   Entity metadata topics are request channels and not entity topology state.
2. Consumers sync from the agent's HTTP snapshot and follow its event channel.
   They never treat retained entity topics as state.
3. Entity validation done once at the agent.
   All consumers receive validated entities only from the agent.
4. Inline twin data in registration messages are dropped.
   The `twin/` channels are the only source of twin data.

### Summary of changes

The IDs refer to the components: agent: `AG` and mapper: `MP`.
Read subsequent sections for details.

| ID | Component | Change | Fixes | Breaks |
|---|---|---|---|---|
| AG1 | Agent | Entity metadata topics are processed as requests; a byte-identical request is a no-op; the agent does not own or maintain these topics. The entity lifecycle events channel with full entity metadata is the one to be consumed. | R1: refused registration stays with the broker but not consumed by other consumers <br>U1: working registration replaced by a broken one is also not consumed | `te/+/+/+/+` is no longer the entity list |
| AG2 | Agent | Full replace over MQTT, partial update over HTTP `PATCH`; an MQTT declaration that drops a currently set core key is rejected | U2: re-declaring wipes the external id | Nothing |
| AG3 | Agent | One validation rule set for registration and update | R2: registration accepts invalid relationships<br>R3: agent and mapper disagree on validity of the samean explicit entity | Previously accepted invalid registrations are rightly rejected |
| AG4 | Agent | Minimal registration schema; inline twin deprecated over MQTT, kept on HTTP `POST` | T1: Inline twin values in registration conflicts with `twin/` topic values<br> T2: invalid twin key accepted through registration<br> T3: twin value reverts after agent restart<br> T4: twin value flips after agent restart<br> T5: main device twin value reverted from stale source | Clients that inline twin over MQTT |
| AG5 | Agent | Ordered event channel for entity creation, updation, and deletion events. Mappers consume this instead of entity metadata on broker. | P1: entities lost after broker restart<br>P2: parent change missed while mapper down | Nothing |
| AG6 | Agent | Persisted contiguous sequence number for metadata changes, returned by the snapshot | P1: entities lost after broker restart<br> P2: parent change missed while mapper down | Nothing |
| AG7 | Agent | REST endpoint that returns all change events from any sequence number, backed by a compacted log with tombstones | P2: deletion missed while mapper down | Nothing |
| AG8 | Agent | Deletion over HTTP with a cascade flag; MQTT empty payload is a live, leaf-only request | D1: accidental empty publish deletes a subtree (mitigated)<br>P3: deletion lost while agent down | Cascading delete over MQTT |
| AG9 | Agent | `inventory.json` applied only when its content changed | T5: main device twin taken from a stale source (file source) | Nothing |
| MP1 | Mapper | Sync from the agent on every connect and on agent restart and follow the lifecycle events channel | P1: entities lost after broker restart<br> P2: parent change missed while mapper down | Hard dependency on the agent |
| MP2 | Mapper | No independent validation, no auto-registration. Mapper only follows the agent. | R3: agent and mapper disagree on validity | Nothing |
| MP3 | Mapper | The pending entity buffer is still retained as data messages can still be received by the mapper before the lifecycle event message for the same is received | R5: data processed before its registration (mitigated) | Nothing |
| MP4 | Mapper | Confirm cloud twin creation with an identity lookup and gate data until confirmed | R6: cloud gets data before the entity exists | First-data latency |
| MP5 | Mapper | Reconcile parent and external id changes with retries; `@id` updatable for children and services | R3: mapper refuses to change a derived id<br> P2: parent change missed while mapper down | Nothing |
| MP6 | Mapper | Persist the last sequence fully applied to the cloud | P2: changes missed while mapper down | Nothing |
| MP7 | Mapper | Services created with status `unknown` | R7: service that never started shows `up` | Monitoring built on the fabricated `up` |

### Agent

Each change has the same shape: what changes, why, what it fixes, what it breaks.

#### AG1: Entity topics are requests

The agent treats messages on the entity metadata channel as requests against its persisted store.
The registration status is published to the entity lifecycles events topic instead.
A request whose payload is identical to the one processed already for that topic
is a no-op.
On an invalid request, the agent does not republish and repair those topics.
It writes to them in one case only: clearing the registration and twin topics
of an entity it has deleted, so a restart does not re-ingest them.

**Why**

The agent must send the registration feedback on some topic.
Re-publishing to the same request topic needs an additional marker
to tell the agent's writes from a client's,
and the marker needs every consumer to handle loopback messages by inspecting them.
Declaring the metadata topics as requests removes the need.

Sharing a single topic prevents securing these topics using ACLs as well.

Using a single topic for feedback gurantees ordering of entities as they are registered as well (parents before children).

**Fixes**

- Rejected registration stays on the broker (R1) but does not affect other consumers 
- A working registration replaced by a broken one (U1)

**Breaks.**

`tedge mqtt sub 'te/+/+/+/+'` is no longer the entity list.
The documentation that advertises it as such changes to point at the HTTP listing.

#### AG2: Entity metadata update semantics

An MQTT registration message is a full declaration and replaces the previous one.
An absent optional key takes its default only if it was never set explicitly.
`@type` is immutable and must match.

A declaration that omits a core key the entity currently has set explicitly
(`@id`, `@parent` or `@health`) is rejected on `te/errors`,
and the entity is left unchanged.
To change a key, even to the default value, declare the new one explicitly.

Partial updates are available over HTTP `PATCH` only:
an absent key keeps its value, and an explicit `null` resets it to its default.
Resetting an explicitly set key to its default goes through `PATCH`.

**Why**

With only four core keys: `@type`, `@id`, `@parent`, `@health`,
a device registering itself knows all of them on bootstrap.
So, a full declaration costs it nothing.
The retained message is then the complete desired state of the entity,
and its meaning does not depend on the messages before it.
An operator or changing a single key uses `PATCH`.

Without the guard, a declaration that forgets a key silently resets it to its default,
and the mapper applies that to the cloud:
* A forgotten `@id` replaces the external identity the device was known by.
  Anything that looks the device up by external id breaks,
  and the derived id may already belong to another device,
  a conflict that cannot be retried.
* A forgotten `@parent` moves a child device and its whole subtree under the main device.
* A forgotten `@health` switches availability monitoring back to the device's `tedge-agent` service,
  or disables it for an entity outside the default topic scheme.

Each of these is undone by the next correct declaration,
but until then the cloud is silently wrong.
Rejecting the declaration makes the mistake visible and keeps the entity as it was.
Entities whose keys were never set explicitly,
such as auto-registered ones or minimal declarations, still get their defaults.

**Fixes**

- Re-declaring to change the parent wipes the external id (U2)

**Breaks.**

The partial update semantics, supported today, is broken.
It was primarily introduced for partial update of inline twin data.
Now that inline twin data is deprecated, it is pointless.


#### AG3: One validation rule set for entity metadata

Registration adopts the rules the update path and the c8y mapper already enforce:
- `@parent` must be a device
- `@health` must be a registered service,
- the hierarchy must stay acyclic
- unknown `@`-prefixed keys are rejected.

**Why**

Every rule is already enforced somewhere.
Enforcing them at one place eliminates the need for duplication by all consumers.

**Fixes**

- Registration accepts invalid metadata (R2)
- Agent and mapper disagree on a registration (R3 & MP2)

**Breaks.**

Registrations that were accepted and silently mishandled soo far are now rejected.

#### AG4: Deprecate inline twin data in registration payload

The MQTT registration payload is limited to core keys starting with `@`.
Inline twin data is not supported anymore.

The HTTP `POST` body would continue supporting inline twin data,
because it is creation-only, never retained, and never re-ingested.
The agent splits it at intake, publishes each key to its `twin/<key>` topic,
and then publishes the entity `created` lifecycle event.

**Why**

Conflict between two sources of truth for the same data in unavoidable.
It also makes the updates difficult to manage for a user,
as they'll have to keep both in sync every time the value is updated.

While a `POST` request with inline twin data is processed,
publishing the twin data first before the `created` event means
a mapper has them buffered before the event arrives,
so the cloud twin is created with the right `name` and `type`.

**Fixes**

- Inline twin values in registration conflicts with `twin/` topic values (T1)
- Registration bypasses twin key validation (T2)
- Updated twin value reverts after a restart (T3)
- Twin value flips after a restart (T4)
- Main device twin restored from a stale source (T5, the inline source)

**Breaks.** Clients that inline twin data over MQTT.
Their migration is one retained publish per twin key.

#### AG5: New entity lifecycle events channel

The agent publishes every validated entity metadata to one agent-owned topic,
proposed as `te/entities/events`, non-retained, QoS 1:

```json
{
  "seq": 1042,
  "event": "created",
  "entity": "device/child01//",
  "@type": "child-device",
  "@parent": "device/main//"
}
```

`created` and `updated` carry the full core metadata of the entity.
`deleted` carries `seq`, `entity` and the last `@id`.
Events carry no twin data:
twin values stay on their own retained `twin/` topics,
which consumers subscribe to directly.
Parents are published before children on creation (when pending children are cached).
When a parent registration releases pending children, they follow it in order.

**Why**

A single topic gives an order between entities, which per-entity topics cannot.
Because all entities share one topic, the topic no longer identifies the entity,
an hence every event carries the `entity` topic id as well.
Though the mappers could infer the `event` type from its internal state,
the field makes it self describing, for stateless consumers such as flow scripts.

Carrying twin data in the events would make them a second copy of the `twin/` topics,
the same two-sources problem that AG4 removes.
The mapper gets the initial `name` and `type` from its pending buffer (MP3) instead.
`GET /te/v1/entities` may still return the twin view for convenience,
without a sequence.

**Fixes**

- Entities lost after a broker restart (P1), together with AG6 and MP1
- Parent change missed while the mapper was down (P2), together with AG6 and MP1

**Breaks.** Nothing. Additive.

#### AG6: Sequence number in entity lifecycle events

A sequence is persisted with each change
in the entity log and carried by every event.
It is contiguous: every published event takes the next number, and only published events take one.
A no-op request takes none, and neither does a twin change.
The HTTP listing returns the sequence of the snapshot it serves.

**Why**

Idempotent events (using the sequence number) solve duplicates.
They cannot tell a consumer that a queued event is older than its snapshot,
nor that an event was never delivered.
Both happen: the broker's queue for an offline session is bounded
(`max_queued_messages` defaults to 1000 and overflow is silent),
and a crash between the agent's log write and its publish loses the event.
A consumer discards events at or below its snapshot sequence
and treats a gap as a signal to re-sync:
having applied 1043, receiving 1045 means 1044 was lost.

**Fixes**

- Entities lost after a broker restart (P1), together with AG5 and MP1
- Parent change missed while the mapper was down (P2), together with AG5 and MP1

**Breaks.**

Nothing

#### AG7: REST endpoint to fetch lifecycle events since a sequence number

`GET /te/v1/entities/events?since=<seq>` returns the state of every entity
whose last change (updated or deleted) is above `seq`.
That is the minimal set of changes a consumer missed, not the full history.

The `entity_store.jsonl` log is compacted to the latest record per entity,
stamped with its sequence.
A deleted entity leaves a tombstone with its sequence and its last `@id`,
instead of being removed from the log as it is today.
The `@id` is kept, as it is required to delete the twin from the cloud as well.
Tombstones are small and may be kept indefinitely.

**Why**

A snapshot shows the current state of every entity, but not which ones changed,
and a deleted entity is simply absent from it.
Without this endpoint, every consumer has to persist and diff its own copy
of the entity set to find what changed while it was down.

**Fixes**

- Deletion or update missed while the mapper was down (P2), together with MP6

**Breaks.** Nothing. Additive.

#### AG8: Deletion by default limited to leaf entities only

`DELETE /te/v1/entities/<id>` refuses an entity with children or services
unless a cascade flag is set.
The MQTT empty retained payload stays as a request,
processed only while the agent is up and only for a leaf entity.
A non-leaf clear is rejected on `te/errors`; the topic stays cleared.
The agent never restores the original entity definition
when a non-leaf entity topic is cleared.

**Why**

A cleared retained message reaches an offline persistent subscriber
through the broker's session queue (MQTT 3.1.1 section 3.3.1.3),
so MQTT deletion works across short outages.
It does not survive a broker restart with lost state,
and inferring deletion from absence would wipe the fleet in exactly that case.
There is no self-deletion use case for an MQTT-only device;
decommissioning is an operator act and belongs on HTTP.

**Fixes**

- Deletion lost while the agent was down (P3)
- An accidental empty publish deletes a subtree (D1). An accidental clear deletes at most one leaf.

**Breaks.** Cascading deletion over MQTT.

#### AG9: inventory.json

After applying `inventory.json`, the agent persists a hash of the file.
On restart an unchanged hash skips the file entirely.
A changed hash applies the keys whose values changed, as twin updates.

**Why**

The current rule waits one second for retained twin messages,
then applies the file for keys that did not arrive.
That is a timing heuristic.
With the hash, the common case has no race at all,
and a file edit is an explicit operator act that is allowed to win.

**Fixes**

- Main device twin restored from a stale source (T5)

**Breaks.**

Nothing.

### Mapper

The c8y mapper is the reference implementation.
The aws and az mappers do not process registrations today and are unaffected.

#### MP1: Sync entity snapshot from the agent

On every connect, not only the first,
the mapper subscribes to the event channel, then fetches the snapshot,
discards events at or below the snapshot sequence, and applies the rest.
After a restart it also fetches the changes since its persisted sequence (AG7, MP6)
and reconciles only those with the cloud.
A gap in the sequence triggers a re-sync to fetch what was missed.
It also re-syncs when the agent's health status flips to `up`.
At startup it retries the snapshot until the agent answers
and forwards nothing before the first snapshot fetch succeeds.

```mermaid
sequenceDiagram
    participant M as Mapper
    participant B as Broker
    participant A as Agent
    M->>B: subscribe te/entities/events
    M->>A: GET /te/v1/entities
    A-->>M: snapshot, seq = 1042
    B->>M: event seq 1041 (discarded)
    B->>M: event seq 1043 (applied)
```

**Why**

A persistent session, with a bounded queue in the broker,
is prone to data loss on an abrupt broker restarts.
On the first start, there is no persistent session either.
Re-syncing on every connect makes none of that matter.

Every way an event can be lost comes with a trigger that re-syncs:

| Loss | Re-sync trigger |
|---|---|
| Broker restart drops queued events | Mapper reconnects |
| Session queue overflows while the mapper is offline | Mapper reconnects |
| Agent crashes between its log write and its publish | Agent health flips to `up` |
| Events published before the mapper's first start | First start fetches a snapshot |
| Events dropped while both are connected | Sequence gap, seen on the next event |

A persistent session therefore only saves work; correctness does not depend on it.

The startup dependency on the agent is accepted,
as the mapper already depends on the agent's HTTP server for file transfer.

**Fixes**

- Entities lost after a broker restart (P1)
- Parent change missed while the mapper was down (P2)

**Breaks.**

The mapper cannot run without the agent.

#### MP2: No independent entity metadata validation

The mapper stops subscribing to the retained entity topics for registration,
but receives entity metadata from lifecycle events channel.
It applies events as given, without re-validating type, parent, or twin changes.
It does not auto-register; data for an unknown entity waits in the pending buffer
until the agent's event arrives.

**Why**

Two validators with two stores diverge.
R3 is the agent accepting what the mapper refuses, one layer up from R1.

**Fixes**

- Agent and mapper disagree on a registration (R3)

**Breaks**

All existing inconsistencies are fixed, some of which could be breaking.
But, fixing wrong behaviour is not breaking change.

#### MP3: Pending buffer per entity

Data for an entity the mapper does not know is cached in a per-entity buffer
with a size bound and a timeout to discard them (to be added).
Twin messages, events and alarms are kept unbounded.
Measurements past the bound evict the oldest ones.
Drops are logged.

Today one ring buffer of 100 messages is shared by all pending entities,
and it evicts events and alarms as well as measurements.

When the entity's `created` event arrives,
buffered twin values like `name` and `type` are used in the creation call.
The rest is flushed in order.

**Why**

Telemetry and twin data published by the client
flows from the broker to the mapper directly.
The lifecycle events from the agent would mostly arrive after that,
so this race is more frequent than today for a client that does not wait.
It cannot be removed, only bounded.

The buffer is also what gives the cloud twin its initial `name` and `type`.

**Fixes**

- Data processed before its registration (R5, mitigated)
- One noisy unregistered entity no longer evicts the data of every other pending entity
- Early events and alarms are no longer evicted

**Breaks.**

Nothing

**Alternative**

An alternative to caching is to lookup the entity metadata from the agent
using an HTTP `GET` call when the `created` event arrives.
This was rejected as the agent only stores the twin data and not telemetry.
When those will have to be cached anyway, adding twin to that costs nothing.
HTTP `GET` would just add yet another synchronous dependency on the agent.

#### MP4: Confirmed cloud creation

Child devices and services are still created with SmartREST `101` and `102`.
The mapper then confirms creation with `GET /identity/externalIds/c8y_Serial/<xid>`
over its existing HTTP proxy, retrying until it returns `200`.
The response also gives the internal id.
Data converted for the entity is held in a bounded queue until then,
and flushed in order.
Prioritise holding twin data, events and alarms in the queue over measurements.

**Why**

MO creation on the parent's topic and data messages on the MO's topic
are not ordered relative to each other.
`101` has no confirmation:
the Cumulocity recommendation is to wait for `PUBACK` before sending data.
But the mapper cannot do that as it publishes to the local broker,
which acknowledges before the bridge forwards.

**Alternative**

Create the MO through the inventory REST API instead of `101`.
This was rejected because it takes two calls:
one to create the MO and one to attach the external id,
and a crash between them leaves an orphan MO.
`101` creates both atomically.

**Fixes**

- Cloud receives data before the entity exists (R6)

**Breaks.**

Nothing

#### MP5: Reconciliation of desired cloud state

Since updates like parent change or external id change are done over HTTP proxy,
a transient network failure should not result in those getting lost.
Those must be retried when the bridge health is `up` again.

For that, the mapper holds the desired cloud state per entity from the agent.
The desired state is kept in the queue until it is applied.
A reconciler retries the same with exponential backoff to a capped interval.

A non-retryable error (an identity conflict) marks that update as failed
on `te/errors` and stops retrying until the desired state changes.

Data flow continues even when such a change is pending or failed.

`@id` becomes updatable for child devices and services:
add the new external identity, remove the old one.
The main device's `@id` stays immutable because it is tied to its certificate.

**Why**

A failed parent or external id update must not be ignored until the next restart.
The http proxy already retries transient failures a bounded number of times.
But the reconciler retires indefinitely until the desired state is achieved.

Not interrupting the data flow even when a change is pending or failed is fine,
because the data belongs to its device regardless of its parent or new id.
So, a temporarily wrong parent or id is better than data loss.
Making `@id` mutable (like `@parent`) makes such corrections feasible as well.

**Fixes**

- Parent change missed while the mapper was down (P2)
- Agent and mapper disagree on a registration (R3, the derived-id case)

**Breaks.**

Nothing.

#### MP6: Mapper persistence

The mapper persists just one number:
the last sequence up to which every change has been applied to the cloud.
On restart it fetches the changes since that sequence (AG7)
and reconciles only those.
A tombstone carries the last `@id`, which is all a cloud deletion needs.

The sequence moves forward only when every change up to it is applied.
A change that fails with a non-retryable error (MP5) is reported on `te/errors`
and the sequence moves past it, so one broken entity cannot block the rest.

**Why**

A snapshot does not contain what was updated or deleted.
With AG7 the agent already knows what changed since a sequence,
so the mapper does not need to persist and diff its own copy of the entity set.

**Alternatives**

Persist the set of entities created in the cloud and diff that against
the snapshot fetched from the agent on every restart.
Treat an entity in that set but absent from the snapshot as deleted.
This was rejected as it duplicates state the agent already holds.

An extension of the same is to use lifecycle events only as notifications,
fetching a new snapshot and diffing it on each one.
This was rejected because every event costs a full fetch,
a burst of registrations becomes a burst of fetches,
and deletions across mapper restarts would still need the persisted set.

**Fixes**

- Parent change or deletions missed while the mapper was down (P2)

**Breaks.**

Nothing.

#### MP7: Service initial health status

Services are created with status `unknown` instead of `up`.
The health topic, retained and last-will-backed, is the only source of status.
The registration message carries no status.

**Why**

A fabricated `up` status on creation is often miseleading.
A self-registering service publishes its health right after registering,
so the `unknown` window is short and honest.

**Fixes**

- A service that never started shows as up (R7)

**Breaks.**

A service that never reports shows `unknown` where it falsely showed `up`.

### Client contract

Best practices for the clients:

* **Prefer HTTP for entity registration when you can.**
  `POST` returns `201` when the entity exists; that is the confirmation.
  The body may carry initial twin data.
* **Over MQTT, publish a declaration.**
  One retained registration with core keys only,
  then one retained message per twin key, then data:

  ```
  te/device/pump01//             {"@type":"child-device","@parent":"device/plc1//"}
  te/device/pump01///twin/name   "Pump 1"
  te/device/pump01///twin/type   "pump"
  ```

  Publish the same declaration on every boot.
  An unchanged declaration is a no-op; a changed one replaces the previous one.
  Absent keys take their default, but a declaration must include every core key that was set explicitly before.
  Reset a key to its default with `PATCH`.
* **Update core metadata by re-declaring, or by `PATCH`.**
  There is no third mechanism.
* **Wait for confirmation if you need it.**
  Subscribe to `te/entities/events` and wait for your entity's `created` event,
  or `GET` the entity.
  A client that does not wait keeps working;
  with mosquitto, messages from one connection at one QoS are delivered in order,
  so a registration published before data is processed before it.
  That is broker behavior, not a protocol guarantee.
* **Delete over HTTP.**
  The MQTT empty payload can only delete a leaf entity, nothing more.
* **Read state from the agent.**
  `GET /te/v1/entities` is the current entity list.
  The retained entity topics (`te/+/+/+/+`) are requests, not state.

## Compatibility and migration

* The mapper does not start without the agent.
* Twin data in an MQTT registration are rejected.
* Previously silent invalid registrations are rejected with feedback.
* An MQTT declaration that omits a previously set core key (`@id`, `@parent` or `@health`) is rejected.
  Resetting such a key to its default goes through HTTP `PATCH`.
* The first data of a new entity reaches the cloud after its creation is confirmed.
* Cascading deletion over MQTT stops working. That's limited to HTTP.
* New services show `unknown` status until their first health message.

## Limitations

* A client that publishes data before its registration is processed
  still loses measurements past the buffer bound.
* Cloud-side rejections (an external id conflict) reach `te/errors`,
  but nothing tells the registrant which cloud refused it unless it subscribes there.
* Reconciliation of twin values that are directly updated in the cloud is out of scope.
  The recommended model is to send the desired twin state to the device
  so that it changes in the cloud only once the device has accepted it.
* A malicious writer with broker access is out of scope.
  Broker ACLs are the answer to that.
* The mapper's hold queues are bounded and overflows can only be logged.

## Testing

### Controlled chaos with unit/integrations tests

Generate random entity hierarchies and operation sequences such as
register, update, delete, publish data, crash agent, crash mapper,
restart broker with and without retained loss, partition the cloud mock.

Invariants, checked after the system goes quiet:

1. The agent's store, the mapper's cache, and the cloud agree.
2. Every event stream has parents before children, and children before parents on deletion.
3. No data reached the cloud for an entity that did not exist there.
4. No twin value flips: once a value is superseded it does not reappear.

### Chaos testing with system tests

**Chaos suite** in Robot with real mosquitto and cloud connections.
A seeded random hierarchy, faults by `kill -9`, broker restart with persistence off,
 and `toxiproxy` in front of the cloud endpoint.
Convergence asserted between the agent's HTTP listing and the cloud API.
A handful of outage shapes only.

## Open questions

* The event topic name. `te/entities/events` is a placeholder.
* Since the existing metadata topics are treated as requests,
  why insist on them being retained?
  Why not even clear them after they are processed?
* Are tombstones for deleted entities  kept indefinitely or pruned? When?
* Introduce a grace period before auto-registration or not.
* Pending buffer and hold queue bounds, and how overflow is exposed.
* How to make `@id` derivation pluggable through flows.
