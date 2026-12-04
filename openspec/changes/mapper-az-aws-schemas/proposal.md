## Why

Since #4441, `mappers.c8y.*` has every key of `c8y.*`,
but `mappers/az/` and `mappers/aws/` are still read with the generic eleven-key mapper schema.
`tedge config` therefore has two readers that disagree about the key set of one file:
`az.mapper.timestamp` works, `mappers.az.mapper.timestamp` is an unknown key,
and a write to `mappers.az.*` is refused once the file holds an az-only key.
This is step 5 of the facet productionisation plan,
the last cloud schema before the mapper runtime moves onto the engine (step 7),
and step 7 does not start until the binary-size cost of the cloud schemas is measured and accepted.

## Proposed solution

`mappers.az.*` and `mappers.aws.*` expose the same keys, defaults, docs and examples as `az.*` and `aws.*`, plus `cloud_type`:

```text
$ tedge config get mappers.az.mapper.timestamp_format
unix
$ tedge config set mappers.aws.mapper.mqtt.max_payload_size 65536
$ tedge config get mappers.az.bridge.topic_prefix
az
$ tedge config get mappers.az.profiles.eu.device.id   # from mappers/az.eu/'s certificate
```

A `tedge` built without a cloud's cargo feature does not carry that cloud's schema:

```text
$ tedge config get mappers.aws.url     # tedge built with --no-default-features --features mapper-config
Error: ... mappers/aws/mapper.toml needs the aws schema, which this build of tedge does not include (cargo feature "aws")
```

## What Changes

- `AzMapperConfig` and `AwsMapperConfig` in `tedge_mapper_config`, 14 leaf keys each plus `cloud_type`, selected by `CloudSchema::Az` and `CloudSchema::Aws`.
- A `TimeFormat` model type for `mapper.timestamp_format`, accepting and rendering the same strings as `tedge_utils::timestamp::TimeFormat`.
- `tedge_mapper_config` features `c8y`, `azure` and `aws`, all default-on, each gating its cloud's schema and the model types only that cloud uses.
  The `tedge` crate's existing `c8y`, `azure` and `aws` features forward to them.
- A mapper directory whose schema is compiled out is mounted as an error source: every read and write of its keys fails naming the cargo feature, and the other mappers keep working.
- Changing `cloud_type` to `az` or `aws` now changes the schema, so the `--force` guard from #4441 applies to those conversions too.
- A binary-size measurement of `tedge` against the commit before #4328 and against `main`, for the default features and for `--no-default-features`, recorded in the PR description.
  #4441 did not record one, so this is the first.
- Everything stays behind the `mapper-config` feature, which is off by default; no released behaviour changes, and `tedge_config` is not modified.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `config-engine-cli-routing`: az and aws key sets, the compiled-out schema error.

## Impact

- `tedge_mapper_config`: two schema modules, one model type, `CloudSchema` arms, cargo features, parity tests.
- `tedge` crate: feature forwarding in `Cargo.toml`, cross-engine write tests extended to az and aws.
- Existing tests that used `mappers/az/` or `mappers/aws/` as a stand-in for a generic mapper are moved to keys the az/aws schemas have.
