## ADDED Requirements

### Requirement: az and aws mapper keys match the legacy cloud keys
`mappers.az.*` SHALL expose every key of the `tedge_config` `az` table,
and `mappers.aws.*` every key of the `aws` table,
each plus `cloud_type`,
with the same defaults, docs and examples.
A value in `mappers/<cloud>/mapper.toml` SHALL read the same through `mappers.<cloud>.<key>` as through `<cloud>.<key>`.
The keys SHALL exist in every build of `tedge` with the `mapper-config` feature,
whichever of the `c8y`, `azure` and `aws` features it has.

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

### Requirement: A cloud mapper's device id falls back and fails like tedge_config
`mappers.<cloud>.device.id` for `c8y`, `az` and `aws` SHALL be
the explicit `device.id` in the mapper file,
else the common name of the certificate at the mapper's `device.cert_path`,
else the root `device.id` set in `tedge.toml` or the environment,
else an error that names `device.id` and the certificate path, and says why the certificate could not be read.
The root certificate's common name SHALL NOT be used when the mapper's own certificate cannot be read.

#### Scenario: Own certificate missing
- **WHEN** `/etc/tedge/device-certs/tedge-certificate.pem` has common name `root-cn`
  and `/etc/tedge/mappers/c8y/mapper.toml` sets `device.cert_path` to a file that does not exist
  and neither file sets `device.id`
  and a user runs `tedge config get mappers.c8y.device.id`
- **THEN** the command SHALL exit with an error naming the missing certificate path and suggesting `tedge cert create --device-id <id>`
  and `tedge config get c8y.device.id` SHALL also fail

#### Scenario: Own certificate corrupt
- **WHEN** the root certificate has common name `root-cn`
  and `/etc/tedge/mappers/az/mapper.toml` sets `device.cert_path` to a file that is not a PEM certificate
  and a user runs `tedge config get mappers.az.device.id`
- **THEN** the command SHALL exit with an error naming that path

#### Scenario: Own certificate unreadable but the root id is set
- **WHEN** `tedge.toml` sets `device.id = "manual"`
  and the root certificate has common name `root-cn`
  and `/etc/tedge/mappers/c8y/mapper.toml` sets `device.cert_path` to a file that does not exist
  and a user runs `tedge config get mappers.c8y.device.id`
- **THEN** stdout SHALL be `manual`, the value `tedge config get c8y.device.id` prints

#### Scenario: No certificate and no id
- **WHEN** there is no certificate and no `device.id` is set
  and a user runs `tedge config get mappers.aws.device.id`
- **THEN** the command SHALL exit with an error suggesting `tedge cert create --device-id <id>`

#### Scenario: An explicit id wins over the certificate
- **WHEN** the root certificate has common name `root-cn`
  and `/etc/tedge/mappers/c8y/mapper.toml` sets `device.id = "mapper-id"`
  and a user runs `tedge config get mappers.c8y.device.id`
- **THEN** stdout SHALL be `mapper-id`
