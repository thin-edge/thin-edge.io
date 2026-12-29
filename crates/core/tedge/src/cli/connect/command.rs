#[cfg(feature = "aws")]
use crate::bridge::aws::BridgeConfigAwsParams;
#[cfg(feature = "azure")]
use crate::bridge::azure::BridgeConfigAzureParams;
#[cfg(feature = "c8y")]
use crate::bridge::c8y::BridgeConfigC8yParams;
use crate::bridge::BridgeConfig;
use crate::bridge::BridgeLocation;
use crate::bridge::CommonMosquittoConfig;
use crate::bridge::TEDGE_BRIDGE_CONF_DIR_PATH;
use crate::cli::common::custom_mapper_service_name;
use crate::cli::common::is_run_all_active;
use crate::cli::common::Cloud;
use crate::cli::common::MaybeBorrowedCloud;
use crate::cli::common::RUN_ALL_SERVICE;
#[cfg(feature = "c8y")]
use crate::cli::connect::c8y::*;
use crate::cli::connect::*;
use crate::cli::log::ConfigLogger;
use crate::cli::log::Fancy;
use crate::cli::log::Spinner;
use crate::cli::CertificateShift;
use crate::command::Command;
use crate::log::MaybeFancy;
use crate::warning;
use crate::ConfigError;
use anyhow::anyhow;
use anyhow::bail;
#[cfg(feature = "c8y")]
use c8y_api::domain_names::DomainNames;
#[cfg(feature = "c8y")]
use c8y_api::http_proxy::read_c8y_credentials;
use camino::Utf8PathBuf;
use certificate::parse_root_certificate::CryptokiConfig;
use certificate::PemCertificate;
use mqtt_channel::Topic;
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::Hash;
use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::Duration;
use tedge_api::mqtt_topics::MqttSchema;
use tedge_api::service_health_topic;
use tedge_config;
use tedge_config::all_or_nothing;
use tedge_config::models::auth_method::AuthType;
use tedge_config::models::proxy_scheme::ProxyScheme;
use tedge_config::models::AbsolutePath;
#[cfg(any(feature = "aws", feature = "azure"))]
use tedge_config::models::HostPort;
use tedge_config::models::TopicPrefix;
use tedge_config::models::MQTT_SERVICE_TLS_PORT;
#[cfg(feature = "aws")]
use tedge_config::tedge_toml::mapper_config::AwsMapperSpecificConfig;
#[cfg(feature = "azure")]
use tedge_config::tedge_toml::mapper_config::AzMapperSpecificConfig;
#[cfg(feature = "c8y")]
use tedge_config::tedge_toml::mapper_config::C8yMapperSpecificConfig;
use tedge_config::tedge_toml::mapper_config::HasUrl;
use tedge_config::tedge_toml::mapper_config::MapperConfig;
use tedge_config::tedge_toml::mapper_config::SpecialisedCloudConfig;
#[cfg(feature = "c8y")]
use tedge_config::tedge_toml::ProfileName;
use tedge_config::tedge_toml::TEdgeConfigReaderMqtt;
use tedge_config::TEdgeConfig;
#[cfg(any(feature = "aws", feature = "azure"))]
use tedge_config::TEdgeConfigError;
use tedge_system_services::*;
use tedge_utils::file::path_exists;
use tedge_utils::paths::ok_if_not_found;
use tracing::warn;
use yansi::Paint as _;

pub(crate) const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(feature = "c8y")]
pub(crate) const CONNECTION_TIMEOUT: Duration = Duration::from_secs(60);
const MOSQUITTO_RESTART_TIMEOUT_SECONDS: u64 = 20;
#[cfg(any(feature = "aws", feature = "azure"))]
const MQTT_TLS_PORT: u16 = 8883;

pub struct ConnectCommand {
    pub cloud: Cloud,
    pub is_test_connection: bool,
    pub offline_mode: bool,
    pub service_manager: Arc<dyn SystemServiceManager>,
    pub is_reconnect: bool,
}

pub enum DeviceStatus {
    AlreadyExists,
    Unknown,
}

#[async_trait::async_trait]
impl Command for ConnectCommand {
    fn description(&self) -> String {
        if self.is_test_connection {
            format!("test connection to {} cloud.", self.cloud)
        } else if self.is_reconnect {
            format!("reconnect to {} cloud.", self.cloud)
        } else {
            format!("connect to {} cloud.", self.cloud)
        }
    }

    async fn execute(&self, tedge_config: TEdgeConfig) -> Result<(), MaybeFancy<anyhow::Error>> {
        if let Cloud::Custom(ref name) = self.cloud {
            if self.is_test_connection {
                return match wait_for_custom_mapper_health(&tedge_config, name).await {
                    Ok(()) => Ok(()),
                    // The check never started: reported like any other error
                    Err(CustomMapperCheckError::Setup(err)) => Err(err.into()),
                    // The spinner has already reported the failure;
                    // exit with the code documenting which check failed
                    Err(err) => std::process::exit(err.exit_code()),
                };
            } else {
                return Err(anyhow::anyhow!(
                    "'tedge connect' is not supported for custom mappers (only --test is available)."
                )
                .into());
            }
        }

        let bridge_config = bridge_config(&tedge_config, &self.cloud)
            .await
            .map_err(anyhow::Error::new)?;
        let credentials_path = credentials_path_for(&tedge_config, &self.cloud).await?;

        let cloud = tedge_config
            .as_cloud_config((&self.cloud).into())
            .map_err(anyhow::Error::new)?;

        let cryptoki_key_uri =
            tedge_config
                .device
                .cryptoki_config(Some(&*cloud))?
                .map(|c| match c {
                    CryptokiConfig::Direct(d) => d.uri,
                    CryptokiConfig::SocketService { uri, .. } => uri,
                });
        let cryptoki_mode = tedge_config.device.cryptoki.mode.clone();
        let cryptoki_status = match cryptoki_key_uri {
            None => "off".to_string(),
            Some(None) => format!("{cryptoki_mode}"),
            Some(Some(key)) => format!("{cryptoki_mode} (key: {key})"),
        };

        let log_msg = if self.is_test_connection {
            format!("Testing connection to {}", self.cloud)
        } else if self.is_reconnect {
            format!("Reconnecting to {}", self.cloud)
        } else {
            format!("Connecting to {}", self.cloud)
        };

        ConfigLogger::log(
            log_msg,
            &bridge_config,
            &*self.service_manager,
            &self.cloud,
            credentials_path.as_ref(),
            &cryptoki_status,
            tedge_config.proxy.address.or_none(),
            tedge_config.proxy.username.or_none().map(|u| u.as_str()),
            cloud.mapper_config_location(),
        );

        validate_config(&tedge_config, &self.cloud)?;
        if matches!(self.cloud, Cloud::C8y(_)) {
            warn_if_cert_cn_invalid(&bridge_config);
        }

        if self.is_test_connection {
            self.check_bridge(&tedge_config, &bridge_config)
                .await
                .map_err(<_>::into)
        } else {
            fail_if_already_connected(&tedge_config, &bridge_config).map_err(anyhow::Error::new)?;

            let shift_failed = match bridge_config.certificate_awaits_validation().await {
                None => false,
                Some(certificate_shift) => {
                    let shift_done = self
                        .validate_new_certificate(&tedge_config, &bridge_config, certificate_shift)
                        .await
                        .unwrap_or(false);
                    !shift_done
                }
            };

            let connected = self.connect_bridge(&tedge_config, &bridge_config).await;
            if connected.is_ok() && shift_failed {
                eprintln!("Successfully connected, however not using the new certificate");
                std::process::exit(3);
            }
            connected.map_err(<_>::into)
        }
    }
}

impl ConnectCommand {
    async fn check_bridge(
        &self,
        tedge_config: &TEdgeConfig,
        bridge_config: &BridgeConfig,
    ) -> Result<(), Fancy<ConnectError>> {
        if !tedge_config.mqtt.bridge.built_in {
            let is_bridge_config_valid = self
                .check_if_bridge_exists(tedge_config, bridge_config)
                .await;
            if !is_bridge_config_valid {
                warning!(
                    r#"The bridge is not currently configured; run "tedge reconnect" to establish a new connection"#
                );
            }
        }

        match self.check_connection(tedge_config).await {
            Ok(DeviceStatus::AlreadyExists) => {
                match self
                    .tenant_matches_configured_url(tedge_config, bridge_config)
                    .await?
                {
                    // Check failed, warning has been printed already
                    // Don't tell them the connection test succeeded because that's not true
                    Some(false) => {}
                    // Either the check succeeded or it wasn't relevant (e.g. non-Cumulocity connection)
                    Some(true) | None => {
                        eprintln!(
                            "Connection check to {} cloud is successful.",
                            bridge_config.cloud_name
                        )
                    }
                }

                Ok(())
            }
            Ok(DeviceStatus::Unknown) => Err(ConnectError::UnknownDeviceStatus.into()),
            Err(err) => Err(err),
        }
    }

    async fn connect_bridge(
        &self,
        tedge_config: &TEdgeConfig,
        bridge_config: &BridgeConfig,
    ) -> Result<(), Fancy<ConnectError>> {
        let updated_mosquitto_config = CommonMosquittoConfig::from_tedge_config(tedge_config);

        match self
            .new_bridge(tedge_config, bridge_config, &updated_mosquitto_config)
            .await
        {
            Ok(()) => (),
            Err(Fancy {
                err:
                    ConnectError::SystemServiceError(SystemServiceError::ServiceManagerUnavailable {
                        ..
                    }),
                ..
            }) => return Ok(()),
            Err(err) => return Err(err),
        }

        // When the components run inside `tedge run all`, the per-component services are not used
        let run_all = is_run_all_active(&*self.service_manager).await;

        if bridge_config.use_mapper && bridge_config.bridge_location == BridgeLocation::BuiltIn {
            // If the bridge is built in, the mapper needs to be running with the new configuration
            // to be connected
            self.start_mapper(run_all).await;
        }

        let mut connection_check_success = true;
        if !self.offline_mode {
            match self
                .check_connection_with_retries(
                    tedge_config,
                    bridge_config.connection_check_attempts,
                )
                .await
            {
                Ok(DeviceStatus::AlreadyExists) => {}
                _ => {
                    warning!(
                        "Bridge has been configured, but {} connection check failed.",
                        self.cloud
                    );
                    connection_check_success = false;
                }
            }
        }

        if bridge_config.use_mapper && bridge_config.bridge_location == BridgeLocation::Mosquitto {
            // If the bridge is in mosquitto, the mapper should only start once the cloud connection
            // is verified
            self.start_mapper(run_all).await;
        }

        match &self.cloud {
            #[cfg(feature = "c8y")]
            Cloud::C8y(_) => {
                if connection_check_success {
                    let _ = self
                        .tenant_matches_configured_url(tedge_config, bridge_config)
                        .await;
                }
                // Under `tedge run all`, the agent runs in the process restarted with the mapper
                if !run_all {
                    enable_software_management(bridge_config, &*self.service_manager).await;
                }
            }
            #[cfg(feature = "aws")]
            Cloud::Aws(_) => (),
            #[cfg(feature = "azure")]
            Cloud::Azure(_) => (),
            Cloud::Custom(_) => unreachable!("custom mappers are handled before connect_bridge"),
        }

        if connection_check_success {
            Ok(())
        } else {
            Err(anyhow::anyhow!("Connection check failed").into())
        }
    }

    /// Validate that the new certificate is actually accepted by the cloud endpoint
    ///
    /// Return:
    /// - Ok(true) when the new certificate has been promoted as the current one
    /// - Ok(false) when it's safer to keep the current certificate untouched
    /// - Err(err) when the endpoint is not correctly configured
    async fn validate_new_certificate(
        &self,
        tedge_config: &TEdgeConfig,
        bridge_config: &BridgeConfig,
        certificate_shift: CertificateShift,
    ) -> Result<bool, ConfigError> {
        if self.offline_mode {
            eprintln!("Offline mode. Skipping new device certificate validation");
            eprintln!(
                "  => use current certificate {}",
                certificate_shift.active_cert_path
            );
            eprintln!(
                "  => ignoring new certificate {}",
                certificate_shift.new_cert_path
            );
            return Ok(false);
        }

        let mut attempt = 0;
        let max_attempts = bridge_config.connection_check_attempts;
        let res = loop {
            attempt += 1;
            let banner = if attempt == 1 {
                format!(
                    "Validating new certificate: {}",
                    certificate_shift.new_cert_path
                )
            } else {
                format!("Validating new certificate: attempt {attempt} of {max_attempts}")
            };

            let spinner = Spinner::start(banner);
            let res = self
                .connect_with_new_certificate(tedge_config, bridge_config, &certificate_shift)
                .await;
            match spinner.finish(res) {
                Ok(()) => break Ok(()),
                Err(err) if attempt >= max_attempts => break Err(err),
                Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        };

        if let Err(err) = res {
            eprintln!("Error validating the new certificate: {err}");
            eprintln!(
                "  => keep using the current certificate unchanged {}",
                certificate_shift.active_cert_path
            );
            return Ok(false);
        }

        if let Err(err) = certificate_shift.promote_new_certificate().await {
            eprintln!("Error replacing the device certificate by the new one: {err}");
            eprintln!(
                "  => keep using the current certificate unchanged {}",
                certificate_shift.active_cert_path
            );
            return Ok(false);
        }

        eprintln!(
            "The new certificate is now the active certificate {}",
            certificate_shift.active_cert_path
        );
        Ok(true)
    }

    async fn connect_with_new_certificate(
        &self,
        tedge_config: &TEdgeConfig,
        _bridge_config: &BridgeConfig,
        certificate_shift: &CertificateShift,
    ) -> anyhow::Result<()> {
        match &self.cloud {
            #[cfg(feature = "c8y")]
            Cloud::C8y(profile_name) => {
                let device_type = &tedge_config.device.ty;
                let c8y_config =
                    tedge_config.mapper_config::<C8yMapperSpecificConfig>(profile_name)?;
                let mut mqtt_auth_config =
                    tedge_config.mqtt_auth_config_cloud_broker(&c8y_config)?;
                certificate_shift
                    .new_cert_path
                    .clone_into(&mut mqtt_auth_config.client.cert_file);

                create_device_with_direct_connection(
                    _bridge_config,
                    profile_name.as_deref(),
                    device_type,
                    mqtt_auth_config,
                )
                .await
            }
            #[cfg(feature = "aws")]
            Cloud::Aws(_) => Ok(()),
            #[cfg(feature = "azure")]
            Cloud::Azure(_) => Ok(()),
            Cloud::Custom(_) => {
                unreachable!("custom mappers are handled before connect_with_new_certificate")
            }
        }
    }
}

async fn credentials_path_for(
    _config: &TEdgeConfig,
    cloud: &Cloud,
) -> anyhow::Result<Option<AbsolutePath>> {
    match cloud {
        #[cfg(feature = "c8y")]
        Cloud::C8y(profile) => {
            let c8y_config = _config.mapper_config::<C8yMapperSpecificConfig>(profile)?;
            Ok(Some(c8y_config.cloud_specific.credentials_path.clone()))
        }
        #[cfg(feature = "aws")]
        Cloud::Aws(_) => Ok(None),
        #[cfg(feature = "azure")]
        Cloud::Azure(_) => Ok(None),
        Cloud::Custom(_) => Ok(None),
    }
}

impl ConnectCommand {
    async fn tenant_matches_configured_url(
        &self,
        tedge_config: &TEdgeConfig,
        bridge_config: &BridgeConfig,
    ) -> Result<Option<bool>, Fancy<ConnectError>> {
        match &self.cloud {
            #[cfg(feature = "c8y")]
            Cloud::C8y(profile) => {
                let c8y_config = tedge_config.mapper_config::<C8yMapperSpecificConfig>(profile)?;

                if bridge_config.auth_type == AuthType::Certificate && !self.offline_mode {
                    tenant_matches_configured_url(
                        tedge_config,
                        profile.as_deref(),
                        &c8y_config
                            .cloud_specific
                            .mqtt
                            .or_none()
                            .map(|u| u.host().to_string())
                            .unwrap_or_default(),
                        &c8y_config
                            .cloud_specific
                            .http
                            .or_none()
                            .map(|u| u.host().to_string())
                            .unwrap_or_default(),
                    )
                    .await
                    .map(Some)
                } else {
                    Ok(None)
                }
            }
            #[cfg(feature = "aws")]
            Cloud::Aws(_) => Ok(None),
            #[cfg(feature = "azure")]
            Cloud::Azure(_) => Ok(None),
            Cloud::Custom(_) => Ok(None),
        }
    }

    async fn check_connection_with_retries(
        &self,
        tedge_config: &TEdgeConfig,
        max_attempts: u32,
    ) -> Result<DeviceStatus, Fancy<ConnectError>> {
        let max_interval = std::time::Duration::from_secs(30);
        let mut interval = std::time::Duration::from_secs(2);
        for i in 1..max_attempts {
            let result = self.check_connection(tedge_config).await;
            if let Ok(DeviceStatus::AlreadyExists) = result {
                return result;
            }
            eprintln!(
                "Connection test failed, attempt {} of {}\n",
                i, max_attempts,
            );
            tokio::time::sleep(interval).await;
            interval = (interval * 2).min(max_interval)
        }
        self.check_connection(tedge_config).await
    }

    async fn check_connection(
        &self,
        tedge_config: &TEdgeConfig,
    ) -> Result<DeviceStatus, Fancy<ConnectError>> {
        let spinner = Spinner::start("Verifying device is connected to cloud");
        let res = match &self.cloud {
            #[cfg(feature = "azure")]
            Cloud::Azure(profile) => {
                azure::check_device_status_azure(tedge_config, profile.as_deref()).await
            }
            #[cfg(feature = "aws")]
            Cloud::Aws(profile) => {
                aws::check_device_status_aws(tedge_config, profile.as_deref()).await
            }
            #[cfg(feature = "c8y")]
            Cloud::C8y(profile) => check_device_status_c8y(tedge_config, profile.as_deref()).await,
            Cloud::Custom(_) => {
                unreachable!("custom mappers are handled before check_connection")
            }
        };
        spinner.finish(res)
    }

    async fn check_if_bridge_exists(
        &self,
        tedge_config: &TEdgeConfig,
        br_config: &BridgeConfig,
    ) -> bool {
        let bridge_conf_path = tedge_config
            .root_dir()
            .join(TEDGE_BRIDGE_CONF_DIR_PATH)
            .join(&*br_config.config_file);

        path_exists(&bridge_conf_path).await
    }

    async fn start_mapper(&self, run_all: bool) {
        if run_all {
            // `tedge run all` selects and configures its mappers when it starts,
            // so the whole process has to be restarted to apply the new connection
            let spinner = Spinner::start(format!("Restarting {RUN_ALL_SERVICE} (tedge run all)"));
            let _ = spinner.finish(
                restart_and_enable_service(
                    &*self.service_manager,
                    SystemService::new(RUN_ALL_SERVICE),
                )
                .await,
            );
        } else if !self.service_manager.has_executable("tedge-mapper").await {
            warning!("tedge-mapper is not installed.");
        } else {
            let spinner = Spinner::start(format!("Enabling {}", self.cloud.mapper_service()));
            let _ = spinner.finish(
                start_and_enable_service(&*self.service_manager, self.cloud.mapper_service()).await,
            );
        }
    }
}

/// How the custom mapper connection check failed.
///
/// `tedge connect <name> --test` maps the check failures to its exit codes;
/// other callers (e.g. `tedge bootstrap`) can retry instead
#[derive(thiserror::Error, Debug)]
pub(crate) enum CustomMapperCheckError {
    /// The check could not start (MQTT client configuration or subscription),
    /// so no spinner has reported it yet
    #[error(transparent)]
    Setup(Fancy<ConnectError>),
    #[error(transparent)]
    Mapper(Fancy<ConnectError>),
    #[error(transparent)]
    Bridge(Fancy<ConnectError>),
}

impl CustomMapperCheckError {
    /// The exit code of `tedge connect <name> --test` for this failure
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::Setup(_) => 1,
            Self::Mapper(_) => 2,
            Self::Bridge(_) => 3,
        }
    }
}

/// Check health of a custom mapper (and its bridge, if one is configured).
///
/// Subscribes to the mapper and bridge health topics on the local MQTT broker
/// and waits up to [`RESPONSE_TIMEOUT`] for each to report `"up"`. The bridge
/// phase is skipped entirely when the mapper's `bridge/` directory does not
/// exist, because a flows-only mapper never publishes bridge health.
pub(crate) async fn wait_for_custom_mapper_health(
    tedge_config: &TEdgeConfig,
    mapper_name: &str,
) -> Result<(), CustomMapperCheckError> {
    let mqtt_schema = MqttSchema::with_root(tedge_config.mqtt.topic_root.clone());
    let device_topic_id = tedge_config.mqtt.device_topic_id.clone();

    let mapper_service = custom_mapper_service_name(mapper_name);
    let bridge_service = format!("tedge-mapper-bridge-{mapper_name}");

    let mapper_health = service_health_topic(&mqtt_schema, &device_topic_id, &mapper_service).name;
    let bridge_health = service_health_topic(&mqtt_schema, &device_topic_id, &bridge_service).name;

    let bridge_dir = tedge_config
        .root_dir()
        .join("mappers")
        .join(mapper_name)
        .join("bridge");
    let has_bridge = tokio::fs::try_exists(&bridge_dir).await.unwrap_or(false);

    const CLIENT_ID: &str = "check_connection_custom_mapper";

    let setup_err = |e: ConnectError| CustomMapperCheckError::Setup(e.into());

    let mut mqtt_options = tedge_config
        .mqtt_config()
        .map_err(|e| setup_err(e.into()))?
        .with_session_prefix(CLIENT_ID)
        .rumqttc_options()
        .map_err(|e| setup_err(e.into()))?;
    mqtt_options.set_keep_alive(RESPONSE_TIMEOUT);

    let (client, mut event_loop) = rumqttc::AsyncClient::new(mqtt_options, 10);

    client
        .subscribe(&mapper_health, rumqttc::QoS::AtLeastOnce)
        .await
        .map_err(|e| setup_err(e.into()))?;
    if has_bridge {
        client
            .subscribe(&bridge_health, rumqttc::QoS::AtLeastOnce)
            .await
            .map_err(|e| setup_err(e.into()))?;
    }

    // Poll the MQTT event loop, tracking the health of each service separately.
    // We show a spinner per service so the user can see which one is slow.
    //
    // Both subscriptions are active from the start, so a bridge health message
    // that arrives before the mapper spinner closes is simply tracked and the
    // bridge spinner finishes instantly in the second phase.
    let mut mapper_up = false;
    let mut bridge_up = false;
    let mut fatal: Option<ConnectError> = None;

    // Phase 1 – wait for mapper health (accumulate bridge health if it arrives early)
    let mapper_spinner = Spinner::start(format!("Waiting for {mapper_service} to be up"));
    loop {
        match event_loop.poll().await {
            Ok(rumqttc::Event::Incoming(rumqttc::Packet::Publish(msg))) => {
                let payload = std::str::from_utf8(&msg.payload).unwrap_or_default();
                if msg.topic == mapper_health && payload.contains("\"up\"") {
                    mapper_up = true;
                    break;
                } else if has_bridge && msg.topic == bridge_health && payload.contains("\"up\"") {
                    bridge_up = true;
                }
            }
            Ok(rumqttc::Event::Outgoing(rumqttc::Outgoing::PingReq)) => break,
            Ok(rumqttc::Event::Incoming(rumqttc::Incoming::Disconnect)) => {
                fatal = Some(ConnectError::Anyhow(anyhow::anyhow!(
                    "Client was disconnected from mosquitto during connection check"
                )));
                break;
            }
            Err(e) => {
                fatal = Some(ConnectError::Anyhow(
                    anyhow::Error::from(e)
                        .context("Failed to connect to mosquitto for connection check"),
                ));
                break;
            }
            _ => {}
        }
    }

    let mapper_result = match fatal.take() {
        Some(err) => Err(err),
        None if mapper_up => Ok(()),
        None => Err(ConnectError::Anyhow(anyhow::anyhow!(
            "{mapper_service} did not report as up"
        ))),
    };
    let mapper_check = mapper_spinner.finish(mapper_result);

    if mapper_check.is_err() || !has_bridge {
        let _ = client.disconnect().await;
        loop {
            match event_loop.poll().await {
                Ok(rumqttc::Event::Outgoing(rumqttc::Outgoing::Disconnect)) | Err(_) => break,
                _ => {}
            }
        }
        return mapper_check.map_err(CustomMapperCheckError::Mapper);
    }

    // Phase 2 – wait for bridge health (may already be done)
    let bridge_spinner = Spinner::start(format!("Waiting for {bridge_service} to be up"));
    if !bridge_up {
        loop {
            match event_loop.poll().await {
                Ok(rumqttc::Event::Incoming(rumqttc::Packet::Publish(msg))) => {
                    let payload = std::str::from_utf8(&msg.payload).unwrap_or_default();
                    if msg.topic == bridge_health && payload.contains("\"up\"") {
                        bridge_up = true;
                        break;
                    }
                }
                Ok(rumqttc::Event::Outgoing(rumqttc::Outgoing::PingReq)) => break,
                Ok(rumqttc::Event::Incoming(rumqttc::Incoming::Disconnect)) => {
                    fatal = Some(ConnectError::Anyhow(anyhow::anyhow!(
                        "Client was disconnected from mosquitto during connection check"
                    )));
                    break;
                }
                Err(e) => {
                    fatal = Some(ConnectError::Anyhow(
                        anyhow::Error::from(e)
                            .context("Failed to connect to mosquitto for connection check"),
                    ));
                    break;
                }
                _ => {}
            }
        }
    }

    let bridge_result = match fatal.take() {
        Some(err) => Err(err),
        None if bridge_up => Ok(()),
        None => Err(ConnectError::Anyhow(anyhow::anyhow!(
            "{bridge_service} did not report as up"
        ))),
    };
    let bridge_check = bridge_spinner.finish(bridge_result);

    let _ = client.disconnect().await;
    loop {
        match event_loop.poll().await {
            Ok(rumqttc::Event::Outgoing(rumqttc::Outgoing::Disconnect)) | Err(_) => break,
            _ => {}
        }
    }

    bridge_check.map_err(CustomMapperCheckError::Bridge)
}

fn warn_if_cert_cn_invalid(bridge_config: &BridgeConfig) {
    if let Err(e) = check_cert_cn(bridge_config) {
        warning!("{e}");
    }
}

fn check_cert_cn(bridge_config: &BridgeConfig) -> anyhow::Result<()> {
    if bridge_config.auth_type != AuthType::Certificate {
        return Ok(());
    }
    let cert = PemCertificate::from_pem_file(&bridge_config.bridge_certfile).map_err(|e| {
        anyhow::anyhow!(
            "Failed to parse device certificate {}: {e}",
            bridge_config.bridge_certfile
        )
    })?;
    let cn = cert.subject_common_name().map_err(|e| {
        anyhow::anyhow!(
            "Failed to read Common Name from device certificate {}: {e}",
            bridge_config.bridge_certfile
        )
    })?;
    certificate::device_id::is_valid_device_id(&cn, 64).map_err(|e| {
        anyhow::anyhow!("The device certificate Common Name may not be accepted by the cloud: {e}")
    })
}

fn validate_config(config: &TEdgeConfig, cloud: &MaybeBorrowedCloud<'_>) -> anyhow::Result<()> {
    if !config.mqtt.bridge.built_in && config.proxy.address.or_none().is_some() {
        warn!("`proxy.address` is configured without the built-in bridge enabled. The bridge MQTT connection to the cloud will {} communicate via the configured proxy.", "not".bold())
    }
    match cloud {
        #[cfg(feature = "aws")]
        MaybeBorrowedCloud::Aws(_) => {
            let configs = config.all_mapper_configs::<AwsMapperSpecificConfig>();
            disallow_matching_url_device_id(&configs)?;
            disallow_matching_bridge_topic_prefix(&configs)?;
        }
        #[cfg(feature = "azure")]
        MaybeBorrowedCloud::Azure(_) => {
            let configs = config.all_mapper_configs::<AzMapperSpecificConfig>();
            disallow_matching_url_device_id(&configs)?;
            disallow_matching_bridge_topic_prefix(&configs)?;
        }
        #[cfg(feature = "c8y")]
        MaybeBorrowedCloud::C8y(_) => {
            let configs = config.all_mapper_configs::<C8yMapperSpecificConfig>();
            disallow_matching_url_device_id(&configs)?;
            disallow_matching_bridge_topic_prefix(&configs)?;
            disallow_matching_proxy_bind_port(&configs)?;
        }
        MaybeBorrowedCloud::Custom(_) => {}
    }
    Ok(())
}

type MapperConfigData<T> = (MapperConfig<T>, Option<ProfileName>);

fn disallow_matching_url_device_id<T>(mapper_configs: &[MapperConfigData<T>]) -> anyhow::Result<()>
where
    MapperConfig<T>: HasUrl,
    T: SpecialisedCloudConfig,
{
    let url_entries = mapper_configs.iter().map(|(config, profile)| {
        let value = config.configured_url();
        (
            (profile, value.key()),
            value.or_none().map(|h| h.to_string()),
        )
    });

    for url_matches in find_all_matching(url_entries) {
        let device_id_entries = mapper_configs.iter().filter_map(|(config, profile)| {
            let (_, url_key) = url_matches.iter().find(|(p, _)| *p == profile)?;
            let value = config.device.id().ok();
            Some(((profile, config.device.id_key(), *url_key), value))
        });
        if let Some(matches) = find_matching(device_id_entries) {
            let url_keys: String = matches
                .iter()
                .map(|(_, _key, url_key)| format!("{}", url_key.yellow().bold()))
                .collect::<Vec<_>>()
                .join(", ");
            let device_id_keys: String = matches
                .iter()
                .map(|(_, key, _)| format!("{}", key.yellow().bold()))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "You have matching URLs and device IDs for different profiles.

{url_keys} are set to the same value, but so are {device_id_keys}.

Each cloud profile requires either a unique URL or unique device ID, \
so it corresponds to a unique device in the associated cloud."
            );
        }
    }
    Ok(())
}

#[cfg(feature = "c8y")]
fn disallow_matching_bridge_topic_prefix<T>(configs: &[MapperConfigData<T>]) -> anyhow::Result<()>
where
    T: SpecialisedCloudConfig,
{
    let entries = configs.iter().map(|(config, _profile)| {
        let value = &config.bridge.topic_prefix;
        (value.key().clone(), (*value).clone())
    });
    if let Some(matches) = find_matching(entries) {
        let keys: String = matches
            .iter()
            .map(|k| format!("{}", k.yellow().bold()))
            .collect::<Vec<_>>()
            .join(", ");

        bail!("The configurations: {keys} should be set to different values before connecting, but are currently set to the same value");
    }
    Ok(())
}

#[cfg(feature = "c8y")]
fn disallow_matching_proxy_bind_port(
    configs: &[MapperConfigData<C8yMapperSpecificConfig>],
) -> anyhow::Result<()> {
    let entries = configs.iter().map(|(config, _profile)| {
        let value = &config.cloud_specific.proxy.bind.port;
        (value.key().clone(), **value)
    });
    if let Some(matches) = find_matching(entries) {
        let keys: String = matches
            .iter()
            .map(|k| format!("{}", k.yellow().bold()))
            .collect::<Vec<_>>()
            .join(", ");

        bail!("The configurations: {keys} should be set to different values before connecting, but are currently set to the same value");
    }
    Ok(())
}

fn find_matching<K, V: Hash + Eq>(entries: impl Iterator<Item = (K, V)>) -> Option<Vec<K>> {
    let match_map = entries.fold(HashMap::<V, Vec<K>>::new(), |mut acc, (key, value)| {
        acc.entry(value).or_default().push(key);
        acc
    });

    match_map.into_values().find(|t| t.len() > 1)
}

fn find_all_matching<K, V: Hash + Eq>(entries: impl Iterator<Item = (K, V)>) -> Vec<Vec<K>> {
    let match_map = entries.fold(HashMap::<V, Vec<K>>::new(), |mut acc, (key, value)| {
        acc.entry(value).or_default().push(key);
        acc
    });

    match_map.into_values().filter(|t| t.len() > 1).collect()
}

pub async fn bridge_config(
    config: &TEdgeConfig,
    cloud: &MaybeBorrowedCloud<'_>,
) -> Result<BridgeConfig, ConfigError> {
    let bridge_location = match config.mqtt.bridge.built_in {
        true => BridgeLocation::BuiltIn,
        false => BridgeLocation::Mosquitto,
    };
    let mqtt_schema = MqttSchema::with_root(config.mqtt.topic_root.clone());
    let proxy = config
        .proxy
        .address
        .or_none()
        .map(|address| {
            let rustls_config = config.cloud_client_tls_config();
            Ok::<_, ConfigError>(rumqttc::Proxy {
                ty: match address.scheme() {
                    ProxyScheme::Http => rumqttc::ProxyType::Http,
                    ProxyScheme::Https => rumqttc::ProxyType::Https(
                        rumqttc::TlsConfiguration::Rustls(Arc::new(rustls_config)),
                    ),
                },
                addr: address.host().to_string(),
                port: address.port().into(),
                auth: match all_or_nothing((
                    config.proxy.username.clone(),
                    config.proxy.password.clone(),
                ))
                .map_err(|e| anyhow::anyhow!(e))?
                {
                    Some((username, password)) => rumqttc::ProxyAuth::Basic { username, password },
                    None => rumqttc::ProxyAuth::None,
                },
            })
        })
        .transpose()?;

    match cloud {
        #[cfg(feature = "azure")]
        MaybeBorrowedCloud::Azure(profile) => {
            let az_config = config.mapper_config::<AzMapperSpecificConfig>(profile)?;

            let params = BridgeConfigAzureParams {
                mqtt_host: HostPort::<MQTT_TLS_PORT>::try_from(
                    az_config.url().or_config_not_set()?.as_str(),
                )
                .map_err(TEdgeConfigError::from)?,
                config_file: cloud.mosquitto_config_filename(),
                bridge_root_cert_path: az_config.root_cert_path.clone().into(),
                remote_clientid: az_config.device.id()?.clone(),
                bridge_certfile: az_config.device.cert_path.clone().into(),
                bridge_keyfile: az_config.device.key_path.clone().into(),
                bridge_location,
                topic_prefix: az_config.bridge.topic_prefix.clone(),
                profile_name: profile.clone().map(Cow::into_owned),
                mqtt_schema,
                keepalive_interval: az_config.bridge.keepalive_interval.duration(),
                proxy,
            };

            Ok(BridgeConfig::from(params))
        }
        #[cfg(feature = "aws")]
        MaybeBorrowedCloud::Aws(profile) => {
            let aws_config = config.mapper_config::<AwsMapperSpecificConfig>(profile)?;

            let params = BridgeConfigAwsParams {
                mqtt_host: HostPort::<MQTT_TLS_PORT>::try_from(
                    aws_config.url().or_config_not_set()?.as_str(),
                )
                .map_err(TEdgeConfigError::from)?,
                config_file: cloud.mosquitto_config_filename(),
                bridge_root_cert_path: aws_config.root_cert_path.clone().into(),
                remote_clientid: aws_config.device.id()?.clone(),
                bridge_certfile: aws_config.device.cert_path.clone().into(),
                bridge_keyfile: aws_config.device.key_path.clone().into(),
                bridge_location,
                topic_prefix: aws_config.bridge.topic_prefix.clone(),
                profile_name: profile.clone().map(Cow::into_owned),
                mqtt_schema,
                keepalive_interval: aws_config.bridge.keepalive_interval.duration(),
                proxy,
            };

            Ok(BridgeConfig::from(params))
        }
        #[cfg(feature = "c8y")]
        MaybeBorrowedCloud::C8y(profile) => {
            use tedge_config::models::MQTT_CORE_TLS_PORT;
            let c8y_config = config.mapper_config::<C8yMapperSpecificConfig>(profile)?;

            let (remote_username, remote_password) = match c8y_config
                .cloud_specific
                .auth_method
                .to_type(&c8y_config.cloud_specific.credentials_path)
            {
                AuthType::Certificate => (None, None),
                AuthType::Basic => {
                    let (username, password) =
                        read_c8y_credentials(&c8y_config.cloud_specific.credentials_path)?;
                    (Some(username), Some(password))
                }
            };

            let use_mqtt_service = c8y_config.cloud_specific.mqtt_service.enabled;
            let mut mqtt_host = c8y_config.cloud_specific.mqtt.or_config_not_set()?.clone();

            // If the MQTT URL is still pointing to the default core MQTT port, when MQTT service is enabled
            // implicitly switch to the MQTT service port.
            // When the port is not the default one,
            // we assume that the user has explicitly configured it to point to the MQTT service endpoint.
            if use_mqtt_service && mqtt_host.port().0 == MQTT_CORE_TLS_PORT {
                mqtt_host.set_port(MQTT_SERVICE_TLS_PORT);
            }

            let params = BridgeConfigC8yParams {
                mqtt_host,
                config_file: cloud.mosquitto_config_filename(),
                bridge_root_cert_path: c8y_config.root_cert_path.clone().into(),
                remote_clientid: c8y_config.device.id()?.clone(),
                remote_username,
                remote_password,
                bridge_certfile: c8y_config.device.cert_path.clone().into(),
                bridge_keyfile: c8y_config.device.key_path.clone().into(),
                smartrest_templates: c8y_config.cloud_specific.smartrest.templates.clone(),
                smartrest_one_templates: c8y_config.cloud_specific.smartrest1.templates.clone(),
                include_local_clean_session: c8y_config
                    .cloud_specific
                    .bridge
                    .include
                    .local_cleansession,
                bridge_location,
                topic_prefix: c8y_config.bridge.topic_prefix.clone(),
                profile_name: profile.clone().map(Cow::into_owned),
                mqtt_schema,
                keepalive_interval: c8y_config.bridge.keepalive_interval.duration(),
                proxy,
                use_mqtt_service,
                custom_topics: c8y_config.cloud_specific.mqtt_service.topics.clone(),
            };

            Ok(BridgeConfig::from(params))
        }
        MaybeBorrowedCloud::Custom(_) => {
            unreachable!("custom mappers are handled before bridge_config is called")
        }
    }
}

pub(crate) fn bridge_health_topic(prefix: &TopicPrefix, tedge_config: &TEdgeConfig) -> Topic {
    let bridge_name = if tedge_config.mqtt.bridge.built_in {
        format!("tedge-mapper-bridge-{prefix}")
    } else {
        format!("mosquitto-{prefix}-bridge")
    };

    let mqtt_schema = MqttSchema::with_root(tedge_config.mqtt.topic_root.clone());
    let device_topic_id = tedge_config.mqtt.device_topic_id.clone();
    service_health_topic(&mqtt_schema, &device_topic_id, &bridge_name)
}

#[cfg(any(feature = "aws", feature = "c8y"))]
pub(crate) fn is_bridge_health_up_message(
    message: &rumqttc::Publish,
    health_topic: &str,
    built_in_bridge: bool,
) -> bool {
    message.topic == health_topic
        && std::str::from_utf8(&message.payload).is_ok_and(|msg| {
            if built_in_bridge {
                msg.contains("\"up\"")
            } else {
                msg.contains("1")
            }
        })
}

impl ConnectCommand {
    async fn new_bridge(
        &self,
        tedge_config: &TEdgeConfig,
        bridge_config: &BridgeConfig,
        common_mosquitto_config: &CommonMosquittoConfig,
    ) -> Result<(), Fancy<ConnectError>> {
        let service_manager = &self.service_manager;
        let service_manager_result = service_manager.check_operational().await;

        if let Err(SystemServiceError::ServiceManagerUnavailable { cmd: _, name }) =
            &service_manager_result
        {
            warning!("'{name}' service manager is not available on the system.",);
        }

        match &self.cloud {
            #[cfg(feature = "c8y")]
            Cloud::C8y(profile_name) => {
                let c8y_config = tedge_config.c8y_mapper_config(profile_name)?;
                // Create bridge rules so the user gets feedback on whether it worked not just within the service
                if tedge_config.mqtt.bridge.built_in {
                    let spinner = Spinner::start("Updating bridge rule templates");
                    let res = tedge_mapper::c8y::mapper::bridge_rules(
                        tedge_config,
                        profile_name.as_deref(),
                        tedge_mapper::c8y::mapper::auth_method(&c8y_config),
                    )
                    .await;
                    spinner.finish(res)?;
                }
                if self.offline_mode {
                    eprintln!("Offline mode. Skipping device creation in Cumulocity cloud.")
                } else {
                    let mqtt_auth_config =
                        tedge_config.mqtt_auth_config_cloud_broker(&c8y_config)?;
                    let spinner = Spinner::start("Creating device in Cumulocity cloud");
                    let res = create_device_with_direct_connection(
                        bridge_config,
                        profile_name.as_deref(),
                        &tedge_config.device.ty,
                        mqtt_auth_config,
                    )
                    .await;
                    spinner.finish(res)?;
                }
            }
            #[cfg(feature = "aws")]
            Cloud::Aws(_) => (),
            #[cfg(feature = "azure")]
            Cloud::Azure(_) => (),
            Cloud::Custom(_) => unreachable!("custom mappers are handled before new_bridge"),
        }

        if let Err(err) = common_mosquitto_config.save(tedge_config).await {
            // We want to preserve previous errors and therefore discard result of this function.
            let _ = clean_up(tedge_config, bridge_config);
            return Err(ConnectError::from(err).into());
        }

        if bridge_config.bridge_location == BridgeLocation::Mosquitto {
            let spinner = Spinner::start("Creating mosquitto bridge");
            let res = write_mosquitto_bridge_config_file(tedge_config, bridge_config).await;
            spinner.finish(res)?;
        } else {
            use_built_in_bridge(tedge_config, bridge_config).await?;
        }

        if let Err(err) = service_manager_result {
            println!("'tedge connect' configured the necessary tedge components, but you will have to start the required services on your own.");
            println!("Start/restart mosquitto and other thin edge components.");
            println!("thin-edge.io works seamlessly with 'systemd'.\n");
            return Err(err.into());
        }

        restart_mosquitto(bridge_config, service_manager.as_ref(), tedge_config).await?;

        let spinner = Spinner::start("Waiting for mosquitto to be listening for connections");
        spinner.finish(wait_for_mosquitto_listening(&tedge_config.mqtt).await)?;

        if let Err(err) = service_manager
            .enable_service(SystemService::new("mosquitto"))
            .await
        {
            clean_up(tedge_config, bridge_config)?;
            return Err(err.into());
        }

        Ok(())
    }
}

pub async fn chown_certificate_and_key(bridge_config: &BridgeConfig, tedge_config: &TEdgeConfig) {
    // Skip chown when using Basic Auth
    if bridge_config.auth_type == AuthType::Basic {
        return;
    }

    let (user, group) = match bridge_config.bridge_location {
        BridgeLocation::BuiltIn => {
            let system_config = tedge_config.read_system_config();
            (system_config.user, system_config.group)
        }
        BridgeLocation::Mosquitto => (
            crate::BROKER_USER.to_owned(),
            crate::BROKER_GROUP.to_owned(),
        ),
    };
    // Ignore errors - This was the behavior with the now deprecated user manager.
    // - When `tedge cert create` is not run as root, a certificate is created but owned by the user running the command.
    // - A better approach could be to remove this `chown` and run the command as mosquitto.
    let path = &bridge_config.bridge_certfile;
    if let Err(err) = tedge_utils::file::change_user_and_group(path, &user, &group).await {
        warn!("Failed to change ownership of {path} to {user}:{group}: {err}");
    }

    let path = &bridge_config.bridge_keyfile;
    // if not using a private key (e.g. because we're signing with an HSM) don't chown it
    if !path.exists() {
        return;
    }
    if let Err(err) = tedge_utils::file::change_user_and_group(path, &user, &group).await {
        warn!("Failed to change ownership of {path} to {user}:{group}: {err}");
    }
}

async fn restart_mosquitto(
    bridge_config: &BridgeConfig,
    service_manager: &dyn SystemServiceManager,
    config: &TEdgeConfig,
) -> Result<(), Fancy<ConnectError>> {
    let spinner = Spinner::start("Restarting mosquitto");
    spinner
        .finish(restart_mosquitto_inner(bridge_config, service_manager, config).await)
        .inspect_err(|_| {
            // We want to preserve existing errors and therefore discard result of this function.
            let _ = clean_up(config, bridge_config);
        })
}
async fn restart_mosquitto_inner(
    bridge_config: &BridgeConfig,
    service_manager: &dyn SystemServiceManager,
    config: &TEdgeConfig,
) -> Result<(), ConnectError> {
    service_manager
        .stop_service(SystemService::new("mosquitto"))
        .await?;
    chown_certificate_and_key(bridge_config, config).await;
    service_manager
        .restart_service(SystemService::new("mosquitto"))
        .await?;

    Ok(())
}

async fn wait_for_mosquitto_listening(mqtt: &TEdgeConfigReaderMqtt) -> Result<(), anyhow::Error> {
    let addr = format!("{}:{}", mqtt.client.host, mqtt.client.port);
    if let Some(addr) = addr.to_socket_addrs().ok().and_then(|mut o| o.next()) {
        let timeout = Duration::from_secs(MOSQUITTO_RESTART_TIMEOUT_SECONDS);
        match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(&addr)).await {
            Ok(_) => Ok(()),
            Err(_) => Err(anyhow!(
                "Timed out after {timeout:?} waiting for mosquitto to be listening"
            )),
        }
    } else {
        bail!("Couldn't resolve configured mosquitto address");
    }
}

#[cfg(feature = "c8y")]
async fn enable_software_management(
    bridge_config: &BridgeConfig,
    service_manager: &dyn SystemServiceManager,
) {
    if bridge_config.use_agent {
        if service_manager.has_executable("tedge-agent").await {
            let spinner = Spinner::start("Enabling tedge-agent");
            let _ = spinner.finish(
                start_and_enable_service(service_manager, SystemService::new("tedge-agent")).await,
            );
        } else {
            println!("Info: Software management is not installed. So, skipping enabling related components.\n");
        }
    }
}

async fn start_and_enable_service(
    service_manager: &dyn SystemServiceManager,
    service: SystemService<'_>,
) -> anyhow::Result<()> {
    service_manager.start_service(service).await?;
    service_manager.enable_service(service).await?;
    Ok(())
}

async fn restart_and_enable_service(
    service_manager: &dyn SystemServiceManager,
    service: SystemService<'_>,
) -> anyhow::Result<()> {
    service_manager.restart_service(service).await?;
    service_manager.enable_service(service).await?;
    Ok(())
}

// To preserve error chain and not discard other errors we need to ignore error here
// (don't use '?' with the call to this function to preserve original error).
pub fn clean_up(
    config: &TEdgeConfig,
    bridge_config: &BridgeConfig,
) -> Result<(), Fancy<ConnectError>> {
    let path = get_bridge_config_file_path(config, bridge_config);
    Spinner::start(format!("Cleaning up {path} due to failure"))
        .finish(std::fs::remove_file(path).or_else(ok_if_not_found))?;
    Ok(())
}

pub async fn use_built_in_bridge(
    config: &TEdgeConfig,
    bridge_config: &BridgeConfig,
) -> Result<(), ConnectError> {
    let path = get_bridge_config_file_path(config, bridge_config);
    tokio::fs::write(
        path,
        "# This file is left empty as the built-in bridge is enabled",
    )
    .await
    .or_else(ok_if_not_found)?;
    Ok(())
}

fn fail_if_already_connected(
    config: &TEdgeConfig,
    bridge_config: &BridgeConfig,
) -> Result<(), ConnectError> {
    let path = get_bridge_config_file_path(config, bridge_config);
    if path.exists() {
        return Err(ConnectError::ConfigurationExists {
            cloud: bridge_config.cloud_name.to_string(),
        });
    }
    Ok(())
}

async fn write_mosquitto_bridge_config_file(
    tedge_config: &TEdgeConfig,
    bridge_config: &BridgeConfig,
) -> Result<(), ConnectError> {
    if let Err(err) = write_bridge_config_to_file(tedge_config, bridge_config).await {
        // We want to preserve previous errors and therefore discard result of this function.
        let _ = clean_up(tedge_config, bridge_config);
        return Err(err);
    }

    Ok(())
}

async fn write_bridge_config_to_file(
    config: &TEdgeConfig,
    bridge_config: &BridgeConfig,
) -> Result<(), ConnectError> {
    let mut contents = Vec::new();
    bridge_config.serialize(&mut contents).await?;
    crate::bridge::write_mosquitto_config(config, &bridge_config.config_file, &contents).await?;
    Ok(())
}

fn get_bridge_config_file_path(config: &TEdgeConfig, bridge_config: &BridgeConfig) -> Utf8PathBuf {
    config
        .root_dir()
        .join(TEDGE_BRIDGE_CONF_DIR_PATH)
        .join(&*bridge_config.config_file)
}

// To confirm the connected c8y tenant is the one that user configured.
#[cfg(feature = "c8y")]
async fn tenant_matches_configured_url(
    tedge_config: &TEdgeConfig,
    profile_name: Option<&ProfileName>,
    configured_mqtt_url: &str,
    configured_http_url: &str,
) -> Result<bool, Fancy<ConnectError>> {
    let spinner = Spinner::start("Checking Cumulocity is connected to intended tenant");
    let c8y_config = tedge_config.mapper_config::<C8yMapperSpecificConfig>(&profile_name)?;
    let res = async {
        let url = get_connected_c8y_url(tedge_config, &c8y_config).await?;
        let matches = url == configured_mqtt_url
            || url == configured_http_url
            || is_configured_tenant_on_another_domain(
                tedge_config,
                &c8y_config,
                configured_http_url,
                &url,
            )
            .await;
        Ok((url, matches))
    }
    .await;
    match spinner.finish(res) {
        Ok((_, true)) => Ok(true),
        Ok((url, false)) => {
            warning!(
            "The device is connected to {}, but the configured URL is (mqtt={}, http={}).\
            \n    To connect the device to the intended tenant, remove the device certificate from {url}, and then run `tedge reconnect c8y`", 
            url.bold(),
            configured_mqtt_url.bold(),
            configured_http_url.bold(),
        );
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

// The tenant can be reachable under several domains, e.g. while a dedicated instance is renamed,
// in which case the device is connected to the configured tenant under its new domain.
#[cfg(feature = "c8y")]
async fn is_configured_tenant_on_another_domain(
    tedge_config: &TEdgeConfig,
    c8y_config: &MapperConfig<C8yMapperSpecificConfig>,
    configured_http_url: &str,
    connected_url: &str,
) -> bool {
    let domain_names = async {
        let c8y_http = c8y_config.http().or_config_not_set()?;
        let http_config = tedge_config.cloud_root_certs().await?;
        anyhow::Ok(DomainNames::detect(&c8y_http.to_string(), &http_config).await?)
    };
    match domain_names.await {
        Ok(domain_names) => {
            domain_names.is_same_tenant_on_another_domain(configured_http_url, connected_url)
        }
        Err(err) => {
            tracing::debug!(
                "Failed to detect the Cumulocity tenant domain names for the tenant check: {err:#}"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mqtt_channel::QoS::AtLeastOnce;

    #[cfg(feature = "c8y")]
    mod start_mapper {
        use super::*;
        use crate::cli::common::test_service_manager::RecordingServiceManager;
        use tedge_test_utils::fs::TempTedgeDir;

        #[tokio::test]
        async fn run_all_restarts_and_enables_only_the_tedge_service() {
            let manager = Arc::new(RecordingServiceManager::with_active(&["tedge"]));
            let cmd = connect_command(manager.clone());

            cmd.start_mapper(true).await;

            assert_eq!(manager.actions(), ["restart tedge", "enable tedge"]);
        }

        #[tokio::test]
        async fn starts_and_enables_the_mapper_service_when_tedge_mapper_is_installed() {
            let manager = Arc::new(
                RecordingServiceManager::with_active(&[]).with_installed(&["tedge-mapper"]),
            );
            let cmd = connect_command(manager.clone());

            cmd.start_mapper(false).await;

            assert_eq!(
                manager.actions(),
                ["start tedge-mapper-c8y", "enable tedge-mapper-c8y"]
            );
        }

        #[tokio::test]
        async fn leaves_the_mapper_service_alone_when_tedge_mapper_is_not_installed() {
            let manager = Arc::new(RecordingServiceManager::with_active(&[]));
            let cmd = connect_command(manager.clone());

            cmd.start_mapper(false).await;

            assert!(manager.actions().is_empty());
        }

        #[tokio::test]
        async fn connecting_under_run_all_restarts_tedge_instead_of_the_component_services() {
            let ttd = TempTedgeDir::new();
            let config = c8y_config(&ttd).await;
            let manager = Arc::new(
                RecordingServiceManager::with_active(&["tedge"]).with_installed(&["tedge-agent"]),
            );
            let mut cmd = connect_command(manager.clone());
            cmd.offline_mode = true;
            let bridge_config = bridge_config(&config, &cmd.cloud).await.unwrap();

            cmd.connect_bridge(&config, &bridge_config).await.unwrap();

            assert_eq!(
                manager.actions(),
                [
                    "stop mosquitto",
                    "restart mosquitto",
                    "enable mosquitto",
                    "restart tedge",
                    "enable tedge"
                ]
            );
        }

        #[tokio::test]
        async fn connecting_without_run_all_starts_and_enables_the_mapper_and_the_agent() {
            let ttd = TempTedgeDir::new();
            let config = c8y_config(&ttd).await;
            let manager = Arc::new(
                RecordingServiceManager::with_active(&[])
                    .with_installed(&["tedge-mapper", "tedge-agent"]),
            );
            let mut cmd = connect_command(manager.clone());
            cmd.offline_mode = true;
            let bridge_config = bridge_config(&config, &cmd.cloud).await.unwrap();

            cmd.connect_bridge(&config, &bridge_config).await.unwrap();

            assert_eq!(
                manager.actions(),
                [
                    "stop mosquitto",
                    "restart mosquitto",
                    "enable mosquitto",
                    "start tedge-mapper-c8y",
                    "enable tedge-mapper-c8y",
                    "start tedge-agent",
                    "enable tedge-agent"
                ]
            );
        }

        async fn c8y_config(ttd: &TempTedgeDir) -> TEdgeConfig {
            let cert = rcgen::generate_simple_self_signed(["test-device".into()]).unwrap();
            let cert_path = ttd
                .file("test.crt")
                .with_raw_content(&cert.cert.pem())
                .path_buf();
            let key_path = ttd
                .file("test.key")
                .with_raw_content(&cert.signing_key.serialize_pem())
                .path_buf();
            // An empty user and group keep the config files owned by the current user
            ttd.file("system.toml")
                .with_raw_content("user = ''\ngroup = ''\n");
            ttd.file("tedge.toml").with_raw_content(&format!(
                "c8y.url = \"example.com\"
                c8y.device.cert_path = \"{cert_path}\"
                c8y.device.key_path = \"{key_path}\""
            ));
            TEdgeConfig::load(ttd.path()).await.unwrap()
        }

        fn connect_command(service_manager: Arc<RecordingServiceManager>) -> ConnectCommand {
            ConnectCommand {
                cloud: Cloud::c8y(None),
                is_test_connection: false,
                offline_mode: false,
                service_manager,
                is_reconnect: true,
            }
        }
    }

    mod is_bridge_health_up_message {
        use super::*;

        #[test]
        fn health_message_up_is_detected_successfully() {
            let health_topic = "te/device/main/service/tedge-mapper-bridge-c8y/status/health";
            let message = test_message(health_topic, "up");
            assert!(is_bridge_health_up_message(&message, health_topic, true))
        }

        #[test]
        fn message_on_wrong_topic_is_ignored() {
            let health_topic = "te/device/main/service/tedge-mapper-bridge-c8y/status/health";
            let message = test_message("a/different/topic", "up");
            assert!(!is_bridge_health_up_message(&message, health_topic, true))
        }

        #[test]
        fn health_message_down_is_ignored() {
            let health_topic = "te/device/main/service/tedge-mapper-bridge-c8y/status/health";
            let message = test_message(health_topic, "down");
            assert!(!is_bridge_health_up_message(&message, health_topic, true))
        }

        fn test_message(topic: &str, status: &str) -> rumqttc::Publish {
            let payload = serde_json::json!({ "status": status}).to_string();
            rumqttc::Publish::new(topic, AtLeastOnce, payload)
        }
    }

    mod validate_config {
        use super::super::validate_config;
        use super::Cloud;
        use tedge_config::TEdgeConfig;
        use tedge_test_utils::fs::TempTedgeDir;

        #[tokio::test]
        async fn allows_default_config() {
            let cloud = Cloud::C8y(None);
            let config = TEdgeConfig::load_toml_str("");

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn allows_single_named_c8y_profile_without_default_profile() {
            let cloud = Cloud::c8y(Some("new".parse().unwrap()));
            let config = TEdgeConfig::load_toml_str("c8y.profiles.new.url = \"example.com\"");

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn disallows_matching_device_id_same_urls() {
            yansi::disable();
            let cloud = Cloud::c8y(Some("new".parse().unwrap()));
            let config = TEdgeConfig::load_toml_str(
                "c8y.url = \"example.com\"
            c8y.profiles.new.url = \"example.com\"",
            );

            let err = validate_config(&config, &cloud).unwrap_err();
            pretty_assertions::assert_eq!(err.to_string(), "You have matching URLs and device IDs for different profiles.

c8y.url, c8y.profiles.new.url are set to the same value, but so are c8y.device.id, c8y.profiles.new.device.id.

Each cloud profile requires either a unique URL or unique device ID, so it corresponds to a unique device in the associated cloud.")
        }

        #[tokio::test]
        async fn disallows_matching_device_id_with_separate_mapper_configs() {
            yansi::disable();
            let cloud = Cloud::c8y(Some("new".parse().unwrap()));
            let ttd = TempTedgeDir::new();
            ttd.dir("mappers")
                .dir("c8y")
                .file("mapper.toml")
                .with_raw_content("url = \"example.com\"");
            ttd.dir("mappers")
                .dir("c8y.new")
                .file("mapper.toml")
                .with_raw_content("url = \"example.com\"");
            let config = TEdgeConfig::load(ttd.path()).await.unwrap();

            let err = validate_config(&config, &cloud).unwrap_err();
            pretty_assertions::assert_eq!(err.to_string(), "You have matching URLs and device IDs for different profiles.

c8y.url, c8y.profiles.new.url are set to the same value, but so are c8y.device.id, c8y.profiles.new.device.id.

Each cloud profile requires either a unique URL or unique device ID, so it corresponds to a unique device in the associated cloud.")
        }

        #[tokio::test]
        async fn specifies_relevant_device_id_for_seperate_mapper_config_same_id_error() {
            yansi::disable();
            let cloud = Cloud::c8y(Some("new".parse().unwrap()));
            let ttd = TempTedgeDir::new();
            ttd.dir("mappers")
                .dir("c8y")
                .file("mapper.toml")
                .with_raw_content("url = \"example.com\"\ndevice.id = \"my-device\"");
            ttd.dir("mappers/c8y.new")
                .file("mapper.toml")
                .with_raw_content("url = \"example.com\"\ndevice.id = \"my-device\"");
            let config = TEdgeConfig::load(ttd.path()).await.unwrap();

            let err = validate_config(&config, &cloud).unwrap_err();
            pretty_assertions::assert_eq!(err.to_string(), "You have matching URLs and device IDs for different profiles.

c8y.url, c8y.profiles.new.url are set to the same value, but so are c8y.device.id, c8y.profiles.new.device.id.

Each cloud profile requires either a unique URL or unique device ID, so it corresponds to a unique device in the associated cloud.")
        }

        #[tokio::test]
        async fn allows_different_urls() {
            let cloud = Cloud::c8y(Some("new".parse().unwrap()));
            let config = TEdgeConfig::load_toml_str(
                "c8y.url = \"example.com\"
            c8y.profiles.new.url = \"different.example.com\"
            c8y.profiles.new.bridge.topic_prefix = \"c8y-new\"
            c8y.profiles.new.proxy.bind.port = 8002",
            );

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn allows_different_device_ids() {
            let cloud = Cloud::c8y(Some("new".parse().unwrap()));
            let ttd = TempTedgeDir::new();
            let cert = rcgen::generate_simple_self_signed(["test-device".into()]).unwrap();
            let mut cert_path = ttd.path().to_owned();
            cert_path.push("test.crt");
            let mut key_path = ttd.path().to_owned();
            key_path.push("test.key");
            std::fs::write(&cert_path, cert.cert.pem()).unwrap();
            std::fs::write(&key_path, cert.signing_key.serialize_pem()).unwrap();
            let config = TEdgeConfig::load_toml_str_with_root_dir(
                ttd.path(),
                &format!(
                    "c8y.url = \"example.com\"
            c8y.profiles.new.url = \"example.com\"
            c8y.profiles.new.device.id = \"test-device\"
            c8y.profiles.new.device.cert_path = \"{cert_path}\"
            c8y.profiles.new.device.key_path = \"{key_path}\"
            c8y.profiles.new.bridge.topic_prefix = \"c8y-new\"
            c8y.profiles.new.proxy.bind.port = 8002"
                ),
            );

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn allows_combination_of_urls_and_device_ids() {
            let cloud = Cloud::c8y(Some("new".parse().unwrap()));
            let ttd = TempTedgeDir::new();
            let mut cert_path = ttd.path().to_owned();
            cert_path.push("test.crt");
            let mut key_path = ttd.path().to_owned();
            key_path.push("test.key");
            let cert = rcgen::generate_simple_self_signed(["test-device".into()]).unwrap();
            std::fs::write(&cert_path, cert.cert.pem()).unwrap();
            std::fs::write(&key_path, cert.signing_key.serialize_pem()).unwrap();
            let config = TEdgeConfig::load_toml_str_with_root_dir(
                ttd.path(),
                &format!(
                    "c8y.url = \"example.com\"
            c8y.profiles.diff_id.url = \"example.com\"
            c8y.profiles.diff_id.device.id = \"test-device-second\"
            c8y.profiles.diff_id.device.cert_path = \"{cert_path}\"
            c8y.profiles.diff_id.device.key_path = \"{key_path}\"
            c8y.profiles.diff_id.bridge.topic_prefix = \"c8y-diff-id\"
            c8y.profiles.diff_id.proxy.bind.port = 8002
            "
                ),
            );

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn allows_single_named_az_profile_without_default_profile() {
            let cloud = Cloud::az(Some("new".parse().unwrap()));
            let config = TEdgeConfig::load_toml_str("az.profiles.new.url = \"example.com\"");

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn allows_single_named_aws_profile_without_default_profile() {
            let cloud = Cloud::aws(Some("new".parse().unwrap()));
            let config = TEdgeConfig::load_toml_str("aws.profiles.new.url = \"example.com\"");

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn rejects_conflicting_topic_prefixes() {
            let cloud = Cloud::C8y(None);
            let config = TEdgeConfig::load_toml_str(
                "c8y.url = \"latest.example.com\"
            c8y.profiles.new.url = \"example.com\"
            c8y.profiles.new.proxy.bind.port = 8002",
            );

            let err = validate_config(&config, &cloud).unwrap_err();
            eprintln!("err={err}");
            assert!(err.to_string().contains("c8y.bridge.topic_prefix"));
            assert!(err
                .to_string()
                .contains("c8y.profiles.new.bridge.topic_prefix"));
        }

        #[tokio::test]
        async fn rejects_conflicting_bind_ports() {
            let cloud = Cloud::C8y(None);
            let config = TEdgeConfig::load_toml_str(
                "c8y.url = \"latest.example.com\"
            c8y.profiles.new.url = \"example.com\"
            c8y.profiles.new.bridge.topic_prefix = \"c8y-new\"",
            );

            let err = validate_config(&config, &cloud).unwrap_err();
            eprintln!("err={err}");
            assert!(err.to_string().contains("c8y.proxy.bind.port"));
            assert!(err.to_string().contains("c8y.profiles.new.proxy.bind.port"));
        }

        #[tokio::test]
        async fn ignores_conflicting_configs_for_other_clouds() {
            let cloud = Cloud::Azure(None);
            let config = TEdgeConfig::load_toml_str(
                "c8y.url = \"latest.example.com\"
                c8y.profiles.new.url = \"example.com\"",
            );

            validate_config(&config, &cloud).unwrap();
        }

        #[tokio::test]
        async fn allows_non_conflicting_topic_prefixes() {
            let cloud = Cloud::Azure(None);
            let config =
                TEdgeConfig::load_toml_str("az.profiles.new.bridge.topic_prefix = \"az-new\"");

            validate_config(&config, &cloud).unwrap();
        }
    }

    mod cert_cn_validation {
        use super::super::check_cert_cn;
        use crate::bridge::BridgeConfig;
        use crate::bridge::BridgeLocation;
        use camino::Utf8PathBuf;
        use std::time::Duration;
        use tedge_config::models::auth_method::AuthType;
        use tedge_config::models::HostPort;
        use tedge_config::models::MQTT_TLS_PORT;
        use tedge_test_utils::fs::TempTedgeDir;

        fn bridge_config_with_cert(cert_path: Utf8PathBuf) -> BridgeConfig {
            BridgeConfig {
                cloud_name: "Cumulocity".into(),
                config_file: "test-bridge.conf".into(),
                connection: "edge_to_c8y".into(),
                address: HostPort::<MQTT_TLS_PORT>::try_from("example.c8y.io:8883").unwrap(),
                remote_username: None,
                remote_password: None,
                bridge_root_cert_path: "/etc/ssl/certs/ca-certificates.crt".into(),
                remote_clientid: "test-device".into(),
                local_clientid: "test".into(),
                bridge_certfile: cert_path,
                bridge_keyfile: "/dev/null".into(),
                use_mapper: false,
                use_agent: false,
                topics: vec![],
                try_private: false,
                start_type: "automatic".into(),
                clean_session: true,
                include_local_clean_session: true,
                local_clean_session: true,
                notifications: false,
                notifications_local_only: false,
                notification_topic: "test_topic".into(),
                bridge_attempt_unsubscribe: false,
                bridge_location: BridgeLocation::Mosquitto,
                connection_check_attempts: 1,
                auth_type: AuthType::Certificate,
                mosquitto_version: None,
                keepalive_interval: Duration::from_secs(60),
                proxy: None,
            }
        }

        fn self_signed_cert_pem(cn: &str) -> String {
            let mut params = rcgen::CertificateParams::new(vec![]).unwrap();
            params.distinguished_name = rcgen::DistinguishedName::new();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, cn);
            let key_pair = rcgen::KeyPair::generate().unwrap();
            params.self_signed(&key_pair).unwrap().pem()
        }

        fn bridge_config_with_cn(cn: &str) -> (TempTedgeDir, BridgeConfig) {
            let ttd = TempTedgeDir::new();
            let cert_path = ttd.path().join("device.crt");
            std::fs::write(&cert_path, self_signed_cert_pem(cn)).unwrap();
            (ttd, bridge_config_with_cert(cert_path))
        }

        #[test]
        fn valid_cn_produces_no_warning() {
            let (_ttd, config) = bridge_config_with_cn("my-valid-device");
            assert!(check_cert_cn(&config).is_ok());
        }

        #[test]
        fn cn_with_colon_produces_warning() {
            let (_ttd, config) = bridge_config_with_cn("my:invalid:device");
            assert!(check_cert_cn(&config)
                .unwrap_err()
                .to_string()
                .contains("my:invalid:device"));
        }

        #[test]
        fn missing_cert_file_produces_error() {
            let config = bridge_config_with_cert("/nonexistent/path/device.crt".into());
            let err = check_cert_cn(&config).unwrap_err().to_string();
            assert!(
                err.contains("Failed to parse device certificate"),
                "unexpected error: {err}"
            );
            assert!(
                err.contains("/nonexistent/path/device.crt"),
                "unexpected error: {err}"
            );
        }

        #[test]
        fn basic_auth_produces_no_warning() {
            let (_ttd, mut config) = bridge_config_with_cn("my:invalid:device");
            config.auth_type = AuthType::Basic;
            assert!(check_cert_cn(&config).is_ok());
        }
    }

    mod wait_for_custom_mapper_health {
        use super::super::wait_for_custom_mapper_health;
        use tedge_config::TEdgeConfig;
        use tedge_test_utils::fs::TempTedgeDir;

        #[tokio::test]
        async fn succeeds_when_mapper_health_arrives() {
            let broker = mqtt_tests::test_mqtt_broker();
            let ttd = TempTedgeDir::new();
            let config = config_pointing_at_broker(broker.port, &ttd);

            // Publish mapper health before the check starts (retained so it's
            // delivered as soon as the subscription is set up)
            broker
                .publish_with_opts(
                    "te/device/main/service/tedge-mapper-mytest/status/health",
                    r#"{"status":"up"}"#,
                    rumqttc::QoS::AtLeastOnce,
                    true,
                )
                .await
                .unwrap();

            wait_for_custom_mapper_health(&config, "mytest")
                .await
                .expect("health check should succeed");

            // Clean up retained message
            broker
                .publish_with_opts(
                    "te/device/main/service/tedge-mapper-mytest/status/health",
                    "",
                    rumqttc::QoS::AtLeastOnce,
                    true,
                )
                .await
                .unwrap();
        }

        #[tokio::test]
        async fn succeeds_for_bridge_mapper_when_both_health_topics_arrive() {
            let broker = mqtt_tests::test_mqtt_broker();
            let ttd = TempTedgeDir::new();
            // Create bridge/ dir so the check knows a bridge is expected
            ttd.dir("mappers").dir("bridgetest").dir("bridge");
            let config = config_pointing_at_broker(broker.port, &ttd);

            broker
                .publish_with_opts(
                    "te/device/main/service/tedge-mapper-bridgetest/status/health",
                    r#"{"status":"up"}"#,
                    rumqttc::QoS::AtLeastOnce,
                    true,
                )
                .await
                .unwrap();
            broker
                .publish_with_opts(
                    "te/device/main/service/tedge-mapper-bridge-bridgetest/status/health",
                    r#"{"status":"up"}"#,
                    rumqttc::QoS::AtLeastOnce,
                    true,
                )
                .await
                .unwrap();

            wait_for_custom_mapper_health(&config, "bridgetest")
                .await
                .expect("health check should succeed");

            for topic in [
                "te/device/main/service/tedge-mapper-bridgetest/status/health",
                "te/device/main/service/tedge-mapper-bridge-bridgetest/status/health",
            ] {
                broker
                    .publish_with_opts(topic, "", rumqttc::QoS::AtLeastOnce, true)
                    .await
                    .unwrap();
            }
        }

        #[tokio::test]
        async fn bridge_health_arriving_after_mapper_exercises_phase2_loop() {
            let broker = mqtt_tests::test_mqtt_broker();
            let ttd = TempTedgeDir::new();
            ttd.dir("mappers").dir("ph2test").dir("bridge");
            let config = config_pointing_at_broker(broker.port, &ttd);

            // Mapper health is retained so Phase 1 resolves immediately.
            // Bridge health is NOT pre-published; a background task delivers it
            // after a short delay so that Phase 2 must actually poll the event loop.
            broker
                .publish_with_opts(
                    "te/device/main/service/tedge-mapper-ph2test/status/health",
                    r#"{"status":"up"}"#,
                    rumqttc::QoS::AtLeastOnce,
                    true,
                )
                .await
                .unwrap();

            tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                mqtt_tests::test_mqtt_broker()
                    .publish(
                        "te/device/main/service/tedge-mapper-bridge-ph2test/status/health",
                        r#"{"status":"up"}"#,
                    )
                    .await
                    .unwrap();
            });

            wait_for_custom_mapper_health(&config, "ph2test")
                .await
                .expect("health check should succeed");

            broker
                .publish_with_opts(
                    "te/device/main/service/tedge-mapper-ph2test/status/health",
                    "",
                    rumqttc::QoS::AtLeastOnce,
                    true,
                )
                .await
                .unwrap();
        }

        #[tokio::test]
        async fn an_unusable_mqtt_client_config_is_a_setup_error() {
            let ttd = TempTedgeDir::new();
            let config = TEdgeConfig::load_toml_str_with_root_dir(
                ttd.path(),
                "mqtt.client.auth.ca_file = \"/nonexistent/ca.pem\"",
            );

            let err = wait_for_custom_mapper_health(&config, "mytest")
                .await
                .expect_err("the MQTT client config cannot be built");

            assert!(
                matches!(err, super::super::CustomMapperCheckError::Setup(_)),
                "{err:?}"
            );
            assert_eq!(err.exit_code(), 1);
        }

        fn config_pointing_at_broker(port: u16, ttd: &TempTedgeDir) -> TEdgeConfig {
            TEdgeConfig::load_toml_str_with_root_dir(
                ttd.path(),
                &format!("mqtt.client.port = {port}"),
            )
        }
    }
}
