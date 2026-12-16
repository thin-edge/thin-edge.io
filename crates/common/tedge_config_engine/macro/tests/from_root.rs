//! Exercises `from_root` through the `define_config!` macro, the public
//! interface of the config library. Covers reading a `from_root` key with and
//! without a root config, building typed readers, and the validation that
//! runs when config sources are attached to a `FederatedConfig`: valid
//! references resolve, a reference to a nonexistent root key is rejected when
//! the source is mounted, a `from_root` user cannot be mounted before the
//! root config, and the root config itself cannot use `from_root`. Also covers
//! `from_root_explicit`, which reads only a root value that is set

use std::path::Path;
use tedge_config_engine::federated::FederatedConfig;
use tedge_config_engine::ops::Action;
use tedge_config_engine::ops::ConfigOps;
use tedge_config_engine::ops::TypedConfigOps;
use tedge_config_engine::ConfigError;
use tedge_config_engine::EnvOverrides;
use tedge_config_engine::RootRead;
use tedge_config_engine::ValueOrigin;
use tedge_test_utils::fs::TempTedgeDir;
use tedge_utils::paths::TedgePaths;

mod root {
    use tedge_config_engine::*;

    tedge_config_engine_macro::define_config! {
        Root {
            device: {
                /// Path to the device certificate
                #[tedge_config(default(value = "/etc/tedge/cert.pem"))]
                cert_path: String,
            },
        }
    }

    pub fn manager() -> ConfigManager {
        ConfigManager::from_schema::<RootConfig>(std::path::Path::new("/nonexistent/tedge"))
    }

    pub fn source() -> Box<dyn ops::ConfigOps> {
        super::typed_source::<RootConfigDto>(manager())
    }
}

mod mapper {
    use tedge_config_engine::*;

    tedge_config_engine_macro::define_config! {
        Mapper {
            device: {
                /// Path to the device certificate for this mapper
                #[tedge_config(default(from_root = "device.cert_path"))]
                cert_path: String,
            },
        }
    }

    pub fn manager() -> ConfigManager {
        ConfigManager::from_schema::<MapperConfig>(std::path::Path::new("/nonexistent/tedge"))
    }

    pub fn source() -> Box<dyn ops::ConfigOps> {
        super::typed_source::<MapperConfigDto>(manager())
    }
}

mod misspelled_mapper {
    use tedge_config_engine::*;

    tedge_config_engine_macro::define_config! {
        MisspelledMapper {
            device: {
                /// Falls back to a key the root config does not define
                #[tedge_config(default(from_root = "device.certificate_path"))]
                cert_path: String,
            },
        }
    }

    pub fn source() -> Box<dyn ops::ConfigOps> {
        super::typed_source::<MisspelledMapperConfigDto>(manager())
    }

    fn manager() -> ConfigManager {
        ConfigManager::from_schema::<MisspelledMapperConfig>(std::path::Path::new(
            "/nonexistent/tedge",
        ))
    }
}

mod explicit_mapper {
    use tedge_config_engine::*;

    tedge_config_engine_macro::define_config! {
        ExplicitMapper {
            device: {
                /// Path to the device certificate, if the root config sets one
                #[tedge_config(default(from_root_explicit = "device.cert_path"))]
                cert_path: String,
            },
        }
    }

    pub fn source() -> Box<dyn ops::ConfigOps> {
        super::typed_source::<ExplicitMapperConfigDto>(ConfigManager::from_schema::<
            ExplicitMapperConfig,
        >(std::path::Path::new(
            "/nonexistent/tedge",
        )))
    }
}

mod misspelled_explicit_mapper {
    use tedge_config_engine::*;

    tedge_config_engine_macro::define_config! {
        MisspelledExplicitMapper {
            device: {
                /// Falls back to a key the root config does not define
                #[tedge_config(default(from_root_explicit = "device.certificate_path"))]
                cert_path: String,
            },
        }
    }

    pub fn source() -> Box<dyn ops::ConfigOps> {
        super::typed_source::<MisspelledExplicitMapperConfigDto>(ConfigManager::from_schema::<
            MisspelledExplicitMapperConfig,
        >(std::path::Path::new(
            "/nonexistent/tedge",
        )))
    }
}

mod reading_from_root_keys {
    use super::*;

    #[test]
    fn read_resolves_through_the_supplied_root_config() {
        let mgr = mapper::manager();
        let dto = mapper::MapperConfigDto::default();
        assert_eq!(
            mgr.read_with_root(&dto, "device.cert_path", Some(&root_with_cert))
                .unwrap(),
            Some("/root/cert.pem".into())
        );
    }

    #[test]
    fn read_without_a_root_config_is_an_error() {
        let mgr = mapper::manager();
        let dto = mapper::MapperConfigDto::default();
        let err = mgr.read(&dto, "device.cert_path").unwrap_err();
        assert_eq!(
            err.to_string(),
            "'device.cert_path' can fall back to the root config key 'device.cert_path', \
             but no root config was supplied"
        );
    }

    #[test]
    fn explicitly_set_value_needs_no_root_config() {
        let mgr = mapper::manager();
        let mut dto = mapper::MapperConfigDto::default();
        mgr.set(&mut dto, "device.cert_path", "/mapper/cert.pem")
            .unwrap();
        assert_eq!(
            mgr.read(&dto, "device.cert_path").unwrap(),
            Some("/mapper/cert.pem".into())
        );
    }

    #[test]
    fn errors_from_the_root_config_propagate() {
        let mgr = mapper::manager();
        let dto = mapper::MapperConfigDto::default();
        let failing_root =
            |key: &str, _| Err::<Option<String>, _>(ConfigError::UnknownKey(key.to_owned()));
        let err = mgr
            .read_with_root(&dto, "device.cert_path", Some(&failing_root))
            .unwrap_err();
        assert!(
            matches!(&err, ConfigError::UnknownKey(key) if key == "device.cert_path"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn reader_field_resolves_through_the_supplied_root_config() {
        let mgr = mapper::manager();
        let dto = mapper::MapperConfigDto::default();
        let config: mapper::MapperConfig = mgr
            .build_reader(&dto, Some(&root_with_cert), "", None)
            .unwrap();
        assert_eq!(
            config.device.cert_path.or_none(),
            Some(&"/root/cert.pem".to_string())
        );
    }

    #[test]
    fn from_root_defaults_require_a_root_config_to_build_the_reader() {
        let mgr = mapper::manager();
        let dto = mapper::MapperConfigDto::default();
        let err = mgr
            .build_reader::<_, mapper::MapperConfig>(&dto, None, "", None)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "'device.cert_path' can fall back to the root config key 'device.cert_path', \
             but no root config was supplied"
        );
    }

    fn root_with_cert(key: &str, _: RootRead) -> Result<Option<String>, ConfigError> {
        Ok(match key {
            "device.cert_path" => Some("/root/cert.pem".into()),
            _ => None,
        })
    }
}

mod mounting_into_a_federated_config {
    use super::*;

    #[test]
    fn valid_from_root_reference_resolves_through_the_root_config() {
        let mut fed = federated();
        fed.mount("", root::source()).unwrap();
        fed.mount("mappers.valid.", mapper::source()).unwrap();

        assert_eq!(
            fed.read("mappers.valid.device.cert_path").unwrap(),
            Some("/etc/tedge/cert.pem".into())
        );
    }

    #[test]
    fn from_root_reference_to_an_unknown_root_key_is_rejected_at_mount() {
        let mut fed = federated();
        fed.mount("", root::source()).unwrap();

        let err = fed
            .mount("mappers.bad.", misspelled_mapper::source())
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "'mappers.bad.device.cert_path' falls back to 'device.certificate_path', \
             which is not a key in the root config"
        );
    }

    #[test]
    fn from_root_user_cannot_be_mounted_before_the_root_config() {
        let mut fed = federated();

        let err = fed.mount("mappers.valid.", mapper::source()).unwrap_err();

        assert_eq!(
            err.to_string(),
            "'mappers.valid.device.cert_path' can fall back to the root config key \
             'device.cert_path', but no root config was supplied"
        );
    }

    #[test]
    fn root_config_cannot_use_from_root_defaults() {
        let mut fed = federated();

        let err = fed.mount("", mapper::source()).unwrap_err();

        assert_eq!(
            err.to_string(),
            "'device.cert_path' falls back to the root config key \
             'device.cert_path', which is not allowed in the root config itself"
        );
    }

    fn federated() -> FederatedConfig {
        FederatedConfig::new(Path::new("/nonexistent/tedge"))
    }
}

mod reading_only_root_values_that_are_set {
    use super::*;

    #[tokio::test]
    async fn from_root_explicit_reads_a_root_value_set_in_the_file() {
        let dir = TempTedgeDir::new();
        dir.file("tedge.toml")
            .with_raw_content("[device]\ncert_path = \"/file/cert.pem\"\n");
        let fed = federated_with_root(&dir, &EnvOverrides::from_pairs([])).await;

        assert_eq!(
            fed.read("mappers.test.device.cert_path").unwrap(),
            Some("/file/cert.pem".into())
        );
    }

    #[tokio::test]
    async fn from_root_explicit_reads_a_root_value_set_in_the_environment() {
        let dir = TempTedgeDir::new();
        let env =
            EnvOverrides::from_pairs([("TEDGE_DEVICE_CERT_PATH".into(), "/env/cert.pem".into())]);
        let fed = federated_with_root(&dir, &env).await;

        assert_eq!(
            fed.read("mappers.test.device.cert_path").unwrap(),
            Some("/env/cert.pem".into())
        );
    }

    #[tokio::test]
    async fn from_root_explicit_ignores_the_root_default() {
        let dir = TempTedgeDir::new();
        let fed = federated_with_root(&dir, &EnvOverrides::from_pairs([])).await;

        assert_eq!(
            fed.read("device.cert_path").unwrap(),
            Some("/etc/tedge/cert.pem".into())
        );
        assert_eq!(fed.read("mappers.test.device.cert_path").unwrap(), None);
    }

    #[test]
    fn from_root_explicit_with_an_unknown_root_key_fails_to_mount() {
        let mut fed = FederatedConfig::new(Path::new("/nonexistent/tedge"));
        fed.mount("", root::source()).unwrap();

        let err = fed
            .mount("mappers.bad.", misspelled_explicit_mapper::source())
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "'mappers.bad.device.cert_path' falls back to 'device.certificate_path', \
             which is not a key in the root config"
        );
    }

    async fn federated_with_root(dir: &TempTedgeDir, env: &EnvOverrides) -> FederatedConfig {
        let file = TedgePaths::from_root_with_defaults(dir.path(), "", "")
            .file("tedge.toml")
            .unwrap();
        let mut root = TypedConfigOps::<root::RootConfigDto>::load(root::manager(), file).await;
        root.apply_env_with_prefix("TEDGE_", env);
        let mut fed = FederatedConfig::new(dir.std_path());
        fed.mount("", Box::new(root)).unwrap();
        fed.mount("mappers.test.", explicit_mapper::source())
            .unwrap();
        fed
    }
}

mod environment_overrides {
    use super::*;

    #[tokio::test]
    async fn the_last_variable_applied_to_a_key_is_its_source() {
        let dir = TempTedgeDir::new();
        let env = EnvOverrides::from_pairs([
            ("TEDGE_B_DEVICE_CERT_PATH".into(), "/b.pem".into()),
            ("TEDGE_A_DEVICE_CERT_PATH".into(), "/a.pem".into()),
        ]);
        let mut root = root_in(&dir).await;
        root.apply_env_with_prefix("TEDGE_A_", &env);
        root.apply_env_with_prefix("TEDGE_B_", &env);

        assert_eq!(
            cert_path_source(&root),
            ("/b.pem".into(), environment("TEDGE_B_DEVICE_CERT_PATH"))
        );
    }

    #[tokio::test]
    async fn a_variable_with_an_invalid_key_or_empty_value_is_not_a_source() {
        let dir = TempTedgeDir::new();
        let env = EnvOverrides::from_pairs([
            ("TEDGE_DEVICE_CERT_PATH".into(), "".into()),
            ("TEDGE_DEVICE_UNKNOWN".into(), "x".into()),
        ]);
        let mut root = root_in(&dir).await;

        let warnings = root.apply_env_with_prefix("TEDGE_", &env);

        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(
            cert_path_source(&root),
            ("/etc/tedge/cert.pem".into(), ValueOrigin::SchemaDefault)
        );
    }

    #[tokio::test]
    async fn a_value_written_over_an_environment_override_comes_from_the_file() {
        let dir = TempTedgeDir::new();
        let env = EnvOverrides::from_pairs([("TEDGE_DEVICE_CERT_PATH".into(), "/env.pem".into())]);
        let mut root = root_in(&dir).await;
        root.apply_env_with_prefix("TEDGE_", &env);

        root.mutate("device.cert_path", Action::Set("/file.pem".into()))
            .await
            .unwrap();

        assert_eq!(
            cert_path_source(&root),
            (
                "/file.pem".into(),
                ValueOrigin::File {
                    path: dir.path().join("tedge.toml")
                }
            )
        );
    }

    fn environment(variable: &str) -> ValueOrigin {
        ValueOrigin::Environment {
            variable: variable.into(),
        }
    }

    fn cert_path_source(root: &TypedConfigOps<root::RootConfigDto>) -> (String, ValueOrigin) {
        let resolved = root.resolve("device.cert_path", None).unwrap().unwrap();
        (resolved.value, resolved.origin)
    }

    async fn root_in(dir: &TempTedgeDir) -> TypedConfigOps<root::RootConfigDto> {
        let file = TedgePaths::from_root_with_defaults(dir.path(), "", "")
            .file("tedge.toml")
            .unwrap();
        TypedConfigOps::load(root::manager(), file).await
    }
}

fn typed_source<T>(manager: tedge_config_engine::ConfigManager) -> Box<dyn ConfigOps>
where
    T: for<'a> facet::Facet<'a> + Default + Send + Sync + 'static,
{
    let file = TedgePaths::from_root_with_defaults("/nonexistent/tedge", "", "")
        .file("config.toml")
        .unwrap();
    Box::new(TypedConfigOps::<T>::empty(manager, file))
}
