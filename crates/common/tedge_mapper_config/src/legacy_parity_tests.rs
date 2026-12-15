//! Differential tests pinning the facet schemas to the `tedge_config` tables
//! they transliterate, until `tedge_config` is deleted

use camino::Utf8Path;
use rstest::rstest;
use std::collections::BTreeMap;
use std::str::FromStr;
use tedge_config::tedge_toml::ReadableKey;
use tedge_config::tedge_toml::READABLE_KEYS;
use tedge_config::TEdgeConfig;
use tedge_config_engine::federated::FederatedConfig;
use tedge_config_engine::ConfigManager;
use tedge_config_engine::ConfigSchema;
use tedge_config_engine::EnvOverrides;
use tedge_config_engine::KeyEntry;
use tedge_test_utils::fs::TempTedgeDir;
use tedge_utils::paths::TedgePaths;

use crate::cloud_schema::CloudSchema;
use crate::root::RootConfig;

#[test]
fn root_device_table_has_the_same_keys_as_tedge_config() {
    let legacy: Vec<_> = legacy_docs("device.").into_keys().collect();
    let ours: Vec<_> = root_docs("device.").into_keys().collect();

    assert_eq!(ours, legacy);
}

#[test]
fn root_device_table_has_the_same_docs_and_examples_as_tedge_config() {
    assert_eq!(root_docs("device."), legacy_docs("device."));
}

#[rstest]
#[case::with_certificate(true)]
#[case::without_certificate(false)]
#[tokio::test]
async fn root_device_table_has_the_same_defaults_as_tedge_config(#[case] with_cert: bool) {
    let dir = TempTedgeDir::new();
    dir.file("tedge.toml");
    if with_cert {
        write_certificate(&dir, "device-certs/tedge-certificate.pem", "test-device");
    }

    let keys: Vec<_> = root_docs("device.").into_keys().collect();
    assert_eq!(read_ours(&dir, &keys).await, read_legacy(&dir, &keys).await);
}

#[rstest]
#[case::device_id("device.id", "\"my-device\"")]
#[case::device_type("device.type", "\"my-type\"")]
#[case::key_path("device.key_path", "\"/tmp/key.pem\"")]
#[case::cryptoki_mode("device.cryptoki.mode", "\"socket\"")]
#[case::batch_size("device.cryptoki.find_objects_batch_size", "10")]
#[tokio::test]
async fn root_device_values_set_in_tedge_toml_read_the_same_as_tedge_config(
    #[case] key: &str,
    #[case] toml_value: &str,
) {
    let dir = TempTedgeDir::new();
    let (group, name) = key.rsplit_once('.').unwrap();
    dir.file("tedge.toml")
        .with_raw_content(&format!("[{group}]\n{name} = {toml_value}\n"));

    let keys = [key.to_owned()];
    assert_eq!(read_ours(&dir, &keys).await, read_legacy(&dir, &keys).await);
}

#[tokio::test]
async fn explicit_device_id_beats_the_certificate_common_name_unlike_tedge_config() {
    let dir = TempTedgeDir::new();
    dir.file("tedge.toml")
        .with_raw_content("[device]\nid = \"explicit\"\n");
    write_certificate(&dir, "device-certs/tedge-certificate.pem", "from-cert");

    let keys = ["device.id".to_owned()];
    assert_eq!(
        read_ours(&dir, &keys).await["device.id"].as_deref(),
        Some("explicit")
    );
    assert_eq!(
        read_legacy(&dir, &keys).await["device.id"].as_deref(),
        Some("from-cert")
    );
}

#[rstest]
fn cloud_schema_has_the_same_keys_as_tedge_config_plus_cloud_type(
    #[values("c8y", "az", "aws")] cloud: &str,
) {
    let mut legacy: Vec<_> = legacy_docs(&format!("{cloud}.")).into_keys().collect();
    legacy.push(format!("{cloud}.cloud_type"));
    legacy.sort();
    let ours: Vec<_> = cloud_docs(cloud).into_keys().collect();

    assert_eq!(ours, legacy);
}

#[rstest]
fn cloud_keys_have_the_same_docs_and_examples_as_tedge_config(
    #[values("c8y", "az", "aws")] cloud: &str,
) {
    let legacy = legacy_docs(&format!("{cloud}."));
    for (key, docs) in cloud_docs(cloud) {
        if key == format!("{cloud}.cloud_type") {
            continue;
        }
        let (doc, examples) = docs;
        let (legacy_doc, legacy_examples) = &legacy[&key];
        // device.id goes on to say where its default comes from
        if key == format!("{cloud}.device.id") {
            assert!(doc.starts_with(legacy_doc), "docs of {key}: {doc}");
        } else {
            assert_eq!(&doc, legacy_doc, "docs of {key}");
        }
        // The clouds share one device table, which has c8y's example
        if key != "aws.device.key_uri" {
            assert_eq!(&examples, legacy_examples, "examples of {key}");
        }
    }
}

#[rstest]
#[tokio::test]
async fn cloud_keys_have_the_same_defaults_as_tedge_config(
    #[values("c8y", "az", "aws")] cloud: &str,
    #[values(true, false)] with_root_cert: bool,
) {
    let dir = config_dir_with_mapper(cloud, "");
    if with_root_cert {
        write_certificate(&dir, "device-certs/tedge-certificate.pem", "root-cn");
    }

    assert_eq!(
        read_cloud(&dir, cloud).await,
        read_legacy(&dir, &cloud_keys(cloud)).await
    );
}

#[rstest]
#[case::url("url = \"example.cumulocity.com\"")]
#[case::basic_auth("auth_method = \"basic\"")]
#[case::auto_auth("auth_method = \"auto\"")]
#[case::root_cert_path("root_cert_path = \"/etc/tedge/c8y-root.pem\"")]
#[case::topics_as_array("topics = [\"te/+/+/+/+/m/+\", \"te/+/+/+/+/e/+\"]")]
#[case::topics_with_empty_items("topics = \"te/+/+/+/+/m/+,, te/+/+/+/+/e/+,\"")]
#[case::topics_as_comma_separated_string("topics = \"te/+/+/+/+/m/+, te/+/+/+/+/e/+\"")]
#[case::smartrest_templates("[smartrest]\ntemplates = [\"a\", \"b\"]")]
#[case::smartrest_flags(
    "[smartrest]\nuse_operation_id = false\nchild_device.create_with_device_marker = true"
)]
#[case::smartrest1_templates("[smartrest1]\ntemplates = \"a,b\"")]
#[case::enable_flags("[enable]\nlog_upload = false\nshell_execute = false")]
#[case::enable_log_management("[enable]\nlog_management = false")]
#[case::max_payload_size("[mapper.mqtt]\nmax_payload_size = 1024")]
#[case::proxy_bind("[proxy.bind]\naddress = \"0.0.0.0\"\nport = 9000")]
#[case::proxy_client_port_follows_bind_port("[proxy.bind]\nport = 9000")]
#[case::proxy_client("[proxy.client]\nhost = \"tedge\"\nport = 9001")]
#[case::proxy_paths(
    "[proxy]\ncert_path = \"/tmp/cert.pem\"\nkey_path = \"/tmp/key.pem\"\nca_path = \"/tmp/ca\""
)]
#[case::bridge_values("[bridge]\ntopic_prefix = \"c8y-other\"\nkeepalive_interval = \"2m\"\ninclude.local_cleansession = \"True\"")]
#[case::keepalive_in_seconds("[bridge]\nkeepalive_interval = 90")]
#[case::software_management("[software_management]\napi = \"advanced\"\nwith_types = true")]
#[case::software_management_capitalised("[software_management]\napi = \"Advanced\"")]
#[case::auto_log_upload("[operations]\nauto_log_upload = \"always\"")]
#[case::availability("[availability]\nenable = false\ninterval = \"5m\"")]
#[case::mqtt_service("[mqtt_service]\nenabled = true\ntopics = [\"incoming/topic\"]")]
#[case::device_paths("[device]\nkey_path = \"/tmp/key.pem\"\ncert_path = \"/tmp/cert.pem\"\ncsr_path = \"/tmp/x.csr\"")]
#[case::device_pkcs11("[device]\nkey_uri = \"pkcs11:token=t\"\nkey_pin = \"1234\"")]
#[case::http_and_mqtt("http = \"http.example.com:1234\"\nmqtt = \"mqtt.example.com\"")]
#[tokio::test]
async fn c8y_values_in_the_mapper_file_read_the_same_as_tedge_config(#[case] mapper_toml: &str) {
    let dir = config_dir_with_mapper("c8y", &format!("{mapper_toml}\n"));

    assert_eq!(
        read_cloud(&dir, "c8y").await,
        read_legacy(&dir, &cloud_keys("c8y")).await
    );
}

#[rstest]
#[case::url("url = \"example.azure-devices.net\"")]
#[case::root_cert_path("root_cert_path = \"/etc/tedge/cloud-root.pem\"")]
#[case::device_paths("[device]\nkey_path = \"/tmp/key.pem\"\ncert_path = \"/tmp/cert.pem\"\ncsr_path = \"/tmp/x.csr\"")]
#[case::device_pkcs11("[device]\nkey_uri = \"pkcs11:token=t\"\nkey_pin = \"1234\"")]
#[case::timestamp("[mapper]\ntimestamp = false\ntimestamp_format = \"rfc-3339\"")]
#[case::timestamp_format_without_a_dash("[mapper]\ntimestamp_format = \"rfc3339\"")]
#[case::timestamp_format_unix("[mapper]\ntimestamp_format = \"unix\"")]
#[case::max_payload_size("[mapper.mqtt]\nmax_payload_size = 1024")]
#[case::bridge_values("[bridge]\ntopic_prefix = \"other\"\nkeepalive_interval = \"2m\"")]
#[case::keepalive_in_seconds("[bridge]\nkeepalive_interval = 90")]
#[case::topics_as_array("topics = [\"te/+/+/+/+/m/+\", \"te/+/+/+/+/e/+\"]")]
#[case::topics_as_comma_separated_string("topics = \"te/+/+/+/+/m/+, te/+/+/+/+/e/+\"")]
#[tokio::test]
async fn az_and_aws_values_in_the_mapper_file_read_the_same_as_tedge_config(
    #[values("az", "aws")] cloud: &str,
    #[case] mapper_toml: &str,
) {
    let dir = config_dir_with_mapper(cloud, &format!("{mapper_toml}\n"));

    assert_eq!(
        read_cloud(&dir, cloud).await,
        read_legacy(&dir, &cloud_keys(cloud)).await
    );
}

#[tokio::test]
async fn az_profile_keys_read_their_own_mapper_file() {
    let dir = config_dir_with_mapper("az", "url = \"base.azure-devices.net\"\n");
    dir.dir("mappers")
        .dir("az.eu")
        .file("mapper.toml")
        .with_raw_content(
            "url = \"eu.azure-devices.net\"\n\n[mapper]\ntimestamp_format = \"rfc-3339\"\n",
        );

    let fed = federated_config(&dir).await;
    let ours: BTreeMap<_, _> = cloud_keys("az")
        .into_iter()
        .map(|key| {
            let key = key.replacen("az.", "az.profiles.eu.", 1);
            let value = fed.read(&format!("mappers.{key}")).ok().flatten();
            (key, value)
        })
        .collect();
    let legacy_keys: Vec<_> = ours.keys().cloned().collect();

    assert_eq!(
        ours["az.profiles.eu.url"].as_deref(),
        Some("eu.azure-devices.net")
    );
    assert_eq!(ours, read_legacy(&dir, &legacy_keys).await);
}

#[rstest]
#[case::defaults("", true, true)]
#[case::set_in_the_file(
    "[entity_store]\nauto_register = false\nclean_start = false",
    false,
    false
)]
#[tokio::test]
async fn c8y_entity_store_keys_read_the_mapper_file(
    #[case] mapper_toml: &str,
    #[case] auto_register: bool,
    #[case] clean_start: bool,
) {
    use tedge_config::tedge_toml::tedge_config::mapper_config::C8yMapperSpecificConfig;

    let dir = config_dir_with_mapper("c8y", &format!("{mapper_toml}\n"));
    let fed = federated_config(&dir).await;
    let legacy = TEdgeConfig::load(dir.path())
        .await
        .unwrap()
        .mapper_config::<C8yMapperSpecificConfig>(&None::<tedge_config::tedge_toml::ProfileName>)
        .unwrap()
        .cloud_specific
        .entity_store;

    let read = |key: &str| {
        fed.read(&format!("mappers.c8y.entity_store.{key}"))
            .unwrap()
    };
    assert_eq!(
        (read("auto_register"), read("clean_start")),
        (
            Some(legacy.auto_register.to_string()),
            Some(legacy.clean_start.to_string())
        )
    );
    assert_eq!(
        (legacy.auto_register, legacy.clean_start),
        (auto_register, clean_start)
    );
}

#[rstest]
#[case::from_the_root_certificate(RootCert::Valid, "", NO_ROOT_ID, Read::Value("root-cn".into()))]
#[case::root_certificate_beats_the_root_id(
    RootCert::Valid,
    "",
    ROOT_ID,
    Read::Value("root-cn".into())
)]
#[case::from_its_own_certificate(RootCert::Valid, OWN_CERT, NO_ROOT_ID, Read::Value("own-cn".into()))]
#[case::own_certificate_beats_the_root_id(
    RootCert::Valid,
    OWN_CERT,
    ROOT_ID,
    Read::Value("own-cn".into())
)]
#[case::fails_when_its_own_certificate_is_missing(
    RootCert::Valid,
    MISSING_CERT,
    NO_ROOT_ID,
    Read::Failed
)]
#[case::from_the_root_id_when_its_own_certificate_is_missing(
    RootCert::Valid,
    MISSING_CERT,
    ROOT_ID,
    Read::Value("manual".into())
)]
#[case::fails_when_its_own_certificate_is_corrupt(
    RootCert::Valid,
    CORRUPT_CERT,
    NO_ROOT_ID,
    Read::Failed
)]
#[case::from_the_root_id_when_its_own_certificate_is_corrupt(
    RootCert::Valid,
    CORRUPT_CERT,
    ROOT_ID,
    Read::Value("manual".into())
)]
#[case::fails_when_the_root_certificate_is_corrupt(RootCert::Corrupt, "", NO_ROOT_ID, Read::Failed)]
#[case::from_the_root_id_when_the_root_certificate_is_corrupt(
    RootCert::Corrupt,
    "",
    ROOT_ID,
    Read::Value("manual".into())
)]
#[case::fails_without_a_certificate(RootCert::Missing, "", NO_ROOT_ID, Read::Failed)]
#[case::from_the_root_id_without_a_certificate(
    RootCert::Missing,
    "",
    ROOT_ID,
    Read::Value("manual".into())
)]
#[tokio::test]
async fn cloud_device_id_falls_back_like_tedge_config(
    #[values("c8y", "az", "aws")] cloud: &str,
    #[case] root_cert: RootCert,
    #[case] mapper_toml: &str,
    #[case] tedge_toml: &str,
    #[case] expected: Read,
) {
    let dir = TempTedgeDir::new();
    dir.file("tedge.toml").with_raw_content(tedge_toml);
    dir.dir("mappers")
        .dir(cloud)
        .file("mapper.toml")
        .with_raw_content(&mapper_toml.replace("CONFIG_DIR", dir.path().as_str()));
    let root_cert_path = "device-certs/tedge-certificate.pem";
    match root_cert {
        RootCert::Valid => write_certificate(&dir, root_cert_path, "root-cn"),
        RootCert::Corrupt => write_corrupt_certificate(&dir, root_cert_path),
        RootCert::Missing => {}
    }
    write_certificate(&dir, "own-cert.pem", "own-cn");
    write_corrupt_certificate(&dir, "corrupt.pem");

    let key = format!("{cloud}.device.id");
    let (ours, legacy) = read_both(&dir, &format!("mappers.{key}"), &key).await;
    assert_eq!(ours, expected);
    assert_eq!(ours, legacy);
}

#[rstest]
#[tokio::test]
async fn explicit_cloud_device_id_beats_the_certificate_common_name_unlike_tedge_config(
    #[values("c8y", "az", "aws")] cloud: &str,
) {
    let dir = config_dir_with_mapper(cloud, "[device]\nid = \"explicit\"\n");
    write_certificate(&dir, "device-certs/tedge-certificate.pem", "from-cert");

    let key = format!("{cloud}.device.id");
    let (ours, legacy) = read_both(&dir, &format!("mappers.{key}"), &key).await;
    assert_eq!(ours, Read::Value("explicit".into()));
    assert_eq!(legacy, Read::Value("from-cert".into()));
}

#[rstest]
#[case::http("http", "example.cumulocity.com:443")]
#[case::mqtt("mqtt", "example.cumulocity.com:8883")]
#[tokio::test]
async fn c8y_endpoints_default_to_the_url_with_their_own_port(
    #[case] key: &str,
    #[case] expected: &str,
) {
    let dir = config_dir_with_mapper("c8y", "url = \"example.cumulocity.com\"\n");

    let fed = federated_config(&dir).await;

    assert_eq!(
        fed.read(&format!("mappers.c8y.{key}")).unwrap().as_deref(),
        Some(expected)
    );
}

#[rstest]
fn host_port_accepts_same_values_as_tedge_config_host_port(
    #[values(
        "example.com",
        "example.com:1234",
        "127.0.0.1",
        "[::1]:8080",
        "example.com:8080:443",
        ":8080",
        "example.com:port",
        ""
    )]
    value: &str,
) {
    use tedge_config::models::HostPort as Theirs;

    let ours = crate::HostPort::<443>::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = Theirs::<443>::from_str(value).ok().map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn absolute_path_accepts_same_values_as_tedge_config_absolute_path(
    #[values("/etc/tedge", "/etc/../tmp/./x", "relative/path", "", "/")] value: &str,
) {
    let ours = crate::AbsolutePath::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::AbsolutePath::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn cryptoki_accepts_same_values_as_tedge_config_cryptoki(
    #[values("off", "socket", "module", "", "OFF", "on")] value: &str,
) {
    let ours = crate::Cryptoki::from_str(value).ok().map(|v| v.to_string());
    let theirs = tedge_config::models::Cryptoki::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn connect_url_accepts_same_values_as_tedge_config_connect_url(
    #[values(
        "example.cumulocity.com",
        "example.cumulocity.com:8443",
        "https://example.cumulocity.com",
        "127.0.0.1",
        "",
        "has space"
    )]
    value: &str,
) {
    let ours = crate::ConnectUrl::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::ConnectUrl::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn templates_set_accepts_same_values_as_tedge_config_templates_set(
    #[values("a", "a,b", "a, b", "", ",", "a,,b")] value: &str,
) {
    let ours = crate::TemplatesSet::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::TemplatesSet::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn templates_set_reads_back_the_list_it_shows(
    #[values(vec![], vec!["a"], vec!["a", "b"], vec!["te/+/+/+/+/m/+", "with \"quote\""])]
    items: Vec<&str>,
) {
    let set = crate::TemplatesSet(items.iter().map(|s| s.to_string()).collect());

    assert_eq!(crate::TemplatesSet::from_str(&set.to_string()), Ok(set));
}

#[rstest]
fn c8y_auth_method_accepts_same_values_as_tedge_config_auth_method(
    #[values("certificate", "basic", "password", "auto", "", "Basic", "token")] value: &str,
) {
    let ours = crate::C8yAuthMethod::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::auth_method::AuthMethod::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn mqtt_payload_limit_accepts_same_values_as_tedge_config_mqtt_payload_limit(
    #[values("1", "16184", "268435455", "268435456", "0", "-1", "", "1k")] value: &str,
) {
    let ours = crate::MqttPayloadLimit::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::MqttPayloadLimit::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn auto_flag_accepts_same_values_as_tedge_config_auto_flag(
    #[values("true", "false", "auto", "True", "Auto", "", "on")] value: &str,
) {
    let ours = crate::AutoFlag::from_str(value).ok().map(|v| v.to_string());
    let theirs = tedge_config::models::AutoFlag::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn topic_prefix_accepts_same_values_as_tedge_config_topic_prefix(
    #[values("c8y", "c8y/sub", "", "c8y/#", "c8y/+", "c8y-internal")] value: &str,
) {
    let ours = crate::TopicPrefix::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::TopicPrefix::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn seconds_or_human_time_accepts_same_values_as_tedge_config_seconds_or_human_time(
    #[values("60", "60s", "2m", "1h 30m", "", "soon")] value: &str,
) {
    let ours = crate::SecondsOrHumanTime::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::SecondsOrHumanTime::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn software_management_api_flag_accepts_same_values_as_tedge_config_flag(
    #[values("legacy", "advanced", "Legacy", "Advanced", "", "auto")] value: &str,
) {
    use tedge_config::models::c8y_software_management::SoftwareManagementApiFlag as Theirs;

    let ours = crate::SoftwareManagementApiFlag::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = Theirs::from_str(value).ok().map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn auto_log_upload_accepts_same_values_as_tedge_config_auto_log_upload(
    #[values("never", "always", "on-failure", "on_failure", "", "Always")] value: &str,
) {
    let ours = crate::AutoLogUpload::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_config::models::AutoLogUpload::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
fn time_format_accepts_same_values_as_tedge_utils_time_format(
    #[values("rfc-3339", "rfc3339", "unix", "RFC-3339", "")] value: &str,
) {
    let ours = crate::TimeFormat::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = tedge_utils::timestamp::TimeFormat::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

#[rstest]
#[case::rfc3339(
    crate::TimeFormat::Rfc3339,
    tedge_utils::timestamp::TimeFormat::Rfc3339
)]
#[case::unix(crate::TimeFormat::Unix, tedge_utils::timestamp::TimeFormat::Unix)]
fn time_format_is_written_to_the_file_as_tedge_config_writes_it(
    #[case] ours: crate::TimeFormat,
    #[case] theirs: tedge_utils::timestamp::TimeFormat,
) {
    assert_eq!(
        toml::Value::String(String::from(&ours)),
        toml::Value::try_from(theirs).unwrap()
    );
}

#[rstest]
fn ip_address_accepts_same_values_as_tedge_config_ip_addr(
    #[values("127.0.0.1", "0.0.0.0", "::1", "fe80::1", "", "localhost", "1.2.3")] value: &str,
) {
    let ours = crate::IpAddress::from_str(value)
        .ok()
        .map(|v| v.to_string());
    let theirs = std::net::IpAddr::from_str(value)
        .ok()
        .map(|v| v.to_string());
    assert_eq!(ours, theirs);
}

/// Docs and examples of every `tedge_config` key under `prefix`, with the
/// whitespace of the doc comment normalised
fn legacy_docs(prefix: &str) -> BTreeMap<String, (String, Vec<String>)> {
    READABLE_KEYS
        .iter()
        .filter(|(key, _)| key.starts_with(prefix))
        .map(|(key, ty)| {
            let mut doc = ty.comment.map(normalise).unwrap_or_default();
            if let Some(note) = ty.metas.get("note") {
                doc = format!("{doc} {}", normalise(note));
            }
            let examples = match ty.example {
                Some(doku::Example::Simple(v) | doku::Example::Literal(v)) => vec![v.to_owned()],
                Some(doku::Example::Compound(vs)) => vs.iter().map(|v| v.to_string()).collect(),
                None => Vec::new(),
            };
            (key.to_string(), (doc, examples))
        })
        .collect()
}

fn root_docs(prefix: &str) -> BTreeMap<String, (String, Vec<String>)> {
    schema_docs::<RootConfig>("")
        .into_iter()
        .filter(|(key, _)| key.starts_with(prefix))
        .collect()
}

/// Docs and examples of every key of `cloud`'s schema, named as tedge_config
/// names it
fn cloud_docs(cloud: &str) -> BTreeMap<String, (String, Vec<String>)> {
    let entries = CloudSchema::from_name(cloud).entries(Utf8Path::new("/etc/tedge"));
    entry_docs(entries, &format!("{cloud}."))
}

fn schema_docs<S: ConfigSchema>(key_prefix: &str) -> BTreeMap<String, (String, Vec<String>)> {
    let entries =
        ConfigManager::from_schema::<S>(std::path::Path::new("/etc/tedge")).key_entries::<S::Dto>();
    entry_docs(entries, key_prefix)
}

fn entry_docs(entries: Vec<KeyEntry>, key_prefix: &str) -> BTreeMap<String, (String, Vec<String>)> {
    entries
        .into_iter()
        .map(|e| {
            let examples = e.examples.iter().map(|v| v.to_string()).collect();
            (
                format!("{key_prefix}{}", e.key),
                (normalise(&e.doc.join("\n")), examples),
            )
        })
        .collect()
}

fn normalise(doc: &str) -> String {
    doc.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn read_ours(dir: &TempTedgeDir, keys: &[String]) -> BTreeMap<String, Option<String>> {
    let fed = federated_config(dir).await;
    keys.iter()
        .map(|key| (key.clone(), fed.read(key).ok().flatten()))
        .collect()
}

async fn read_legacy(dir: &TempTedgeDir, keys: &[String]) -> BTreeMap<String, Option<String>> {
    let config = TEdgeConfig::load(dir.path()).await.unwrap();
    keys.iter()
        .map(|key| {
            let readable = ReadableKey::from_str(key).unwrap();
            (key.clone(), config.read_string(&readable).ok())
        })
        .collect()
}

async fn federated_config(dir: &TempTedgeDir) -> FederatedConfig {
    let root = TedgePaths::from_root_with_defaults(dir.path(), "", "");
    crate::schema::load_federated_config_with_env(&root, &EnvOverrides::from_pairs([]))
        .await
        .unwrap()
}

/// How reading a key turned out, keeping a failure apart from an unset key so
/// one can't pass for the other
#[derive(Debug, PartialEq, Eq)]
enum Read {
    Value(String),
    Unset,
    Failed,
}

/// Reads `ours` through the facet engine and `legacy` through tedge_config
async fn read_both(dir: &TempTedgeDir, ours: &str, legacy: &str) -> (Read, Read) {
    use tedge_config::tedge_toml::ReadError;

    let ours = match federated_config(dir).await.read(ours) {
        Ok(Some(value)) => Read::Value(value),
        Ok(None) => Read::Unset,
        Err(_) => Read::Failed,
    };
    let config = TEdgeConfig::load(dir.path()).await.unwrap();
    let legacy = match config.read_string(&ReadableKey::from_str(legacy).unwrap()) {
        Ok(value) => Read::Value(value),
        Err(ReadError::ConfigNotSet(_)) => Read::Unset,
        Err(_) => Read::Failed,
    };
    (ours, legacy)
}

enum RootCert {
    Valid,
    Corrupt,
    Missing,
}

const ROOT_ID: &str = "[device]\nid = \"manual\"";
const NO_ROOT_ID: &str = "";
const OWN_CERT: &str = "[device]\ncert_path = \"CONFIG_DIR/own-cert.pem\"";
const MISSING_CERT: &str = "[device]\ncert_path = \"CONFIG_DIR/missing.pem\"";
const CORRUPT_CERT: &str = "[device]\ncert_path = \"CONFIG_DIR/corrupt.pem\"";

fn write_corrupt_certificate(dir: &TempTedgeDir, path: &str) {
    let path = dir.path().join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "not a certificate").unwrap();
}

fn write_certificate(dir: &TempTedgeDir, path: &str, common_name: &str) {
    use certificate::CsrTemplate;
    use certificate::KeyCertPair;
    use certificate::KeyKind;

    let cert = KeyCertPair::new_selfsigned_certificate(
        &CsrTemplate::default(),
        common_name,
        &KeyKind::New,
    )
    .unwrap();
    let path = dir.path().join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, cert.certificate_pem_string().unwrap()).unwrap();
}

/// The keys of `cloud` whose tedge_config key string reads the mapper file
///
/// tedge_config's `c8y.entity_store.*` key strings are deprecated names of
/// `agent.entity_store.*`, so they never read the `entity_store` table of the
/// mapper file; [c8y_entity_store_keys_read_the_mapper_file] covers them
fn cloud_keys(cloud: &str) -> Vec<String> {
    cloud_docs(cloud)
        .into_keys()
        .filter(|key| {
            *key != format!("{cloud}.cloud_type") && !key.starts_with("c8y.entity_store.")
        })
        .collect()
}

/// Reads every key of `cloud` through `mappers.<cloud>.`, named as
/// tedge_config names it
async fn read_cloud(dir: &TempTedgeDir, cloud: &str) -> BTreeMap<String, Option<String>> {
    let fed = federated_config(dir).await;
    cloud_keys(cloud)
        .into_iter()
        .map(|key| {
            let value = fed.read(&format!("mappers.{key}")).ok().flatten();
            (key, value)
        })
        .collect()
}

fn config_dir_with_mapper(name: &str, mapper_toml: &str) -> TempTedgeDir {
    let dir = TempTedgeDir::new();
    dir.file("tedge.toml");
    dir.dir("mappers")
        .dir(name)
        .file("mapper.toml")
        .with_raw_content(mapper_toml);
    dir
}
