## 1. `refactor(tedge_mapper_config): stop using az and aws mappers as generic mappers in tests`

- [ ] 1.1 Change `group_key_reaches_base_mapper_when_a_profile_is_named_after_the_group` to set `mappers.az.bridge.topic_prefix`, with `url = "bridge.example.com"` in `mappers/az.bridge/`
- [ ] 1.2 Check the commit passes on its own: these tests still pass with az and aws on the generic schema

## 2. `feat(tedge_mapper_config): add the TimeFormat model`

- [ ] 2.1 Add `time_format.rs` with `TimeFormat { Rfc3339, Unix }`, `#[facet(proxy = String)]`, `FromStr` accepting `rfc-3339`, `rfc3339`, `unix`, `Display` matching `tedge_utils::timestamp::TimeFormat`
- [ ] 2.2 Test `time_format_accepts_same_values_as_tedge_utils_time_format` over `rfc-3339`, `rfc3339`, `unix`, `RFC-3339`, `""`
- [ ] 2.3 Test `time_format_is_written_to_the_file_as_tedge_config_writes_it` (`rfc-3339`, not `rfc3339`)

## 3. `feat(tedge_mapper_config): read az mappers with an az schema`

- [ ] 3.1 Add `az.rs` with `AzMapperConfig`: `cloud_type`, `url`, `root_cert_path`, `device.*`, `mapper.{timestamp, timestamp_format, mqtt.max_payload_size}`, `bridge.{topic_prefix, keepalive_interval}`, `topics`, docs and examples copied from `tedge_config`
- [ ] 3.2 Wire `CloudSchema::Az` to `AzMapperConfig` in `load`, `empty`, `entries` and `accepts`
- [ ] 3.3 Delete `setting_cloud_type_leaves_other_keys_unchanged`: no `cloud_type` value keeps the generic schema any more, and task 5.1 covers the conversion
- [ ] 3.4 Change the `az` case of `builtin_mapper_keys_are_overridden_by_the_env_variables_of_the_legacy_cloud_key` to expect `example.com`
- [ ] 3.5 Generalise the c8y helpers in `legacy_parity_tests.rs` (`c8y_docs`, `c8y_keys`, `read_c8y`, `config_dir_with_c8y_mapper`) to take the cloud name
- [ ] 3.6 Parity tests over `az`: `<cloud>_schema_has_the_same_keys_as_tedge_config_plus_cloud_type`, `<cloud>_keys_have_the_same_docs_and_examples_as_tedge_config`, `<cloud>_keys_have_the_same_defaults_as_tedge_config`
- [ ] 3.7 Parity test `<cloud>_values_in_the_mapper_file_read_the_same_as_tedge_config` with a case per group, including `timestamp_format = "rfc3339"` and `topics` as an array and as a string
- [ ] 3.8 Parity tests `<cloud>_device_id_falls_back_like_tedge_config` and `explicit_<cloud>_device_id_beats_the_certificate_common_name_unlike_tedge_config`
- [ ] 3.9 Test `az_profile_keys_read_their_own_mapper_file` for `mappers.az.profiles.eu.*`

## 4. `feat(tedge_mapper_config): read aws mappers with an aws schema`

- [ ] 4.1 Add `aws.rs` with `AwsMapperConfig`, differing from az in `max_payload_size` (131072), `topic_prefix` (`aws`), docs and the `device.key_uri` example
- [ ] 4.2 Wire `CloudSchema::Aws` to `AwsMapperConfig`
- [ ] 4.3 Change the `aws` env case to expect `example.com`
- [ ] 4.4 Add the `aws` case to every parity test from tasks 3.6 to 3.8

## 5. `test(tedge_mapper_config): convert mappers to and from az and aws`

- [ ] 5.1 Cases in the cloud_type conversion tests: generic → az drops `bridge.tls.enable` and needs `--force`; c8y → aws keeps `url`, `root_cert_path` and `device.*`, drops `smartrest.*`; az → aws keeps every key
- [ ] 5.2 Test `changing_cloud_type_between_az_and_aws_keeps_every_value`

## 6. `test(tedge): write az and aws config through one engine and read it through the other`

- [ ] 6.1 Parametrise the cross-engine tests in `crates/core/tedge/tests/main.rs` over `c8y`, `az` and `aws`, with a cloud-specific key for each (`mapper.timestamp_format` for az and aws)

## 7. `feat(tedge_mapper_config): put each cloud schema behind a cargo feature`

- [ ] 7.1 Add features `c8y`, `azure`, `aws` (default-on) to `tedge_mapper_config`, gating each schema module and its cloud-only model types; gate shared cloud model types on `any(...)`
- [ ] 7.2 Add `ConfigError::SchemaNotBuilt { path, cloud, feature }`
- [ ] 7.3 Rename `CollidingMapper` to `UnavailableMapper` with a reason (prefix collision or schema not built); mount it for a directory whose schema is compiled out
- [ ] 7.4 Refuse a `cloud_type` change to a compiled-out cloud in `mutate_mapper_key` with `SchemaNotBuilt`
- [ ] 7.5 Gate the cloud parity tests on their feature
- [ ] 7.6 Tests behind `#[cfg(not(feature = "aws"))]`: `a_mapper_whose_schema_is_not_built_fails_naming_the_feature`, `other_mappers_work_when_one_schema_is_not_built`, `converting_to_a_cloud_that_is_not_built_is_refused`
- [ ] 7.7 Run `cargo nextest run -p tedge_mapper_config --no-default-features --features c8y` and with default features

## 8. `build(tedge): forward the cloud features to tedge_mapper_config`

- [ ] 8.1 Depend on `tedge_mapper_config` with `default-features = false`; forward `c8y`, `azure`, `aws` with `tedge_mapper_config?/<feature>`
- [ ] 8.2 Check `cargo check -p tedge --no-default-features --features mapper-config` and `--features mapper-config,azure` build

## 9. Size measurement (PR description only, no commit)

- [ ] 9.1 Build stripped `tedge` for `x86_64-unknown-linux-musl` at the parent of #4328, `main` and this branch, default features with and without `mapper-config`, and `--no-default-features --features mapper-config`
- [ ] 9.2 Record the table in the PR description

## 10. Checks

- [ ] 10.1 `cargo +nightly fmt`, `just check`, `just test`
- [ ] 10.2 Confirm `git diff main -- crates/common/tedge_config` is empty
