## Context

This change gives `mappers.az.*` and `mappers.aws.*` the key sets of `az.*` and `aws.*`,
moves the cloud `device` table into one shared group,
and makes `mappers.<cloud>.device.id` fail where `<cloud>.device.id` fails (see [proposal](proposal.md)).

Constraints:

- `tedge_config` is not modified. Where the two engines disagree, the engine side changes, or the difference is pinned by a test that names it.
- `tedge_mapper_config` uses `tedge_config` only in `[dev-dependencies]`.
- The model types are copies of `tedge_config::models` types, not `#[derive(Facet)]` on them, so the binary does not carry two sets of reflection metadata during the migration (plan step 14 removes the copies).
- Everything stays behind the `tedge` crate's `mapper-config` feature.
- The prototype (`prototypes/facet-config/crates/mapper-config/src/lib.rs`, `CloudSchema::{source, load, reserialize}`) leaves az and aws on the generic schema with a TODO.
  The schemas follow the production c8y schema from #4441; the shared device group follows the prototype's `shared::MapperDeviceConfig`.

## Goals / Non-Goals

**Goals:**

- `tedge config get/set/unset/add/remove/list` give the same keys, defaults, docs and examples for `mappers.az.*` as for `az.*`, and for `mappers.aws.*` as for `aws.*`, plus `cloud_type`.
- `mappers.<cloud>.device.id` gives the same value or failure as `<cloud>.device.id`, except where an explicit id is set.

**Non-Goals, later in this migration:**

- The mapper runtime, `MapperConfig<T>` and `custom/resolve.rs`.
  They keep reading through the old code until plan steps 7 and 8.
- A default for the generic schema's `device.id`, which the custom mapper runtime derives from the certificate.
  It belongs with plan step 7, which moves that runtime onto the engine.
- The legacy group alias `azure.*` → `az.*`.
  It belongs to legacy key routing (plan step 9); a directory `mappers/azure/` stays a generic mapper.
- A binary-size measurement.
  While both engines are compiled in, the size difference is the whole cost of the new engine, with none of the saving from deleting the old one.
  The first comparison of like with like is after plan step 9, when the cloud tables leave `define_tedge_config!`.
- Reading the generic `device.root_cert_path` as an alias of the cloud schemas' `root_cert_path`.
  Without it, changing a generic mapper's `cloud_type` to a cloud drops the root certificate path, and the `--force` guard names it.
  It comes in its own change, so that a `cloud_type` conversion keeps the path.

**Non-Goals, outside this migration:**

- Keys in the cloud schemas beyond those `tedge_config` has, such as the generic `bridge.clean_session`, `bridge.tls.enable`, and `auth_method` and `credentials_path` for az and aws.
  The built-in bridges hard-code these settings (clean session `true` for c8y and `false` for az and aws, TLS always on, certificate authentication for az and aws), so the keys would be accepted and then ignored.
  A key is added together with the runtime feature that reads it, to the schemas of the clouds that support it.
  Until then, the `--force` guard on a `cloud_type` change names these keys when a conversion drops them.
- Defining keys once and including them at the top level of several schemas.
  An `extern` group can only be mounted under its own group name, so this needs a new macro feature: adding a schema's keys at the top level, and merging two groups that share a name, such as `bridge`.
  It is worth building when several clouds share a set of top-level keys.

**Non-Goals, not planned:**

- Cargo features for the cloud schemas.
  `tedge_config` has no features: its `c8y`, `az` and `aws` tables exist in every build, and the `tedge` crate's `c8y`, `azure` and `aws` features only gate the bridge and connect code.
  The facet schemas follow it, so a cloud's configuration can be read and written whether or not that cloud's mapper is compiled in, and plan step 9 can route `az.*` to `mappers.az.*` in every build.
- A port in a cloud schema's `url`.
  `tedge_config` takes a bare domain for `c8y.url`, `az.url` and `aws.url`, and c8y keeps its ports in `c8y.http` and `c8y.mqtt`.
  The cloud schemas do the same, so a generic mapper's `url = "host:port"` is reported by the `--force` guard when it is converted to a cloud.

## Decisions

### The cloud schemas share one `device` group

A new `CloudDevice` schema in `device.rs` holds `id, key_path, cert_path, csr_path, key_uri, key_pin`,
and `C8yMapperConfig`, `AzMapperConfig` and `AwsMapperConfig` mount it with `device: extern CloudDevice`, as the prototype's `shared::MapperDeviceConfig` does.
The c8y schema moves onto it first, unchanged, in its own commit, so the c8y parity tests show that the move changes nothing.
`id`'s `from_key_via` names `cert_path` relative to the group, and the mount remaps it to the mapper's `device.cert_path`; `from_root` keys are not remapped.
The engine's `extern` tests cover `from_key_via`, `from_key` and `from_root` inside a group, but not a default with several sources, so a test for that comes with the move.

The three legacy tables differ only in one example: aws's `device.key_uri` example is `pkcs11:model=PKCS%2315%20emulated`, c8y's and az's are `pkcs11:token=my-pkcs11-token;object=my-key`.
That affects docs, not behaviour, so the group uses the c8y example and the docs parity test lists `aws.device.key_uri`'s example as an accepted difference.

The generic `MapperConfig` keeps its own `device` table.
Its keys differ (it has `device.root_cert_path` and no `csr_path`, `key_uri` or `key_pin`),
its paths are relative to the mapper directory,
and its key set is pinned to the custom mapper runtime's `custom_mapper_schema_keys()`.

### `device.id` fails where `tedge_config` fails

`tedge_config` reads `<cloud>.device.id` as:
the common name of the cloud's certificate,
else an explicit `<cloud>.device.id`,
else the root `device.id` set in `tedge.toml` or the environment (never the root certificate's common name),
else an error saying why the certificate could not be read.

The shared group reads `device.id` as:

```text
default(
    from_key_via(key = "cert_path", function = "certificate_common_name"),
    from_root_explicit = "device.id",
)
```

so the value is
an explicit `device.id`,
else the certificate's common name,
else the explicit root `device.id`,
else the certificate error.
Two changes make it so:

- `certificate_common_name` returns an error for a missing certificate, as it already does for a corrupt one, with `tedge_config`'s hint: "The device id is read from the device certificate. To set 'device.id' to some <id>, you can use `tedge cert create --device-id <id>`."
  A default with several sources already remembers the first derivation error and returns it when no later source gives a value.
  The root table's `device.id` then also fails without a certificate, as `tedge_config`'s does.
  `tedge config list` leaves out a key it cannot read, in both engines, so a device without a certificate still lists cleanly.
- A new engine default source, `from_root_explicit`, reads the root value only if it is set in the file or the environment.
  `from_root` resolves the root's own defaults, so it would take the root certificate's common name and hide the cloud's certificate error.
  A flag on `from_root` was rejected, because the macro's `default(...)` arguments are each one source with one value, and this keeps them that way.

The remaining difference is unchanged from #4441: an explicit `<cloud>.device.id` wins over a readable certificate, where `tedge_config` prefers the certificate.
The custom mapper runtime (#4398) already gives an explicit id priority, so mappers whose certificates share a common name can still use different ids.

The error says the failure is in `device.id`, derived from the mapper's `device.cert_path`.
`tedge_config` names `device.id` without the cloud prefix; the facet error names the path that failed, which says more.

### `TimeFormat` uses a string proxy

`mapper.timestamp_format` is the only key with a new type.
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
The `note = "…"` on `root_cert_path` becomes part of its `///` doc comment, as in the c8y schema, so `tedge config list --doc` matches.

### Tests that used az and aws as generic mappers move

Four existing tests in `tedge_mapper_config/src/tests.rs` relied on `mappers/az/` and `mappers/aws/` having the generic schema:
`group_key_reaches_base_mapper_when_a_profile_is_named_after_the_group` (sets `bridge.clean_session`),
the `az` and `aws` cases of `builtin_mapper_keys_are_overridden_by_the_env_variables_of_the_legacy_cloud_key` (expect `example.com:8883`, which `ConnectUrl` rejects),
and `setting_cloud_type_leaves_other_keys_unchanged` (sets `cloud_type = "az"` and expects the generic key set).
Each keeps its intent with keys the new schemas have:
the profile test sets `mappers.az.bridge.topic_prefix`,
the env cases expect `example.com`,
and the `cloud_type` test is replaced by a case in the existing cloud_type conversion tests (generic → az drops `bridge.tls.enable` and requires `--force`).

## Parity checks against `tedge_config`

All in `legacy_parity_tests.rs`, parametrised over `c8y`, `az` and `aws` with `rstest` where the c8y test already exists:

- key set equals `READABLE_KEYS` under the cloud prefix, plus `cloud_type`;
- docs and examples equal, key by key, with `note` included (`device.id` may extend the legacy doc, as for c8y; `aws.device.key_uri`'s example differs);
- defaults equal on an empty `mapper.toml`, with and without a root certificate;
- values set in `mapper.toml` read the same through both engines, for every group;
- `device.id` gives the same value **or the same failure** in every certificate setup:
  root certificate, own certificate, own certificate missing, own certificate corrupt, root certificate corrupt, no certificate, each with and without an explicit root `device.id`.
  The comparison keeps errors as errors instead of mapping them to `None`, which is how the current tests miss the missing and corrupt cases;
- an explicit `device.id` beats a readable certificate, unlike `tedge_config` (the one pinned difference);
- `TimeFormat` accepts, rejects and renders the same strings as `tedge_utils::timestamp::TimeFormat`;
- `TEDGE_AZ_*` / `TEDGE_AWS_*` (and `_PROFILES_<p>_`) variables give the same values through both engines.

The cross-engine write tests in `crates/core/tedge/tests/main.rs` gain `az` and `aws` cases: a value written through one engine reads the same through the other, both write the same TOML, no empty groups, unrelated keys survive.

## Risks / Trade-offs

- [`mappers.c8y.device.id` now fails in setups where #4441 returned the root certificate's common name] → Only builds with `mapper-config` are affected, and the new result is the one `c8y.device.id` already gives.
- [A missing certificate is now an error for every `device.id` read, not unset] → `tedge config list` already leaves out keys it cannot read, and the runtime still reads `device.id` through `tedge_config` until plan step 7.
- [A custom mapper with `cloud_type = "az"` or `"aws"` is now read with the cloud schema, so its generic keys (`bridge.tls.enable`, `credentials_path` …) become unknown and writes are refused] → Same rule #4441 introduced for `cloud_type = "c8y"`; the refusal names the keys and the file is never changed.
- [Duplicated model type `TimeFormat` drifts from `tedge_utils`] → Pinned by the parity test until plan step 14 deletes the copy.
