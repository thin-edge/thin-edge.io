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
Over HTTP, one endpoint serves the full snapshot or the changes since any sequence number.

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
| Mapper | Cloud state: external ids, internal ids, confirmed cloud state | Cloud-specific rules, asynchronously | The last sequence applied to the cloud | Fetches the entity snapshot on start and the changes since its last sequence on every reconnect; follows the lifecycle event channel; reconciles the cloud |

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
This independent processing of messages from the broker is reason behind
most of the failures below.

### Failure catalogue

The failures are grouped by root cause.
Each failure has a short name that other sections link to.
The link anchors are stable and can be referenced from tests.

#### Agent and mapper validate entity registrations independently

The agent and the mapper read the same retained entity registration messages,
but decides whether to accept them or not, on their own.
They do not reconcile later.

The diagram shows the first failure in the table below.

```mermaid
sequenceDiagram
    autonumber
    participant C as Client
    participant B as Broker
    participant A as Agent
    participant M as Mapper
    participant Y as Cumulocity
    C->>B: te/device/child01// (a registration the agent refuses)
    B->>A: registration
    B->>M: registration
    Note over A: refuses child01, the message stays retained on the broker
    Note over M: validates on its own and accepts child01
    M->>Y: creates child01
    Note over A,Y: child01 exists in the cloud but not in the agent
```

Here are a few other variations of the same undelying issue:

| Failure | Change from the diagram | What a user sees |
|---|---|---|
| <a id="refused-registration-reaches-cloud"></a>**Refused registration reaches the cloud** | Shown in the diagram | A registration the agent refused is still created in the cloud by the mapper |
| <a id="registration-skips-update-validation"></a>**Registration skips update validation** | At step 2, the agent accepts a service as the parent, which it refuses on update | Registration accepts invalid metadata that update would refuse |
| <a id="mapper-refuses-what-agent-accepts"></a>**Mapper refuses what the agent accepts** | The agent accepts the registration, and at step 3 the mapper refuses it (e.g: a conflicting external id) | An entity the agent accepts never reaches the cloud; the agent and the mapper diverge permanently |
| <a id="broken-registration-stays-on-broker"></a>**Broken registration stays on the broker** | At step 1, the client replaces the valid metadata of `child01` with a broken one | The agent rejects it, but never corrects it. The broker keeps the broken message forever. The mapper on restart receives and rejects the same and ends up without a `child01`, while the agent still holds the old `child01` |

#### The mapper rebuilds its state from the broker on every restart

The mapper rebuilds its entity cache from the retained messages on the broker on every restart.
Without any persistent state, it can't differentiate between new registrations and updates.
So, it treats every retained message received on startup as a fresh registration.
This leads to the mapper accepting an entity update rejected by the agent as a new entity.

The broker is not a reliable message store either,
as it only flushes retained messages to disk periodically or on graceful shutdowns.
So an abrupt power off can lead to all unflushed messages to be lost.


The diagram shows the first failure in the table below.

```mermaid
sequenceDiagram
    autonumber
    participant C as Client
    participant B as Broker
    participant A as Agent
    participant M as Mapper
    C->>B: registration: te/device/child01// {"@type": "child-device"}
    B->>A: registration
    B->>M: registration
    Note over A: stores child01 as child-device
    Note over M: creates child01 in the cloud, keeps it in its in-memory entity cache
    Note over A,M: agent and mapper stop
    C->>B: te/device/child01// {"@type": "child-device", "@parent": "device/child0//"}
    Note over B: replaces the retained registration
    Note over A,M: agent and mapper restart
    B->>A: te/device/child01// {"@type": "child-device", "@parent": "device/child0//"}
    B->>M: te/device/child01// {"@type": "child-device", "@parent": "device/child0//"}
    Note over A: moves child01 from main to child0
    Note over M: has no record of the old child01, creates a new child01 under child0, while the old child01 also stays in the cloud
```

Here are a few other variations of the same undelying issue:

| Failure | Change from the diagram | What a user sees |
|---|---|---|
| <a id="changes-missed-while-mapper-down"></a>**Changes missed while the mapper is down** | Shown in the diagram; a deletion at step 4 is also missed the same way | Entity updates or deletions made while the mapper was down are not applied to the cloud |
| <a id="entities-lost-on-broker-restart"></a>**Entities lost on broker restart** | After step 3, the broker shuts down before it flushes the registration to disk, after the restart, the broker has nothing to replay and the mapper does not recongnise an entity that it accepted previously, rejecting all data from it | Entities registered in one session are missing after a broker restart; the mapper diverges from its own earlier state and from the agent |
| <a id="deletion-lost-while-agent-down"></a>**Deletion lost while the agent is down** | Only the agent is down, step 4 is a deletion, and the broker restarts before the agent reconnects | The deletion is lost: it was queued in the agent's broker session, which the broker restart dropped. The mapper never deletes it from the cloud |

#### A twin value has more than one source

A twin value can come from the registration payload (inline),
from the `twin/` topic, and from the `inventory.json` for the main device .
The agent applies them in the order the broker replays them,
and the broker does not guarantee any defines order across topics.
This leads to indeterministic twin values based on which one wins.

The diagram captures the scenario where the inline value in registration message
and the twin topic are different:

```mermaid
sequenceDiagram
    autonumber
    participant C as Client
    participant B as Broker
    participant A as Agent
    C->>B: registration: te/device/pump001// {"@type": "child-device", "name": "Pump 001"}
    C->>A: publish: te/device/pump001///twin/name "Pump 1"
    alt broker delivers the registration first
        B->>A: te/device/pump001// {"name": "Pump 001", ...}
        Note over A: name is "Pump 001"
        B->>A: te/device/pump001///twin/name "Pump 1"
        Note over A: name is updated to "Pump 1"
    else broker delivers the twin topic first
        B->>A: te/device/pump001///twin/name "Pump 1"
        Note over A: name is "Pump 1"
        B->>A: te/device/pump001// {"name": "Pump 001", ...}
        Note over A: Latest name is replaced with stale value: "Pump 001"
        A->>B: Publish inline twin: te/device/pump001///twin/name "Pump 001"
        Note over B: Latest value: "Pump 1" is lost from the broker too
    end
```

| Failure | Scenario | What a user sees |
|---|---|---|
| <a id="inline-and-topic-twin-values-conflict"></a>**Inline and topic twin values conflict** | Shown in the diagram | Inline twin values in the registration conflict with `twin/` topic values and the final value is non deterministic |
| <a id="invalid-twin-keys-accepted-on-registration"></a>**Invalid twin keys accepted on registration** | At step 1, the registration carries a twin key that the twin APIs reject (e.g: with `@` prefix); the agent accepts it | Invalid twin keys are accepted through the registration payload but rejected in update payload |
| <a id="twin-update-reverts-after-restart"></a>**Twin update reverts after restart** | The same message order race on an agent restart after step 2 | A twin value updated using the twin API reverts to the older inline value after an agent restart |
| <a id="twin-value-flips-across-restarts"></a>**Twin value flips across restarts** | Both branches: which one runs depends on the replay order, so repeated restarts can give different results | A twin value flips between two values after an agent restart |
| <a id="main-device-twin-from-stale-source"></a>**Main device twin restored from a stale source** | The entity is the main device, and `inventory.json` is a third source applied at startup, next to steps 6 to 10 | The main device's twin takes a value from a stale source after a restart |

#### No ordering across topics

A registration and the data that follows hit different topics,
both from the client to the mapper and from the mapper to Cumulocity.
Neither the broker nor Cumulocity guarantees order across topics,
and no confirmation exists that the client or the mapper could wait on.

The diagram shows the first failure in the table below.

```mermaid
sequenceDiagram
    autonumber
    participant C as Client
    participant B as Broker
    participant M as Mapper
    participant Y as Cumulocity
    C->>B: te/device/pump001// {"@type": "child-device", "name": "Pump A"}
    C->>B: te/device/pump001///m/env {"temp": 21}
    B->>M: registration
    B->>M: measurement
    M->>Y: s/us: 101 (create pump001 as "Pump A")
    M->>Y: s/us/pump001: measurement
    alt processes the measurement first
      Note over Y: creates pump001 with the default name and type
      Note over Y: ignores the 101 because pump001 already exists
    else processes the 101 first
      Note over Y: creates pump001 with the provided name
    end
```

| Failure | Change from the diagram | What a user sees |
|---|---|---|
| <a id="cloud-entity-created-with-defaults"></a>**Cloud entity created with defaults** | Shown in the diagram | The cloud entity has the default `name` and `type` instead of the ones the user provided |
| <a id="premature-auto-registration"></a>**Premature auto-registration** | Steps 3 and 4 arrive in the opposite order, and the mapper auto-registers `pump001` from the measurement | Data published right after a registration is processed before it, and the entity is auto-registered prematurely |

#### Other failures

| Failure | What a user sees | Cause |
|---|---|---|
| <a id="mqtt-and-http-disagree-on-parent-order"></a>**MQTT and HTTP disagree on parent-before-child** | Registering a child before its parent succeeds over MQTT and fails over HTTP | Deliberate: each API behaves as its shape allows; HTTP can give immediate feedback, MQTT cannot |
| <a id="unstarted-service-shown-as-up"></a>**Unstarted service shown as up** | A service that never started shows as `up` in the cloud | The mapper must supply a status in the `102` message and hardcodes `up` |
| <a id="re-registration-wipes-external-id"></a>**Re-registration wipes the external id** | Re-publishing a registration to change the parent wipes the external id | An MQTT update is a full replace, not a merge |
| <a id="empty-publish-deletes-subtree"></a>**Empty publish deletes a subtree** | An accidental empty publish deletes a device and its subtree | An empty payload means "delete the entity and its subtree" |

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

### How it works

Clients still register entities over the `te/+/+/+/+` MQTT topics or HTTP.
The agent consumes these as requests and builds the entity store from them.
It assigns and tracks  sequence numbers for all lifecycle events that it sees.
These sequence numbers are used for delta syncing mappers.
It serves the entity snapshot via HTTP for conusmers like mappers,
and also publishes lifecycle events on `te/entities/events` topic while live.

The mapper no longer builds its entity cache from the `te/+/+/+/+` topics.
It learns about entities only from the agent:
from a snapshot over HTTP when it starts or reconnects,
and lifecycle events on `te/entities/events` while it runs.

Twin data and telemetry still go directly from the client to the mapper
through the broker, as they do today.

The following diagram captures this scheme:

```mermaid
sequenceDiagram
    autonumber
    participant C as Client
    participant B as Broker
    participant A as Agent
    participant M as Mapper
    participant Y as Cumulocity
    A->>B: subscribe te/+/+/+/+ (registration requests)
    M->>B: subscribe te/entities/events (lifecycle events, NOT te/+/+/+/+)
    M->>B: subscribe te/+/+/+/+/twin/+ and te/+/+/+/+/m/+
    C->>B: te/device/child01// (@type, @parent)
    C->>B: te/device/child01///twin/name and twin/type
    C->>B: te/device/child01///m/environment
    B->>A: te/device/child01//
    Note over A: validates it, stores it with seq 10
    B->>M: twin values and measurement
    Note over M: does not know child01 yet, so holds them
    A->>B: te/entities/events (seq 10, created child01)
    B->>M: te/entities/events (seq 10, created child01)
    M->>Y: create child01, with the held name and type
    Note over M,Y: mapper waits until Cumulocity confirms child01 exists
    Note over M: persists seq 10 as applied to the cloud
    M->>Y: publish the rest of the cached messages, in order
```

* Steps 1 to 3: only the agent subscribes to the registration topics.
  The mapper subscribes to the agent's event channel and to the twin and telemetry topics.
* Steps 4 to 6: the client publishes the registration, the twin values and a measurement.
* Step 7: the agent validates the registration and stores it with the next sequence number, say 10.
* Step 8: the twin values and the measurement usually reach the mapper before the agent's event.
  The mapper does not know `child01` yet, so it caches them instead of auto-registering `child01`.
* Steps 9 and 10: the agent publishes the `created` lifecycle event for `child01`.
* Step 11: the mapper creates `child01` in Cumulocity, using the held `name` and `type`.
* Step 12: once Cumulocity confirms that `child01` exists,
  the mapper sends the rest of the held data in order,
  and persists 10 as the last sequence it has applied to the cloud.

The sections below take the root causes from the [failure catalogue](#failure-catalogue) one at a time,
and show which part of this flow removes each one.
The [agent changes](#agent-changes) and [mapper changes](#mapper-changes) give the details.

#### One validation, at the agent

Fixes: [agent and mapper validate entity registrations independently](#agent-and-mapper-validate-entity-registrations-independently).

The agent validates registrations and updates with one rule set ([AG3](#ag3-one-validation-rule-set-for-entity-metadata)).
The mapper does not validate entity metadata and does not auto-register entities from data
([MP2](#mp2-no-independent-entity-metadata-validation)).
It applies what the agent's lifecycle events carry which is already validated.
So an entity reaches the cloud only if the agent accepted it,
and every entity the agent accepted reaches the cloud.

The registration topics become requests to the agent ([AG1](#ag1-entity-topics-are-requests)).
A rejected request stays on the broker, but no consumer reads it,
so it can no longer reach the cloud, or replace a valid entity when the mapper restarts.
The result of a request goes to the lifecycle events channel when it is accepted,
and to `te/errors` when it is rejected.

#### Mappers follow the agent's event log

Fixes: [the mapper rebuilds its state from the broker on every restart](#the-mapper-rebuilds-its-state-from-the-broker-on-every-restart).

The agent gives every accepted change the next sequence number ([AG6](#ag6-sequence-number-in-entity-lifecycle-events)),
persists it in its entity log,
and publishes it as a lifecycle event ([AG5](#ag5-new-entity-lifecycle-events-channel)).
The numbers have no gaps, so a consumer that gets 1045 right after 1043 knows that it missed 1044.
The same log is served over HTTP ([AG7](#ag7-rest-endpoint-for-entity-changes)):
`GET /te/v1/entities/changes` returns every entity, and a tombstone for every deleted one,
and `?since=<seq>` returns only the entries changed after `seq`.

The mapper persists one number:
the last sequence it has fully applied to the cloud ([MP6](#mp6-mapper-persistence)).
Whenever it reconnects with the broker,
it only fetches the changes from the last seen event/sequence number.
It never rebuilds its state from the retained entity metadata messages,
so retained messages lost by the broker no longer matter to it.

```mermaid
sequenceDiagram
    autonumber
    participant M as Mapper
    participant B as Broker
    participant A as Agent
    M->>B: subscribe te/entities/events
    M->>A: GET /te/v1/entities/changes?since=0
    A-->>M: every entity and tombstone, upto seq: 100
    Note over M: loads its entity cache and persists seq: 100
    B->>M: event seq 99 (event while the snapshot was being prepared)
    Note over M: discards, as already received in the snapshot
    A->>B: te/entities/events (seq 101: created child01)
    B->>M: te/entities/events (seq 101)
    Note over M: applies and advances seq to 101
    opt mapper restart, after agent advances
        Note over M: Restart
        M->>A: GET /te/v1/entities/changes?since=101
        A-->>M: lifecycle events above 101
    end
```

* Step 1: the mapper subscribes to the event channel before it fetches the snapshot,
  so an event published during the fetch is not lost.
* Steps 2 and 3: the mapper fetches the full snapshot ([MP1](#mp1-sync-entity-snapshot-from-the-agent))
  and loads them into its entity cache.
* Step 4: Events that were already seen are discarded.
* Steps 6 and 7: Events higher than the last persisted one are applied.
* Steps 7 and 8: when the mapper reconnects to the broker,
  it fetches only the changes since the last sequence it saw.

#### One source per twin value

Fixes: [a twin value has more than one source](#a-twin-value-has-more-than-one-source).

An MQTT registration carries only the core `@` keys.
Twin data comes only from the `twin/<key>` topics
([AG4](#ag4-deprecate-inline-twin-data-in-registration-payload)),
so the order in which the broker replays the topics no longer decides the value.

An HTTP `POST` can still carry twin data when it creates an entity.
The agent publishes that data on the `twin/` topics before the `created` event,
so it is not a second source.
Lifecycle events carry no twin data either:
the mapper reads twin values from the `twin/` topics like any other consumer.

For the main device,
the agent applies `inventory.json` only when the file has changed since it was last applied
([AG9](#ag9-inventoryjson)),
so a restart cannot replace a newer twin value with the value from the file.

#### Data waits for its entity

Fixes: [no ordering across topics](#no-ordering-across-topics).

The order is lost at two points, and the mapper holds data at both.

Between the client and the mapper,
data for a new entity usually arrives before its `created` event (step 8 in the first diagram),
because the registration now goes through the agent.
The mapper keeps that data in a buffer per entity
([MP3](#mp3-pending-buffer-per-entity)), instead of auto-registering the entity.
Twin data, events and alarms are kept;
only measurements are dropped when the buffer is full.
The buffer also gives the cloud entity its initial `name` and `type`.

Between the mapper and Cumulocity,
the create message and the data use different topics, and the create message is not acknowledged.
The mapper looks up the new entity's external id until Cumulocity returns it,
and holds the entity's data until then ([MP4](#mp4-confirmed-cloud-creation)).
The cost is a short delay before the first data of a new entity reaches the cloud.

#### Other changes

These changes fix the [other failures](#other-failures), which do not share a root cause:

* Parent and external id changes reach the cloud over HTTP, which can fail.
  The mapper keeps retrying them until they are applied ([MP5](#mp5-reconciliation-of-desired-cloud-state)),
  and the persisted sequence does not move past a change until it is applied or fails for good.
* A deletion is a change in the same log.
  Deletion over HTTP is recorded by the agent before it responds,
  so a broker restart cannot drop it ([AG8](#ag8-deletion-by-default-limited-to-leaf-entities-only)).
* An MQTT registration is a full declaration.
  A declaration that drops a core key that was set explicitly before is rejected,
  so a forgotten `@id` or `@parent` cannot silently change the entity in the cloud
  ([AG2](#ag2-entity-metadata-full-update-semantics)).
* An empty retained payload deletes only a leaf entity.
  Cascading deletion is available over HTTP only
  ([AG8](#ag8-deletion-by-default-limited-to-leaf-entities-only)).
* New services are created with status `unknown` until their first health message
  ([MP7](#mp7-service-initial-health-status)).

### Agent changes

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

- [Refused registration reaches the cloud](#refused-registration-reaches-cloud): the registration stays on the broker, but no consumer reads it
- [Broken registration stays on the broker](#broken-registration-stays-on-broker)

**Breaks.**

`tedge mqtt sub 'te/+/+/+/+'` is no longer the entity list.
The documentation that advertises it as such changes to point at the HTTP listing.

#### AG2: Entity metadata full update semantics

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

- [Re-registration wipes the external id](#re-registration-wipes-external-id)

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

- [Registration skips update validation](#registration-skips-update-validation)
- [Mapper refuses what the agent accepts](#mapper-refuses-what-agent-accepts), together with MP2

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

- All of [a twin value has more than one source](#a-twin-value-has-more-than-one-source); for [main device twin restored from a stale source](#main-device-twin-from-stale-source), only the inline source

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
`GET /te/v1/entities` stays the end-user view
and may still return twin data for convenience.
It carries no sequence: consumers sync from `/te/v1/entities/changes` (AG7) instead.

**Fixes**

- [Changes missed while the mapper is down](#changes-missed-while-mapper-down), together with AG6 and MP1
- [Entities lost on broker restart](#entities-lost-on-broker-restart), together with AG6 and MP1

**Breaks.** Nothing. Additive.

#### AG6: Sequence number in entity lifecycle events

A sequence is persisted with each change
in the entity log and carried by every event.
It is contiguous: every published event takes the next number, and only published events take one.
A no-op request takes none, and neither does a twin change.
The changes endpoint (AG7) returns the last sequence the agent recorded
in its response body,
and the consumer discards events at or below it.
`GET /te/v1/entities` carries no sequence.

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

- [Changes missed while the mapper is down](#changes-missed-while-mapper-down), together with AG5 and MP1
- [Entities lost on broker restart](#entities-lost-on-broker-restart), together with AG5 and MP1

**Breaks.**

Nothing

#### AG7: REST endpoint for entity changes

`GET /te/v1/entities/changes` returns the current state of every entity,
and a tombstone for every deleted one,
each stamped with the sequence of its last change.
`?since=<seq>` narrows it to the entries above `seq`:
the minimal set of changes a consumer missed, not the full history.
Each entry has the shape of a lifecycle event (AG5),
and the response carries the sequence it is current to (AG6) in a top-level `seq`:

```json
{
  "seq": 1042,
  "changes": [
    {"seq": 1, "event": "created", "entity": "device/main//", "@type": "device"},
    {"seq": 1038, "event": "updated", "entity": "device/child01//", "@type": "child-device", "@parent": "device/main//"},
    {"seq": 1042, "event": "deleted", "entity": "device/child05//", "@id": "tedge-child05"}
  ]
}
```

The agent reads the sequence and the entries in one atomic step,
so the response holds exactly the changes up to that sequence.
The top-level `seq` is needed even though entries carry their own:
a `since` response with no changes has no entries,
and a pruned tombstone takes its sequence with it.

The `entity_store.jsonl` log is compacted to the latest record per entity,
stamped with its sequence.
A deleted entity leaves a tombstone with its sequence and its last `@id`,
instead of being removed from the log as it is today.
The `@id` is kept, as it is required to delete the twin from the cloud as well.
Tombstones are small and may be kept indefinitely.

**Why**

A plain entity list shows the current state of every entity, but not which ones changed,
and a deleted entity is simply absent from it.
Without this endpoint, every consumer has to persist and diff its own copy
of the entity set to find what changed while it was down.

One endpoint serves both the snapshot and the delta,
in the same shape as the events,
so a consumer parses one format.
It is separate from `GET /te/v1/entities`,
which stays the end-user view and may include twin data.
Syncing from that view would give consumers twin data from two sources,
the problem AG4 removes.

**Fixes**

- [Changes missed while the mapper is down](#changes-missed-while-mapper-down), together with MP6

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

- [Deletion lost while the agent is down](#deletion-lost-while-agent-down)
- [Empty publish deletes a subtree](#empty-publish-deletes-subtree): an accidental clear deletes at most one leaf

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

- [Main device twin restored from a stale source](#main-device-twin-from-stale-source), the `inventory.json` source

**Breaks.**

Nothing.

### Mapper changes

The c8y mapper is the reference implementation.
The aws and az mappers do not process registrations today and are unaffected.

#### MP1: Sync entity snapshot from the agent

When the mapper process starts,
it subscribes to the event channel,
then fetches the full snapshot from `GET /te/v1/entities/changes` (AG7).
It loads every live entity into its entity store
and reconciles with the cloud only the entries above its persisted sequence (MP6),
tombstones included.
It discards events at or below the snapshot sequence and applies the rest.
At startup it retries the fetch until the agent answers
and forwards nothing before the first fetch succeeds.

While running, it re-syncs with `?since=<last seen seq>` instead of the full snapshot
when it reconnects to the broker, when the agent's health status flips to `up`,
or when it sees a gap in the sequence.

**Why**

A process start needs the full snapshot, not only the changes since the persisted sequence:
the mapper persists only that sequence,
so it must also rebuild its store of the entities that did not change.
While running, its store is intact and the delta is enough.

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

- [Changes missed while the mapper is down](#changes-missed-while-mapper-down)
- [Entities lost on broker restart](#entities-lost-on-broker-restart)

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
They disagree in both directions: [mapper refuses what the agent accepts](#mapper-refuses-what-agent-accepts), and [refused registration reaches the cloud](#refused-registration-reaches-cloud).

**Fixes**

- [Mapper refuses what the agent accepts](#mapper-refuses-what-agent-accepts)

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

- [Premature auto-registration](#premature-auto-registration) (mitigated)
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

- [Cloud entity created with defaults](#cloud-entity-created-with-defaults)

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

- [Changes missed while the mapper is down](#changes-missed-while-mapper-down), for parent changes
- [Mapper refuses what the agent accepts](#mapper-refuses-what-agent-accepts), the derived-id case

**Breaks.**

Nothing.

#### MP6: Mapper persistence

The mapper persists just one number:
the last sequence up to which every change has been applied to the cloud.
On restart it fetches the full snapshot (AG7) to rebuild its entity store,
and reconciles with the cloud only the entries above that sequence.
A tombstone carries the last `@id`, which is all a cloud deletion needs.

The sequence moves forward only when every change up to it is applied.
A change that fails with a non-retryable error (MP5) is reported on `te/errors`
and the sequence moves past it, so one broken entity cannot block the rest.

**Why**

A plain entity list does not show what was updated or deleted.
The changes endpoint (AG7) stamps every entry with its sequence and keeps tombstones,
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

- [Changes missed while the mapper is down](#changes-missed-while-mapper-down)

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

- [Unstarted service shown as up](#unstarted-service-shown-as-up)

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

### Failure coverage

Every failure in the [failure catalogue](#failure-catalogue) and the changes that fix it.

| Failure | Fixed by |
|---|---|
| [Refused registration reaches the cloud](#refused-registration-reaches-cloud) | [AG1](#ag1-entity-topics-are-requests), [MP2](#mp2-no-independent-entity-metadata-validation) |
| [Registration skips update validation](#registration-skips-update-validation) | [AG3](#ag3-one-validation-rule-set-for-entity-metadata) |
| [Mapper refuses what the agent accepts](#mapper-refuses-what-agent-accepts) | [AG3](#ag3-one-validation-rule-set-for-entity-metadata), [MP2](#mp2-no-independent-entity-metadata-validation), [MP5](#mp5-reconciliation-of-desired-cloud-state) |
| [Broken registration stays on the broker](#broken-registration-stays-on-broker) | [AG1](#ag1-entity-topics-are-requests), [MP1](#mp1-sync-entity-snapshot-from-the-agent) |
| [Changes missed while the mapper is down](#changes-missed-while-mapper-down) | [AG5](#ag5-new-entity-lifecycle-events-channel), [AG6](#ag6-sequence-number-in-entity-lifecycle-events), [AG7](#ag7-rest-endpoint-for-entity-changes), [MP1](#mp1-sync-entity-snapshot-from-the-agent), [MP5](#mp5-reconciliation-of-desired-cloud-state), [MP6](#mp6-mapper-persistence) |
| [Entities lost on broker restart](#entities-lost-on-broker-restart) | [AG5](#ag5-new-entity-lifecycle-events-channel), [AG6](#ag6-sequence-number-in-entity-lifecycle-events), [MP1](#mp1-sync-entity-snapshot-from-the-agent) |
| [Deletion lost while the agent is down](#deletion-lost-while-agent-down) | [AG8](#ag8-deletion-by-default-limited-to-leaf-entities-only) |
| [Inline and topic twin values conflict](#inline-and-topic-twin-values-conflict) | [AG4](#ag4-deprecate-inline-twin-data-in-registration-payload) |
| [Invalid twin keys accepted on registration](#invalid-twin-keys-accepted-on-registration) | [AG4](#ag4-deprecate-inline-twin-data-in-registration-payload) |
| [Twin update reverts after restart](#twin-update-reverts-after-restart) | [AG4](#ag4-deprecate-inline-twin-data-in-registration-payload) |
| [Twin value flips across restarts](#twin-value-flips-across-restarts) | [AG4](#ag4-deprecate-inline-twin-data-in-registration-payload) |
| [Main device twin restored from a stale source](#main-device-twin-from-stale-source) | [AG4](#ag4-deprecate-inline-twin-data-in-registration-payload), [AG9](#ag9-inventoryjson) |
| [Cloud entity created with defaults](#cloud-entity-created-with-defaults) | [MP3](#mp3-pending-buffer-per-entity), [MP4](#mp4-confirmed-cloud-creation) |
| [Premature auto-registration](#premature-auto-registration) | [MP2](#mp2-no-independent-entity-metadata-validation), [MP3](#mp3-pending-buffer-per-entity) (mitigated) |
| [MQTT and HTTP disagree on parent-before-child](#mqtt-and-http-disagree-on-parent-order) | Not changed: kept by design |
| [Unstarted service shown as up](#unstarted-service-shown-as-up) | [MP7](#mp7-service-initial-health-status) |
| [Re-registration wipes the external id](#re-registration-wipes-external-id) | [AG2](#ag2-entity-metadata-full-update-semantics) |
| [Empty publish deletes a subtree](#empty-publish-deletes-subtree) | [AG8](#ag8-deletion-by-default-limited-to-leaf-entities-only) (mitigated) |

## Compatibility and migration

* The mapper does not start without the agent.
* The retained entity topics (`te/+/+/+/+`) are no longer the entity list.
  Read it from `GET /te/v1/entities` instead.
* Twin data in an MQTT registration are rejected.
  Publish each twin value on its own `twin/<key>` topic instead.
* An MQTT registration replaces the previous one; partial updates over MQTT stop working.
* Previously silent invalid registrations are rejected with feedback.
* An MQTT declaration that omits a previously set core key (`@id`, `@parent` or `@health`) is rejected.
  Resetting such a key to its default goes through HTTP `PATCH`.
* The first data of a new entity reaches the cloud after its creation is confirmed.
* Cascading deletion over MQTT stops working. That's limited to HTTP.
* New services show `unknown` status until their first health message.
  Monitoring that relied on new services showing `up` sees `unknown` instead.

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
* Are tombstones for deleted entities kept indefinitely or pruned? When?
  A mapper that restarts reconciles deletions from tombstones above its persisted sequence (MP1, MP6),
  so a tombstone pruned before every consumer has passed its sequence
  leaves that entity in the cloud.
  The agent does not know the consumers' sequences,
  so pruning needs either a retention bound that consumers must catch up within,
  or a way for consumers to report the sequence they have applied.
* Introduce a grace period before auto-registration or not.
* Pending buffer and hold queue bounds, and how overflow is exposed.
* How to make `@id` derivation pluggable through flows.
