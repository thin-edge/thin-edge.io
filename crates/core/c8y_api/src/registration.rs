//! Device onboarding endpoints of Cumulocity
//!
//! * the device registration page of the Device Management application,
//! * the tenant `loginOptions` query, whose `self` link reveals
//!   the tenant's canonical domain (its MQTT endpoint),
//! * the check of issued username/password device credentials.
//!
//! These functions perform one exchange each and leave polling,
//! retries and reporting to the caller.

use crate::http_proxy::c8y_credentials_toml;
use reqwest::StatusCode;
use tedge_config::models::HostPort;
use tedge_config::models::HTTPS_PORT;
use url::form_urlencoded;
use url::Url;
use zeroize::Zeroizing;

/// The device registration page, pre-filled with the device id
/// and, for a certificate registration, the one-time password.
///
/// The one-time password parameter is only added for the Cumulocity CA flow:
/// `Some("")` keeps a secret password out of the URL while still
/// highlighting the field to fill in; `None` omits the parameter altogether
pub fn device_registration_url(
    c8y_url: &HostPort<HTTPS_PORT>,
    device_id: &str,
    one_time_password: Option<&str>,
) -> String {
    let host = c8y_url.host();
    let port = c8y_url.port().0;
    let authority = if port == HTTPS_PORT {
        host.to_string()
    } else {
        format!("{host}:{port}")
    };
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("externalId", device_id);
    if let Some(password) = one_time_password {
        query.append_pair("one-time-password", password);
    }
    let query = query.finish();
    format!("https://{authority}/apps/devicemanagement/index.html#/deviceregistration?{query}")
}

#[derive(thiserror::Error, Debug)]
pub enum LoginOptionsError {
    #[error(transparent)]
    Request(#[from] reqwest::Error),

    #[error("The URL may not be correct, or may point to a non-Cumulocity instance")]
    UnexpectedStatus(#[source] reqwest::Error),

    #[error("No self link in the loginOptions response")]
    NoSelfLink,

    #[error("Invalid self link in the loginOptions response: {0}")]
    InvalidSelfLink(String),
}

/// Query the tenant's login options to discover its canonical domain.
///
/// The `self` link of the response points at the tenant's canonical domain,
/// which is the MQTT endpoint when the tenant is served
/// through a separate HTTP domain (e.g. behind an enterprise gateway).
///
/// `http_url` is the platform's HTTP base URL, e.g. `https://<host>`.
pub async fn discover_tenant_domain(
    client: &reqwest::Client,
    http_url: &str,
) -> Result<String, LoginOptionsError> {
    let response: serde_json::Value = client
        .get(format!("{http_url}/tenant/loginOptions"))
        .send()
        .await?
        .error_for_status()
        .map_err(LoginOptionsError::UnexpectedStatus)?
        .json()
        .await?;
    let self_link = response
        .get("self")
        .and_then(|v| v.as_str())
        .ok_or(LoginOptionsError::NoSelfLink)?;
    Url::parse(self_link)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .ok_or_else(|| LoginOptionsError::InvalidSelfLink(self_link.to_owned()))
}

/// The permanent device credentials issued by the platform (out of band)
pub struct DeviceCredentials {
    /// `<tenant-id>/<username>`, as expected by the Cumulocity MQTT/HTTP endpoints
    pub username: String,
    /// Zeroed on drop
    pub password: Zeroizing<String>,
}

impl DeviceCredentials {
    /// The content of a credentials file the mappers read (`[c8y]` section)
    pub fn to_credentials_file(&self) -> Result<Zeroizing<String>, toml::ser::Error> {
        c8y_credentials_toml(&self.username, &self.password).map(Zeroizing::new)
    }
}

impl std::fmt::Debug for DeviceCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// The outcome of checking issued credentials against the platform
#[derive(Debug, PartialEq, Eq)]
pub enum CredentialsCheck {
    Verified,
    /// The platform rejected the credentials (HTTP 401)
    Rejected,
    /// The platform answered with an unexpected status
    UnexpectedStatus(StatusCode),
}

/// Check issued device credentials with an authenticated no-op request
/// (`GET /user/currentUser`); a request that does not reach the platform is an error
pub async fn verify_device_credentials(
    client: &reqwest::Client,
    base_url: &str,
    credentials: &DeviceCredentials,
) -> Result<CredentialsCheck, reqwest::Error> {
    let response = client
        .get(format!("{base_url}/user/currentUser"))
        .basic_auth(&credentials.username, Some(credentials.password.as_str()))
        .send()
        .await?;
    Ok(match response.status() {
        StatusCode::UNAUTHORIZED => CredentialsCheck::Rejected,
        status if status.is_success() => CredentialsCheck::Verified,
        status => CredentialsCheck::UnexpectedStatus(status),
    })
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn registration_url_is_built_from_the_c8y_host() {
        let c8y_url = HostPort::<HTTPS_PORT>::try_from("example.cumulocity.com").unwrap();
        assert_eq!(
            device_registration_url(&c8y_url, "my-device", Some("s3cr3t")),
            "https://example.cumulocity.com/apps/devicemanagement/index.html#/deviceregistration?externalId=my-device&one-time-password=s3cr3t"
        );
    }

    #[test]
    fn registration_url_keeps_a_non_default_port() {
        let c8y_url = HostPort::<HTTPS_PORT>::try_from("example.cumulocity.com:8443").unwrap();
        assert_eq!(
            device_registration_url(&c8y_url, "my-device", Some("s3cr3t")),
            "https://example.cumulocity.com:8443/apps/devicemanagement/index.html#/deviceregistration?externalId=my-device&one-time-password=s3cr3t"
        );
    }

    #[test]
    fn registration_url_escapes_the_device_id_and_password() {
        let c8y_url = HostPort::<HTTPS_PORT>::try_from("example.cumulocity.com").unwrap();
        assert_eq!(
            device_registration_url(&c8y_url, "my device/01", Some("a&b=c d")),
            "https://example.cumulocity.com/apps/devicemanagement/index.html#/deviceregistration?externalId=my+device%2F01&one-time-password=a%26b%3Dc+d"
        );
    }

    #[test]
    fn registration_url_without_a_one_time_password_omits_the_parameter() {
        let c8y_url = HostPort::<HTTPS_PORT>::try_from("example.cumulocity.com:443").unwrap();
        assert_eq!(
            device_registration_url(&c8y_url, "dev 01", None),
            "https://example.cumulocity.com/apps/devicemanagement/index.html#/deviceregistration?externalId=dev+01"
        );
        assert_eq!(
            device_registration_url(&c8y_url, "dev", Some("")),
            "https://example.cumulocity.com/apps/devicemanagement/index.html#/deviceregistration?externalId=dev&one-time-password="
        );
    }

    #[tokio::test]
    async fn tenant_domain_is_discovered_from_the_login_options_self_link() {
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", "/tenant/loginOptions")
            .with_status(200)
            .with_body(r#"{"self": "https://t1234.eu-latest.cumulocity.com/tenant/loginOptions"}"#)
            .create_async()
            .await;
        let host = discover_tenant_domain(&reqwest::Client::new(), &server.url())
            .await
            .unwrap();
        assert_eq!(host, "t1234.eu-latest.cumulocity.com");
    }

    #[tokio::test]
    async fn non_cumulocity_endpoints_fail_discovery_with_guidance() {
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", "/tenant/loginOptions")
            .with_status(404)
            .create_async()
            .await;
        let err = discover_tenant_domain(&reqwest::Client::new(), &server.url())
            .await
            .unwrap_err();
        assert!(
            matches!(err, LoginOptionsError::UnexpectedStatus(_)),
            "{err}"
        );
    }

    #[test]
    fn credentials_file_is_valid_toml_with_special_characters() {
        let credentials = DeviceCredentials {
            username: "t1234/device_test".into(),
            password: Zeroizing::new("pa\"ss\\word\n".into()),
        };
        let content = credentials.to_credentials_file().unwrap();
        let parsed: toml::Value = toml::from_str(&content).unwrap();
        assert_eq!(
            parsed["c8y"]["password"].as_str().unwrap(),
            "pa\"ss\\word\n"
        );
        assert_eq!(
            parsed["c8y"]["username"].as_str().unwrap(),
            "t1234/device_test"
        );
    }

    #[tokio::test]
    async fn issued_credentials_are_verified_against_the_platform() {
        let credentials = DeviceCredentials {
            username: "t1234/device_demo01".into(),
            password: Zeroizing::new("pw".into()),
        };
        let mut server = mockito::Server::new_async().await;
        let client = reqwest::Client::new();
        for (status, expected) in [
            (200, CredentialsCheck::Verified),
            (401, CredentialsCheck::Rejected),
            (
                503,
                CredentialsCheck::UnexpectedStatus(StatusCode::SERVICE_UNAVAILABLE),
            ),
        ] {
            let mock = server
                .mock("GET", "/user/currentUser")
                .with_status(status)
                .create_async()
                .await;
            let check = verify_device_credentials(&client, &server.url(), &credentials)
                .await
                .unwrap();
            assert_eq!(check, expected);
            mock.remove_async().await;
        }
    }
}
