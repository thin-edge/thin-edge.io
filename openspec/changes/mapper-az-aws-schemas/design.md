## Context

See [proposal](proposal.md).
This design operates under the following constraints:

- **`tedge_config` remains untouched.**
  Wherever the two engines disagree,
  we either adjust the `facet` side or add a test that explicitly documents the difference.
- **`tedge_mapper_config` only depends on `tedge_config` in `[dev-dependencies]`.**
- **Model types are copied from `tedge_config::models`** rather than deriving `Facet` on them directly.
  This avoids shipping two sets of reflection metadata in the binary during the migration;
  plan step 14 will delete these copies.
- **All changes remain gated** behind the `tedge` crate's `mapper-config` feature.
- The new schemas follow production's `c8y` schema (#4441),
  and the shared device group follows the prototype's `shared::MapperDeviceConfig`.

## Goals / Non-Goals

**Goals:**

- Ensure `mappers.az.*` and `mappers.aws.*` expose the same keys, defaults, documentation, and examples as `az.*` and `aws.*`,
  plus `cloud_type`.
- Ensure `mappers.<cloud>.device.id` returns the same value or error as `<cloud>.device.id`,
  except when an explicit ID is configured.

**Non-Goals (deferred to later in this migration):**

| Item | Planned Timing | Reason for Deferral |
|---|---|---|
| Mapper runtime, `MapperConfig<T>`, `custom/resolve.rs` | Plan steps 7, 8 | The runtime continues reading through `tedge_config` until then. |
| Default for the generic schema's `device.id` (the custom mapper runtime uses the certificate's CN) | Plan step 7 | Moves alongside the custom mapper runtime. |
| `azure.*` → `az.*` alias | Plan step 9 | Part of legacy key routing; `mappers/azure/` remains a generic mapper for now. |
| Binary-size measurement | After plan step 9 | Until then, both engines are compiled in, so measurements would only show the overhead and none of the savings. |
| Generic `device.root_cert_path` as an alias of cloud `root_cert_path` | Separate change | Allows `cloud_type` conversions to preserve the path; currently, `--force` reports it as dropped. |

**Non-Goals (outside this migration):**

- **Adding cloud keys that don't exist in `tedge_config`.**
  The built-in bridges hard-code the settings that generic keys would otherwise control:

  ```text
  key                    c8y            az / aws
  bridge.clean_session   true           false
  bridge.tls.enable      always on      always on
  auth_method            read           certificate only
  credentials_path       read           unused
  ```

  Accepting these keys now would silently ignore them.
  Each key should be added alongside the runtime feature that actually reads it,
  and only on clouds that support it.
  Until then, `--force` will flag them when a `cloud_type` conversion drops them.
- **Sharing top-level keys across multiple schemas.**
  The `extern` mechanism only mounts keys under its own group name:

  ```rust
  device: extern CloudDevice,   // supported: keys appear as device.*
  extern GenericMapperKeys,     // not supported: requires splicing at the top level
                                // and merging overlapping groups like `bridge`
  ```

  We can build top-level splicing later
  if several clouds end up sharing a common set of top-level keys.

**Non-Goals (not planned):**

- **Cargo features for individual cloud schemas.**
  `tedge_config` has no such features—its `c8y`, `az`, and `aws` tables exist in every build,
  while `tedge` crate features only gate bridge and connect code.
  The `facet` schemas match this behavior
  so plan step 9 can route `az.*` to `mappers.az.*` in all builds.
- **Allowing a port in a cloud `url`.**
  `tedge_config` expects a bare domain for `c8y.url`, `az.url`, and `aws.url`
  (with `c8y` ports configured separately in `c8y.http` and `c8y.mqtt`).
  When converting a generic mapper with `url = "host:port"` to a cloud mapper,
  `--force` will report it.

## Decisions

### Cloud schemas share a single `device` group

```rust
// device.rs
define_config! { CloudDevice { id, key_path, cert_path, csr_path, key_uri, key_pin } }

// c8y.rs, az.rs, aws.rs
device: extern CloudDevice,
```

- **`c8y` migrates first in its own commit**, with no behavioral changes;
  existing `c8y` parity tests will verify that nothing regresses.
- **Relative key resolution:** `from_key_via(key = "cert_path")` resolves relative to the group,
  so mounting it maps to `device.cert_path`.
  `from_root` keys are not remapped.
- **Test coverage:** Existing `extern` tests cover `from_key_via`, `from_key`, and `from_root` inside a group,
  but not defaults with multiple sources.
  We will add a test for that as part of this move.
- **Docs discrepancy:** The legacy tables differ in a single documentation example—AWS's `device.key_uri` uses `pkcs11:model=PKCS%2315%20emulated`.
  The shared group will use `c8y`'s example,
  and the docs parity test will mark AWS's example as an accepted difference.

The generic `MapperConfig` keeps its own `device` table.
It has a different key set (`device.root_cert_path`, and no `csr_path`, `key_uri`, or `key_pin`),
resolves paths relative to the mapper directory,
and is pinned to `custom_mapper_schema_keys()`.

### `device.id` fails in the same cases as `tedge_config`

```text
tedge_config  <cloud>.device.id          shared group  device.id
1. CN of own certificate                 1. explicit device.id          ← differs, kept (#4441)
2. explicit <cloud>.device.id            2. CN of own certificate
3. root device.id set in file/env        3. root device.id set in file/env
4. error: why the cert can't be read     4. error: why the cert can't be read
```

```rust
#[tedge_config(default(
    from_key_via(key = "cert_path", function = "certificate_common_name"),
    from_root_explicit = "device.id",          // was: from_root
))]
id: String,
```

Matching `tedge_config`'s failure behavior requires two changes:

- **`certificate_common_name` now fails on a missing certificate**,
  just as it already does on a corrupt one,
  including `tedge_config`'s hint (`tedge cert create --device-id <id>`).
  Multi-source defaults already preserve the first derivation error
  and return it if no later source produces a value.
  As a result, the root `device.id` will also fail when no certificate is present,
  matching `tedge_config`.
  In both engines, `tedge config list` omits keys it cannot read.
- **A new `from_root_explicit` engine source** reads a root value only when it is explicitly set in the config file or environment.
  The existing `from_root` source evaluates root defaults,
  which would fall back to the root certificate's CN and mask the cloud certificate error.
  We chose a dedicated source over adding a flag to `from_root`
  so that every `default(...)` argument remains a single source with a single value.

We are intentionally keeping the explicit-ID-first precedence:
the custom mapper runtime (#4398) behaves the same way,
allowing mappers that share a certificate CN to use distinct device IDs.
Note that the error message will include the specific certificate path that failed,
whereas `tedge_config` only names `device.id`.

### `TimeFormat` uses a string proxy

```rust
#[derive(Facet)]
#[facet(proxy = String)]          // matches SoftwareManagementApiFlag
pub enum TimeFormat { Rfc3339, Unix }

// FromStr:   "rfc-3339" | "rfc3339" | "unix"       (serde name and alias)
// file form: "rfc-3339"                            (as tedge_config writes)
// Display:   as tedge_utils::timestamp::TimeFormat (as `tedge config get` prints)
```

Because `facet` does not support per-variant aliases
and `tedge_config` accepts `rfc3339` in config files,
we use a `String` proxy.
A parity test will verify all three behaviors (`FromStr`, serialization, and `Display`)
against `tedge_utils::timestamp::TimeFormat`.

### Legacy defaults become static value defaults

```diff
-default(variable = "TimeFormat::Unix")           +default(value = "unix")
-default(function = "az_mqtt_payload_limit")      +default(value = "262144")   # aws: 131072
-default(function = "az_topic_prefix")            +default(value = "az")       # aws: aws
-default(function = "default_root_cert_path")     +default(value = "/etc/ssl/certs")
-default(from_str = "60s")                        +default(value = "60s")
-note = "…"                                       +/// … appended to the doc comment
```

### Updating tests that treated `az` and `aws` as generic mappers

| Test | Previously Relied On | Updated Behavior |
|---|---|---|
| `group_key_reaches_base_mapper_when_a_profile_is_named_after_the_group` | `mappers.az.bridge.clean_session` | Uses `mappers.az.bridge.keepalive_interval` instead. |
| `builtin_mapper_keys_are_overridden_by_…` (`az`, `aws` cases) | `url` = `example.com:8883` | Uses `example.com` (`ConnectUrl` rejects ports). |
| `setting_cloud_type_leaves_other_keys_unchanged` | `cloud_type = "az"` retaining the generic schema | Removed; replaced by a conversion test (generic → `az` drops `bridge.tls.enable` and requires `--force`). |

## Parity Checks Against `tedge_config`

In `legacy_parity_tests.rs`, we will add `rstest` cases covering `c8y`, `az`, and `aws`:

| Check | What Is Compared |
|---|---|
| Key set | `READABLE_KEYS` under the cloud prefix, plus `cloud_type`. |
| Docs & examples | Key by key, including `note`. `device.id` may extend the doc, and `aws.device.key_uri` has an accepted example difference. |
| Defaults | Empty `mapper.toml`, tested both with and without a root certificate. |
| Values | One test case per group, configured in `mapper.toml`. |
| `device.id` | Value **or error** across six scenarios (root cert, own cert, missing own cert, corrupt own cert, corrupt root cert, no cert), each tested with and without a root `device.id`. Errors are preserved rather than mapped to `None` (the current helper maps them to `None`, which previously hid this gap). |
| `device.id` difference | Verifies that an explicit ID takes precedence over a readable certificate (`…_unlike_tedge_config`). |
| `TimeFormat` | Accepted, rejected, and formatted string representations. |
| Env vars | `TEDGE_AZ_*`, `TEDGE_AWS_*`, and `…_PROFILES_<p>_*`. |

We will also add `az` and `aws` cases to the cross-engine tests in `crates/core/tedge/tests/main.rs`.
For each cloud, these verify that a write through one engine reads back identically through the other,
the generated TOML matches,
no empty groups are left behind,
and unrelated keys are preserved.

## Risks / Trade-offs

- **`mappers.c8y.device.id` now fails where #4441 fell back to the root certificate's CN.**
  This only affects `mapper-config` builds,
  and the new behavior matches `c8y.device.id`.
- **A missing certificate causes every `device.id` read to fail rather than reporting it as unset.**
  `tedge config list` already skips unreadable keys,
  and the runtime continues reading through `tedge_config` until plan step 7.
- **Custom mappers setting `cloud_type = "az"` or `"aws"` lose their generic keys.**
  This follows the same rule established for `"c8y"` in #4441:
  writes are refused, the error lists the dropped keys, and the file remains unchanged.
- **The copied `TimeFormat` enum could drift from `tedge_utils`.**
  The parity test pins both implementations together until the copy is removed in plan step 14.
