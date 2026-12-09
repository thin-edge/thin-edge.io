## 1. `refactor(tedge_mapper_config): stop using az and aws mappers as generic mappers in tests`

- [ ] 1.1 Change `group_key_reaches_base_mapper_when_a_profile_is_named_after_the_group` to set `mappers.az.bridge.topic_prefix`, with `url = "bridge.example.com"` in `mappers/az.bridge/`
- [ ] 1.2 Check the commit passes on its own: these tests still pass with az and aws on the generic schema

## 2. `refactor(tedge_mapper_config): move the c8y device table into a shared group`

- [ ] 2.1 Add `device.rs` with `CloudDevice`, the six `device.*` fields of `C8yMapperConfig`, with `from_key_via(key = "cert_path", …)`
- [ ] 2.2 Replace `C8yMapperConfig`'s `device` table with `device: extern CloudDevice`
- [ ] 2.3 Test `a_shared_group_tries_each_default_source_in_order` in `tedge_config_engine/macro/tests/external_group.rs`
- [ ] 2.4 Check every c8y parity test passes unchanged

## 3. `test(tedge_mapper_config): compare device.id failures with tedge_config, not just values`

- [ ] 3.1 Add a parity helper that reads a key through each engine keeping `Err` as `Err`, comparing values and whether each failed
- [ ] 3.2 Rewrite `c8y_device_id_falls_back_like_tedge_config` on it, with cases for own certificate missing, own certificate corrupt, root certificate corrupt and no certificate, each with and without an explicit root `device.id`
- [ ] 3.3 Mark the cases that fail today (own certificate missing or corrupt without a root id; no certificate) `#[ignore = "fixed in the next commits"]`, so this commit passes

## 4. `feat(tedge_config_engine): add a default that reads only a root value that is set`

- [ ] 4.1 Add `DefaultSpec::FromRootExplicit` and the `default(from_root_explicit = "…")` macro attribute, validated against the root keys like `from_root`
- [ ] 4.2 Give `RootResolver` a way to read a root key without its defaults
- [ ] 4.3 Tests in `macro/tests/from_root.rs`: `from_root_explicit_reads_a_root_value_set_in_the_file`, `from_root_explicit_reads_a_root_value_set_in_the_environment`, `from_root_explicit_ignores_the_root_default`, `from_root_explicit_with_an_unknown_root_key_fails_to_mount`

## 5. `fix(tedge_mapper_config): fail device.id like tedge_config when its certificate can't be read`

- [ ] 5.1 Return an error with `tedge_config`'s `tedge cert create --device-id` hint from `certificate_common_name` for a missing certificate
- [ ] 5.2 Change `CloudDevice`'s `device.id` second source from `from_root` to `from_root_explicit`
- [ ] 5.3 Remove the `#[ignore]` marks from task 3.3
- [ ] 5.4 Change the `unset_without_a_certificate` case and `a_certificate_path_that_cannot_be_opened_is_an_error` to expect the error
- [ ] 5.5 Test `tedge_config_list_leaves_out_a_device_id_without_a_certificate` in `crates/core/tedge/tests/main.rs` for `device.id` and `mappers.c8y.device.id`

## 6. `feat(tedge_mapper_config): add the TimeFormat model`

- [ ] 6.1 Add `time_format.rs` with `TimeFormat { Rfc3339, Unix }`, `#[facet(proxy = String)]`, `FromStr` accepting `rfc-3339`, `rfc3339`, `unix`, `Display` matching `tedge_utils::timestamp::TimeFormat`
- [ ] 6.2 Test `time_format_accepts_same_values_as_tedge_utils_time_format` over `rfc-3339`, `rfc3339`, `unix`, `RFC-3339`, `""`
- [ ] 6.3 Test `time_format_is_written_to_the_file_as_tedge_config_writes_it` (`rfc-3339`, not `rfc3339`)

## 7. `feat(tedge_mapper_config): read az mappers with an az schema`

- [ ] 7.1 Add `az.rs` with `AzMapperConfig`: `cloud_type`, `url`, `root_cert_path`, `device: extern CloudDevice`, `mapper.{timestamp, timestamp_format, mqtt.max_payload_size}`, `bridge.{topic_prefix, keepalive_interval}`, `topics`, docs and examples copied from `tedge_config`
- [ ] 7.2 Wire `CloudSchema::Az` to `AzMapperConfig` in `load`, `empty`, `entries` and `accepts`
- [ ] 7.3 Delete `setting_cloud_type_leaves_other_keys_unchanged`: no `cloud_type` value keeps the generic schema any more, and task 9.1 covers the conversion
- [ ] 7.4 Change the `az` case of `builtin_mapper_keys_are_overridden_by_the_env_variables_of_the_legacy_cloud_key` to expect `example.com`
- [ ] 7.5 Generalise the c8y helpers in `legacy_parity_tests.rs` (`c8y_docs`, `c8y_keys`, `read_c8y`, `config_dir_with_c8y_mapper`) to take the cloud name
- [ ] 7.6 Add the `az` case to `<cloud>_schema_has_the_same_keys_as_tedge_config_plus_cloud_type`, `<cloud>_keys_have_the_same_docs_and_examples_as_tedge_config` and `<cloud>_keys_have_the_same_defaults_as_tedge_config`
- [ ] 7.7 Add the `az` case to `<cloud>_values_in_the_mapper_file_read_the_same_as_tedge_config`, with a case per group, including `timestamp_format = "rfc3339"` and `topics` as an array and as a string
- [ ] 7.8 Add the `az` case to `<cloud>_device_id_falls_back_like_tedge_config` and `explicit_<cloud>_device_id_beats_the_certificate_common_name_unlike_tedge_config`
- [ ] 7.9 Test `az_profile_keys_read_their_own_mapper_file` for `mappers.az.profiles.eu.*`

## 8. `feat(tedge_mapper_config): read aws mappers with an aws schema`

- [ ] 8.1 Add `aws.rs` with `AwsMapperConfig`, differing from az in `max_payload_size` (131072), `topic_prefix` (`aws`) and docs
- [ ] 8.2 Wire `CloudSchema::Aws` to `AwsMapperConfig`
- [ ] 8.3 Change the `aws` env case to expect `example.com`
- [ ] 8.4 Add the `aws` case to every parity test from tasks 7.6 to 7.8, listing `aws.device.key_uri`'s example as the one accepted docs difference

## 9. `test(tedge_mapper_config): convert mappers to and from az and aws`

- [ ] 9.1 Cases in the cloud_type conversion tests: generic → az drops `bridge.tls.enable` and needs `--force`; c8y → aws keeps `url`, `root_cert_path` and `device.*`, drops `smartrest.*`; az → aws keeps every key
- [ ] 9.2 Test `changing_cloud_type_between_az_and_aws_keeps_every_value`

## 10. `test(tedge): write az and aws config through one engine and read it through the other`

- [ ] 10.1 Parametrise the cross-engine tests in `crates/core/tedge/tests/main.rs` over `c8y`, `az` and `aws`, with a cloud-specific key for each (`mapper.timestamp_format` for az and aws)
- [ ] 10.2 Test `az_keys_work_in_a_build_without_the_azure_feature`, run with `--no-default-features --features mapper-config,c8y`

## 11. Checks

- [ ] 11.1 `cargo +nightly fmt`, `just check`, `just test`
- [ ] 11.2 Confirm `git diff main -- crates/common/tedge_config` is empty
