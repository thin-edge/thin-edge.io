//! Storing Cumulocity username/password device credentials
//! where the mapper reads them.
//!
//! The exchanges themselves are [`c8y_api::registration`]'s.

use super::create_parent_dir;
use anyhow::Context;
use c8y_api::registration::DeviceCredentials;
use camino::Utf8Path;
use certificate::CloudHttpConfig;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// The per-request timeout of the registration exchanges
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The HTTP client of the registration exchanges
pub(super) fn client(http_config: &CloudHttpConfig) -> reqwest::Result<reqwest::Client> {
    http_config
        .client_builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
}

/// Store the credentials with mode 600, owned by tedge:tedge where possible
pub async fn store_credentials(
    path: &Utf8Path,
    credentials: &DeviceCredentials,
) -> anyhow::Result<()> {
    // the serialized form carries the password too: zeroed on drop
    let content = credentials
        .to_credentials_file()
        .context("Failed to serialize the credentials")?;
    create_parent_dir(path).await?;
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options
        .open(path)
        .await
        .with_context(|| format!("Failed to create the credentials file at {path}"))?;
    file.write_all(content.as_bytes()).await?;
    file.flush().await?;

    if let Err(err) = tedge_utils::file::change_user_and_group(path, "tedge", "tedge").await {
        eprintln!("Warning: could not change the owner of {path} to tedge:tedge ({err})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use c8y_api::http_proxy::read_c8y_credentials;
    use certificate::Zeroizing;

    #[tokio::test]
    async fn stored_credentials_are_private_and_readable_back() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Utf8Path::from_path(tmp.path())
            .unwrap()
            .join("credentials.toml");
        let credentials = DeviceCredentials {
            username: "t1234/device_demo01".into(),
            password: Zeroizing::new("pw".into()),
        };
        store_credentials(&path, &credentials).await.unwrap();

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            read_c8y_credentials(&path).unwrap(),
            ("t1234/device_demo01".to_owned(), "pw".to_owned())
        );
    }
}
