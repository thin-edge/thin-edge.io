## Context

This change gives `mappers.az.*` and `mappers.aws.*` the key sets of `az.*` and `aws.*`,
puts each cloud schema behind a cargo feature,
and measures what the schemas cost in binary size (see [proposal](proposal.md)).

Constraints:

- `tedge_config` is not modified. Where the two engines disagree, the engine side changes, or the difference is pinned by a test that names it.
- `tedge_mapper_config` uses `tedge_config` only in `[dev-dependencies]`.
- The model types are copies of `tedge_config::models` types, not `#[derive(Facet)]` on them, so the binary does not carry two sets of reflection metadata during the migration (plan step 14 removes the copies).
- Everything stays behind the `tedge` crate's `mapper-config` feature.
- The prototype (`prototypes/facet-config/crates/mapper-config/src/lib.rs`, `CloudSchema::{source, load, reserialize}`) leaves az and aws on the generic schema with a TODO.
  The pattern to follow is the production c8y schema from #4441, not the prototype's c8y schema, which has only a handful of keys and a shared `extern` device group.

## Goals / Non-Goals

**Goals:**

- `tedge config get/set/unset/add/remove/list` give the same keys, defaults, docs and examples for `mappers.az.*` as for `az.*`, and for `mappers.aws.*` as for `aws.*`, plus `cloud_type`.
- A build without a cloud's feature does not compile that cloud's schema, and fails clearly on that cloud's mapper directories.
- One binary-size table that decides whether plan step 7 (the mapper runtime on the engine) opens.

**Non-Goals:**

- The mapper runtime, `MapperConfig<T>` and `custom/resolve.rs`. They keep reading through the old code until plan steps 7 and 8.
- Provenance (`tedge config get -v`). Plan step 6.
- The legacy group alias `azure.*` → `az.*`. It belongs to legacy key routing (plan step 9); a directory `mappers/azure/` stays a generic mapper.
- Removing the `mapper-config` feature. Plan step 7.

## Decisions

### Each schema inlines its own `device` table

`AzMapperConfig` and `AwsMapperConfig` each declare `device.{id, key_path, cert_path, csr_path, key_uri, key_pin}` inline,
with the same attributes as `C8yMapperConfig`'s `device` table:
`id` defaults first to the common name of the mapper's own `device.cert_path` certificate (`from_key_via`, `certificate_common_name`), then to root `device.id` (`from_root`);
the three paths default from the root `device.*` paths.

The engine supports `extern` groups, and the prototype shares one `MapperDevice` group between schemas.
It is not used here because the examples differ per cloud (aws's `device.key_uri` example is `pkcs11:model=PKCS%2315%20emulated`, c8y's and az's are `pkcs11:token=my-pkcs11-token;object=my-key`),
and the docs-and-examples parity test compares them key by key.
A shared group would need an example override mechanism the engine does not have, for six keys.

### `TimeFormat` uses a string proxy

`mapper.timestamp_format` is the only key whose type is new.
`TimeFormat { Rfc3339, Unix }` follows `SoftwareManagementApiFlag`: `#[facet(proxy = String)]` with `FromStr` and `Display`.
A proxy is needed because `tedge_config` writes `rfc-3339` to files but also reads the serde alias `rfc3339`,
and facet has no per-variant alias.
`FromStr` accepts `rfc-3339`, `rfc3339` and `unix`;
the proxy writes the serde form (`rfc-3339`) to the file;
`Display` matches `tedge_utils::timestamp::TimeFormat`'s `Display`, which is what `tedge config get az.mapper.timestamp_format` prints.
A parity test pins all three against `tedge_utils::timestamp::TimeFormat`.

### Legacy defaults become value defaults

`default(variable = "TimeFormat::Unix")` becomes `default(value = "unix")`;
`default(function = "az_mqtt_payload_limit")` becomes `default(value = "262144")` (aws: `131072`);
`default(function = "az_topic_prefix")` becomes `default(value = "az")` (aws: `aws`);
`default(function = "default_root_cert_path")` becomes `default(value = "/etc/ssl/certs")`;
`default(from_str = "60s")` becomes `default(value = "60s")`.
The `note = "…"` on `root_cert_path` folds into its `///` doc comment, as in the c8y schema, so `tedge config list --doc` matches.

### Cloud schemas are cargo features of `tedge_mapper_config`

`tedge_mapper_config` gains features `c8y`, `azure` and `aws`, all default-on, using the names the `tedge` and `tedge-mapper` crates already use.
Each gates its schema module and the model types only that schema uses
(c8y: `C8yAuthMethod`, `AutoLogUpload`, `SoftwareManagementApiFlag`, `IpAddress`, `AutoFlag`, `HostPort`; az and aws: `TimeFormat`).
Types shared by the cloud schemas (`ConnectUrl`, `TemplatesSet`, `MqttPayloadLimit`, `TopicPrefix`) are gated on any of the three features.
Types the generic or root schema uses (`AbsolutePath`, `Cryptoki`, `SecondsOrHumanTime`, `TlsEnable`, `AuthMethod`, `CloudType`) stay ungated.
The `tedge` crate depends on `tedge_mapper_config` with `default-features = false` and forwards with weak dependency features:
`c8y = ["tedge-mapper/c8y", "tedge_mapper_config?/c8y"]`, and likewise for `azure` and `aws`.

`CloudSchema` keeps all four variants, because `CloudType` always has three values and a file can name any of them.
The arms of a compiled-out schema resolve to an unavailable source instead of the generic schema.
Falling back to the generic schema was rejected: reads of cloud keys would report "unknown key" instead of the real cause,
and a forced `cloud_type` change would rewrite a valid file under the wrong schema.

### A compiled-out schema mounts a failing source

`CollidingMapper` in `schema.rs` already mounts a source that fails every read and write.
It becomes `UnavailableMapper` with a reason:
an environment prefix collision (today's behaviour) or a schema not in this build.
A new `ConfigError::SchemaNotBuilt { path, cloud, feature }` reads
"`<path>` needs the `<cloud>` schema, which this build of tedge does not include (cargo feature `<feature>`)".
`entries()` returns no keys for a compiled-out schema, so `tedge config list` omits that mapper's keys and warns once, as it does for a broken file.
`mutate_mapper_key` refuses a `cloud_type` change to a compiled-out cloud with the same error.

### Tests that used az and aws as generic mappers move

Four existing tests in `tedge_mapper_config/src/tests.rs` relied on `mappers/az/` and `mappers/aws/` having the generic schema:
`group_key_reaches_base_mapper_when_a_profile_is_named_after_the_group` (sets `bridge.clean_session`),
the `az` and `aws` cases of `builtin_mapper_keys_are_overridden_by_the_env_variables_of_the_legacy_cloud_key` (expect `example.com:8883`, which `ConnectUrl` rejects),
and `setting_cloud_type_leaves_other_keys_unchanged` (sets `cloud_type = "az"` and expects the generic key set).
Each keeps its intent with keys the new schemas have:
the profile test sets `mappers.az.bridge.topic_prefix`,
the env cases expect `example.com`,
and the `cloud_type` test is replaced by a case in the existing cloud_type conversion tests (generic → az drops `bridge.tls.enable` and requires `--force`).

### Size measurement

The PR description records the stripped size of the `tedge` release binary for `x86_64-unknown-linux-musl`, built with `just release`'s profile, at three revisions:
the parent of #4328 (no engine), `main` (engine with the c8y schema), and this branch;
each with default features plus `mapper-config`, and with `--no-default-features --features mapper-config`.
A row for `main` without `mapper-config` shows the cost when the feature is off, which must be zero.

## Parity checks against `tedge_config`

All in `legacy_parity_tests.rs`, parametrised over `az` and `aws` with `rstest`:

- key set equals `READABLE_KEYS` under `az.` / `aws.`, plus `cloud_type`;
- docs and examples equal, key by key, with `note` folded in (`device.id` may extend the legacy doc, as for c8y);
- defaults equal on an empty `mapper.toml`, with and without a root certificate;
- values set in `mapper.toml` read the same through both engines, for every group;
- `device.id` falls back the same way (own certificate, root certificate, root `device.id`, unset), and the explicit-id divergence already pinned for c8y is pinned for az and aws;
- `TimeFormat` accepts, rejects and renders the same strings as `tedge_utils::timestamp::TimeFormat`;
- `TEDGE_AZ_*` / `TEDGE_AWS_*` (and `_PROFILES_<p>_`) variables give the same values through both engines.

The cross-engine write tests in `crates/core/tedge/tests/main.rs` gain `az` and `aws` cases: a value written through one engine reads the same through the other, both write the same TOML, no empty groups, unrelated keys survive.

## Risks / Trade-offs

- [Feature gates make `mappers.az.*` disappear in a no-`azure` build while legacy `az.*` stays] → Acceptable while `mapper-config` is off by default. Plan step 9 routes `az.*` to `mappers.az.*` and must decide what a no-`azure` build does then; the decision is recorded in the open questions.
- [A custom mapper with `cloud_type = "az"` or `"aws"` is now read with the cloud schema, so its generic keys (`bridge.tls.enable`, `credentials_path` …) become unknown and writes are refused] → Same rule #4441 introduced for `cloud_type = "c8y"`; the refusal names the keys and the file is never changed. Only builds with `mapper-config` are affected.
- [The size table could show a cost the team does not accept] → That is the point of the gate: plan step 7 does not open until it is accepted. Nothing in this change depends on the answer.
- [Duplicated model type `TimeFormat` drifts from `tedge_utils`] → Pinned by the parity test until plan step 14 deletes the copy.

## Open Questions

- In plan step 9, should a build without a cloud's feature still route that cloud's legacy keys (`az.*`) to a schema, which would mean the legacy `az.*` keys keep working only if the schema is compiled in regardless of the feature?
- What binary-size delta is acceptable for plan step 7 to open? The plan defers it to the team; this change provides the numbers, not the threshold.
