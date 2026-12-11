## Why

Since #4441, `mappers.c8y.*` supports every key in `c8y.*`,
but `mappers/az/` and `mappers/aws/` are still parsed using the generic 11-key mapper schema.
As a result, `tedge config` has two readers that disagree on the valid keys for the same file:
`az.mapper.timestamp` works, while `mappers.az.mapper.timestamp` fails as an unknown key,
and any write to `mappers.az.*` is rejected once the file contains an Azure-specific key.

`mappers.c8y.device.id` also has a different fallback behavior than `c8y.device.id`.
When the `c8y` certificate is missing or corrupt,
`mappers.c8y.device.id` silently falls back to the root certificate's common name (CN),
whereas `tedge_config` returns an error.
This allows a mapper to connect with a device ID that does not match the certificate it presents.

## Proposed Solution

Update `mappers.az.*` and `mappers.aws.*` to expose the same keys, defaults, documentation, and examples as `az.*` and `aws.*`,
plus `cloud_type`:

```text
$ tedge config get mappers.az.mapper.timestamp_format
unix
$ tedge config set mappers.aws.mapper.mqtt.max_payload_size 65536
$ tedge config get mappers.az.bridge.topic_prefix
az
```

Align `mappers.<cloud>.device.id` with `<cloud>.device.id`
so it fails whenever the certificate it derives from cannot be read:

```text
$ tedge config get mappers.c8y.device.id     # mappers/c8y/ points device.cert_path at a missing file
Error: failed to get the configuration value for key: 'mappers.c8y.device.id'
Caused by:
    Failed to derive a value for 'device.id' from device.cert_path '/etc/tedge/c8y.pem': The device id is read from the device certificate. To set 'device.id' to some <id>, you can use `tedge cert create --device-id <id>`.
```

## What Changes

- **Azure and AWS schemas:** Add `AzMapperConfig` and `AwsMapperConfig` to `tedge_mapper_config`,
  selected via `CloudSchema::Az` and `CloudSchema::Aws`.
- **Shared device group:** Extract a single `CloudDevice` group containing the six `device.*` keys,
  shared across the `c8y`, `az`, and `aws` schemas.
- **`TimeFormat` model:** Add a `TimeFormat` model type for `mapper.timestamp_format`.
- **New default source:** Add `default(from_root_explicit = "…")` to the config engine,
  which reads a root value only if it is explicitly set in `tedge.toml` or the environment
  (ignoring derived root defaults).
- **Aligned `device.id` resolution:** Resolve `mappers.<cloud>.device.id` in the following order:
  1. Explicit `device.id`
  2. Common name (CN) of the mapper's own certificate
  3. Explicit root `device.id`
  4. An error explaining why the certificate could not be read

  This matches `tedge_config` in every case except one (unchanged from #4441):
  an explicit `<cloud>.device.id` takes precedence over a readable certificate.
- **`--force` guard on schema changes:** Changing `cloud_type` to `az` or `aws` now switches the schema,
  applying the same `--force` guard introduced in #4441.
- **Unconditional compilation:** Compile the `az` and `aws` schemas into every build—matching
  `tedge_config`'s `az` and `aws` tables—with no new Cargo features.
- **Feature gating:** All changes remain behind the `mapper-config` feature (off by default),
  and `tedge_config` is not modified.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `config-engine-cli-routing`: Adds `az` and `aws` key sets,
  and updates how `mappers.<cloud>.device.id` falls back and reports errors.

## Impact

- **`tedge_config_engine`**: Adds the `from_root_explicit` default source.
- **`tedge_mapper_config`**: Adds `device.rs`, `az.rs`, `aws.rs`, and `time_format.rs`;
  updates `CloudSchema` arms, `certificate_common_name`, and parity tests.
- **`tedge` crate**: Extends cross-engine write tests to cover `az` and `aws`.
- **Existing tests**: Updates tests that previously used `mappers/az/` or `mappers/aws/` as stand-ins for generic mappers
  to use keys valid in the `az`/`aws` schemas.
