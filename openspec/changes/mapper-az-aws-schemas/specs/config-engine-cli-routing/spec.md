## ADDED Requirements

### Requirement: az and aws mapper keys match the legacy cloud keys
`mappers.az.*` SHALL expose every key of the `tedge_config` `az` table,
and `mappers.aws.*` every key of the `aws` table,
each plus `cloud_type`,
with the same defaults, docs and examples.
A value in `mappers/<cloud>/mapper.toml` SHALL read the same through `mappers.<cloud>.<key>` as through `<cloud>.<key>`.

#### Scenario: Read an az default
- **WHEN** `/etc/tedge/mappers/az/mapper.toml` is empty
  and a user runs `tedge config get mappers.az.mapper.mqtt.max_payload_size`
- **THEN** stdout SHALL be `262144`, the value `tedge config get az.mapper.mqtt.max_payload_size` prints

#### Scenario: Read an aws default
- **WHEN** `/etc/tedge/mappers/aws/mapper.toml` is empty
  and a user runs `tedge config get mappers.aws.bridge.topic_prefix`
- **THEN** stdout SHALL be `aws`

#### Scenario: Set an az-only key
- **WHEN** a user runs `tedge config set mappers.az.mapper.timestamp_format rfc-3339`
- **THEN** `/etc/tedge/mappers/az/mapper.toml` SHALL contain a `[mapper]` table with `timestamp_format = "rfc-3339"`
  and `tedge config get az.mapper.timestamp_format` SHALL print the same value as `tedge config get mappers.az.mapper.timestamp_format`

#### Scenario: A file written by tedge_config is accepted
- **WHEN** `/etc/tedge/mappers/aws/mapper.toml` contains `cloud_type = "aws"`, `url = "x.amazonaws.com"` and a `[mapper]` table with `timestamp = false`
  and a user runs `tedge config set mappers.aws.bridge.keepalive_interval 2m`
- **THEN** the command SHALL succeed
  and `mapper.toml` SHALL still contain `cloud_type`, `url` and `mapper.timestamp`

#### Scenario: Profiled az mapper device id
- **WHEN** `/etc/tedge/mappers/az.eu/mapper.toml` sets `device.cert_path` to a certificate with common name `eu-device`
  and a user runs `tedge config get mappers.az.profiles.eu.device.id`
- **THEN** stdout SHALL be `eu-device`

### Requirement: A mapper whose schema is not in the build fails clearly
When `tedge` is built without the cargo feature of a cloud (`c8y`, `azure` or `aws`),
every read and write of a key of a mapper directory with that cloud's schema
SHALL fail with an error naming the mapper file and the missing feature,
and the other mappers SHALL keep working.

#### Scenario: Get on a compiled-out cloud
- **WHEN** `tedge` is built with `--no-default-features --features mapper-config,c8y`
  and `/etc/tedge/mappers/aws/mapper.toml` exists
  and a user runs `tedge config get mappers.aws.url`
- **THEN** the command SHALL exit with an error naming `/etc/tedge/mappers/aws/mapper.toml` and the cargo feature `aws`

#### Scenario: Other mappers are unaffected
- **WHEN** `tedge` is built with `--no-default-features --features mapper-config,c8y`
  and both `/etc/tedge/mappers/aws/mapper.toml` and `/etc/tedge/mappers/c8y/mapper.toml` exist
  and a user runs `tedge config set mappers.c8y.url example.cumulocity.com`
- **THEN** the command SHALL succeed

#### Scenario: Converting to a compiled-out cloud is refused
- **WHEN** `tedge` is built without the `azure` feature
  and a user runs `tedge config set mappers.tb.cloud_type az --force`
- **THEN** the command SHALL exit with an error naming the cargo feature `azure`
  and `/etc/tedge/mappers/tb/mapper.toml` SHALL be unchanged
