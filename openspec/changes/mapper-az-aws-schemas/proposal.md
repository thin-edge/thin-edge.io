## Why

Since #4441, `mappers.c8y.*` has every key of `c8y.*`,
but `mappers/az/` and `mappers/aws/` are still read with the generic eleven-key mapper schema.
`tedge config` therefore has two readers that disagree about the key set of one file:
`az.mapper.timestamp` works, `mappers.az.mapper.timestamp` is an unknown key,
and a write to `mappers.az.*` is refused once the file holds an az-only key.

`mappers.c8y.device.id` also falls back differently from `c8y.device.id`:
when c8y's own certificate is missing or corrupt, it quietly takes the root certificate's common name, where `tedge_config` fails.
A mapper can then connect with an id that does not match the certificate it presents.

## Proposed solution

`mappers.az.*` and `mappers.aws.*` expose the same keys, defaults, docs and examples as `az.*` and `aws.*`, plus `cloud_type`:

```text
$ tedge config get mappers.az.mapper.timestamp_format
unix
$ tedge config set mappers.aws.mapper.mqtt.max_payload_size 65536
$ tedge config get mappers.az.bridge.topic_prefix
az
```

`mappers.<cloud>.device.id` fails as `<cloud>.device.id` does when the certificate it is derived from can't be read:

```text
$ tedge config get mappers.c8y.device.id     # mappers/c8y/ points device.cert_path at a missing file
Error: failed to get the configuration value for key: 'mappers.c8y.device.id'
Caused by:
    Failed to derive a value for 'device.id' from device.cert_path '/etc/tedge/c8y.pem': The device id is read from the device certificate. To set 'device.id' to some <id>, you can use `tedge cert create --device-id <id>`.
```

## What Changes

- `AzMapperConfig` and `AwsMapperConfig` in `tedge_mapper_config`, selected by `CloudSchema::Az` and `CloudSchema::Aws`.
- One `CloudDevice` group holding the six `device.*` keys, shared by the c8y, az and aws schemas.
- A `TimeFormat` model type for `mapper.timestamp_format`.
- A new default source in the engine, `default(from_root_explicit = "…")`, which reads only a root value that is set in `tedge.toml` or the environment, not one the root derives.
- `mappers.<cloud>.device.id` resolves as: explicit `device.id`, else the common name of the mapper's own certificate, else the explicit root `device.id`, else an error saying why the certificate could not be read.
  This matches `tedge_config` in every case except one, which is unchanged from #4441: an explicit `<cloud>.device.id` wins over a readable certificate.
- Changing `cloud_type` to `az` or `aws` now changes the schema, so the `--force` guard from #4441 applies to those conversions too.
- The az and aws schemas are compiled into every build, as the `az` and `aws` tables of `tedge_config` are; no cargo features are added.
- Everything stays behind the `mapper-config` feature, which is off by default. `tedge_config` is not modified.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `config-engine-cli-routing`: az and aws key sets; how `mappers.<cloud>.device.id` falls back and fails.

## Impact

- `tedge_config_engine`: the `from_root_explicit` default source.
- `tedge_mapper_config`: `device.rs`, `az.rs`, `aws.rs`, `time_format.rs`, `CloudSchema` arms, `certificate_common_name`, parity tests.
- `tedge` crate: cross-engine write tests extended to az and aws.
- Existing tests that used `mappers/az/` or `mappers/aws/` as a stand-in for a generic mapper move to keys the az/aws schemas have.
