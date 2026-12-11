use certificate::CertificateError;
use certificate::PemCertificate;

/// Returns the subject common name of the PEM certificate at `cert_path`
///
/// Like tedge_config, a missing certificate is an error that says how to
/// create one, so a device id can't be read before `tedge cert create` runs.
pub fn certificate_common_name(cert_path: &str) -> Result<Option<String>, String> {
    let cert = match PemCertificate::from_pem_file(cert_path) {
        Ok(cert) => cert,
        Err(CertificateError::IoError { error, .. })
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            return Err(MISSING_CERTIFICATE.to_owned())
        }
        Err(e) => return Err(e.to_string()),
    };
    cert.subject_common_name()
        .map(Some)
        .map_err(|e| e.to_string())
}

/// The message tedge_config gives for a device id without a certificate
const MISSING_CERTIFICATE: &str = "The device id is read from the device certificate. \
    To set 'device.id' to some <id>, you can use `tedge cert create --device-id <id>`.";

#[cfg(test)]
mod tests {
    use super::*;
    use tedge_test_utils::fs::TempTedgeDir;

    #[test]
    fn a_certificate_path_that_cannot_be_opened_is_an_error() {
        let dir = TempTedgeDir::new();
        dir.file("not-a-dir");
        let cert_path = dir.path().join("not-a-dir/cert.pem");

        assert!(certificate_common_name(cert_path.as_str()).is_err());
    }

    #[test]
    fn a_missing_certificate_is_an_error_suggesting_tedge_cert_create() {
        let dir = TempTedgeDir::new();
        let cert_path = dir.path().join("cert.pem");

        let err = certificate_common_name(cert_path.as_str()).unwrap_err();

        assert!(
            err.contains("tedge cert create --device-id <id>"),
            "error should say how to create a certificate: {err}"
        );
    }
}
