use assert_matches::assert_matches;
use rstest::rstest;
use std::path::Path;
use tedge_test_utils::fs::TempTedgeDir;
use tedge_utils::paths::ManagedFile;
use tedge_utils::paths::TedgePaths;

use tedge_config_engine::federated::FederatedConfig;
use tedge_config_engine::ops::Action;
use tedge_config_engine::ops::ConfigOps;
use tedge_config_engine::ops::TypedConfigOps;
use tedge_config_engine::ConfigError;
use tedge_config_engine::ConfigManager;
use tedge_config_engine::EnvOverrides;

use crate::cloud_schema::CloudSchema;
use crate::root::RootConfig;
use crate::root::RootConfigDto;
use crate::schema::mapper::MapperConfig;
use crate::schema::mapper::MapperConfigDto;

#[test]
fn auth_method_accepts_same_values_as_auth_method_config() {
    use crate::AuthMethod;
    use std::str::FromStr;

    for value in ["auto", "certificate", "password", "basic"] {
        assert!(
            AuthMethod::from_str(value).is_ok(),
            "AuthMethod should accept '{value}'"
        );
    }

    assert_eq!(AuthMethod::from_str("auto").unwrap(), AuthMethod::Auto);
    assert_eq!(
        AuthMethod::from_str("certificate").unwrap(),
        AuthMethod::Certificate
    );
    assert_eq!(
        AuthMethod::from_str("password").unwrap(),
        AuthMethod::Password
    );
    assert_eq!(AuthMethod::from_str("basic").unwrap(), AuthMethod::Password);
}

#[rstest]
fn cloud_type_accepts_same_values_as_tedge_config_cloud_type(
    #[values("c8y", "az", "aws", "", "C8Y", "azure", "notacloud")] value: &str,
) {
    use crate::CloudType;
    use std::str::FromStr;
    use tedge_config::models::CloudType as TedgeConfigCloudType;

    let ours = CloudType::from_str(value).ok().map(|v| v.to_string());
    let theirs = TedgeConfigCloudType::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[tokio::test]
async fn cloud_type_can_be_set_and_read() {
    let dir = config_dir_with_mapper("thingsboard", "");
    let mut fed = load_without_env(&dir).await;

    fed.mutate("mappers.thingsboard.cloud_type", Action::Set("c8y".into()))
        .await
        .unwrap();

    assert_eq!(
        fed.read("mappers.thingsboard.cloud_type")
            .unwrap()
            .as_deref(),
        Some("c8y")
    );
    let file: toml::Table = read_mapper_file(&dir, "thingsboard").parse().unwrap();
    assert_eq!(file["cloud_type"].as_str(), Some("c8y"));
}

#[tokio::test]
async fn unknown_cloud_type_is_rejected() {
    let dir = config_dir_with_mapper("thingsboard", "");
    let mut fed = load_without_env(&dir).await;

    let err = fed
        .mutate(
            "mappers.thingsboard.cloud_type",
            Action::Set("notacloud".into()),
        )
        .await
        .unwrap_err();

    let msg = err.to_string();
    assert!(
        msg.contains("notacloud"),
        "error should name the rejected value: {msg}"
    );
    assert_eq!(read_mapper_file(&dir, "thingsboard"), "");
}

#[tokio::test]
async fn from_root_references_resolve_against_the_root_config() {
    let dir = config_dir_with_mapper("test", "");

    let mut fed = FederatedConfig::new(dir.std_path());
    fed.mount("", root_source(&dir).await).unwrap();
    fed.mount("mappers.test.", mapper_source(&dir, "test").await)
        .unwrap();

    let cert = fed.read("mappers.test.device.cert_path").unwrap();
    assert_eq!(
        cert.as_deref(),
        Some("/etc/tedge/device-certs/tedge-certificate.pem")
    );

    let key = fed.read("mappers.test.device.key_path").unwrap();
    assert_eq!(
        key.as_deref(),
        Some("/etc/tedge/device-certs/tedge-private-key.pem")
    );

    let root = fed.read("mappers.test.device.root_cert_path").unwrap();
    assert_eq!(root.as_deref(), Some("/etc/ssl/certs"));
}

#[tokio::test]
async fn build_federated_config_discovers_mapper_directories() {
    let dir = config_dir_with_mapper("alpha", "url = \"alpha.example.com:8883\"\n");
    add_mapper(&dir, "beta", "url = \"beta.example.com:8883\"\n");

    let fed = load_without_env(&dir).await;

    assert_eq!(
        fed.read("mappers.alpha.url").unwrap().as_deref(),
        Some("alpha.example.com:8883")
    );
    assert_eq!(
        fed.read("mappers.beta.url").unwrap().as_deref(),
        Some("beta.example.com:8883")
    );
}

#[tokio::test]
async fn unknown_mapper_name_lists_known_mappers() {
    let dir = config_dir_with_mapper("thingsboard", "");

    let fed = load_without_env(&dir).await;

    let err = fed.read("mappers.noexist.url").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("noexist"),
        "error should mention 'noexist': {msg}"
    );
    assert!(
        msg.contains("thingsboard"),
        "error should list known mapper 'thingsboard': {msg}"
    );
}

#[tokio::test]
async fn unknown_key_in_known_mapper_produces_error() {
    let dir = config_dir_with_mapper("test", "");

    let fed = load_without_env(&dir).await;

    let err = fed.read("mappers.test.nonexistent").unwrap_err();
    assert_matches!(err, ConfigError::UnknownKey(_));
}

#[tokio::test]
async fn env_variable_overrides_toml_value() {
    let dir = config_dir_with_mapper("thingsboard", "url = \"file.example.com:8883\"\n");

    let env = EnvOverrides::from_pairs([(
        "TEDGE_MAPPERS_THINGSBOARD_URL".into(),
        "env.example.com:8883".into(),
    )]);

    let mut fed = FederatedConfig::new(dir.std_path());

    let root_mgr = ConfigManager::from_schema::<RootConfig>(dir.std_path());
    let mut root_ops =
        TypedConfigOps::<RootConfigDto>::load(root_mgr, managed_file(&dir, "tedge.toml")).await;
    root_ops.apply_env_excluding(&env, &["mappers."]);
    fed.mount("", Box::new(root_ops)).unwrap();

    let mapper_mgr = ConfigManager::from_schema::<MapperConfig>(dir.std_path());
    let mut mapper_ops = TypedConfigOps::<MapperConfigDto>::load(
        mapper_mgr,
        managed_file(&dir, "mappers/thingsboard/mapper.toml"),
    )
    .await;
    mapper_ops.apply_env_with_prefix("TEDGE_MAPPERS_THINGSBOARD_", &env);
    fed.mount("mappers.thingsboard.", Box::new(mapper_ops))
        .unwrap();

    assert_eq!(
        fed.read("mappers.thingsboard.url").unwrap().as_deref(),
        Some("env.example.com:8883")
    );
}

#[test]
fn is_builtin_mapper_name_accepts_base_names() {
    assert!(crate::is_builtin_mapper_name("c8y"));
    assert!(crate::is_builtin_mapper_name("az"));
    assert!(crate::is_builtin_mapper_name("aws"));
}

#[test]
fn is_builtin_mapper_name_accepts_profiled_variants() {
    assert!(crate::is_builtin_mapper_name("c8y.prod"));
    assert!(crate::is_builtin_mapper_name("az.staging"));
    assert!(crate::is_builtin_mapper_name("aws.eu"));
}

#[test]
fn is_builtin_mapper_name_rejects_unknown_names() {
    assert!(!crate::is_builtin_mapper_name("thingsboard"));
    assert!(!crate::is_builtin_mapper_name(""));
    assert!(!crate::is_builtin_mapper_name("c8yy"));
    assert!(!crate::is_builtin_mapper_name("c8y."));
}

#[rstest]
#[case::cloud_key("mappers.c8y.url", Some("c8y"))]
#[case::profile_key("mappers.c8y.profiles.prod.url", Some("c8y.prod"))]
#[case::key_without_profiles("mappers.c8y.prod.url", Some("c8y"))]
#[case::nested_key("mappers.az.device.id", Some("az"))]
#[case::non_mapper_key("device.id", None)]
#[case::custom_mapper_key("mappers.thingsboard.url", None)]
fn finds_the_builtin_mapper_a_key_belongs_to(#[case] key: &str, #[case] expected: Option<&str>) {
    assert_eq!(crate::extract_builtin_mapper_name(key).as_deref(), expected);
}

#[tokio::test]
async fn profile_keys_are_read_and_written_under_profiles() {
    let dir = config_dir_with_mapper("c8y.prod", "");
    let mut fed = load_without_env(&dir).await;

    fed.mutate(
        "mappers.c8y.profiles.prod.url",
        Action::Set("prod.example.com".into()),
    )
    .await
    .unwrap();

    assert_eq!(
        fed.read("mappers.c8y.profiles.prod.url")
            .unwrap()
            .as_deref(),
        Some("prod.example.com")
    );
    let file: toml::Table = read_mapper_file(&dir, "c8y.prod").parse().unwrap();
    assert_eq!(file["url"].as_str(), Some("prod.example.com"));
}

#[tokio::test]
async fn group_key_reaches_base_mapper_when_a_profile_is_named_after_the_group() {
    let dir = config_dir_with_mapper("az", "");
    add_mapper(&dir, "az.bridge", "url = \"bridge.example.com\"\n");
    let mut fed = load_without_env(&dir).await;

    fed.mutate(
        "mappers.az.bridge.keepalive_interval",
        Action::Set("2m".into()),
    )
    .await
    .unwrap();

    let file: toml::Table = read_mapper_file(&dir, "az").parse().unwrap();
    assert!(
        file["bridge"].get("keepalive_interval").is_some(),
        "the base mapper's file should hold the key: {file}"
    );
    assert_eq!(
        read_mapper_file(&dir, "az.bridge"),
        "url = \"bridge.example.com\"\n"
    );
}

#[tokio::test]
async fn profile_key_without_profiles_is_an_unknown_key_of_the_base_mapper() {
    let dir = config_dir_with_mapper("c8y", "");
    add_mapper(&dir, "c8y.prod", "");
    let mut fed = load_without_env(&dir).await;

    let err = fed
        .mutate(
            "mappers.c8y.prod.url",
            Action::Set("prod.example.com".into()),
        )
        .await
        .unwrap_err();

    assert_matches!(err, ConfigError::UnknownKey(_));
}

#[rstest]
#[case::profile("c8y.prod.url", "mappers.c8y.profiles.prod.url")]
#[case::base_cloud("c8y.url", "mappers.c8y.url")]
#[case::custom_mapper("thingsboard.url", "mappers.thingsboard.url")]
#[tokio::test]
async fn mapper_command_key_becomes_its_mappers_key(#[case] key: &str, #[case] expected: &str) {
    let dir = config_dir_with_mapper("c8y.prod", "");
    add_mapper(&dir, "c8y", "");

    assert_eq!(
        crate::mapper_key_from_dir_key(key, &config_root(&dir)).await,
        expected
    );
}

#[test]
fn mapper_schema_has_no_profiles_group() {
    let keys = mapper_manager().keys::<MapperConfigDto>();
    assert!(
        keys.iter().all(|k| k.split('.').next() != Some("profiles")),
        "'profiles' is reserved for profile keys: {keys:?}"
    );
}

#[tokio::test]
async fn profile_keys_are_overridden_by_env_variables_named_after_the_key() {
    let dir = config_dir_with_mapper("c8y.prod", "url = \"file.example.com\"\n");
    let env = EnvOverrides::from_pairs([(
        "TEDGE_MAPPERS_C8Y_PROFILES_PROD_URL".into(),
        "env.example.com".into(),
    )]);

    let fed = crate::schema::load_federated_config_with_env(&config_root(&dir), &env)
        .await
        .unwrap();

    assert_eq!(
        fed.read("mappers.c8y.profiles.prod.url")
            .unwrap()
            .as_deref(),
        Some("env.example.com")
    );
}

#[tokio::test]
async fn root_device_keys_are_overridden_by_env_variables_and_reach_mapper_defaults() {
    let dir = config_dir_with_mapper("c8y", "");
    dir.file("tedge.toml")
        .with_raw_content("[device]\nid = \"from-file\"\n");
    let env = EnvOverrides::from_pairs([("TEDGE_DEVICE_ID".into(), "from-env".into())]);

    let fed = crate::schema::load_federated_config_with_env(&config_root(&dir), &env)
        .await
        .unwrap();

    assert_eq!(
        (
            fed.read("device.id").unwrap(),
            fed.read("mappers.c8y.device.id").unwrap()
        ),
        (Some("from-env".into()), Some("from-env".into()))
    );
}

#[tokio::test]
async fn custom_mapper_keys_are_overridden_by_env_variables() {
    let dir = config_dir_with_mapper("my-mapper", "url = \"file.example.com:8883\"\n");
    let env = EnvOverrides::from_pairs([(
        "TEDGE_MAPPERS_MY_MAPPER_URL".into(),
        "env.example.com:8883".into(),
    )]);

    let fed = crate::schema::load_federated_config_with_env(&config_root(&dir), &env)
        .await
        .unwrap();

    assert_eq!(
        fed.read("mappers.my-mapper.url").unwrap().as_deref(),
        Some("env.example.com:8883")
    );
}

#[rstest::rstest]
#[case::c8y("c8y", "TEDGE_C8Y_URL", "mappers.c8y.url", "example.com")]
#[case::c8y_profile(
    "c8y.prod",
    "TEDGE_C8Y_PROFILES_PROD_URL",
    "mappers.c8y.profiles.prod.url",
    "example.com"
)]
#[case::c8y_nested_key(
    "c8y",
    "TEDGE_C8Y_PROXY_BIND_PORT",
    "mappers.c8y.proxy.bind.port",
    "1234"
)]
#[case::az("az", "TEDGE_AZ_URL", "mappers.az.url", "example.com")]
#[case::aws("aws", "TEDGE_AWS_URL", "mappers.aws.url", "example.com")]
#[tokio::test]
async fn builtin_mapper_keys_are_overridden_by_the_env_variables_of_the_legacy_cloud_key(
    #[case] mapper: &str,
    #[case] env_name: &str,
    #[case] key: &str,
    #[case] value: &str,
) {
    let dir = config_dir_with_mapper(mapper, "");
    let env = EnvOverrides::from_pairs([(env_name.into(), value.into())]);

    let fed = crate::schema::load_federated_config_with_env(&config_root(&dir), &env)
        .await
        .unwrap();

    assert_eq!(fed.read(key).unwrap().as_deref(), Some(value));
}

#[tokio::test]
async fn legacy_cloud_env_variables_override_the_mappers_form() {
    let dir = config_dir_with_mapper("c8y", "");
    let env = EnvOverrides::from_pairs([
        (
            "TEDGE_MAPPERS_C8Y_URL".into(),
            "mappers-form.example.com".into(),
        ),
        ("TEDGE_C8Y_URL".into(), "cloud-form.example.com".into()),
    ]);

    let fed = crate::schema::load_federated_config_with_env(&config_root(&dir), &env)
        .await
        .unwrap();

    assert_eq!(
        fed.read("mappers.c8y.url").unwrap().as_deref(),
        Some("cloud-form.example.com")
    );
}

#[tokio::test]
async fn legacy_cloud_env_variables_reach_only_their_own_profile() {
    let dir = config_dir_with_mapper("c8y", "");
    add_mapper(&dir, "c8y.prod", "");
    add_mapper(&dir, "c8y.staging", "");
    let env = EnvOverrides::from_pairs([
        ("TEDGE_C8Y_URL".into(), "base.example.com".into()),
        (
            "TEDGE_C8Y_PROFILES_PROD_URL".into(),
            "prod.example.com".into(),
        ),
    ]);

    let fed = crate::schema::load_federated_config_with_env(&config_root(&dir), &env)
        .await
        .unwrap();

    assert_eq!(
        [
            "mappers.c8y.url",
            "mappers.c8y.profiles.prod.url",
            "mappers.c8y.profiles.staging.url"
        ]
        .map(|key| fed.read(key).unwrap()),
        [
            Some("base.example.com".into()),
            Some("prod.example.com".into()),
            None
        ]
    );
}

#[tokio::test]
async fn custom_mapper_keys_ignore_env_variables_without_the_mappers_prefix() {
    let dir = config_dir_with_mapper("thingsboard", "");
    let env =
        EnvOverrides::from_pairs([("TEDGE_THINGSBOARD_URL".into(), "tb.example.com:8883".into())]);

    let fed = crate::schema::load_federated_config_with_env(&config_root(&dir), &env)
        .await
        .unwrap();

    assert_eq!(fed.read("mappers.thingsboard.url").unwrap(), None);
}

#[tokio::test]
async fn mapper_directories_with_the_same_env_variable_name_fail_every_read_and_write() {
    let dir = config_dir_with_mapper("thingsboard.eu", "url = \"eu.example.com:8883\"\n");
    add_mapper(&dir, "thingsboard-eu", "url = \"eu.example.com:8883\"\n");
    add_mapper(&dir, "c8y", "url = \"c8y.example.com\"\n");

    let mut fed = crate::schema::load_federated_config_with_env(
        &config_root(&dir),
        &EnvOverrides::from_pairs([]),
    )
    .await
    .unwrap();

    for key in ["mappers.thingsboard.eu.url", "mappers.thingsboard-eu.url"] {
        let msg = fed.read(key).unwrap_err().to_string();
        for expected in [
            "thingsboard.eu",
            "thingsboard-eu",
            "TEDGE_MAPPERS_THINGSBOARD_EU_",
        ] {
            assert!(
                msg.contains(expected),
                "reading {key} should name '{expected}': {msg}"
            );
        }
        fed.mutate(key, Action::Set("other.example.com:8883".into()))
            .await
            .unwrap_err();
    }
    assert_eq!(
        fed.read("mappers.c8y.url").unwrap().as_deref(),
        Some("c8y.example.com")
    );
}

#[tokio::test]
async fn set_is_refused_when_mapper_file_has_unknown_key() {
    let original = "url = \"a.example.com:8883\"\n\n[unknown]\nkey = [\"x\"]\n";
    let dir = config_dir_with_mapper("thingsboard", original);
    let mut fed = load_without_env(&dir).await;

    let err = fed
        .mutate(
            "mappers.thingsboard.url",
            Action::Set("b.example.com:8883".into()),
        )
        .await
        .unwrap_err();

    let msg = err.to_string();
    assert!(
        msg.contains("mappers/thingsboard/mapper.toml"),
        "error should name the file: {msg}"
    );
    assert!(
        msg.contains("unknown.key"),
        "error should name the unknown key: {msg}"
    );
    assert_eq!(read_mapper_file(&dir, "thingsboard"), original);
}

#[tokio::test]
async fn set_is_refused_when_a_known_key_holds_a_table() {
    let original = "[url]\nfoo = \"x\"\n";
    let dir = config_dir_with_mapper("thingsboard", original);
    let mut fed = load_without_env(&dir).await;

    let err = fed
        .mutate(
            "mappers.thingsboard.bridge.clean_session",
            Action::Set("true".into()),
        )
        .await
        .unwrap_err();

    let msg = err.to_string();
    assert!(
        msg.contains("mappers/thingsboard/mapper.toml"),
        "error should name the file: {msg}"
    );
    assert_eq!(read_mapper_file(&dir, "thingsboard"), original);
}

#[tokio::test]
async fn get_still_works_when_mapper_file_has_unknown_key() {
    let dir = config_dir_with_mapper(
        "thingsboard",
        "url = \"a.example.com:8883\"\n\n[unknown]\nkey = [\"x\"]\n",
    );
    let fed = load_without_env(&dir).await;

    assert_eq!(
        fed.read("mappers.thingsboard.url").unwrap().as_deref(),
        Some("a.example.com:8883")
    );
}

#[tokio::test]
async fn set_works_when_every_key_in_mapper_file_is_known() {
    let dir = config_dir_with_mapper(
        "thingsboard",
        "url = \"a.example.com:8883\"\n\n[bridge]\nclean_session = true\n",
    );
    let mut fed = load_without_env(&dir).await;

    fed.mutate(
        "mappers.thingsboard.url",
        Action::Set("b.example.com:8883".into()),
    )
    .await
    .unwrap();

    let file: toml::Table = read_mapper_file(&dir, "thingsboard").parse().unwrap();
    assert_eq!(file["url"].as_str(), Some("b.example.com:8883"));
    assert_eq!(file["bridge"]["clean_session"].as_bool(), Some(true));
}

#[rstest]
#[case::invalid_toml("[bridge\n")]
#[case::missing_value("url = \n")]
#[case::invalid_value("[bridge]\ntls.enable = \"on\"\n")]
#[tokio::test]
async fn set_on_another_mapper_succeeds_while_one_mapper_file_is_invalid(
    #[case] broken_file: &str,
) {
    let dir = config_dir_with_mapper("broken", broken_file);
    add_mapper(&dir, "thingsboard", "");
    let mut fed = load_without_env(&dir).await;

    fed.mutate(
        "mappers.thingsboard.url",
        Action::Set("a.example.com:8883".into()),
    )
    .await
    .unwrap();

    let file: toml::Table = read_mapper_file(&dir, "thingsboard").parse().unwrap();
    assert_eq!(file["url"].as_str(), Some("a.example.com:8883"));
}

#[rstest]
#[case::invalid_toml("[bridge\n")]
#[case::missing_value("url = \n")]
#[case::invalid_value("[bridge]\ntls.enable = \"on\"\n")]
#[tokio::test]
async fn reading_the_invalid_mapper_names_its_file(#[case] broken_file: &str) {
    let dir = config_dir_with_mapper("broken", broken_file);
    let fed = load_without_env(&dir).await;

    let err = fed.read("mappers.broken.url").unwrap_err();

    let msg = err.to_string();
    assert!(
        msg.contains("mappers/broken/mapper.toml"),
        "error should name the file: {msg}"
    );
}

#[rstest]
#[case::invalid_toml("[bridge\n")]
#[case::missing_value("url = \n")]
#[case::invalid_value("[bridge]\ntls.enable = \"on\"\n")]
#[tokio::test]
async fn setting_a_key_of_the_invalid_mapper_names_its_file(#[case] broken_file: &str) {
    let dir = config_dir_with_mapper("broken", broken_file);
    let mut fed = load_without_env(&dir).await;

    let err = fed
        .mutate(
            "mappers.broken.url",
            Action::Set("a.example.com:8883".into()),
        )
        .await
        .unwrap_err();

    assert_matches!(err, ConfigError::InvalidFile { .. });
    assert!(
        err.to_string().contains("mappers/broken/mapper.toml"),
        "error should name the file: {err}"
    );
    assert_eq!(read_mapper_file(&dir, "broken"), broken_file);
}

#[tokio::test]
async fn invalid_enum_value_is_rejected_naming_the_key_and_the_allowed_values() {
    let dir = config_dir_with_mapper("tb", "");
    let mut fed = load_without_env(&dir).await;

    let err = fed
        .mutate("mappers.tb.bridge.tls.enable", Action::Set("on".into()))
        .await
        .unwrap_err();

    let msg = err.to_string();
    assert!(
        msg.contains("mappers.tb.bridge.tls.enable"),
        "error should name the key: {msg}"
    );
    assert!(
        msg.contains("expected one of: true, false, auto"),
        "error should list the allowed values: {msg}"
    );
}

#[tokio::test]
async fn invalid_value_in_mapper_file_is_reported_with_its_key() {
    let dir = config_dir_with_mapper("broken", "[bridge]\ntls.enable = \"on\"\n");
    let fed = load_without_env(&dir).await;

    let err = fed.read("mappers.broken.url").unwrap_err();

    let msg = err.to_string();
    assert!(
        msg.contains("bridge.tls.enable"),
        "error should name the key: {msg}"
    );
    assert!(
        msg.contains("expected one of: true, false, auto"),
        "error should list the allowed values: {msg}"
    );
}

#[tokio::test]
async fn nested_keys_are_written_as_table_sections() {
    let dir = config_dir_with_mapper("tb", "");
    let mut fed = load_without_env(&dir).await;

    fed.mutate("mappers.tb.bridge.tls.enable", Action::Set("false".into()))
        .await
        .unwrap();

    assert_eq!(
        read_mapper_file(&dir, "tb"),
        "[bridge.tls]\nenable = \"false\"\n"
    );
}

#[rstest]
#[case::cloud_type("tb", "cloud_type", "c8y", "az")]
#[case::tls_enable("tb", "bridge.tls.enable", "false", "true")]
#[case::host_and_port("c8y", "http", "b.example.com:443", "a.example.com:443")]
#[case::defaulted_from_the_root_config("c8y", "device.cert_path", "/b.pem", "/a.pem")]
#[tokio::test]
async fn single_value_keys_are_replaced_by_add_and_cleared_only_by_removing_their_value(
    #[case] mapper: &str,
    #[case] key: &str,
    #[case] value: &str,
    #[case] other_value: &str,
) {
    let dir = config_dir_with_mapper(mapper, "");
    let mut fed = load_without_env(&dir).await;
    let key = format!("mappers.{mapper}.{key}");

    fed.mutate(&key, Action::Add(other_value.into()))
        .await
        .unwrap();
    fed.mutate(&key, Action::Add(value.into())).await.unwrap();
    assert_eq!(fed.read(&key).unwrap().as_deref(), Some(value));

    fed.mutate(&key, Action::Remove(other_value.into()))
        .await
        .unwrap();
    assert_eq!(fed.read(&key).unwrap().as_deref(), Some(value));

    fed.mutate(&key, Action::Remove(value.into()))
        .await
        .unwrap();
    assert_ne!(fed.read(&key).unwrap().as_deref(), Some(value));
}

#[tokio::test]
async fn adding_to_a_list_that_only_has_its_default_keeps_the_default_items() {
    let dir = config_dir_with_mapper("c8y", "");
    let mut fed = load_without_env(&dir).await;
    let key = "mappers.c8y.topics";
    let mut expected = topics(&fed, key);
    expected.insert("x/y".into());

    fed.mutate(key, Action::Add("x/y".into())).await.unwrap();

    assert_eq!(topics(&fed, key), expected);
}

#[tokio::test]
async fn removing_from_a_list_that_only_has_its_default_keeps_the_other_default_items() {
    let dir = config_dir_with_mapper("c8y", "");
    let mut fed = load_without_env(&dir).await;
    let key = "mappers.c8y.topics";
    let mut expected = topics(&fed, key);
    assert!(expected.remove("te/+/+/+/+"));

    fed.mutate(key, Action::Remove("te/+/+/+/+".into()))
        .await
        .unwrap();

    assert_eq!(topics(&fed, key), expected);
}

#[tokio::test]
async fn set_items_are_merged_by_add_and_dropped_by_remove() {
    let dir = config_dir_with_mapper("c8y", "");
    let mut fed = load_without_env(&dir).await;
    let key = "mappers.c8y.smartrest.templates";

    fed.mutate(key, Action::Add("a".into())).await.unwrap();
    fed.mutate(key, Action::Add("b,a".into())).await.unwrap();
    assert_eq!(fed.read(key).unwrap().as_deref(), Some(r#"["a", "b"]"#));

    fed.mutate(key, Action::Remove("a".into())).await.unwrap();
    assert_eq!(fed.read(key).unwrap().as_deref(), Some(r#"["b"]"#));
}

#[tokio::test]
async fn topic_prefix_is_written_as_set() {
    let dir = config_dir_with_mapper("c8y", "");
    let mut fed = load_without_env(&dir).await;

    fed.mutate(
        "mappers.c8y.bridge.topic_prefix",
        Action::Set("custom".into()),
    )
    .await
    .unwrap();

    assert_eq!(
        read_mapper_file(&dir, "c8y"),
        "[bridge]\ntopic_prefix = \"custom\"\n"
    );
}

#[tokio::test]
async fn reading_a_mapper_whose_file_cannot_be_read_names_its_file() {
    let dir = TempTedgeDir::new();
    dir.file("tedge.toml");
    // A directory where the file should be fails to read with something other than "not found"
    dir.dir("mappers").dir("broken").dir("mapper.toml");
    let fed = load_without_env(&dir).await;

    let err = fed.read("mappers.broken.url").unwrap_err();

    assert!(
        err.to_string().contains("mappers/broken/mapper.toml"),
        "error should name the file: {err}"
    );
}

#[tokio::test]
async fn mapper_directories_with_the_same_env_variable_name_still_list_their_keys() {
    let dir = config_dir_with_mapper("thingsboard.eu", "");
    add_mapper(&dir, "thingsboard-eu", "");
    let fed = load_without_env(&dir).await;

    let keys: Vec<String> = fed.all_entries().into_iter().map(|e| e.key).collect();

    for key in ["mappers.thingsboard.eu.url", "mappers.thingsboard-eu.url"] {
        assert!(
            keys.iter().any(|k| k == key),
            "{key} should be listed: {keys:?}"
        );
    }
}

#[test]
fn builtin_mapper_without_a_directory_lists_its_keys_under_its_name() {
    let dir = TempTedgeDir::new();

    let keys: Vec<String> = crate::builtin_mapper_entries(dir.path(), "c8y")
        .into_iter()
        .map(|e| e.key)
        .collect();

    assert!(
        keys.iter().any(|k| k == "mappers.c8y.url"),
        "mappers.c8y.url should be listed: {keys:?}"
    );
    assert!(
        keys.iter().all(|k| k.starts_with("mappers.c8y.")),
        "every key should be under mappers.c8y.: {keys:?}"
    );
}

#[rstest]
#[case::cloud_type_in_file("thingsboard", "cloud_type = \"c8y\"\n", CloudSchema::C8y)]
#[case::cloud_type_beats_name("c8y", "cloud_type = \"az\"\n", CloudSchema::Az)]
#[case::builtin_name("aws", "", CloudSchema::Aws)]
#[case::builtin_profile_name("c8y.prod", "", CloudSchema::C8y)]
#[case::builtin_profile_name_with_a_dot("c8y.prod.eu", "", CloudSchema::C8y)]
#[case::custom_name("thingsboard", "", CloudSchema::Generic)]
#[case::name_resembling_a_cloud("c8yy", "", CloudSchema::Generic)]
#[case::builtin_name_with_an_empty_profile("c8y.", "", CloudSchema::Generic)]
#[case::unreadable_file_uses_name("c8y", "[broken\n", CloudSchema::C8y)]
#[case::unknown_cloud_type_uses_name("c8y", "cloud_type = \"other\"\n", CloudSchema::C8y)]
#[tokio::test]
async fn mapper_schema_is_chosen_by_cloud_type_then_by_directory_name(
    #[case] name: &str,
    #[case] mapper_toml: &str,
    #[case] expected: CloudSchema,
) {
    let dir = config_dir_with_mapper(name, mapper_toml);
    let file = managed_file(&dir, &format!("mappers/{name}/mapper.toml"));

    assert_eq!(CloudSchema::resolve(name, &file).await, expected);
}

#[rstest::rstest]
#[case::cloud("mappers.c8y.url")]
#[case::profile("mappers.c8y.profiles.prod.url")]
#[case::cloud_type("mappers.c8y.cloud_type")]
#[tokio::test]
async fn writes_to_a_builtin_mapper_whose_config_is_still_in_tedge_toml_are_refused(
    #[case] key: &str,
) {
    let dir = TempTedgeDir::new();
    dir.file("tedge.toml")
        .with_raw_content("[c8y]\nurl = \"old.example.com\"\n");

    let err = crate::mutate_mapper_key(&config_root(&dir), key, Action::Set("c8y".into()), false)
        .await
        .unwrap_err();

    assert!(
        err.to_string().contains("tedge config upgrade"),
        "error should say how to migrate: {err}"
    );
    assert!(!dir.path().join("mappers").exists());
}

#[tokio::test]
async fn writes_to_a_builtin_mapper_are_allowed_when_another_cloud_is_still_in_tedge_toml() {
    let dir = config_dir_with_mapper("c8y", "");
    dir.file("tedge.toml")
        .with_raw_content("[az]\nurl = \"az.example.com\"\n");

    crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.c8y.url",
        Action::Set("new.example.com".into()),
        false,
    )
    .await
    .unwrap();

    assert_eq!(read_mapper_file(&dir, "c8y"), "url = \"new.example.com\"\n");
}

#[rstest]
#[case::az("az")]
#[case::aws("aws")]
#[tokio::test]
async fn sets_a_cloud_specific_key_of_a_mapper_with_no_config_file_yet(#[case] cloud: &str) {
    let dir = TempTedgeDir::new();

    crate::mutate_mapper_key(
        &config_root(&dir),
        &format!("mappers.{cloud}.mapper.timestamp_format"),
        Action::Set("unix".into()),
        false,
    )
    .await
    .unwrap();

    assert_eq!(
        read_mapper_file(&dir, cloud),
        "[mapper]\ntimestamp_format = \"unix\"\n"
    );
}

#[rstest]
#[case::generic_to_c8y(
    "tb",
    "url = \"tb.example.com:8883\"\n\n[bridge]\nclean_session = true\n",
    "c8y",
    &["url", "bridge.clean_session"],
    &[]
)]
#[case::generic_to_az(
    "tb",
    "[device]\ncert_path = \"/tmp/cert.pem\"\n\n[bridge.tls]\nenable = \"true\"\n",
    "az",
    &["bridge.tls.enable"],
    &["device.cert_path"]
)]
#[case::c8y_to_aws(
    "c8y",
    "url = \"example.cumulocity.com\"\nroot_cert_path = \"/tmp/root.pem\"\n\n[device]\nid = \"my-device\"\ncert_path = \"/tmp/cert.pem\"\n\n[smartrest]\ntemplates = [\"a\"]\n",
    "aws",
    &["smartrest.templates"],
    &["url", "root_cert_path", "device.id", "device.cert_path"]
)]
#[tokio::test]
async fn changing_cloud_type_that_would_delete_keys_is_refused_naming_every_one(
    #[case] mapper: &str,
    #[case] original: &str,
    #[case] cloud_type: &str,
    #[case] dropped: &[&str],
    #[case] kept: &[&str],
) {
    let dir = config_dir_with_mapper(mapper, original);

    let err = crate::mutate_mapper_key(
        &config_root(&dir),
        &format!("mappers.{mapper}.cloud_type"),
        Action::Set(cloud_type.into()),
        false,
    )
    .await
    .unwrap_err();

    let msg = err.to_string();
    assert!(msg.contains("--force"), "error should name --force: {msg}");
    for key in dropped {
        let key = format!("mappers.{mapper}.{key}");
        assert!(msg.contains(&key), "error should name '{key}': {msg}");
    }
    for key in kept {
        let key = format!("mappers.{mapper}.{key}");
        assert!(!msg.contains(&key), "error should not name '{key}': {msg}");
    }
    assert_eq!(read_mapper_file(&dir, mapper), original);
}

#[tokio::test]
async fn refused_cloud_type_change_says_why_each_key_would_be_deleted() {
    let dir = config_dir_with_mapper(
        "tb",
        "url = \"tb.example.com:8884\"\n\n[bridge.tls]\nenable = \"true\"\n",
    );

    let err = crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Set("az".into()),
        false,
    )
    .await
    .unwrap_err();

    let file = dir.path().join("mappers/tb/mapper.toml");
    assert_eq!(
        err.to_string(),
        format!(
            "Changing 'mappers.tb.cloud_type' would delete these settings from {file}:\n  \
             mappers.tb.bridge.tls.enable: no such az setting\n  \
             mappers.tb.url: failed to parse \"tb.example.com:8884\" as ConnectUrl\n\
             Run the command again with --force to delete them"
        )
    );
}

#[tokio::test]
async fn changing_cloud_type_keeps_keys_the_new_schema_knows_by_their_old_name() {
    let dir = config_dir_with_mapper("tb", "[enable]\nlog_management = false\n");

    crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Set("c8y".into()),
        false,
    )
    .await
    .unwrap();

    let fed = load_without_env(&dir).await;
    assert_eq!(
        fed.read("mappers.tb.enable.log_upload").unwrap().as_deref(),
        Some("false")
    );
}

#[tokio::test]
async fn forced_cloud_type_change_rewrites_the_file_under_the_new_schema() {
    let dir = config_dir_with_mapper(
        "tb",
        "url = \"tb.example.com:8883\"\ncredentials_path = \"/tmp/creds.toml\"\n\n[bridge]\nclean_session = true\n",
    );

    crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Set("c8y".into()),
        true,
    )
    .await
    .unwrap();

    let file: toml::Table = read_mapper_file(&dir, "tb").parse().unwrap();
    assert_eq!(
        file,
        toml::toml! {
            cloud_type = "c8y"
            credentials_path = "/tmp/creds.toml"
        }
    );
    let fed = load_without_env(&dir).await;
    assert_eq!(
        fed.read("mappers.tb.smartrest.use_operation_id")
            .unwrap()
            .as_deref(),
        Some("true")
    );
}

#[rstest]
#[case::generic_to_c8y("tb", "credentials_path = \"/tmp/creds.toml\"\n", "c8y")]
#[case::az_to_aws("az", AZ_MAPPER_FILE, "aws")]
#[tokio::test]
async fn changing_cloud_type_that_keeps_every_key_needs_no_force(
    #[case] mapper: &str,
    #[case] original: &str,
    #[case] cloud_type: &str,
) {
    let dir = config_dir_with_mapper(mapper, original);

    crate::mutate_mapper_key(
        &config_root(&dir),
        &format!("mappers.{mapper}.cloud_type"),
        Action::Set(cloud_type.into()),
        false,
    )
    .await
    .unwrap();

    let mut file: toml::Table = read_mapper_file(&dir, mapper).parse().unwrap();
    assert_eq!(
        file.remove("cloud_type")
            .and_then(|v| v.as_str().map(str::to_owned)),
        Some(cloud_type.to_owned())
    );
    let mut expected: toml::Table = original.parse().unwrap();
    expected.remove("cloud_type");
    assert_eq!(file, expected);
}

#[rstest]
#[case::az_to_aws("az", "aws")]
#[case::aws_to_az("aws", "az")]
#[tokio::test]
async fn changing_cloud_type_between_az_and_aws_keeps_every_value(
    #[case] from: &str,
    #[case] to: &str,
) {
    let dir = config_dir_with_mapper("tb", &format!("cloud_type = \"{from}\"\n{AZ_MAPPER_FILE}"));
    let keys = [
        "url",
        "root_cert_path",
        "device.id",
        "device.cert_path",
        "mapper.timestamp",
        "mapper.timestamp_format",
        "mapper.mqtt.max_payload_size",
        "bridge.topic_prefix",
        "bridge.keepalive_interval",
        "topics",
    ]
    .map(|key| format!("mappers.tb.{key}"));
    let read_all = |fed: FederatedConfig| keys.clone().map(|key| fed.read(&key).unwrap());
    let before = read_all(load_without_env(&dir).await);

    crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Set(to.into()),
        false,
    )
    .await
    .unwrap();

    assert_eq!(read_all(load_without_env(&dir).await), before);
}

#[tokio::test]
async fn unsetting_cloud_type_returns_to_the_schema_of_the_directory_name() {
    let original = "cloud_type = \"c8y\"\n\n[smartrest]\ntemplates = [\"a\"]\n";
    let dir = config_dir_with_mapper("tb", original);

    let err = crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Unset,
        false,
    )
    .await
    .unwrap_err();

    assert!(
        err.to_string().contains("mappers.tb.smartrest.templates"),
        "error should name the key: {err}"
    );
    assert_eq!(read_mapper_file(&dir, "tb"), original);
}

#[tokio::test]
async fn removing_the_cloud_type_a_mapper_has_returns_to_the_schema_of_the_directory_name() {
    let original = "cloud_type = \"c8y\"\n\n[smartrest]\ntemplates = [\"a\"]\n";
    let dir = config_dir_with_mapper("tb", original);

    let err = crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Remove("c8y".into()),
        false,
    )
    .await
    .unwrap_err();

    assert!(
        err.to_string().contains("mappers.tb.smartrest.templates"),
        "error should name the key: {err}"
    );
    assert_eq!(read_mapper_file(&dir, "tb"), original);
}

#[tokio::test]
async fn removing_a_cloud_type_the_mapper_does_not_have_keeps_its_schema() {
    let dir = config_dir_with_mapper(
        "tb",
        "cloud_type = \"c8y\"\n\n[smartrest]\ntemplates = [\"a\"]\n",
    );

    crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Remove("az".into()),
        false,
    )
    .await
    .unwrap();

    let file: toml::Table = read_mapper_file(&dir, "tb").parse().unwrap();
    assert_eq!(file["cloud_type"].as_str(), Some("c8y"));
    assert_eq!(file["smartrest"]["templates"][0].as_str(), Some("a"));
}

#[tokio::test]
async fn changing_the_cloud_type_of_a_profile_names_the_keys_under_the_profile() {
    let original = "[smartrest]\ntemplates = [\"a\"]\n";
    let dir = config_dir_with_mapper("c8y.prod", original);

    let err = crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.c8y.profiles.prod.cloud_type",
        Action::Set("az".into()),
        false,
    )
    .await
    .unwrap_err();

    assert!(
        err.to_string()
            .contains("mappers.c8y.profiles.prod.smartrest.templates"),
        "error should name the key under the profile: {err}"
    );
    assert_eq!(read_mapper_file(&dir, "c8y.prod"), original);
}

#[tokio::test]
async fn setting_the_cloud_type_a_mapper_already_has_is_an_ordinary_write() {
    let dir = config_dir_with_mapper("c8y", "[smartrest]\ntemplates = [\"a\"]\n");

    crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.c8y.cloud_type",
        Action::Set("c8y".into()),
        false,
    )
    .await
    .unwrap();

    let file: toml::Table = read_mapper_file(&dir, "c8y").parse().unwrap();
    assert_eq!(file["cloud_type"].as_str(), Some("c8y"));
    assert_eq!(file["smartrest"]["templates"][0].as_str(), Some("a"));
}

#[tokio::test]
async fn an_invalid_cloud_type_is_rejected_by_the_ordinary_write() {
    let dir = config_dir_with_mapper("tb", "");

    let err = crate::mutate_mapper_key(
        &config_root(&dir),
        "mappers.tb.cloud_type",
        Action::Set("notacloud".into()),
        true,
    )
    .await
    .unwrap_err();

    assert!(
        err.to_string().contains("expected one of: c8y, az, aws"),
        "error should list the cloud types: {err}"
    );
}

/// An az mapper file setting every key the az and aws schemas share
const AZ_MAPPER_FILE: &str = r#"url = "example.azure-devices.net"
root_cert_path = "/tmp/root.pem"
topics = ["te/+/+/+/+/m/+"]

[device]
id = "my-device"
cert_path = "/tmp/cert.pem"

[mapper]
timestamp = false
timestamp_format = "rfc-3339"

[mapper.mqtt]
max_payload_size = 1024

[bridge]
topic_prefix = "cloud"
keepalive_interval = "2m"
"#;

fn config_dir_with_mapper(name: &str, mapper_toml: &str) -> TempTedgeDir {
    let dir = TempTedgeDir::new();
    dir.file("tedge.toml");
    add_mapper(&dir, name, mapper_toml);
    dir
}

/// Loads the config ignoring the process environment, so exported `TEDGE_MAPPERS_*`
/// variables can't change the result
async fn load_without_env(dir: &TempTedgeDir) -> FederatedConfig {
    crate::schema::load_federated_config_with_env(&config_root(dir), &EnvOverrides::from_pairs([]))
        .await
        .unwrap()
}

fn topics(fed: &FederatedConfig, key: &str) -> std::collections::BTreeSet<String> {
    let shown = fed.read(key).unwrap().unwrap();
    let topics: crate::templates_set::TemplatesSet = shown.parse().unwrap();
    topics.0.into_iter().collect()
}

fn add_mapper(dir: &TempTedgeDir, name: &str, mapper_toml: &str) {
    dir.dir("mappers")
        .dir(name)
        .file("mapper.toml")
        .with_raw_content(mapper_toml);
}

fn read_mapper_file(dir: &TempTedgeDir, name: &str) -> String {
    std::fs::read_to_string(mapper_file(dir, name)).unwrap()
}

fn mapper_file(dir: &TempTedgeDir, name: &str) -> camino::Utf8PathBuf {
    dir.path().join("mappers").join(name).join("mapper.toml")
}

fn mapper_manager() -> ConfigManager {
    ConfigManager::from_schema::<MapperConfig>(Path::new("/etc/tedge"))
}

fn root_manager() -> ConfigManager {
    ConfigManager::from_schema::<RootConfig>(Path::new("/etc/tedge"))
}

async fn mapper_source(dir: &TempTedgeDir, name: &str) -> Box<dyn ConfigOps> {
    let file = managed_file(dir, &format!("mappers/{name}/mapper.toml"));
    Box::new(TypedConfigOps::<MapperConfigDto>::load(mapper_manager(), file).await)
}

async fn root_source(dir: &TempTedgeDir) -> Box<dyn ConfigOps> {
    let file = managed_file(dir, "tedge.toml");
    Box::new(TypedConfigOps::<RootConfigDto>::load(root_manager(), file).await)
}

fn config_root(dir: &TempTedgeDir) -> TedgePaths {
    TedgePaths::from_root_with_defaults(dir.path(), "", "")
}

fn managed_file(dir: &TempTedgeDir, path: &str) -> ManagedFile {
    config_root(dir).file(path).unwrap()
}
