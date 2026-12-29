#[cfg(test)]
mod tests {
    use predicates::prelude::*;
    use test_case::test_case;

    fn tedge_command<I, S>(args: I) -> Result<assert_cmd::Command, Box<dyn std::error::Error>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let path: &str = "tedge";
        let mut cmd = assert_cmd::Command::cargo_bin(path)?;
        cmd.args(args);
        Ok(cmd)
    }

    #[test]
    fn run_help() -> Result<(), Box<dyn std::error::Error>> {
        let mut cmd = tedge_command(["--help"])?;

        cmd.assert()
            .success()
            .stdout(predicate::str::contains("Usage"));

        Ok(())
    }

    #[test]
    fn run_version() -> Result<(), Box<dyn std::error::Error>> {
        let mut cmd = tedge_command(["-V"])?;

        let version_string = format!("tedge {}", env!("CARGO_PKG_VERSION"));

        cmd.assert()
            .success()
            .stdout(predicate::str::starts_with(version_string));

        Ok(())
    }

    #[test]
    fn run_create_certificate() -> Result<(), Box<dyn std::error::Error>> {
        let tempdir = tempfile::tempdir()?;
        let device_id = "test";
        let cert_path = temp_path(&tempdir, "test-cert.pem");
        let key_path = temp_path(&tempdir, "test-key.pem");
        let home_dir = tempdir.path().to_str().unwrap();

        let mut get_device_id_cmd =
            tedge_command_with_test_home(["--config-dir", home_dir, "config", "get", "device.id"])?;
        let mut set_cert_path_cmd = tedge_command_with_test_home([
            "--config-dir",
            home_dir,
            "config",
            "set",
            "device.cert_path",
            &cert_path,
        ])?;
        let mut set_key_path_cmd = tedge_command_with_test_home([
            "--config-dir",
            home_dir,
            "config",
            "set",
            "device.key_path",
            &key_path,
        ])?;

        let mut create_cmd = tedge_command_with_test_home([
            "--config-dir",
            home_dir,
            "cert",
            "create",
            "--device-id",
            device_id,
        ])?;
        let mut show_cmd =
            tedge_command_with_test_home(["--config-dir", home_dir, "cert", "show"])?;
        let mut remove_cmd =
            tedge_command_with_test_home(["--config-dir", home_dir, "cert", "remove"])?;

        // Configure tedge to use specific paths for the private key and the certificate
        set_cert_path_cmd.assert().success();
        set_key_path_cmd.assert().success();

        // The remove command can be run when there is no certificate
        remove_cmd.assert().success();

        // We start with no certificate, hence no device id
        get_device_id_cmd
            .assert()
            .failure()
            .stderr(predicate::str::contains("'device.id' is not configured"));

        // The create command created a certificate
        create_cmd.assert().success();

        // The certificate use the device id as CN
        show_cmd
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("CN={},", device_id)));

        // The create command updated the config with the device.id
        get_device_id_cmd
            .assert()
            .success()
            .stdout(predicate::str::contains(device_id));

        // When a certificate exists, it is not over-written by the create command
        create_cmd
            .assert()
            .failure()
            .stderr(predicate::str::contains("A certificate already exists"));

        // The remove command removed the certificate
        remove_cmd.assert().success();

        // which can no more be displayed
        show_cmd
            .assert()
            .failure()
            .stderr(predicate::str::contains("No such file"));

        // The remove command also removed the device id from the config
        get_device_id_cmd
            .assert()
            .failure()
            .stderr(predicate::str::contains("device.id"));

        // A new certificate can then be created.
        create_cmd.assert().success();

        Ok(())
    }

    // #[test_case(config key, config value, expected unset value)]
    #[test_case(
        "c8y.url",
        "mytenant.cumulocity.com",
        "The provided config key: \'c8y.url\' is not set\n",
        false
    )]
    #[test_case("mqtt.bind.port", "8880", "1883", true)]
    fn run_config_set_get_unset_read_write_key(
        config_key: &str,
        config_value: &str,
        default_value_or_error_message: &str,
        is_default: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir().unwrap();
        let temp_dir_path = temp_dir.path();
        let test_home_str = temp_dir_path.to_str().unwrap();

        let mut get_config_command = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            config_key,
        ])?;

        let get_config_command = get_config_command.assert();

        if is_default {
            get_config_command
                .stdout(predicate::str::contains(default_value_or_error_message))
                .success();
        } else {
            get_config_command
                .stderr(predicate::str::contains(default_value_or_error_message))
                .failure();
        }

        let mut set_config_command = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "set",
            config_key,
            config_value,
        ])?;

        set_config_command.assert().success();

        let mut get_config_command = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            config_key,
        ])?;

        get_config_command
            .assert()
            .success()
            .stdout(predicate::str::contains(config_value));

        let mut unset_config_command = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "unset",
            config_key,
        ])?;

        unset_config_command.assert().success();

        let mut get_config_command = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            config_key,
        ])?;

        let get_config_command = get_config_command.assert();

        if is_default {
            get_config_command
                .stdout(predicate::str::contains(default_value_or_error_message))
                .success();
        } else {
            get_config_command
                .stderr(predicate::str::contains(default_value_or_error_message))
                .failure();
        }

        Ok(())
    }

    #[test]
    fn run_config_defaults() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir().unwrap();
        let temp_dir_path = temp_dir.path();
        let test_home_str = temp_dir_path.to_str().unwrap();

        let cert_path = temp_path(&temp_dir, "device-certs/tedge-certificate.pem");
        let key_path = temp_path(&temp_dir, "device-certs/tedge-private-key.pem");

        let mut get_device_id_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            "device.id",
        ])?;

        get_device_id_cmd
            .assert()
            .failure()
            .stderr(predicate::str::contains("device.id"));

        let mut get_cert_path_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            "device.cert_path",
        ])?;

        get_cert_path_cmd
            .assert()
            .success()
            .stdout(predicate::str::contains(cert_path));

        let mut get_key_path_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            "device.key_path",
        ])?;

        get_key_path_cmd
            .assert()
            .success()
            .stdout(predicate::str::contains(key_path));

        let mut get_c8y_url_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            "c8y.url",
        ])?;

        get_c8y_url_cmd
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "The provided config key: 'c8y.url' is not set",
            ));

        let mut get_c8y_root_cert_path_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "get",
            "c8y.root_cert_path",
        ])?;

        get_c8y_root_cert_path_cmd
            .assert()
            .success()
            .stdout(predicate::str::contains("/etc/ssl/cert"));

        Ok(())
    }

    #[test]
    fn run_config_list_default() {
        let temp_dir = tempfile::tempdir().unwrap();
        let test_home_str = temp_dir.path().to_str().unwrap();

        let mut list_cmd =
            tedge_command_with_test_home(["--config-dir", test_home_str, "config", "list"])
                .unwrap();
        let assert = list_cmd.assert().success();
        let output = assert.get_output().clone();
        let output_str = String::from_utf8(output.stdout).unwrap();

        let key_path = extract_config_value(&output_str, "device.key_path");
        assert!(key_path.ends_with("tedge-private-key.pem"));
        assert!(key_path.contains(test_home_str));

        let cert_path = extract_config_value(&output_str, "device.cert_path");
        assert!(cert_path.ends_with("tedge-certificate.pem"));
        assert!(cert_path.contains(test_home_str));
    }

    fn extract_config_value<'a>(output: &'a str, key: &str) -> &'a str {
        output
            .lines()
            .map(|line| line.splitn(2, '=').collect::<Vec<_>>())
            .find(|pair| pair[0] == key)
            .unwrap_or_else(|| panic!("couldn't find config value for '{key}'"))[1]
    }

    #[test]
    fn tedge_disconnect_c8y_no_bridge_config() {
        let temp_dir = tempfile::tempdir().unwrap();
        let temp_dir_path = temp_dir.path();
        let test_home_str = temp_dir_path.to_str().unwrap();

        // If file doesn't exist exit code will be 0.
        tedge_command_with_test_home(["--config-dir", test_home_str, "disconnect", "c8y"])
            .unwrap()
            .assert()
            .success();
    }

    #[test]
    fn run_config_list_all() {
        let temp_dir = tempfile::tempdir().unwrap();
        let test_home_str = temp_dir.path().to_str().unwrap();

        let mut list_cmd =
            tedge_command(["--config-dir", test_home_str, "config", "list", "--all"]).unwrap();

        let assert = list_cmd.assert().success();
        let output = assert.get_output();
        let output_str = String::from_utf8(output.clone().stdout).unwrap();

        let key_path = extract_config_value(&output_str, "device.key_path");
        assert!(key_path.ends_with("tedge-private-key.pem"));
        assert!(key_path.contains(test_home_str));

        let cert_path = extract_config_value(&output_str, "device.cert_path");
        assert!(cert_path.ends_with("tedge-certificate.pem"));
        assert!(cert_path.contains(test_home_str));

        for key in get_tedge_config_keys() {
            assert!(
                output_str.contains(key),
                "couldn't find '{key}' in output of tedge config list --all"
            );
        }
    }

    #[test]
    fn run_config_list_doc() {
        let temp_dir = tempfile::tempdir().unwrap();
        let test_home_str = temp_dir.path().to_str().unwrap();

        let mut list_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home_str,
            "config",
            "list",
            "--doc",
        ])
        .unwrap();
        let assert = list_cmd.assert().success();
        let output = assert.get_output().clone();
        let output_str = String::from_utf8(output.stdout).unwrap();

        for key in get_tedge_config_keys() {
            assert!(
                output_str.contains(key),
                "couldn't find '{key}' in output of tedge config list --doc"
            );
        }
        assert!(output_str.contains("Example"));
    }

    #[test_case("set", "c8y.url", "new.example.com", "c8y"; "set c8y")]
    #[test_case("unset", "c8y.url", "", "c8y"; "unset c8y")]
    #[test_case("add", "c8y.smartrest.templates", "template1", "c8y"; "add c8y")]
    #[test_case("set", "az.url", "new.example.com", "az"; "set az")]
    #[test_case("unset", "az.url", "", "az"; "unset az")]
    #[test_case("set", "aws.url", "new.example.com", "aws"; "set aws")]
    #[test_case("unset", "aws.url", "", "aws"; "unset aws")]
    fn legacy_config_allows_mutation_commands(
        cmd: &str,
        config_key: &str,
        value: &str,
        cloud: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;

        // Setup legacy config for the specific cloud being tested
        setup_legacy_config(&temp_dir, cloud);

        let test_home = temp_dir.path().to_str().unwrap();

        // Attempt the command
        let mut args = vec!["--config-dir", test_home, "config", cmd, config_key];
        if !value.is_empty() {
            args.push(value);
        }

        let mut command = tedge_command_with_test_home(args)?;

        // Verify it succeeds
        command.assert().success();

        Ok(())
    }

    #[test]
    fn non_cloud_configs_unaffected_by_migration() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;

        // Setup: All three clouds migrated
        setup_migrated_default(&temp_dir, "c8y");
        setup_migrated_default(&temp_dir, "az");
        setup_migrated_default(&temp_dir, "aws");

        let test_home = temp_dir.path().to_str().unwrap();

        // Try to set a non-cloud config (mqtt.port)
        let mut set_mqtt_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home,
            "config",
            "set",
            "mqtt.bind.port",
            "1234",
        ])?;

        // Should succeed despite all clouds being migrated
        set_mqtt_cmd.assert().success();

        // Verify the value was set
        let mut get_mqtt_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home,
            "config",
            "get",
            "mqtt.bind.port",
        ])?;

        get_mqtt_cmd
            .assert()
            .success()
            .stdout(predicate::str::contains("1234"));

        Ok(())
    }

    #[test_case::test_case("aws")]
    #[test_case::test_case("c8y")]
    #[test_case::test_case("az")]
    fn migrated_configs_are_written_to_by_tedge_config_set(
        cloud: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;

        setup_migrated_default(&temp_dir, cloud);
        let test_home = temp_dir.path().to_str().unwrap();

        let mut set_config_cmd = tedge_command_with_test_home([
            "--config-dir",
            test_home,
            "config",
            "set",
            &format!("{cloud}.url"),
            "new.example.com",
        ])?;
        set_config_cmd.assert().success();

        let migrated_toml =
            std::fs::read_to_string(temp_dir.path().join(format!("mappers/{cloud}/mapper.toml")))?;
        assert_eq!(
            migrated_toml.trim(),
            format!("cloud_type = \"{cloud}\"\nurl = \"new.example.com\"")
        );

        // tedge.toml will be created when `tedge config set` runs
        let tedge_toml = std::fs::read_to_string(temp_dir.path().join("tedge.toml"))?;
        assert_eq!(tedge_toml.trim(), "");
        Ok(())
    }

    #[test_case::test_case("aws")]
    #[test_case::test_case("c8y")]
    #[test_case::test_case("az")]
    fn migrated_profiled_configs_can_be_created_by_tedge_config_set(
        cloud: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;

        setup_migrated_default(&temp_dir, cloud);
        let test_home = temp_dir.path().to_str().unwrap();

        let mut set_config_command = tedge_command_with_test_home([
            "--config-dir",
            test_home,
            "config",
            "set",
            &format!("{cloud}.url"),
            "new.example.com",
            "--profile",
            "profile",
        ])?;
        set_config_command.assert().success();

        let migrated_toml = std::fs::read_to_string(
            temp_dir
                .path()
                .join(format!("mappers/{cloud}.profile/mapper.toml")),
        )
        .unwrap();
        assert_eq!(
            migrated_toml.trim(),
            format!("cloud_type = \"{cloud}\"\nurl = \"new.example.com\"")
        );

        // tedge.toml will be created when `tedge config set` runs
        let tedge_toml = std::fs::read_to_string(temp_dir.path().join("tedge.toml"))?;
        assert_eq!(tedge_toml.trim(), "");
        Ok(())
    }

    #[test_case::test_case("aws")]
    #[test_case::test_case("c8y")]
    #[test_case::test_case("az")]
    fn migrated_profiled_configs_can_be_updated_by_tedge_config_set(
        cloud: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;

        setup_migrated_profile(&temp_dir, cloud, "profile");
        let test_home = temp_dir.path().to_str().unwrap();

        let mut set_config_command = tedge_command_with_test_home([
            "--config-dir",
            test_home,
            "config",
            "set",
            &format!("{cloud}.url"),
            "new.example.com",
            "--profile",
            "profile",
        ])?;
        set_config_command.assert().success();

        let migrated_toml = std::fs::read_to_string(
            temp_dir
                .path()
                .join(format!("mappers/{cloud}.profile/mapper.toml")),
        )
        .unwrap();
        assert_eq!(
            migrated_toml.trim(),
            format!("cloud_type = \"{cloud}\"\nurl = \"new.example.com\"")
        );

        // tedge.toml will be created when `tedge config set` runs
        let tedge_toml = std::fs::read_to_string(temp_dir.path().join("tedge.toml"))?;
        assert_eq!(tedge_toml.trim(), "");
        Ok(())
    }

    // Helper functions for restrict_cloud_config_update tests
    fn setup_legacy_config(temp_dir: &tempfile::TempDir, cloud: &str) {
        let tedge_toml = temp_dir.path().join("tedge.toml");
        let content = format!("[{cloud}]\nurl = \"example.com\"\n");
        std::fs::write(tedge_toml, content).unwrap();
    }

    fn setup_migrated_default(temp_dir: &tempfile::TempDir, cloud: &str) {
        let cloud_dir = temp_dir.path().join("mappers").join(cloud);
        std::fs::create_dir_all(&cloud_dir).unwrap();
        let config_path = cloud_dir.join("mapper.toml");
        std::fs::write(config_path, "url = \"example.com\"\n").unwrap();
    }

    fn setup_migrated_profile(temp_dir: &tempfile::TempDir, cloud: &str, profile: &str) {
        let profile_dir = temp_dir
            .path()
            .join("mappers")
            .join(format!("{cloud}.{profile}"));
        std::fs::create_dir_all(&profile_dir).unwrap();
        let config_path = profile_dir.join("mapper.toml");
        std::fs::write(config_path, "url = \"example.com\"\n").unwrap();
    }

    fn tedge_command_with_test_home<I, S>(
        args: I,
    ) -> Result<assert_cmd::Command, Box<dyn std::error::Error>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let command = tedge_command(args)?;
        Ok(command)
    }

    fn temp_path(dir: &tempfile::TempDir, filename: &str) -> String {
        String::from(dir.path().join(filename).to_str().unwrap())
    }

    fn get_tedge_config_keys() -> Vec<&'static str> {
        let vec = vec![
            "device.id",
            "device.key_path",
            "device.cert_path",
            "c8y.url",
            "c8y.root_cert_path",
        ];
        vec
    }

    // `tedge completions` is sourced from shell startup files, so any warnings
    // printed to stderr would appear on every new shell session. Verify that
    // even when the config file contains an unrecognised key (which would
    // normally produce a warning), running `tedge completions` stays silent.
    #[test_case("bash")]
    #[test_case("zsh")]
    #[test_case("fish")]
    fn completions_produces_no_stderr_even_with_unknown_config_key(
        shell: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();

        // Write a config file with an unrecognised key so that, if logging were
        // active, a warning would be emitted.
        std::fs::write(
            temp_dir.path().join("tedge.toml"),
            "[unknown_section]\nunknown_key = \"value\"\n",
        )?;

        // Another tedge command with the same config *does* emit the warning —
        // this confirms the config really does trigger one.
        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "device.cert_path",
        ])?
        .assert()
        .success()
        .stderr(predicate::str::contains("Unknown configuration field"));

        // `tedge completions` must remain completely silent on stderr.
        tedge_command(["--config-dir", config_dir, "completions", shell])?
            .assert()
            .success()
            .stderr(predicate::str::is_empty());

        Ok(())
    }
}

#[cfg(feature = "mapper-config")]
#[cfg(test)]
mod mapper_config_tests {
    use predicates::prelude::*;

    #[test]
    fn get_reads_from_mapper_toml() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "url = \"tb.example.com:8883\"\n");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.url",
        ])?
        .assert()
        .success()
        .stdout(predicate::str::contains("tb.example.com:8883"));

        Ok(())
    }

    #[test]
    fn set_writes_to_mapper_toml() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "set",
            "mappers.thingsboard.url",
            "tb.example.com:8883",
        ])?
        .assert()
        .success();

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.url",
        ])?
        .assert()
        .success()
        .stdout(predicate::str::contains("tb.example.com:8883"));

        Ok(())
    }

    #[rstest::rstest]
    #[case::mapper_file(
        "mappers.c8y.url",
        &[],
        "  set in {config_dir}/mappers/c8y/mapper.toml"
    )]
    #[case::environment(
        "mappers.c8y.url",
        &[("TEDGE_C8Y_URL", "env.example.com")],
        "  set by TEDGE_C8Y_URL"
    )]
    #[case::own_default("mappers.c8y.bridge.topic_prefix", &[], "  built-in default")]
    #[case::another_mapper_key(
        "mappers.c8y.http",
        &[],
        "  inherited from mappers.c8y.url\n    set in {config_dir}/mappers/c8y/mapper.toml"
    )]
    #[case::another_mapper_key_from_the_environment(
        "mappers.c8y.http",
        &[("TEDGE_C8Y_URL", "env.example.com")],
        "  inherited from mappers.c8y.url\n    set by TEDGE_C8Y_URL"
    )]
    #[case::root_file(
        "mappers.c8y.device.key_path",
        &[],
        "  inherited from device.key_path\n    set in {config_dir}/tedge.toml"
    )]
    #[case::root_environment(
        "mappers.c8y.device.key_path",
        &[("TEDGE_DEVICE_KEY_PATH", "/env/key.pem")],
        "  inherited from device.key_path\n    set by TEDGE_DEVICE_KEY_PATH"
    )]
    #[case::root_default(
        "mappers.c8y.device.cert_path",
        &[],
        "  inherited from device.cert_path\n    built-in default"
    )]
    fn verbose_get_says_where_the_value_comes_from(
        #[case] key: &str,
        #[case] env: &[(&str, &str)],
        #[case] source: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, "c8y", "url = \"c8y.example.com\"\n");
        std::fs::write(
            temp_dir.path().join("tedge.toml"),
            "[device]\nkey_path = \"/root/key.pem\"\n",
        )?;

        let output = config(&temp_dir, &["get", "-v", key])?
            .envs(env.iter().copied())
            .assert()
            .success();

        let config_dir = temp_dir.path().to_str().unwrap();
        assert_stderr_ends_with(&output, &source.replace("{config_dir}", config_dir));

        Ok(())
    }

    #[rstest::rstest]
    #[case::then_inherited(
        "mappers.c8y.http",
        &[("TEDGE_C8Y_HTTP", "")],
        "  inherited from mappers.c8y.url (TEDGE_C8Y_HTTP is empty)\n    \
           set in {config_dir}/mappers/c8y/mapper.toml"
    )]
    #[case::then_own_default(
        "mappers.c8y.bridge.topic_prefix",
        &[("TEDGE_C8Y_BRIDGE_TOPIC_PREFIX", "")],
        "  built-in default (TEDGE_C8Y_BRIDGE_TOPIC_PREFIX is empty)"
    )]
    #[case::root_key_then_default(
        "mappers.c8y.device.key_path",
        &[("TEDGE_DEVICE_KEY_PATH", "")],
        "  inherited from device.key_path\n    built-in default (TEDGE_DEVICE_KEY_PATH is empty)"
    )]
    #[case::after_another_variable_set_it(
        "mappers.c8y.http",
        &[("TEDGE_MAPPERS_C8Y_HTTP", "env.example.com"), ("TEDGE_C8Y_HTTP", "")],
        "  inherited from mappers.c8y.url (TEDGE_C8Y_HTTP is empty)\n    \
           set in {config_dir}/mappers/c8y/mapper.toml"
    )]
    #[case::before_another_variable_sets_it(
        "mappers.c8y.http",
        &[("TEDGE_MAPPERS_C8Y_HTTP", ""), ("TEDGE_C8Y_HTTP", "env.example.com")],
        "  set by TEDGE_C8Y_HTTP"
    )]
    fn verbose_get_names_an_empty_variable_that_unsets_a_key(
        #[case] key: &str,
        #[case] env: &[(&str, &str)],
        #[case] source: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(
            &temp_dir,
            "c8y",
            "url = \"c8y.example.com\"\nhttp = \"http.example.com\"\n\
             [bridge]\ntopic_prefix = \"custom\"\n",
        );
        std::fs::write(
            temp_dir.path().join("tedge.toml"),
            "[device]\nkey_path = \"/root/key.pem\"\n",
        )?;

        let output = config(&temp_dir, &["get", "-v", key])?
            .envs(env.iter().copied())
            .assert()
            .success();

        let config_dir = temp_dir.path().to_str().unwrap();
        assert_stderr_ends_with(&output, &source.replace("{config_dir}", config_dir));

        Ok(())
    }

    #[test]
    fn verbose_get_names_the_empty_variable_that_leaves_a_key_without_a_value(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, "c8y", "url = \"c8y.example.com\"\n");

        let output = config(&temp_dir, &["get", "-v", "mappers.c8y.url"])?
            .env("TEDGE_C8Y_URL", "")
            .assert()
            .code(1)
            .stdout("");

        assert_stderr_ends_with(
            &output,
            "The provided config key: 'mappers.c8y.url' is not set\n  TEDGE_C8Y_URL is empty",
        );

        Ok(())
    }

    #[test]
    fn verbose_get_names_a_variable_whose_value_was_rejected(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, "c8y", "");

        let output = config(&temp_dir, &["get", "-v", "mappers.c8y.proxy.bind.port"])?
            .env("TEDGE_MAPPERS_C8Y_PROXY_BIND_PORT", "80x")
            .assert()
            .success()
            .stdout("8001\n");

        assert_stderr_ends_with(
            &output,
            "  built-in default (TEDGE_MAPPERS_C8Y_PROXY_BIND_PORT=80x is not valid: \
             Failed to parse value: failed to parse \"80x\" as u16)",
        );

        Ok(())
    }

    #[rstest::rstest]
    #[case::default_path("", "tedge-certificate.pem", "built-in default")]
    #[case::path_set_in_root_file(
        "[device]\ncert_path = \"{config_dir}/device-certs/custom.pem\"\n",
        "custom.pem",
        "set in {config_dir}/tedge.toml"
    )]
    fn verbose_get_says_which_certificate_a_device_id_is_derived_from_and_what_set_its_path(
        #[case] tedge_toml: &str,
        #[case] certificate: &str,
        #[case] path_source: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "c8y", "");
        std::fs::write(
            temp_dir.path().join("tedge.toml"),
            tedge_toml.replace("{config_dir}", config_dir),
        )?;
        std::fs::create_dir(temp_dir.path().join("device-certs"))?;
        tedge_command([
            "--config-dir",
            config_dir,
            "cert",
            "create",
            "--device-id",
            "my-device",
        ])?
        .assert()
        .success();

        let output = config(&temp_dir, &["get", "-v", "mappers.c8y.device.id"])?
            .assert()
            .success()
            .stdout("my-device\n");

        let path_source = path_source.replace("{config_dir}", config_dir);
        assert_stderr_ends_with(
            &output,
            &format!(
                "  derived from mappers.c8y.device.cert_path = \
                 {config_dir}/device-certs/{certificate}\n    \
                 inherited from device.cert_path\n      \
                 {path_source}"
            ),
        );

        Ok(())
    }

    #[test]
    fn verbose_get_prints_only_the_value_on_stdout() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, "c8y", "url = \"c8y.example.com\"\n");

        config(&temp_dir, &["get", "--verbose", "mappers.c8y.url"])?
            .assert()
            .success()
            .stdout("c8y.example.com\n");

        Ok(())
    }

    #[test]
    fn get_without_verbose_does_not_print_the_source() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, "c8y", "url = \"c8y.example.com\"\n");

        config(&temp_dir, &["get", "mappers.c8y.url"])?
            .assert()
            .success()
            .stderr(predicate::str::contains("mapper.toml").not());

        Ok(())
    }

    #[test]
    fn verbose_get_is_rejected_for_keys_outside_mappers() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp_dir = tempfile::tempdir()?;

        config(&temp_dir, &["get", "-v", "device.type"])?
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "--verbose is only supported for `mappers.*` keys, not 'device.type'",
            ));

        Ok(())
    }

    #[test]
    fn unset_removes_key_from_mapper_toml() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "url = \"tb.example.com:8883\"\n");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "unset",
            "mappers.thingsboard.url",
        ])?
        .assert()
        .success();

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.url",
        ])?
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not set"));

        Ok(())
    }

    #[test]
    fn list_includes_mapper_keys() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "url = \"tb.example.com:8883\"\n");

        tedge_command(["--config-dir", config_dir, "config", "list"])?
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "mappers.thingsboard.url=tb.example.com:8883",
            ));

        Ok(())
    }

    #[test]
    fn from_root_fallback_returns_root_default() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.device.cert_path",
        ])?
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "{config_dir}/device-certs/tedge-certificate.pem"
        )));

        Ok(())
    }

    #[test]
    fn tedge_config_list_leaves_out_a_device_id_without_a_certificate(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, "c8y", "");

        let output = config(&temp_dir, &["list"])?.assert().success();

        let stdout = String::from_utf8(output.get_output().stdout.clone())?;
        for key in ["device.id", "mappers.c8y.device.id"] {
            assert!(
                !stdout
                    .lines()
                    .any(|line| line.starts_with(&format!("{key}="))),
                "{key} should be left out: {stdout}"
            );
        }
        Ok(())
    }

    #[test]
    fn cloud_type_change_that_deletes_keys_needs_force() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "tb", "[bridge]\nclean_session = true\n");
        let set_cloud_type = |force: &[&str]| {
            let mut args = vec![
                "--config-dir",
                config_dir,
                "config",
                "set",
                "mappers.tb.cloud_type",
                "c8y",
            ];
            args.extend(force);
            tedge_command(args)
        };

        set_cloud_type(&[])?
            .assert()
            .failure()
            .stderr(predicate::str::contains("mappers.tb.bridge.clean_session"));
        set_cloud_type(&["--force"])?.assert().success();

        let file = std::fs::read_to_string(temp_dir.path().join("mappers/tb/mapper.toml"))?;
        assert_eq!(file, "cloud_type = \"c8y\"\n");
        Ok(())
    }

    #[test]
    fn unknown_mapper_reports_error() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.nonexistent.url",
        ])?
        .assert()
        .failure();

        Ok(())
    }

    #[test]
    fn unknown_key_within_mapper_reports_error() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.nonexistent",
        ])?
        .assert()
        .failure();

        Ok(())
    }

    #[test]
    fn add_replaces_single_value_mapper_key() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "url = \"old.example.com:8883\"\n");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "add",
            "mappers.thingsboard.url",
            "new.example.com:8883",
        ])?
        .assert()
        .success();

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.url",
        ])?
        .assert()
        .success()
        .stdout(predicate::str::contains("new.example.com:8883"));

        Ok(())
    }

    #[test]
    fn remove_clears_matching_mapper_key() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "url = \"tb.example.com:8883\"\n");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "remove",
            "mappers.thingsboard.url",
            "tb.example.com:8883",
        ])?
        .assert()
        .success();

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.url",
        ])?
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not set"));

        Ok(())
    }

    #[test]
    fn list_doc_includes_mapper_keys() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "");

        tedge_command(["--config-dir", config_dir, "config", "list", "--doc"])?
            .assert()
            .success()
            .stdout(predicate::str::contains("mappers.thingsboard.url"));

        Ok(())
    }

    #[test]
    fn list_doc_shows_mapper_key_description() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "list",
            "--doc",
            "mappers.thingsboard.url",
        ])?
        .assert()
        .success()
        .stdout(predicate::str::contains("Cloud broker URL"));

        Ok(())
    }

    #[test]
    fn core_keys_still_work_with_mapper_config_enabled() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "device.cert_path",
        ])?
        .assert()
        .success()
        .stdout(predicate::str::contains("tedge-certificate.pem"));

        Ok(())
    }

    fn tedge_command<I, S>(args: I) -> Result<assert_cmd::Command, Box<dyn std::error::Error>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let mut cmd = assert_cmd::Command::cargo_bin("tedge")?;
        cmd.args(args);
        Ok(cmd)
    }

    #[test]
    fn profile_flag_rejected_for_mapper_keys() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let config_dir = temp_dir.path().to_str().unwrap();
        setup_mapper(&temp_dir, "thingsboard", "url = \"tb.example.com:8883\"\n");

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "get",
            "mappers.thingsboard.url",
            "--profile",
            "foo",
        ])?
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--profile is not supported for mapper key",
        ));

        tedge_command([
            "--config-dir",
            config_dir,
            "config",
            "set",
            "mappers.thingsboard.url",
            "new.example.com",
            "--profile",
            "foo",
        ])?
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--profile is not supported for mapper key",
        ));

        Ok(())
    }

    /// Keys of each type the c8y schema uses, with a value that isn't the default
    const C8Y_VALUES: &[(&str, &str)] = &[
        ("url", "example.cumulocity.com"),
        ("auth_method", "basic"),
        ("root_cert_path", "/etc/tedge/c8y-root.pem"),
        ("smartrest.templates", "a,b"),
        ("enable.log_upload", "false"),
        ("mapper.mqtt.max_payload_size", "1024"),
        ("proxy.bind.address", "0.0.0.0"),
        ("bridge.include.local_cleansession", "true"),
        ("bridge.keepalive_interval", "2m"),
        ("software_management.api", "advanced"),
        ("operations.auto_log_upload", "always"),
        ("http", "http.example.cumulocity.com:1234"),
        ("device.key_path", "/etc/tedge/c8y-key.pem"),
    ];

    /// Keys of each type the az and aws schemas use, with a value that isn't
    /// the default
    const AZ_AND_AWS_VALUES: &[(&str, &str)] = &[
        ("url", "example.com"),
        ("root_cert_path", "/etc/tedge/cloud-root.pem"),
        ("mapper.timestamp", "false"),
        ("mapper.timestamp_format", "rfc-3339"),
        ("mapper.mqtt.max_payload_size", "1024"),
        ("bridge.topic_prefix", "other"),
        ("bridge.keepalive_interval", "2m"),
        ("topics", "a/b,c/d"),
        ("device.key_path", "/etc/tedge/cloud-key.pem"),
    ];

    fn cloud_values(cloud: &str) -> &'static [(&'static str, &'static str)] {
        match cloud {
            "c8y" => C8Y_VALUES,
            _ => AZ_AND_AWS_VALUES,
        }
    }

    #[rstest::rstest]
    fn a_value_written_through_one_engine_reads_the_same_through_the_other(
        #[values("c8y", "az", "aws")] cloud: &str,
        #[values(false, true)] write_through_mappers: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, cloud, "");
        let (legacy, mappers) = (format!("{cloud}."), format!("mappers.{cloud}."));
        let (write_prefix, read_prefix) = match write_through_mappers {
            true => (mappers, legacy),
            false => (legacy, mappers),
        };

        for (key, value) in cloud_values(cloud) {
            set(&temp_dir, &format!("{write_prefix}{key}"), value)?;
            assert_eq!(
                get(&temp_dir, &format!("{read_prefix}{key}"))?,
                get(&temp_dir, &format!("{write_prefix}{key}"))?,
                "{key} written through {write_prefix} reads differently through {read_prefix}"
            );
        }
        Ok(())
    }

    #[rstest::rstest]
    fn a_value_from_an_env_variable_reads_the_same_through_both_engines(
        #[values("c8y", "az", "aws")] cloud: &str,
        #[values(None, Some("prod"))] profile: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let upper = cloud.to_uppercase();
        let (mapper, env_prefix, legacy_args, mappers_prefix) = match profile {
            None => (
                cloud.to_owned(),
                format!("TEDGE_{upper}_"),
                vec![],
                format!("mappers.{cloud}."),
            ),
            Some(profile) => (
                format!("{cloud}.{profile}"),
                format!("TEDGE_{upper}_PROFILES_{}_", profile.to_uppercase()),
                vec!["--profile", profile],
                format!("mappers.{cloud}.profiles.{profile}."),
            ),
        };
        setup_mapper(&temp_dir, &mapper, "");

        for (key, value) in cloud_values(cloud) {
            let env = (
                format!("{env_prefix}{}", key.replace('.', "_").to_uppercase()),
                *value,
            );
            let legacy = config(
                &temp_dir,
                &[&["get", &format!("{cloud}.{key}")], legacy_args.as_slice()].concat(),
            )?
            .env(&env.0, env.1)
            .assert()
            .success();
            let mappers = config(&temp_dir, &["get", &format!("{mappers_prefix}{key}")])?
                .env(&env.0, env.1)
                .assert()
                .success();
            assert_eq!(
                String::from_utf8_lossy(&mappers.get_output().stdout),
                String::from_utf8_lossy(&legacy.get_output().stdout),
                "{key} from {}",
                env.0
            );
        }
        Ok(())
    }

    #[rstest::rstest]
    fn adding_to_and_removing_from_a_defaulted_list_gives_the_same_list_through_both_engines(
        #[values("c8y", "az", "aws")] cloud: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut topics = Vec::new();
        for prefix in [format!("{cloud}."), format!("mappers.{cloud}.")] {
            let temp_dir = tempfile::tempdir()?;
            setup_mapper(&temp_dir, cloud, "");
            let key = format!("{prefix}topics");

            config(&temp_dir, &["add", &key, "x/y"])?.assert().success();
            config(&temp_dir, &["remove", &key, "te/+/+/+/+/status/health"])?
                .assert()
                .success();

            topics.push((
                get(&temp_dir, &format!("{cloud}.topics"))?,
                get(&temp_dir, &format!("mappers.{cloud}.topics"))?,
            ));
        }
        let (legacy_written, mappers_written) = (&topics[0], &topics[1]);
        assert_eq!(
            legacy_written.0, legacy_written.1,
            "written through {cloud}."
        );
        assert_eq!(
            mappers_written, legacy_written,
            "written through mappers.{cloud}."
        );
        Ok(())
    }

    #[rstest::rstest]
    fn both_engines_write_a_value_to_the_mapper_file_in_the_same_format(
        #[values("c8y", "az", "aws")] cloud: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        for (key, value) in cloud_values(cloud) {
            let legacy = written_mapper_file(cloud, &format!("{cloud}.{key}"), value)?;
            let facet = written_mapper_file(cloud, &format!("mappers.{cloud}.{key}"), value)?;
            assert_eq!(facet, legacy, "files written for {key}");
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::c8y("c8y", "bridge.include.local_cleansession", "true")]
    #[case::az("az", "mapper.timestamp_format", "rfc-3339")]
    #[case::aws("aws", "mapper.timestamp_format", "rfc-3339")]
    fn unsetting_the_last_key_of_a_group_leaves_no_empty_group(
        #[case] cloud: &str,
        #[case] key: &str,
        #[case] value: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        for prefix in [format!("{cloud}."), format!("mappers.{cloud}.")] {
            let temp_dir = tempfile::tempdir()?;
            setup_mapper(&temp_dir, cloud, "url = \"example.com\"\n");
            let key = format!("{prefix}{key}");

            set(&temp_dir, &key, value)?;
            unset(&temp_dir, &key)?;

            assert_eq!(
                mapper_file(&temp_dir, cloud)?,
                toml::toml! { url = "example.com" },
                "file after unsetting {key}"
            );
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::c8y("c8y", "smartrest.templates", "a,b", toml::Value::from(vec!["a", "b"]))]
    #[case::az(
        "az",
        "mapper.timestamp_format",
        "rfc-3339",
        toml::Value::from("rfc-3339")
    )]
    #[case::aws(
        "aws",
        "mapper.timestamp_format",
        "rfc-3339",
        toml::Value::from("rfc-3339")
    )]
    fn a_write_through_one_engine_keeps_keys_written_through_the_other(
        #[case] cloud: &str,
        #[case] key: &str,
        #[case] value: &str,
        #[case] in_file: toml::Value,
        #[values(false, true)] first_through_mappers: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, cloud, "");
        let (legacy, mappers) = (format!("{cloud}."), format!("mappers.{cloud}."));
        let (first, second) = match first_through_mappers {
            true => (mappers, legacy),
            false => (legacy, mappers),
        };

        set(&temp_dir, &format!("{first}{key}"), value)?;
        set(&temp_dir, &format!("{second}url"), "example.com")?;

        let file = mapper_file(&temp_dir, cloud)?;
        assert_eq!(file["url"].as_str(), Some("example.com"));
        let (group, name) = key.split_once('.').unwrap();
        assert_eq!(file[group][name], in_file);
        Ok(())
    }

    /// Writes one key to an empty `cloud` mapper and returns the file, without
    /// the `cloud_type` tedge_config adds to every file it writes
    fn written_mapper_file(
        cloud: &str,
        key: &str,
        value: &str,
    ) -> Result<toml::Table, Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        setup_mapper(&temp_dir, cloud, "");
        set(&temp_dir, key, value)?;
        mapper_file(&temp_dir, cloud)
    }

    fn mapper_file(
        temp_dir: &tempfile::TempDir,
        cloud: &str,
    ) -> Result<toml::Table, Box<dyn std::error::Error>> {
        let path = temp_dir.path().join(format!("mappers/{cloud}/mapper.toml"));
        let mut file: toml::Table = std::fs::read_to_string(path)?.parse()?;
        file.remove("cloud_type");
        Ok(file)
    }

    fn set(
        temp_dir: &tempfile::TempDir,
        key: &str,
        value: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        config(temp_dir, &["set", key, value])?.assert().success();
        Ok(())
    }

    fn unset(temp_dir: &tempfile::TempDir, key: &str) -> Result<(), Box<dyn std::error::Error>> {
        config(temp_dir, &["unset", key])?.assert().success();
        Ok(())
    }

    fn get(temp_dir: &tempfile::TempDir, key: &str) -> Result<String, Box<dyn std::error::Error>> {
        let output = config(temp_dir, &["get", key])?.assert().success();
        Ok(String::from_utf8(output.get_output().stdout.clone())?)
    }

    fn config(
        temp_dir: &tempfile::TempDir,
        args: &[&str],
    ) -> Result<assert_cmd::Command, Box<dyn std::error::Error>> {
        let config_dir = temp_dir.path().to_str().unwrap();
        tedge_command(["--config-dir", config_dir, "config"].iter().chain(args))
    }

    /// Checks the last lines on stderr, which may follow warnings about file
    /// ownership
    fn assert_stderr_ends_with(output: &assert_cmd::assert::Assert, expected: &str) {
        let stderr = String::from_utf8_lossy(&output.get_output().stderr);
        let lines: Vec<_> = stderr.lines().collect();
        let count = expected.lines().count();
        let last_lines = lines[lines.len().saturating_sub(count)..].join("\n");
        assert_eq!(last_lines, expected);
    }

    fn setup_mapper(temp_dir: &tempfile::TempDir, name: &str, toml_content: &str) {
        let mapper_dir = temp_dir.path().join("mappers").join(name);
        std::fs::create_dir_all(&mapper_dir).unwrap();
        std::fs::write(mapper_dir.join("mapper.toml"), toml_content).unwrap();
    }
}
