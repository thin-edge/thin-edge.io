//! The built-in Cumulocity registration methods:
//! `c8y-ca`, `self-signed` and `basic-preregistered`

use super::basic;
use super::create_parent_dir;
use super::env;
use super::method;
use super::REGISTRATION_TIMEOUT;
use crate::cli::bootstrap::command::missing_device_id_error;
use crate::cli::bootstrap::command::BootstrapCommand;
use crate::cli::bootstrap::descriptor::input_value;
use crate::cli::bootstrap::mapper_toml::instance_cert_path;
use crate::cli::bootstrap::mapper_toml::instance_credentials_path;
use crate::cli::bootstrap::mapper_toml::instance_csr_path;
use crate::cli::bootstrap::mapper_toml::MapperToml;
use crate::cli::bootstrap::resolve::RegistrationMethod;
use crate::cli::bootstrap::settings::key;
use crate::cli::bootstrap::settings::KeyValue;
use crate::cli::bootstrap::tls::tls_trust_error;
use crate::cli::certificate::c8y::DownloadCertCmd;
use crate::cli::certificate::certificate_owner;
use crate::cli::certificate::create_csr::Key;
use crate::cli::certificate::csr_template;
use crate::cli::certificate::DownloadCertCli;
use crate::cli::certificate::TEdgeCertCli;
use crate::cli::certificate::UploadCertCli;
use crate::cli::common::Cloud;
use crate::cli::common::CloudArg;
use crate::command::BuildCommand;
use crate::command::Command;
use crate::log::MaybeFancy;
use anyhow::anyhow;
use c8y_api::http_proxy::read_c8y_credentials;
use c8y_api::registration;
use c8y_api::registration::DeviceCredentials;
use camino::Utf8Path;
use camino::Utf8PathBuf;
use certificate::Zeroizing;
use std::time::Duration;
use tedge_config::models::HostPort;
use tedge_config::models::HTTPS_PORT;
use tedge_config::tedge_toml::models::auth_method::AuthMethod;
use tedge_config::tedge_toml::CloudConfig;
use tedge_config::TEdgeConfig;

/// How often a pending c8y-ca registration is polled
const CA_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Where a Cumulocity instance keeps its basic-auth state:
/// the default instance and profiles in the tedge config,
/// custom-named instances in their mapper.toml
struct BasicAuthTarget {
    credentials_path: Utf8PathBuf,
    /// The device id already configured for the instance
    configured_device_id: Option<String>,
    /// The platform's HTTP host, when resolvable from the configuration
    http_host: Option<HostPort<HTTPS_PORT>>,
    /// The credentials path is bootstrap's choice and must be persisted
    /// (false when the user configured `c8y.credentials_path` explicitly)
    persist_credentials_path: bool,
}

impl BootstrapCommand {
    /// Register with one of the built-in Cumulocity methods
    pub(in crate::cli::bootstrap) async fn register_builtin(
        &self,
        config: TEdgeConfig,
    ) -> Result<(), MaybeFancy<anyhow::Error>> {
        // The certificate methods need the cloud: defer obtaining the
        // certificate, but persist the device identity - it is local
        // configuration, and the staged services need it.
        // The basic-preregistered method handles offline itself (its auth
        // switch and credentials path are local configuration too)
        // A certificate method on an instance switched to basic auth
        // (e.g. by an earlier basic-preregistered run) switches it back:
        // the auth method is local configuration, so this applies offline too
        let auth_switch = self.certificate_auth_switch(&config);
        if self.offline && !matches!(self.register, RegistrationMethod::BasicPreregistered) {
            self.ui.line(
                "offline: registration deferred - \
                 re-run this command once the device is online",
            );
            let mut updates: Vec<KeyValue> = auth_switch.into_iter().collect();
            if let Some(device_id) = &self.device_id {
                updates.push(KeyValue::new(key::DEVICE_ID, device_id));
            }
            if !updates.is_empty() {
                self.apply_instance_updates(&updates).await?;
            }
            return Ok(());
        }

        match self.register {
            RegistrationMethod::C8yCa => match self.custom_mapper_name() {
                Some(name) => self.register_c8y_ca_named(name, &config).await?,
                None => self.register_c8y_ca(config).await?,
            },
            RegistrationMethod::SelfSigned => self.register_self_signed(config).await?,
            RegistrationMethod::BasicPreregistered => {
                return self.register_basic_preregistered(&config).await
            }
            RegistrationMethod::Hook { .. } => unreachable!("hook methods never reach here"),
        }
        if let Some(update) = auth_switch {
            self.apply_instance_updates(&[update]).await?;
        }
        Ok(())
    }

    /// The auth method update a certificate method makes on the default
    /// instance or a profile that is configured for basic auth
    /// (custom-named instances set their auth method themselves)
    fn certificate_auth_switch(&self, config: &TEdgeConfig) -> Option<KeyValue> {
        if self.custom_mapper_name().is_some()
            || !matches!(
                self.register,
                RegistrationMethod::C8yCa | RegistrationMethod::SelfSigned
            )
        {
            return None;
        }
        let auth_method = self.read_instance_setting(config, key::AUTH_METHOD)?;
        (auth_method == AuthMethod::Basic.to_string())
            .then(|| KeyValue::new(key::AUTH_METHOD, AuthMethod::Certificate.to_string()))
    }

    /// The device certificate of a built-in cloud instance.
    ///
    /// On a dry run a not-yet-created profile cannot be resolved
    /// (the configure step did not persist it): `None`, with a note
    fn builtin_cert_path(
        &self,
        config: &TEdgeConfig,
    ) -> Result<Option<Utf8PathBuf>, MaybeFancy<anyhow::Error>> {
        match config.device_cert_path(Some(&self.cloud)) {
            Ok(path) => Ok(Some(path.into())),
            Err(_) if self.dry_run => {
                self.ui
                    .line("would register once the configure step has created the profile");
                Ok(None)
            }
            Err(err) => Err(anyhow::Error::new(err).into()),
        }
    }

    /// Request a certificate from the Cumulocity CA for the default
    /// instance or a profile, via the existing `tedge cert download c8y`
    async fn register_c8y_ca(&self, config: TEdgeConfig) -> Result<(), MaybeFancy<anyhow::Error>> {
        let Some(cert_path) = self.builtin_cert_path(&config)? else {
            return Ok(());
        };
        if cert_path.exists() {
            self.detail(&format!(
                "certificate already present at {cert_path}, skipping"
            ));
            return Ok(());
        }
        if self.dry_run {
            self.ui.line(&format!(
                "would request a certificate from the Cumulocity CA (stored at {cert_path})"
            ));
            return Ok(());
        }
        create_parent_dir(&cert_path).await?;
        // Resolved here rather than left to the cert download,
        // which would otherwise prompt for it on stdin:
        // no prompting once the pipeline has started
        let device_id = match &self.device_id {
            Some(device_id) => {
                // The request waits for an operator and may be interrupted:
                // once the certificate is there, the id is read from it,
                // but until then a re-run without --device-id needs this one
                self.apply_instance_updates(&[KeyValue::new(key::DEVICE_ID, device_id)])
                    .await?;
                device_id.clone()
            }
            None => self
                .c8y_config(&config)?
                .device
                .id()
                .map_err(|_| missing_device_id_error(method::CA))?,
        };
        let cert_cli = TEdgeCertCli::Download(DownloadCertCli::C8y {
            id: device_id,
            one_time_password: self
                .one_time_password
                .value()
                .unwrap_or_default()
                .to_owned(),
            show_one_time_password: self.one_time_password.generated().is_some(),
            prompt: false,
            no_registration_url: false,
            profile: self.profile().cloned(),
            csr_path: None,
            url: None,
            retry_every: CA_POLL_INTERVAL,
            max_timeout: REGISTRATION_TIMEOUT,
        });
        let cmd = cert_cli
            .build_command(&config)
            .await
            .map_err(|e| anyhow!(e))?;
        cmd.execute(config).await
    }

    /// Cumulocity CA registration for a custom-named c8y instance.
    ///
    /// Each Cumulocity instance needs its own CA-signed public certificate
    /// (each tenant's CA signs its own), stored under the instance's mapper
    /// directory; the private key is shared with the default instance.
    async fn register_c8y_ca_named(
        &self,
        name: &str,
        config: &TEdgeConfig,
    ) -> Result<(), MaybeFancy<anyhow::Error>> {
        let mapper_dir = self.mapper_dir(name);
        let cert_path = instance_cert_path(&mapper_dir);
        let key_path: Utf8PathBuf = config
            .device_key_path(None::<&Cloud>)
            .map_err(anyhow::Error::new)?
            .into();

        if cert_path.exists() {
            self.detail(&format!(
                "certificate already present at {cert_path}, skipping"
            ));
        } else if self.dry_run {
            self.ui.line(&format!(
                "would request a certificate from the Cumulocity CA, \
                 stored at {cert_path} (using the shared device key)"
            ));
        } else {
            create_parent_dir(&cert_path).await?;
            let c8y_url = self.named_instance_c8y_url(name).await?;
            // Resolved here rather than left to the cert download,
            // which would otherwise prompt for it on stdin
            let device_id = match &self.device_id {
                Some(device_id) => device_id.clone(),
                None => MapperToml::load_or_empty(&self.mapper_config_path(name))
                    .await
                    .device_id()
                    .map(str::to_owned)
                    .ok_or_else(|| missing_device_id_error(method::CA))?,
            };
            // The same key resolution as `tedge cert download c8y`:
            // the HSM-backed key when cryptoki is configured,
            // else the shared private key file
            let key = match config.device.cryptoki_config(None::<&dyn CloudConfig>)? {
                Some(cryptoki) => Key::Cryptoki(cryptoki),
                None => Key::Local(key_path.clone()),
            };
            let (user, group) = certificate_owner(config);
            let cmd = DownloadCertCmd {
                device_id,
                one_time_password: self
                    .one_time_password
                    .value()
                    .unwrap_or_default()
                    .to_owned(),
                show_one_time_password: self.one_time_password.generated().is_some(),
                prompt: false,
                show_registration_url: true,
                c8y_url,
                root_certs: config.cloud_root_certs().await?,
                cert_path: cert_path.clone(),
                key,
                csr_path: instance_csr_path(&mapper_dir),
                generate_csr: true,
                retry_every: CA_POLL_INTERVAL,
                max_timeout: REGISTRATION_TIMEOUT,
                csr_template: csr_template(config),
                user,
                group,
                cloud: None,
            };
            let fresh = self.load_config().await?;
            cmd.execute(fresh).await?;
        }

        // Point the instance at certificate auth and its own certificate
        self.apply_instance_updates(&[
            KeyValue::new(key::AUTH_METHOD, AuthMethod::Certificate.to_string()),
            KeyValue::new(key::DEVICE_CERT_PATH, cert_path.to_string()),
            KeyValue::new(key::DEVICE_KEY_PATH, key_path.to_string()),
        ])
        .await?;
        Ok(())
    }

    /// Create a self-signed certificate and upload it using user credentials
    ///
    /// The Cumulocity user credentials are the method's declared inputs
    /// (`$C8Y_USER` / `$C8Y_PASSWORD`): collected by the wizard or taken
    /// from the environment; otherwise the upload step prompts for them.
    async fn register_self_signed(
        &self,
        config: TEdgeConfig,
    ) -> Result<(), MaybeFancy<anyhow::Error>> {
        if self.custom_mapper_name().is_some() {
            return Err(anyhow!(
                "--register {} is not supported for custom-named instances; \
                 use {}, {}, or a register hook",
                method::SELF_SIGNED,
                method::CA,
                method::BASIC_PREREGISTERED
            )
            .into());
        }
        let Some(cert_path) = self.builtin_cert_path(&config)? else {
            return Ok(());
        };
        if cert_path.exists() {
            self.detail(&format!(
                "certificate already present at {cert_path}, skipping"
            ));
            return Ok(());
        }
        if self.dry_run {
            self.ui.line(&format!(
                "would create a self-signed certificate and upload it to Cumulocity \
                 (requires {}/{} or an interactive prompt)",
                env::USER,
                env::PASSWORD
            ));
            return Ok(());
        }
        create_parent_dir(&cert_path).await?;

        let create_cli = TEdgeCertCli::Create {
            id: self.device_id.clone(),
            cloud: Some(CloudArg::C8y {
                profile: self.profile().cloned(),
            }),
        };
        let cmd = create_cli
            .build_command(&config)
            .await
            .map_err(|e| anyhow!(e))?;
        cmd.execute(config).await?;

        let username = input_value(&self.hook_envs, env::USER).unwrap_or_default();
        let password = input_value(&self.hook_envs, env::PASSWORD)
            .or_else(|| input_value(&self.hook_envs, env::PASSWORD_DEPRECATED))
            .unwrap_or_default();
        let upload_cli = TEdgeCertCli::Upload(UploadCertCli::C8y {
            username,
            password,
            profile: self.profile().cloned(),
        });
        // Reload so the device id can be derived from the new certificate
        let config = self.load_config().await?;
        let cmd = upload_cli
            .build_command(&config)
            .await
            .map_err(|e| anyhow!(e))?;
        cmd.execute(config).await?;
        Ok(())
    }

    /// Where the `basic-preregistered` method stores this instance's credentials
    /// (which need not be the configured `credentials_path` yet:
    /// bootstrap moves the legacy default under the mapper's directory)
    pub(in crate::cli::bootstrap) async fn basic_auth_credentials_path(
        &self,
        config: &TEdgeConfig,
    ) -> anyhow::Result<Utf8PathBuf> {
        Ok(self.basic_auth_target(config).await?.credentials_path)
    }

    /// Where this instance keeps its basic-auth state
    async fn basic_auth_target(&self, config: &TEdgeConfig) -> anyhow::Result<BasicAuthTarget> {
        if let Some(name) = self.custom_mapper_name() {
            let mapper_toml = MapperToml::load_or_empty(&self.mapper_config_path(name)).await;
            // a credentials_path set in the mapper.toml (e.g. by the package
            // shipping the mapper) is honoured; the default is bootstrap's choice
            let configured = mapper_toml.get_str(key::CREDENTIALS_PATH).is_some();
            return Ok(BasicAuthTarget {
                credentials_path: mapper_toml.credentials_path(),
                configured_device_id: mapper_toml.device_id().map(str::to_owned),
                http_host: self.named_instance_c8y_url(name).await.ok(),
                persist_credentials_path: !configured,
            });
        }
        let c8y = self.c8y_config(config)?;
        // Store the credentials under the mapper's own directory
        // (following the custom-mapper convention) rather than the legacy
        // default of <config-dir>/credentials.toml —
        // unless the user explicitly configured c8y.credentials_path
        let configured: Utf8PathBuf = c8y.cloud_specific.credentials_path.clone().into();
        let legacy_default = self.config_dir.join("credentials.toml");
        let (credentials_path, persist_credentials_path) = if configured == legacy_default {
            let mapper_dir = self.mapper_dir(&self.cloud.mapper_dir_name());
            (instance_credentials_path(&mapper_dir), true)
        } else {
            (configured, false)
        };
        Ok(BasicAuthTarget {
            credentials_path,
            configured_device_id: c8y.device.id().ok(),
            http_host: c8y.cloud_specific.http.or_config_not_set().ok().cloned(),
            persist_credentials_path,
        })
    }

    /// Username/password (basic auth) registration with pre-registered credentials.
    ///
    /// Takes the credentials issued out of band (no cloud exchange,
    /// so this also works offline), stores them (mode 600), then switches the instance
    /// to basic auth, points it at the credentials, and persists the
    /// device id the credentials belong to — it cannot be derived from a
    /// certificate in this mode and is required as the MQTT client id
    async fn register_basic_preregistered(
        &self,
        config: &TEdgeConfig,
    ) -> Result<(), MaybeFancy<anyhow::Error>> {
        let target = self.basic_auth_target(config).await?;
        let path = &target.credentials_path;
        let effective_id = self
            .device_id
            .clone()
            .or_else(|| target.configured_device_id.clone());

        // the id the credentials were actually minted for
        let mut registered_device_id = None;
        if path.exists() {
            self.detail(&format!("credentials already present at {path}, skipping"));
            self.warn_credentials_mismatch(path, effective_id.as_deref());
        } else if self.dry_run {
            self.ui.line(&format!(
                "would store device credentials (basic auth) at {path}"
            ));
        } else {
            let (username, password) = self.credential_inputs(
                method::BASIC_PREREGISTERED,
                "the issued device credentials",
                env::DEVICE_USER,
                env::DEVICE_PASSWORD,
            )?;
            let credentials = DeviceCredentials { username, password };
            let device_id = self.resolve_preregistered_device_id(
                &credentials,
                target.configured_device_id.as_deref(),
            )?;
            match (&target.http_host, self.offline) {
                (_, true) => self.detail("offline: skipping the credentials verification"),
                (Some(host), false) => {
                    self.verify_device_credentials(config, host, &credentials)
                        .await?
                }
                (None, false) => {}
            }
            basic::store_credentials(path, &credentials).await?;
            self.ui.line(&format!("credentials stored at {path}"));
            registered_device_id = Some(device_id);
        }

        let mut updates = vec![KeyValue::new(
            key::AUTH_METHOD,
            AuthMethod::Basic.to_string(),
        )];
        if target.persist_credentials_path {
            updates.push(KeyValue::new(key::CREDENTIALS_PATH, path.to_string()));
        }
        if let Some(device_id) = registered_device_id.or_else(|| self.device_id.clone()) {
            updates.push(KeyValue::new(key::DEVICE_ID, device_id));
        }
        self.apply_instance_updates(&updates).await?;
        Ok(())
    }

    /// Verify the pre-registered credentials against the platform,
    /// so a typo fails at bootstrap time instead of surfacing as an
    /// opaque MQTT NotAuthorized at the connect step.
    /// An unreachable platform only warns - connect is the backstop;
    /// an untrusted one is an error, as every later exchange fails the same way
    async fn verify_device_credentials(
        &self,
        config: &TEdgeConfig,
        http_host: &HostPort<HTTPS_PORT>,
        credentials: &DeviceCredentials,
    ) -> Result<(), MaybeFancy<anyhow::Error>> {
        let client =
            basic::client(&config.cloud_root_certs().await?).map_err(anyhow::Error::new)?;
        let base_url = format!("https://{http_host}");
        let unverifiable =
            match registration::verify_device_credentials(&client, &base_url, credentials).await {
                Ok(registration::CredentialsCheck::Verified) => {
                    self.detail("verified the device credentials against the platform");
                    return Ok(());
                }
                Ok(registration::CredentialsCheck::Rejected) => {
                    return Err(anyhow!(
                        "The pre-registered device credentials were rejected by {http_host}. \
                     Check the username and password (and that the device user is enabled)"
                    )
                    .into())
                }
                Ok(registration::CredentialsCheck::UnexpectedStatus(status)) => {
                    format!("HTTP {status} from {http_host}")
                }
                Err(err) => {
                    let trust_store = self.trust_store(config).await;
                    match tls_trust_error(&err, &http_host.host().to_string(), &trust_store) {
                        Some(err) => return Err(err.into()),
                        None => err.to_string(),
                    }
                }
            };
        self.ui.line(&format!(
            "Warning: could not verify the device credentials ({unverifiable}); \
             the connect step will verify them"
        ));
        Ok(())
    }

    /// A method's username and password inputs, both required;
    /// the password buffer is zeroed on drop
    pub(super) fn credential_inputs(
        &self,
        method: &str,
        what: &str,
        user_env: &str,
        password_env: &str,
    ) -> anyhow::Result<(String, Zeroizing<String>)> {
        match (
            input_value(&self.hook_envs, user_env),
            input_value(&self.hook_envs, password_env),
        ) {
            (Some(user), Some(password)) => Ok((user, Zeroizing::new(password))),
            _ => Err(anyhow!(
                "The {method} registration method requires {what}: \
                 set the {user_env} and {password_env} environment variables"
            )),
        }
    }

    /// The MQTT client id must match the device the credentials belong to:
    /// see [`preregistered_device_id`]; a conflicting id
    /// is warned about (the cloud will refuse it)
    fn resolve_preregistered_device_id(
        &self,
        credentials: &DeviceCredentials,
        configured_device_id: Option<&str>,
    ) -> anyhow::Result<String> {
        let (device_id, conflict) = preregistered_device_id(
            self.device_id.as_deref(),
            configured_device_id,
            &credentials.username,
        )?;
        if let Some(derived) = conflict {
            self.ui.line(&format!(
                "Warning: the credentials belong to \"{derived}\" but the \
                 device id is \"{device_id}\"; the cloud will refuse the connection"
            ));
        }
        Ok(device_id)
    }

    /// Warn when the stored basic-auth credentials belong to a different
    /// device id than the one this run will connect with.
    ///
    /// A Cumulocity device user may only connect as its own device,
    /// so the mismatch otherwise surfaces later as an opaque
    /// MQTT `NotAuthorized` at the connect step.
    /// The comparison relies on the platform's `device_<id>` username
    /// convention; credentials that do not follow it are left alone
    fn warn_credentials_mismatch(&self, credentials_path: &Utf8Path, device_id: Option<&str>) {
        let Some(device_id) = device_id else { return };
        let Some(credentials_id) = read_c8y_credentials(credentials_path)
            .ok()
            .and_then(|(username, _)| device_id_from_device_username(&username))
        else {
            return;
        };
        if credentials_id != device_id {
            self.ui.line(&format!(
                "Warning: the stored credentials belong to \"{credentials_id}\" \
                 but the device id is \"{device_id}\"; the cloud will refuse the \
                 connection - re-run with --re-register to obtain matching credentials"
            ));
        }
    }
}

/// The device id to register pre-registered credentials under:
/// the --device-id flag, else the id carried by the issued username's
/// `device_<id>` convention, else the instance's configured device id.
///
/// Also returns the id the username carries when it conflicts with the chosen one
fn preregistered_device_id(
    flag: Option<&str>,
    configured: Option<&str>,
    username: &str,
) -> anyhow::Result<(String, Option<String>)> {
    let derived = device_id_from_device_username(username);
    let device_id = flag
        .map(str::to_owned)
        .or_else(|| derived.clone())
        .or_else(|| configured.map(str::to_owned))
        .ok_or_else(|| {
            anyhow!(
                "Could not derive the device id from the username {username:?}, \
                 and no device id is configured; provide it with --device-id"
            )
        })?;
    let conflict = derived.filter(|derived| *derived != device_id);
    Ok((device_id, conflict))
}

/// The device id carried inside an issued Cumulocity device username
/// (`t<tenant-id>/device_<device-id>`), the platform's naming convention
fn device_id_from_device_username(username: &str) -> Option<String> {
    username
        .split('/')
        .nth(1)?
        .strip_prefix("device_")
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::bootstrap::command::test_support::Fixture;
    use crate::cli::bootstrap::mapper_toml::write_mapper_config;

    #[tokio::test]
    async fn a_certificate_method_switches_a_basic_auth_instance_back_to_certificates() {
        let fx = Fixture::new("[c8y]\nurl = \"example.cumulocity.com\"\nauth_method = \"basic\"\n")
            .await;
        let mut command = fx.command(Cloud::c8y(None));
        command.register = RegistrationMethod::C8yCa;
        // offline: the switch is local configuration, no cloud exchange needed
        command.offline = true;

        command.register_builtin(fx.config().await).await.unwrap();
        let config = fx.config().await;
        assert_eq!(
            crate::cli::bootstrap::command::read_config_string(&config, "c8y.auth_method")
                .as_deref(),
            Some("certificate")
        );

        // the pre-registered method leaves basic auth alone
        let basic = Fixture::new("[c8y]\nauth_method = \"basic\"\n").await;
        let mut command = basic.command(Cloud::c8y(None));
        command.register = RegistrationMethod::BasicPreregistered;
        assert!(command
            .certificate_auth_switch(&basic.config().await)
            .is_none());
    }

    #[tokio::test]
    async fn an_interrupted_certificate_request_keeps_the_device_id() {
        let fx = Fixture::new("[c8y]\nurl = \"example.cumulocity.com\"\n").await;
        // the private key cannot be created, so the request fails before reaching the cloud
        std::fs::create_dir_all(fx.config_dir.join("device-certs/tedge-private-key.pem")).unwrap();
        let mut command = fx.command(Cloud::c8y(None));
        command.register = RegistrationMethod::C8yCa;
        command.device_id = Some("demo01".into());

        assert!(command.register_builtin(fx.config().await).await.is_err());
        let config = fx.config().await;
        assert_eq!(config.device_id(None::<&Cloud>).unwrap(), "demo01");
    }

    #[tokio::test]
    async fn a_custom_instance_keeps_a_credentials_path_set_in_its_mapper_toml() {
        let fx = Fixture::new("").await;
        let path = MapperToml::path_for(&fx.config_dir, "c8y-second");
        write_mapper_config(
            &path,
            &[KeyValue::new(key::CREDENTIALS_PATH, "/etc/acme/creds.toml")],
        )
        .await
        .unwrap();
        let command = fx.command(Cloud::Custom("c8y-second".into()));

        let target = command.basic_auth_target(&fx.config().await).await.unwrap();
        assert_eq!(target.credentials_path, "/etc/acme/creds.toml");
        assert!(!target.persist_credentials_path);

        // without one, bootstrap picks (and persists) the instance default
        let command = fx.command(Cloud::Custom("c8y-third".into()));
        let target = command.basic_auth_target(&fx.config().await).await.unwrap();
        assert_eq!(
            target.credentials_path,
            fx.config_dir.join("mappers/c8y-third/credentials.toml")
        );
        assert!(target.persist_credentials_path);
    }

    #[test]
    fn device_id_follows_the_platform_username_convention() {
        assert_eq!(
            device_id_from_device_username("t1234/device_demo01").as_deref(),
            Some("demo01")
        );
        assert_eq!(device_id_from_device_username("t1234/device_"), None);
        assert_eq!(device_id_from_device_username("t1234/admin"), None);
        assert_eq!(device_id_from_device_username("device_demo01"), None);
    }

    #[test]
    fn preregistered_device_id_prefers_the_flag_then_the_username_then_the_config() {
        let id = |flag, configured, username| {
            preregistered_device_id(flag, configured, username).unwrap()
        };
        assert_eq!(
            id(Some("flag01"), Some("cfg01"), "t1/device_user01"),
            ("flag01".to_owned(), Some("user01".to_owned()))
        );
        assert_eq!(
            id(None, Some("cfg01"), "t1/device_user01"),
            ("user01".to_owned(), None)
        );
        // a username without the device_<id> convention falls back to the config
        assert_eq!(
            id(None, Some("cfg01"), "t1/someuser"),
            ("cfg01".to_owned(), None)
        );
        let err = preregistered_device_id(None, None, "t1/someuser").unwrap_err();
        assert!(err.to_string().contains("--device-id"), "{err}");
    }
}
