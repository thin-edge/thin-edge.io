//! Interfaces with the PKCS#11 dynamic module using cryptoki crate.
//!
//! # `p11tool` quirks
//!
//! As `p11tool` was used during development to inspect and manipulate PKCS #11 token and may be used by users for the
//! same purpose, below is a description of some `p11tool` quirks and why some information it should display is missing.
//!
//! These quirks were observed with p11tool 3.8.9.
//!
//! ## Listing full algorithm types of private keys
//!
//! When displaying objects on the token, like this:
//!
//! ```sh
//! $ p11tool --login --set-pin=123456 --list-all "pkcs11:token=token1"
//! Object 0:
//!     URL: pkcs11:model=SoftHSM%20v2;manufacturer=SoftHSM%20project;serial=c4d820e1042971ea;token=token1;id=%6A%6C%5A%EA%8C%04%91%5C%67%77%AA%E2%B1%67%C7%C0%56%4E%97%01;object=p11tool-ec256;type=public
//!     Type: Public key (EC/ECDSA-SECP256R1)
//!     Label: p11tool-ec256
//!     Flags: CKA_WRAP/UNWRAP;
//!     ID: 6a:6c:5a:ea:8c:04:91:5c:67:77:aa:e2:b1:67:c7:c0:56:4e:97:01
//!
//! Object 1:
//!     URL: pkcs11:model=SoftHSM%20v2;manufacturer=SoftHSM%20project;serial=c4d820e1042971ea;token=token1;id=%43%2F%58%39%E5%33%30%B2%F9%E0%99%6E%FD%92%32%03%98%E7%72%7A;object=ec521;type=private
//!     Type: Private key (EC/ECDSA)
//!     Label: ec521
//!     Flags: CKA_WRAP/UNWRAP; CKA_PRIVATE; CKA_NEVER_EXTRACTABLE; CKA_SENSITIVE;
//!     ID: 43:2f:58:39:e5:33:30:b2:f9:e0:99:6e:fd:92:32:03:98:e7:72:7a
//!
//! Object 2:
//!     URL: pkcs11:model=SoftHSM%20v2;manufacturer=SoftHSM%20project;serial=c4d820e1042971ea;token=token1;id=%BB%DD%35%F4%26%51%C8%E2%ED%E9%1E%21%4E%59%29%5F%C1%75%FB%21;object=rsa3072;type=private
//!     Type: Private key (RSA-3072)
//!     Label: rsa3072
//!     Flags: CKA_WRAP/UNWRAP; CKA_PRIVATE; CKA_NEVER_EXTRACTABLE; CKA_SENSITIVE;
//!     ID: bb:dd:35:f4:26:51:c8:e2:ed:e9:1e:21:4e:59:29:5f:c1:75:fb:21
//!
//! Object 3:
//!     URL: pkcs11:model=SoftHSM%20v2;manufacturer=SoftHSM%20project;serial=c4d820e1042971ea;token=token1;id=%6A%6C%5A%EA%8C%04%91%5C%67%77%AA%E2%B1%67%C7%C0%56%4E%97%01;object=p11tool-ec256;type=private
//!     Type: Private key (EC/ECDSA-SECP256R1)
//!     Label: p11tool-ec256
//!     Flags: CKA_WRAP/UNWRAP; CKA_PRIVATE; CKA_NEVER_EXTRACTABLE; CKA_SENSITIVE;
//!     ID: 6a:6c:5a:ea:8c:04:91:5c:67:77:aa:e2:b1:67:c7:c0:56:4e:97:01
//!
//! Object 4:
//!     URL: pkcs11:model=SoftHSM%20v2;manufacturer=SoftHSM%20project;serial=c4d820e1042971ea;token=token1;id=%EC%60%3C%DF%10%E7%54%7D%EE%27%EE%B9%99%8A%D6%B1%45%C3%73%B8;type=public
//!     Type: Public key (EC/ECDSA-SECP521R1)
//!     Label:
//!     Flags: CKA_WRAP/UNWRAP;
//!     ID: ec:60:3c:df:10:e7:54:7d:ee:27:ee:b9:99:8a:d6:b1:45:c3:73:b8
//! ```
//!
//! Things to note are:
//! - for full key algorithm type (EC/ECDSA-SECP256R1) to be displayed next to private keys
//!     - distinct keys/keypairs need to have unique ids (otherwise it gets confused and can display incorrect keytype)
//!     - for EC keys
//!         - there needs to be both private and public key objects (curve is read from pubkey object)
//!         - pubkey object needs to have the same ID as the privkey object
//!     - for RSA keys
//!         - only private key object itself needs to be present
//!
//! Reference:
//! - thin-edge: docs/src/references/hsm-support.md
//! - PKCS#11: <https://docs.oasis-open.org/pkcs11/pkcs11-base/v2.40/os/pkcs11-base-v2.40-os.html>

use anyhow::Context;
use asn1_rs::FromDer as _;
use asn1_rs::ToDer;
use camino::Utf8Path;
use camino::Utf8PathBuf;
use cryptoki::context::CInitializeArgs;
use cryptoki::context::CInitializeFlags;
use cryptoki::context::Pkcs11;
use cryptoki::error::Error;
use cryptoki::error::RvError;
use cryptoki::mechanism::Mechanism;
use cryptoki::object::Attribute;
use cryptoki::object::AttributeType;
use cryptoki::object::KeyType;
use cryptoki::object::ObjectClass;
use cryptoki::object::ObjectHandle;
use cryptoki::session::Session;
use cryptoki::session::UserType;
use cryptoki::slot::Slot;
use cryptoki::slot::SlotInfo;
use cryptoki::slot::TokenInfo;
use rsa::pkcs1::EncodeRsaPublicKey;
use rustls::sign::SigningKey;
use serde::Deserialize;
use serde::Serialize;
use std::num::NonZeroU16;
use tracing::debug;
use tracing::error;
use tracing::instrument;
use tracing::trace;
use tracing::warn;

use std::fmt::Debug;
use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

pub use cryptoki::types::AuthPin;

use crate::service;
use crate::service::ChangePinRequest;
use crate::service::ChangePinResponse;
use crate::service::ChooseSchemeRequest;
use crate::service::ChooseSchemeResponse;
use crate::service::CreateKeyRequest;
use crate::service::CreateKeyResponse;
use crate::service::DeleteKeyRequest;
use crate::service::DeleteKeyResponse;
use crate::service::InitTokenRequest;
use crate::service::InitTokenResponse;
use crate::service::KeyDetails;
use crate::service::ListKeysRequest;
use crate::service::ListKeysResponse;
use crate::service::ListTokensResponse;
use crate::service::SecretString;
use crate::service::SignRequestWithSigScheme;
use crate::service::SignResponse;
use crate::service::TedgeP11Service;
use crate::service::TokenDetails;

mod signing;
pub use signing::Pkcs11Signer;
pub use signing::SigScheme;

pub mod uri;

/// Parameters used when opening a session.
#[derive(Debug, Clone)]
pub struct SessionParams {
    /// URI identifying the token to which we want to open the session.
    pub(crate) uri: Option<String>,
    /// User PIN value when logging in to the token.
    pub(crate) pin: Option<SecretString>,
    /// How the configured URI is combined with the request URI (see [`Cryptoki::request_uri`]).
    pub(crate) scope: ConfigUriScope,
}

/// How the configured `device.cryptoki.uri` is combined with the URI of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigUriScope {
    /// The configured attributes take precedence over the requested ones.
    ///
    /// Used for signing, so the server only signs with the configured key.
    Override,
    /// The request must stay within the configured URI.
    ///
    /// Used for requests where we want to use request URI if available, but
    /// still apply some restictions based on the configured URI. For example,
    /// reading a public key and management commands (create/delete key, change
    /// PIN). The configured URI only fills in attributes missing from the
    /// request URI. It is an error if the two disagree on any attribute, or if
    /// the configured URI selects a key and the request doesn't select that
    /// key.
    Restrict,
    /// The configured URI is not used.
    ///
    /// Used for requests where we don't mutate the token and want to operate on
    /// the exact object the caller asks for, e.g listing keys or tokens
    Ignore,
}

// oIDs for curves defined here: https://datatracker.ietf.org/doc/html/rfc5480#section-2.1.1.1
// other can be browsed here: https://oid-base.com/get/1.3.132.0.34
const SECP256R1_OID: &str = "1.2.840.10045.3.1.7";
const SECP384R1_OID: &str = "1.3.132.0.34";
const SECP521R1_OID: &str = "1.3.132.0.35";

/// Default number of object handles requested per `C_FindObjects` call.
///
/// A batch size of 1 improves compatibility with PKCS#11 modules that mishandle
/// larger batches.
pub const DEFAULT_FIND_OBJECTS_BATCH_SIZE: NonZeroU16 = NonZeroU16::new(1).unwrap();

#[derive(Clone)]
pub struct CryptokiConfigDirect {
    pub module_path: Utf8PathBuf,
    pub pin: SecretString,
    pub uri: Option<Arc<str>>,
    /// Number of object handles to request per `C_FindObjects` call.
    pub find_objects_batch_size: NonZeroU16,
}

impl Debug for CryptokiConfigDirect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CryptokiConfigDirect")
            .field("module_path", &self.module_path)
            .field("pin", &"[REDACTED]")
            .field("uri", &self.uri)
            .field("find_objects_batch_size", &self.find_objects_batch_size)
            .finish()
    }
}

/// A [`TedgeP11Service`] implementation that uses the loaded cryptoki library to perform PKCS #11 operations.
#[derive(Debug, Clone)]
pub struct Cryptoki {
    context: Arc<Mutex<Pkcs11>>,
    config: CryptokiConfigDirect,
    /// When the module was last reloaded from the signing path, used to rate-limit reloads so a
    /// burst of failed signings does not churn a physical reader (see [`Cryptoki::should_reinit`]).
    last_reinit: Arc<Mutex<Option<Instant>>>,
}

impl TedgeP11Service for Cryptoki {
    #[instrument(skip_all)]
    fn choose_scheme(&self, request: ChooseSchemeRequest) -> anyhow::Result<ChooseSchemeResponse> {
        let signing_key = self.signing_key_retry(SessionParams {
            uri: request.uri,
            pin: request.pin,
            scope: ConfigUriScope::Override,
        })?;
        let offered: Vec<_> = request.offered.into_iter().map(|s| s.0).collect();
        let signer = signing_key
            .choose_scheme(&offered[..])
            .context("failed to choose scheme")?;

        Ok(ChooseSchemeResponse {
            scheme: Some(service::SignatureScheme(signer.scheme())),
            algorithm: service::SignatureAlgorithm(signing_key.algorithm()),
        })
    }

    #[instrument(skip_all)]
    fn sign(&self, request: SignRequestWithSigScheme) -> anyhow::Result<SignResponse> {
        let signing_key = self.signing_key_retry(SessionParams {
            uri: request.uri,
            pin: request.pin,
            scope: ConfigUriScope::Override,
        })?;
        let signature = signing_key.sign(&request.to_sign, request.sigscheme)?;
        Ok(SignResponse(signature))
    }

    fn get_public_key_pem(&self, uri: Option<&str>) -> anyhow::Result<String> {
        let params = SessionParams {
            uri: uri.map(|s| s.to_string()),
            // PIN is not required when reading public objects like public keys
            pin: None,
            scope: ConfigUriScope::Restrict,
        };
        // No extra context: callers match on the error message, e.g. "Failed to find a key"
        self.retry_after_reinit(None, is_module_failure, || {
            self.open_session_ro(&params)?.get_public_key_pem()
        })
    }

    fn get_tokens_uris(&self) -> anyhow::Result<Vec<String>> {
        // refresh the slots before getting slot list
        let _ = self.reinit();
        let cryptoki = self.context.lock().unwrap();
        let slots = cryptoki.get_slots_with_initialized_token().unwrap();
        let uris = slots
            .into_iter()
            .filter_map(|slot| {
                cryptoki
                    .get_token_info(slot)
                    .inspect_err(|e| error!(?e, ?slot, "Failed to get_token_info for slot"))
                    .map(|t| export_session_uri(&t))
                    .ok()
            })
            .collect();

        Ok(uris)
    }

    fn list_tokens(&self) -> anyhow::Result<ListTokensResponse> {
        let tokens = self
            .snapshot_tokens()?
            .into_iter()
            .map(|(slot, info)| TokenDetails {
                slot: slot.id(),
                label: info.label().to_string(),
                model: info.model().to_string(),
                manufacturer: info.manufacturer_id().to_string(),
                serial: info.serial_number().to_string(),
                initialized: info.token_initialized(),
                // An uninitialized token has no label or serial, so its URI selects the slot id.
                uri: export_slot_uri(slot, &info),
            })
            .collect();
        Ok(ListTokensResponse { tokens })
    }

    #[instrument(skip_all)]
    fn list_keys(&self, request: ListKeysRequest) -> anyhow::Result<ListKeysResponse> {
        // Listing doesn't change anything, so a token requested explicitly is listed even if it
        // is outside of the configured URI. Without a requested URI, the token of the configured
        // URI is listed.
        let scope = if request.uri.is_some() {
            ConfigUriScope::Ignore
        } else {
            ConfigUriScope::Override
        };
        let params = SessionParams {
            uri: request.uri,
            pin: request.pin,
            scope,
        };
        let session = self.open_session_ro(&params)?;

        let mut keys = Vec::new();
        for (class, class_name) in [
            (ObjectClass::PRIVATE_KEY, "private"),
            (ObjectClass::PUBLIC_KEY, "public"),
        ] {
            let template = [Attribute::Token(true), Attribute::Class(class)];
            let objects = match self.find_objects(&session.session, &template) {
                Ok(objects) => objects,
                Err(e) => {
                    error!(?e, class = class_name, "Failed to find key objects");
                    continue;
                }
            };
            for object in objects {
                let uri = session
                    .export_object_uri(object)
                    .unwrap_or_else(|_| "<unknown>".to_string());

                let mut label = String::new();
                let mut id = String::new();
                let mut key_type = String::new();
                if let Ok(attrs) = session.session.get_attributes(
                    object,
                    &[
                        AttributeType::Label,
                        AttributeType::Id,
                        AttributeType::KeyType,
                    ],
                ) {
                    for attr in attrs {
                        match attr {
                            Attribute::Label(bytes) => {
                                label = String::from_utf8_lossy(&bytes).into_owned();
                            }
                            Attribute::Id(bytes) => {
                                id = bytes.iter().map(|b| format!("{b:02x}")).collect();
                            }
                            Attribute::KeyType(kt) => {
                                key_type = match kt {
                                    KeyType::RSA => "RSA".to_string(),
                                    KeyType::EC => "EC".to_string(),
                                    other => format!("{other:?}"),
                                };
                            }
                            _ => {}
                        }
                    }
                }

                keys.push(KeyDetails {
                    class: class_name.to_string(),
                    key_type,
                    label,
                    id,
                    uri,
                });
            }
        }

        Ok(ListKeysResponse { keys })
    }

    #[instrument(skip_all)]
    fn change_pin(&self, request: ChangePinRequest) -> anyhow::Result<ChangePinResponse> {
        // The token is selected by all attributes of the URI, the same way as in `open_session`,
        // so a `slot-id` that conflicts with the configured token label doesn't match any token.
        let uri_attributes = self.request_uri(request.uri.as_deref(), ConfigUriScope::Restrict)?;

        // Refresh the slot list so a recently attached/initialized token is visible.
        let _ = self.reinit();
        let context = match self.context.lock() {
            Ok(c) => c,
            Err(e) => e.into_inner(),
        };

        // Only an initialized token has a user PIN to change.
        let initialized = context
            .get_slots_with_initialized_token()
            .context("Failed to list slots with an initialized token")?;

        // Narrow to the token(s) matching the requested URI, if one was given.
        let matching: Vec<Slot> = initialized
            .into_iter()
            .filter(|slot| {
                let Ok(info) = context.get_token_info(*slot) else {
                    return false;
                };
                token_matches_uri(&uri_attributes, *slot, &info)
            })
            .collect();

        let slot = match matching.as_slice() {
            [] => anyhow::bail!(
                "No initialized token was found{}. Ensure the HSM is connected and a token has \
                 been initialized with `tedge hsm init`.",
                if request.uri.is_some() {
                    " matching the requested URI"
                } else {
                    ""
                }
            ),
            [slot] => *slot,
            many => {
                let uris: Vec<String> = many
                    .iter()
                    .filter_map(|s| context.get_token_info(*s).ok())
                    .map(|i| export_session_uri(&i))
                    .collect();
                anyhow::bail!(
                    "Found multiple initialized tokens. Please select one by passing its URI:\n{}",
                    uris.join("\n")
                );
            }
        };

        // A token that doesn't require a login has no user PIN to change. Without this check the
        // command would fail in C_Login with an error that says nothing about the actual problem.
        let token_info = context
            .get_token_info(slot)
            .context("Failed to read token info")?;
        anyhow::ensure!(
            token_info.login_required(),
            "The token '{}' does not use a PIN (it doesn't set CKF_LOGIN_REQUIRED), so there is no \
             user PIN to change.",
            token_info.label()
        );

        // NOTE: changing a PIN mutates the token, so a read-write session is required.
        let session = context
            .open_rw_session(slot)
            .context("Failed to open a read-write session")?;

        if request.reset {
            // Recovery path: a Security Officer resets the user PIN without knowing the old one.
            let so_pin = request.so_pin.context(
                "A Security Officer PIN is required to reset the user PIN (pass --so-pin).",
            )?;
            session
                .login(UserType::So, Some(&AuthPin::from(so_pin)))
                .context("Failed to log in as Security Officer")?;
            session
                .init_pin(&AuthPin::from(request.new_pin))
                .context("Failed to reset the user PIN (C_InitPIN)")?;
        } else {
            // Normal path: change the user PIN using the current one. While PKCS #11 allows
            // C_SetPIN in a public session, several modules (SoftHSM2, tpm2-pkcs11) expect the user
            // to be logged in first, so log in with the current PIN before changing it.
            let old_pin = request.old_pin.unwrap_or_else(|| self.config.pin.clone());
            session
                .login(UserType::User, Some(&AuthPin::from(old_pin.clone())))
                .context(
                    "Failed to log in with the current user PIN. Check that it is correct, or use \
                     --reset with the Security Officer PIN.",
                )?;
            session
                .set_pin(&AuthPin::from(old_pin), &AuthPin::from(request.new_pin))
                .context("Failed to change the user PIN (C_SetPIN)")?;
        }

        let info = context
            .get_token_info(slot)
            .context("Failed to read token info after changing the PIN")?;
        Ok(ChangePinResponse {
            uri: export_session_uri(&info),
        })
    }

    #[instrument(skip_all)]
    fn delete_key(&self, request: DeleteKeyRequest) -> anyhow::Result<DeleteKeyResponse> {
        let params = SessionParams {
            uri: Some(request.uri),
            pin: request.pin,
            scope: ConfigUriScope::Restrict,
        };
        // Destroying objects requires a read-write session, and private objects require a login;
        // open_session_rw provides both.
        let session = self.open_session_rw(&params)?;

        // Require a specific selector so a whole token's contents can never be wiped by accident.
        anyhow::ensure!(
            session.uri_attributes.object.is_some() || session.uri_attributes.id.is_some(),
            "Refusing to delete: the key must be identified by a label and/or id. Provide a label \
             (and optionally an id), or a URI that selects an object."
        );

        let mut template = vec![Attribute::Token(true)];
        if let Some(object) = &session.uri_attributes.object {
            template.push(Attribute::Label(object.as_bytes().to_vec()));
        }
        if let Some(id) = &session.uri_attributes.id {
            template.push(Attribute::Id(id.clone()));
        }

        // Matches both the private and public key objects that share the label/id. A missing key
        // is not an error: delete is idempotent, so an empty result means there was nothing to do.
        let objects = self
            .find_objects(&session.session, &template)
            .context("Failed to find key objects to delete")?;

        // Attempt to destroy every matching object even if some fail, so one failure doesn't
        // leave the others behind; as delete is idempotent, a re-run retries only what's left.
        let mut deleted = Vec::with_capacity(objects.len());
        let mut failed = Vec::new();
        for object in objects {
            // Read the URI before destroying the object so it can be reported back.
            let uri = session
                .export_object_uri(object)
                .unwrap_or_else(|_| "<unknown object>".to_string());
            match session.session.destroy_object(object) {
                Ok(()) => deleted.push(uri),
                Err(e) => failed.push(format!("{uri}: {e}")),
            }
        }

        if !failed.is_empty() {
            let deleted_note = if deleted.is_empty() {
                String::new()
            } else {
                format!("\nSuccessfully destroyed:\n{}", deleted.join("\n"))
            };
            anyhow::bail!(
                "Failed to destroy some key objects:\n{}{deleted_note}",
                failed.join("\n")
            );
        }

        Ok(DeleteKeyResponse { deleted })
    }

    fn create_key(&self, request: CreateKeyRequest) -> anyhow::Result<CreateKeyResponse> {
        let session_params = SessionParams {
            uri: Some(request.uri.to_string()),
            pin: request.pin,
            scope: ConfigUriScope::Restrict,
        };
        // NOTE: when writing to HSM, session must always be rw
        let session = self.open_session_rw(&session_params)?;
        let key = session.create_key(request.params)?;
        let pem = session.export_public_key_pem(key)?;
        let uri = session.export_object_uri(key)?;
        Ok(CreateKeyResponse { pem, uri })
    }

    #[instrument(skip_all)]
    fn init_token(&self, request: InitTokenRequest) -> anyhow::Result<InitTokenResponse> {
        let label = request.label;
        // The SO PIN is only needed to initialize the token; when not provided, the user PIN is
        // reused, which works for tokens that don't enforce distinct PINs (e.g. SoftHSM2).
        let user_pin = request.pin.unwrap_or_else(|| self.config.pin.clone());
        let so_pin = request.so_pin.unwrap_or_else(|| user_pin.clone());

        let tokens = self.snapshot_tokens()?;
        // A token that is initialized and has a user PIN is ready to use as-is. A token that
        // doesn't require a login has no user PIN to set, so CKF_USER_PIN_INITIALIZED stays unset
        // even though the token is ready; treat it as usable too, otherwise a working token (e.g.
        // a provisioned ATECC608) looks like it still needs initializing.
        let is_usable = |i: &TokenInfo| {
            i.token_initialized() && (i.user_pin_initialized() || !i.login_required())
        };

        // The URI selects the slot to initialize. Only the attributes of the request URI are used,
        // not those of the configured `cryptoki.uri`: the latter points at the token tedge signs
        // with, which is exactly the token that doesn't exist yet on a fresh HSM.
        let requested_uri = request
            .uri
            .as_deref()
            .map(|uri| uri::Pkcs11Uri::parse(uri).context("Failed to parse PKCS #11 URI"))
            .transpose()?;

        // Like the other management commands, init can only create the token selected by the
        // configured URI, i.e. the token must get the configured label.
        let mut new_token_uri = request
            .uri
            .as_deref()
            .map(|uri| uri::Pkcs11Uri::parse(uri).context("Failed to parse PKCS #11 URI"))
            .transpose()?
            .unwrap_or_default();
        new_token_uri.token = Some(label.as_str().into());
        ensure_within_config_uri(&new_token_uri, &self.config_uri()?)?;

        // A usable token that already carries the requested label; used for idempotent re-runs.
        let usable_with_label = || {
            tokens
                .iter()
                .find(|(_, i)| is_usable(i) && i.label() == label)
        };

        // Resolve which slot to reuse (idempotent) or initialize.
        let slot = match requested_uri {
            Some(uri) => {
                let matching: Vec<&(Slot, TokenInfo)> = tokens
                    .iter()
                    .filter(|(slot, info)| token_matches_uri(&uri, *slot, info))
                    .collect();

                let (slot, info) = match matching.as_slice() {
                    [entry] => *entry,
                    // Note: slot ids are transient (initializing a token can renumber the slots),
                    // so a stored slot URI may go stale and stop matching.
                    [] => anyhow::bail!(
                        "No token matching the given URI was found. Use `tedge hsm list-tokens` \
                         to see the available tokens."
                    ),
                    many => {
                        let uris = many
                            .iter()
                            .map(|(slot, i)| export_slot_uri(*slot, i))
                            .collect::<Vec<_>>()
                            .join("\n");
                        anyhow::bail!(
                            "Found multiple tokens matching the given URI. Please select one by \
                             passing a URI that identifies a single token:\n{uris}"
                        );
                    }
                };

                // Idempotent: a slot that already holds a usable token is left untouched.
                if is_usable(info) {
                    return Ok(InitTokenResponse {
                        uri: export_session_uri(info),
                    });
                }
                // Never reinitialize an already-initialized token: C_InitToken would erase it.
                anyhow::ensure!(
                    !info.token_initialized(),
                    "Slot {} already holds an initialized token (label '{}') without a usable \
                     user PIN. Refusing to reinitialize it as this would erase its contents.",
                    slot.id(),
                    info.label()
                );
                // The URI selects a free slot, but a usable token with the requested label
                // already exists: return it instead of creating a duplicate label, which would
                // break label-based selection.
                if let Some((_, existing)) = usable_with_label() {
                    return Ok(InitTokenResponse {
                        uri: export_session_uri(existing),
                    });
                }
                *slot
            }
            None => {
                // Idempotency: if a token with the requested label is already usable, return it.
                if let Some((_, info)) = usable_with_label() {
                    return Ok(InitTokenResponse {
                        uri: export_session_uri(info),
                    });
                }

                // Otherwise prefer creating a token (with the requested label) on an uninitialized
                // slot.
                let uninitialized: Vec<Slot> = tokens
                    .iter()
                    .filter(|(_, i)| !i.token_initialized())
                    .map(|(s, _)| *s)
                    .collect();
                match uninitialized.as_slice() {
                    [slot] => *slot,
                    [_, _, ..] => {
                        let uris = tokens
                            .iter()
                            .filter(|(s, _)| uninitialized.contains(s))
                            .map(|(s, i)| export_slot_uri(*s, i))
                            .collect::<Vec<_>>()
                            .join("\n");
                        anyhow::bail!(
                            "Found multiple uninitialized slots. Please select one by passing its \
                             URI:\n{uris}"
                        );
                    }
                    // No slot to initialize. Fall back to reusing an existing usable token if
                    // there is exactly one - e.g. a pre-initialized Nitrokey/SmartCard-HSM, which
                    // never exposes an uninitialized slot.
                    [] => {
                        let usable: Vec<&(Slot, TokenInfo)> =
                            tokens.iter().filter(|(_, i)| is_usable(i)).collect();
                        match usable.as_slice() {
                            [entry] => {
                                debug!(label = %entry.1.label(), "A usable token already exists, reusing it");
                                return Ok(InitTokenResponse {
                                    uri: export_session_uri(&entry.1),
                                });
                            }
                            [] => anyhow::bail!(
                                "No token was found. Ensure the HSM is connected and exposes a slot \
                                 with a token."
                            ),
                            _ => {
                                let uris = usable
                                    .iter()
                                    .map(|(_, i)| export_session_uri(i))
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                anyhow::bail!(
                                    "Found multiple initialized tokens and no uninitialized slot to \
                                     create a new one. Use one of the existing tokens directly by \
                                     its URI: {uris}"
                                );
                            }
                        }
                    }
                }
            }
        };

        // Initialize the resolved (uninitialized) slot under the module lock.
        let token_info = {
            let context = match self.context.lock() {
                Ok(c) => c,
                Err(e) => e.into_inner(),
            };
            debug!(slot = slot.id(), %label, "Initializing token");

            let so_auth = AuthPin::from(so_pin);
            context
                .init_token(slot, &so_auth, &label)
                .context("Failed to initialize the token (C_InitToken)")?;

            // Set the user PIN: open a RW session, log in as Security Officer, then C_InitPIN.
            let session = context
                .open_rw_session(slot)
                .context("Failed to open a read-write session after initializing the token")?;
            session
                .login(UserType::So, Some(&so_auth))
                .context("Failed to log in as Security Officer")?;
            session
                .init_pin(&AuthPin::from(user_pin))
                .context("Failed to set the user PIN (C_InitPIN)")?;
            drop(session);

            context
                .get_token_info(slot)
                .context("Failed to read token info after initialization")?
        };

        // Refresh the slot list; some libraries (e.g. SoftHSM2) renumber slots after init.
        let _ = self.reinit();

        Ok(InitTokenResponse {
            uri: export_session_uri(&token_info),
        })
    }
}

impl Cryptoki {
    pub fn new(config: CryptokiConfigDirect) -> anyhow::Result<Self> {
        let pkcs11client = Self::load(&config.module_path)?;
        pkcs11client.initialize(CInitializeArgs::new(CInitializeFlags::OS_LOCKING_OK))?;

        Ok(Self {
            context: Arc::new(Mutex::new(pkcs11client)),
            config,
            last_reinit: Arc::new(Mutex::new(None)),
        })
    }

    /// Rate-limit module reloads driven by signing failures.
    ///
    /// Returns `true` (and records the time) if the module has not been reloaded from the signing
    /// path within [`SIGNING_REINIT_MIN_INTERVAL`], otherwise `false`. Reloading the PKCS #11 module
    /// (`C_Finalize` + `C_Initialize`) can recover a token that was re-inserted, but on a physical
    /// reader (a CCID smartcard via pcscd) it churns the connection and can hang it, so a
    /// reconnecting cloud mapper retrying to sign must not trigger it on every attempt.
    fn should_reinit(&self) -> bool {
        const SIGNING_REINIT_MIN_INTERVAL: Duration = Duration::from_secs(30);
        let now = Instant::now();
        let mut last = self.last_reinit.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            Some(t) if now.duration_since(t) < SIGNING_REINIT_MIN_INTERVAL => false,
            _ => {
                *last = Some(now);
                true
            }
        }
    }

    /// Snapshot the (slot, token info) of every slot that currently holds a token.
    ///
    /// Does not reinitialize the module first (that churns physical readers), but reinit-and-
    /// retries once if nothing is present, to pick up a token that was just attached or created.
    fn snapshot_tokens(&self) -> anyhow::Result<Vec<(Slot, TokenInfo)>> {
        let read = || -> anyhow::Result<Vec<(Slot, TokenInfo)>> {
            let context = match self.context.lock() {
                Ok(c) => c,
                Err(e) => e.into_inner(),
            };
            let slots = context
                .get_slots_with_token()
                .context("Failed to list slots with a token")?;
            Ok(slots
                .into_iter()
                .filter_map(|s| context.get_token_info(s).ok().map(|i| (s, i)))
                .collect())
        };
        let tokens = read()?;
        if !tokens.is_empty() {
            return Ok(tokens);
        }
        let _ = self.reinit();
        read()
    }

    /// Reinitializes the PKCS11 library.
    ///
    /// In some libraries, if the slot list changes, this change might not be visible until C_Initialize is called
    /// again ([C_GetSlotList]).
    ///
    /// [C_GetSlotList]: https://docs.oasis-open.org/pkcs11/pkcs11-base/v2.40/errata01/os/pkcs11-base-v2.40-errata01-os-complete.html#_Toc441755804
    fn reinit(&self) -> anyhow::Result<()> {
        // load a new client before locking so if error we don't poison the mutex
        let new_client = Self::load(&self.config.module_path)?;

        // we never use multiple threads or modify context outside of new and reinit, so we should never panic
        self.context.clear_poison();
        let mut context = self.context.lock().unwrap();
        let old_client = std::mem::replace(context.deref_mut(), new_client);

        // the spec says "(C_Finalize) should be the last Cryptoki call made by an application", so call it on the old
        // client before initializing new client
        // https://docs.oasis-open.org/pkcs11/pkcs11-base/v2.40/errata01/os/pkcs11-base-v2.40-errata01-os-complete.html#_Toc441755803
        let _ = old_client.finalize();

        // can return Error::AlreadyInitialized, but it shouldn't, only warn if it does anyway
        if let Err(err) = context.initialize(CInitializeArgs::new(CInitializeFlags::OS_LOCKING_OK))
        {
            warn!(?err, "Initializing cryptoki library failed");
        }

        Ok(())
    }

    fn load(module_path: &Utf8Path) -> anyhow::Result<Pkcs11> {
        debug!(%module_path, "Loading PKCS#11 module");
        // can fail with Pkcs11(GeneralError, GetFunctionList) if P11_KIT_SERVER_ADDRESS is wrong
        let client = match Pkcs11::new(module_path) {
            Ok(p) => p,
            // i want to get inner error but i don't know if there is a better way to do this
            Err(Error::LibraryLoading(e)) => {
                return Err(e).context("Failed to load PKCS#11 dynamic object")
            }
            Err(e) => return Err(e).context("Failed to load PKCS#11 dynamic object"),
        };
        Ok(client)
    }

    /// Returns the signing key.
    ///
    /// Reloads the PKCS11 library and retries if the key cannot be found, because some PKCS11
    /// libraries may not always show new slots/objects properly when something changes, or if the
    /// module is in a broken state (see [`is_module_failure`]).
    pub fn signing_key_retry(&self, session_params: SessionParams) -> anyhow::Result<Pkcs11Signer> {
        let recoverable = |err: &anyhow::Error| is_key_not_found(err) || is_module_failure(err);
        self.retry_after_reinit(Some("Failed to find a signing key"), recoverable, || {
            self.open_session_ro(&session_params)
                .and_then(|s| s.signing_key())
        })
    }

    /// Runs `op`, and if it fails with an error that is `recoverable` by reloading the PKCS11
    /// library, reloads the library and runs `op` once more, so the server doesn't have to be
    /// restarted manually. If given, `context` is added to the error returned by `op`.
    ///
    /// Reloads are rate-limited (see [`Cryptoki::should_reinit`]) so a client repeatedly retrying
    /// doesn't churn the module on every attempt.
    fn retry_after_reinit<T>(
        &self,
        context: Option<&'static str>,
        recoverable: impl Fn(&anyhow::Error) -> bool,
        op: impl Fn() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let run = || match context {
            Some(context) => op().context(context),
            None => op(),
        };

        let err = match run() {
            Ok(value) => return Ok(value),
            // Any session opened by `op` has already been dropped by the time we get here.
            Err(e) => e,
        };

        if recoverable(&err) && self.should_reinit() {
            warn!(
                error = format!("{err:#}"),
                "{}, reloading the library to retry",
                context.unwrap_or("PKCS #11 operation failed")
            );
            self.reinit()?;
            return run();
        }

        Err(err)
    }

    fn open_session_ro<'a>(
        &'a self,
        params: &'a SessionParams,
    ) -> anyhow::Result<CryptokiSession<'a>> {
        self.open_session(params, CryptokiSessionType::ReadOnly)
    }

    fn open_session_rw<'a>(
        &'a self,
        params: &'a SessionParams,
    ) -> anyhow::Result<CryptokiSession<'a>> {
        self.open_session(params, CryptokiSessionType::ReadWrite)
    }

    #[instrument(skip_all)]
    fn open_session<'a>(
        &'a self,
        params: &'a SessionParams,
        session_type: CryptokiSessionType,
    ) -> anyhow::Result<CryptokiSession<'a>> {
        let uri_attributes = self.request_uri(params.uri.as_deref(), params.scope)?;

        let context = match self.context.lock() {
            Ok(c) => c,
            Err(e) => e.into_inner(),
        };

        debug!(slots = ?get_all_slots_info(&context));
        debug!(tokens = ?get_all_token_info(&context));

        let slots_with_tokens = context.get_slots_with_token()?;
        let tokens: Result<Vec<_>, _> = slots_with_tokens
            .iter()
            .map(|s| {
                context
                    .get_token_info(*s)
                    .context("Failed to get slot info")
            })
            .collect();
        let tokens = tokens?;

        // if slot-id/token/serial attributes are passed, find a token that has these attributes, otherwise any token will do
        let mut tokens = slots_with_tokens
            .into_iter()
            .zip(tokens)
            .filter(|(slot, t)| token_matches_uri(&uri_attributes, *slot, t));
        let (slot, _) = tokens
            .next()
            .context("Didn't find a slot to use. The device may be disconnected.")?;

        let slot_info = context.get_slot_info(slot)?;
        let token_info = context.get_token_info(slot)?;
        debug!(?slot_info, ?token_info, "Selected slot");

        let session = match session_type {
            CryptokiSessionType::ReadOnly => context.open_ro_session(slot)?,
            CryptokiSessionType::ReadWrite => context.open_rw_session(slot)?,
        };

        // A token that doesn't set CKF_LOGIN_REQUIRED gives access to its objects without a login,
        // e.g. hardware that gates access by other means than a PIN. Logging in to such a token is
        // not just redundant, it breaks it: the module rejects the login (CKR_USER_TYPE_INVALID with
        // the p11-kit trust module, CKR_USER_PIN_NOT_INITIALIZED with others) and every operation
        // fails. So only log in when the token asks for it, and ignore the configured PIN otherwise.
        if token_info.login_required() {
            let pin = uri_attributes
                .pin_value
                .as_ref()
                .or(params.pin.as_ref())
                .cloned()
                .as_ref()
                .unwrap_or(&self.config.pin)
                .to_owned();
            let pin = AuthPin::from(pin);

            session.login(UserType::User, Some(&pin))?;
        } else {
            debug!(
                "Token doesn't require a login (CKF_LOGIN_REQUIRED is not set), skipping C_Login"
            );
        }

        let session_info = session.get_session_info()?;
        debug!(?session_info, "Opened a session");

        let session = CryptokiSession {
            session,
            token_info,
            uri_attributes,
        };

        let template = [];
        let objects = self.find_objects(&session.session, &template);
        match objects {
            Err(err) => {
                error!(?template, ?err, "failed to find objects");
            }
            Ok(objects) => {
                let objects = objects
                    .into_iter()
                    .flat_map(|o| {
                        let uri = session.export_object_uri(o).inspect_err(
                            |err| error!(?err, object = ?o, "failed to read properties of object"),
                        );
                        uri.map(|u| (o, u)).ok()
                    })
                    .collect::<Vec<_>>();
                trace!(?objects, "Objects found in the token");
            }
        }

        Ok(session)
    }

    /// Find objects matching `template`, using the configured batch size.
    ///
    /// `Session::find_objects` is not used because it hardcodes a batch size of 10.
    fn find_objects(
        &self,
        session: &Session,
        template: &[Attribute],
    ) -> Result<Vec<ObjectHandle>, cryptoki::error::Error> {
        session
            .iter_objects_with_cache_size(template, self.config.find_objects_batch_size.into())?
            .collect()
    }

    /// Combines the configured URI with the one from a request, as selected by `scope`.
    ///
    /// A request that doesn't stay within the configured URI in [`ConfigUriScope::Restrict`]
    /// fails with a "key not found" error.
    fn request_uri<'a>(
        &'a self,
        request_uri: Option<&'a str>,
        scope: ConfigUriScope,
    ) -> anyhow::Result<uri::Pkcs11Uri<'a>> {
        let request_uri = request_uri
            .map(|uri| uri::Pkcs11Uri::parse(uri).context("Failed to parse PKCS #11 URI"))
            .transpose()?
            .unwrap_or_default();

        match scope {
            ConfigUriScope::Ignore => Ok(request_uri),
            ConfigUriScope::Override => {
                let mut config_uri = self.config_uri()?;
                config_uri.append_attributes(request_uri);
                Ok(config_uri)
            }
            ConfigUriScope::Restrict => {
                let config_uri = self.config_uri()?;
                ensure_within_config_uri(&request_uri, &config_uri)?;
                let mut request_uri = request_uri;
                request_uri.append_attributes(config_uri);
                Ok(request_uri)
            }
        }
    }

    /// The configured `device.cryptoki.uri`, or an empty URI if it isn't set.
    fn config_uri(&self) -> anyhow::Result<uri::Pkcs11Uri<'_>> {
        Ok(self
            .config
            .uri
            .as_deref()
            .map(|u| uri::Pkcs11Uri::parse(u).context("Failed to parse config PKCS#11 URI"))
            .transpose()?
            .unwrap_or_default())
    }
}

/// Whether the error is caused by a token or key that cannot be found, i.e.:
/// - we didn't find a slot with the token that matches the URI
/// - we didn't find an object on the token that matches the URI
fn is_key_not_found(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("Didn't find a slot to use") || msg.contains("Failed to find a key")
}

/// Whether the error is a failure of the PKCS #11 module or device that can leave the module's
/// per-process state broken until it is reloaded (`C_Finalize` + `C_Initialize`).
///
/// E.g. once the ESYS context of tpm2-pkcs11 is out of sequence, every `C_Login` fails with
/// `CKR_GENERAL_ERROR` until the module is finalized.
///
/// Errors caused by the request itself (e.g. a wrong PIN) are not included: reloading doesn't fix
/// them, and retrying them could even lock the token.
fn is_module_failure(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<Error>(),
            Some(Error::Pkcs11(
                RvError::GeneralError
                    | RvError::DeviceError
                    | RvError::DeviceRemoved
                    | RvError::TokenNotPresent
                    | RvError::TokenNotRecognized
                    | RvError::SessionHandleInvalid
                    | RvError::SessionClosed
                    | RvError::CryptokiNotInitialized,
                _
            ))
        )
    })
}

fn get_all_slots_info(cryptoki: &Pkcs11) -> Vec<SlotInfo> {
    let slots = match cryptoki.get_all_slots() {
        Ok(slots) => slots,
        Err(err) => {
            error!(?err, "failed to get slots");
            return vec![];
        }
    };
    slots
        .into_iter()
        .flat_map(|s| {
            cryptoki
                .get_slot_info(s)
                .inspect_err(|err| error!(slot = ?s, ?err, "failed to read slot info from slot"))
                .ok()
        })
        .collect::<Vec<_>>()
}

fn get_all_token_info(cryptoki: &Pkcs11) -> Vec<TokenInfo> {
    let slots = match cryptoki.get_slots_with_token() {
        Ok(slots) => slots,
        Err(err) => {
            error!(?err, "failed to get slots");
            return vec![];
        }
    };

    slots
        .into_iter()
        .flat_map(|s| {
            cryptoki
                .get_token_info(s)
                .inspect_err(|err| error!(slot = ?s, ?err, "failed to read token info from slot"))
                .ok()
        })
        .collect::<Vec<_>>()
}

/// A cryptoki session opened with a token.
struct CryptokiSession<'a> {
    session: Session,
    token_info: TokenInfo,
    uri_attributes: uri::Pkcs11Uri<'a>,
}

#[derive(Debug, Clone, Copy)]
enum CryptokiSessionType {
    ReadOnly,
    ReadWrite,
}

impl CryptokiSession<'_> {
    pub fn signing_key(self) -> anyhow::Result<Pkcs11Signer> {
        // get the signing key
        let key = self.find_key_by_attributes(&self.uri_attributes, ObjectClass::PRIVATE_KEY)?;
        let key_type = self
            .session
            .get_attributes(key, &[AttributeType::KeyType])?
            .into_iter()
            .next()
            .context("no keytype attribute")?;

        let Attribute::KeyType(keytype) = key_type else {
            anyhow::bail!("can't get key type");
        };

        // we need to select a signature scheme to use with a key - each type of key can only have one signature scheme
        // ideally we'd simply get a cryptoki mechanism that corresponds to this sigscheme but it's not possible;
        // instead we have to manually parse additional attributes to select a proper sigscheme; currently don't do it
        // and just select the most common sigscheme for both types of keys
        let key = match keytype {
            KeyType::EC => {
                let sigscheme =
                    get_ec_mechanism(&self.session, key).unwrap_or(SigScheme::EcdsaNistp256Sha256);

                Pkcs11Signer {
                    session: Arc::new(Mutex::new(self.session)),
                    key,
                    sigscheme,
                    secondary_schemes: Vec::new(),
                }
            }
            KeyType::RSA => Pkcs11Signer {
                session: Arc::new(Mutex::new(self.session)),
                key,
                sigscheme: SigScheme::RsaPssSha256,
                secondary_schemes: vec![SigScheme::RsaPkcs1Sha256],
            },
            _ => anyhow::bail!("unsupported key type"),
        };

        Ok(key)
    }

    fn get_public_key_pem(&self) -> anyhow::Result<String> {
        let key = self.find_key_by_attributes(&self.uri_attributes, ObjectClass::PUBLIC_KEY)?;

        self.export_public_key_pem(key)
    }

    fn find_key_by_attributes(
        &self,
        uri: &uri::Pkcs11Uri,
        class: ObjectClass,
    ) -> anyhow::Result<ObjectHandle> {
        let mut key_template = vec![Attribute::Token(true), Attribute::Class(class)];
        if let Some(object) = &uri.object {
            key_template.push(Attribute::Label(object.as_bytes().to_vec()));
        }
        if let Some(id) = &uri.id {
            key_template.push(Attribute::Id(id.clone()));
        }

        trace!(?key_template, ?uri.object, "Finding a key");

        let mut keys = self
            .session
            .find_objects(&key_template)
            .context("Failed to find private key objects")?
            .into_iter();

        let key = keys.next().context("Failed to find a key")?;
        if keys.len() > 0 {
            warn!(
                "Multiple keys were found. If the wrong one was chosen, please use a URI that uniquely identifies a key."
            )
        }

        Ok(key)
    }

    /// Given a handle to a private or a public key object, export public key in PEM format.
    fn export_public_key_pem(&self, key: ObjectHandle) -> anyhow::Result<String> {
        let keytype = self
            .session
            .get_attributes(key, &[AttributeType::KeyType])?
            .into_iter()
            .next()
            .context("object is not a key")?;
        let Attribute::KeyType(keytype) = keytype else {
            // really all the instances where pkcs11 gives us different attribute than the one we asked for are the same error: invalid behaviour of pkcs11 library or the token
            anyhow::bail!("No keytype");
        };

        let pubkey_der = match keytype {
            KeyType::RSA => {
                let attrs = self.session.get_attributes(
                    key,
                    &[AttributeType::Modulus, AttributeType::PublicExponent],
                )?;
                trace!(?attrs);
                let mut attrs = attrs.into_iter();

                let Attribute::Modulus(modulus) = attrs.next().context("Not modulus")? else {
                    anyhow::bail!("No modulus");
                };
                let modulus = rsa::BoxedUint::from_be_slice_vartime(&modulus);

                let Attribute::PublicExponent(exponent) = attrs.next().context("Not modulus")?
                else {
                    anyhow::bail!("No public exponent");
                };
                let exponent = rsa::BoxedUint::from_be_slice_vartime(&exponent);

                let pubkey = rsa::PublicKey::new(modulus, exponent)
                    .context("Failed to construct RSA pubkey from components")?;

                pubkey
                    .to_pkcs1_der()
                    .context("Failed to serialize pubkey as DER")?
                    .into_vec()
            }

            KeyType::EC => {
                let attrs = self
                    .session
                    .get_attributes(key, &[AttributeType::EcPoint])?;
                trace!(?attrs);
                let mut attrs = attrs.into_iter();

                // Elliptic-Curve-Point-to-Octet-String from SEC 1: Elliptic Curve Cryptography (Version 2.0) section 2.3.3 (page 10)
                let ec_point = attrs.next().context("Failed to get pubkey EcPoint")?;
                let Attribute::EcPoint(ec_point) = ec_point else {
                    anyhow::bail!("No ec point");
                };
                let (_, ec_point) =
                    asn1_rs::OctetString::from_der(&ec_point).context("Invalid EcPoint")?;
                ec_point.into_cow().to_vec()
            }
            _ => anyhow::bail!("unsupported keytype"),
        };
        let pubkey_pem = pem::Pem::new("PUBLIC KEY", pubkey_der);
        let pubkey_pem = pem::encode(&pubkey_pem);

        Ok(pubkey_pem)
    }

    fn export_object_uri(&self, object: ObjectHandle) -> anyhow::Result<String> {
        let template = &[AttributeType::Id, AttributeType::Label];
        let attrs = self.session.get_attributes(object, template)?.into_iter();

        let mut key_uri = export_session_uri(&self.token_info);

        for attr in attrs {
            match attr {
                Attribute::Id(id) => {
                    key_uri.push(';');
                    key_uri.push_str("id=");
                    // from RFC section 2.3: Note that the value of the "id" attribute SHOULD NOT be encoded as UTF-8 because it can
                    // contain non-textual data, instead it SHOULD be entirely percent-encoded
                    for byte in &id {
                        key_uri.push_str(percent_encoding::percent_encode_byte(*byte));
                    }
                }
                Attribute::Label(label) => {
                    let label = std::str::from_utf8(&label).context("label should be utf-8")?;
                    key_uri.push(';');
                    key_uri.push_str("object=");
                    let label = uri::percent_encode(label);
                    key_uri.push_str(&label);
                }
                other => warn!(asked = ?template, got= ?other, "Got invalid attribute"),
            }
        }

        // omit the "type" attribute since its not relevant when used as device.key_uri, which is intended use for this produced value

        anyhow::ensure!(key_uri.starts_with("pkcs11:"));

        Ok(key_uri)
    }

    /// Create a new keypair on the token.
    fn create_key(&self, params: CreateKeyParams) -> anyhow::Result<ObjectHandle> {
        let (mechanism, attrs_pub) = match params.key {
            KeyTypeParams::Rsa { bits } => {
                anyhow::ensure!(
                    bits == 2048 || bits == 3072 || bits == 4096,
                    "Invalid bits value: only 2048/3072/4096 key sizes are valid"
                );
                (
                    Mechanism::RsaPkcsKeyPairGen,
                    vec![Attribute::ModulusBits(
                        // u64 or u32 depending on the platform
                        std::os::raw::c_ulong::from(bits).into(),
                    )],
                )
            }
            KeyTypeParams::Ec { curve } => {
                // serialize chosen curve to CKA_EC_PARAMS choice structure
                // https://docs.oasis-open.org/pkcs11/pkcs11-curr/v3.0/os/pkcs11-curr-v3.0-os.html#_Toc30061181
                let oid = match curve {
                    256 => SECP256R1_OID,
                    384 => SECP384R1_OID,
                    _ => anyhow::bail!("Invalid EC curve value: only P256/P384 valid"),
                };
                let components: Vec<u64> = oid.split('.').map(|c| c.parse().unwrap()).collect();
                let curve_oid = asn1_rs::Oid::from(&components)
                    .unwrap()
                    .to_der_vec()
                    .unwrap();
                trace!("{curve_oid:x?}");
                (
                    Mechanism::EccKeyPairGen,
                    vec![Attribute::EcParams(curve_oid)],
                )
            }
        };

        let id = params.id.unwrap_or(rand::random::<[u8; 20]>().to_vec());

        let objects = self.session.find_objects(&[Attribute::Id(id.clone())])?;
        anyhow::ensure!(
            objects.is_empty(),
            "Object with this id already exists on the token"
        );

        let mut pub_key_template = attrs_pub;
        pub_key_template.extend_from_slice(&[
            Attribute::Token(true),
            Attribute::Private(false),
            Attribute::Verify(true),
            Attribute::Encrypt(true),
            Attribute::Label(params.label.clone().into()),
            Attribute::Id(id.to_vec()),
        ]);

        let mut priv_key_template = vec![
            Attribute::Token(true),
            Attribute::Private(true),
            Attribute::Sensitive(true),
            Attribute::Extractable(false),
            Attribute::Sign(true),
            Attribute::Decrypt(true),
            Attribute::Label(params.label.clone().into()),
            Attribute::Id(id.to_vec()),
        ];

        trace!(?pub_key_template, ?priv_key_template, "Generating keypair");
        let result =
            self.session
                .generate_key_pair(&mechanism, &pub_key_template, &priv_key_template);

        // PKCS #11 puts the curve in the public key template and leaves CKA_CLASS implied, but
        // Microchip's cryptoauthlib reads both from the private key template and rejects the
        // request when they are missing. Which dialect a module speaks cannot be queried (and both
        // SoftHSM2 and tpm2-pkcs11 reject a private key template carrying CKA_EC_PARAMS, so
        // cryptoauthlib's cannot be the default), which leaves the module's own answer as the only
        // reliable signal: when the standard template is rejected, extend it with the attributes
        // cryptoauthlib wants and try again. A rejected template creates nothing, so the retry is
        // safe.
        let result = match result {
            Err(Error::Pkcs11(RvError::TemplateInconsistent, _)) => {
                debug!("Keypair template was rejected, retrying with the cryptoauthlib attributes");
                priv_key_template.push(Attribute::Class(ObjectClass::PRIVATE_KEY));
                // Copy the curve from the public key template, where the spec puts it (for RSA
                // there is none and nothing is copied).
                priv_key_template.extend(
                    pub_key_template
                        .iter()
                        .find(|attr| matches!(attr, Attribute::EcParams(_)))
                        .cloned(),
                );
                trace!(?pub_key_template, ?priv_key_template, "Generating keypair");
                self.session
                    .generate_key_pair(&mechanism, &pub_key_template, &priv_key_template)
            }
            result => result,
        };

        let (pub_handle, _priv_handle) = result.context("Failed to generate keypair")?;

        Ok(pub_handle)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateKeyParams {
    pub key: KeyTypeParams,
    pub label: String,
    pub id: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyTypeParams {
    Rsa { bits: u16 },
    Ec { curve: u16 },
}

fn get_ec_mechanism(session: &Session, key: ObjectHandle) -> anyhow::Result<SigScheme> {
    let key_params = &[AttributeType::EcParams];
    let attrs = session
        .get_attributes(key, key_params)
        .context("Failed to get key params")?;
    trace!(?attrs);

    let attr = attrs
        .into_iter()
        .next()
        .context("Failed to get EcParams attribute")?;
    let Attribute::EcParams(ecparams) = attr else {
        anyhow::bail!("Failed to get EcParams attribute");
    };

    // this can be oid, but also a bunch of other things
    // https://docs.oasis-open.org/pkcs11/pkcs11-curr/v3.0/os/pkcs11-curr-v3.0-os.html#_Toc30061181
    let (_, ecparams) = asn1_rs::Any::from_der(&ecparams).context("Failed to parse EC_PARAMS")?;
    let oid = ecparams.as_oid().context("EC_PARAMS isn't an oID")?;
    let oid = oid.to_id_string();
    match oid.as_str() {
        SECP256R1_OID => Ok(SigScheme::EcdsaNistp256Sha256),
        SECP384R1_OID => Ok(SigScheme::EcdsaNistp384Sha384),
        SECP521R1_OID => Ok(SigScheme::EcdsaNistp521Sha512),
        _ => anyhow::bail!("Parsed oID({oid}) doesn't match any supported EC curve"),
    }
}

/// Generates the PKCS11 URI identifying a slot, whether or not it holds an initialized token.
///
/// An uninitialized token has neither a label nor a serial - both are only assigned by
/// `C_InitToken` - so [`export_session_uri`] would return the same URI for every one of them. Such a
/// slot can only be addressed by its "slot-id"; the model is included as well since it is the one
/// attribute that says which HSM the slot belongs to.
fn export_slot_uri(slot: Slot, token_info: &TokenInfo) -> String {
    if token_info.token_initialized() {
        export_session_uri(token_info)
    } else {
        format!(
            "pkcs11:model={};slot-id={}",
            uri::percent_encode(token_info.model()),
            slot.id()
        )
    }
}

/// Fails if a request selects something the configured `device.cryptoki.uri` doesn't allow.
///
/// If the configured URI selects a key, only that key can be used, so requests for other keys or
/// for the token itself (e.g. changing its PIN) are rejected.
fn ensure_within_config_uri(
    request: &uri::Pkcs11Uri,
    config: &uri::Pkcs11Uri,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !request.misses_key_attributes_of(config),
        "Failed to find a key: the request conflicts with the configured device.cryptoki.uri, \
         which selects a single key. Only that key can be used. To use other keys or manage the \
         token, set device.cryptoki.uri to a URI of the token, without `object` and `id` \
         attributes"
    );
    anyhow::ensure!(
        !request.conflicts_with(config),
        "Failed to find a key: the requested URI conflicts with the configured \
         device.cryptoki.uri"
    );
    Ok(())
}

/// Whether a slot and the token it holds match the attributes given in a PKCS #11 URI.
///
/// Only the attributes present in the URI are considered, so a URI selecting a token by its label
/// matches it in whichever slot it currently sits.
fn token_matches_uri(uri: &uri::Pkcs11Uri, slot: Slot, token_info: &TokenInfo) -> bool {
    uri.slot_id.is_none_or(|id| id == slot.id())
        && uri
            .token
            .as_ref()
            .is_none_or(|label| token_info.label() == label)
        && uri
            .serial
            .as_ref()
            .is_none_or(|serial| token_info.serial_number() == serial)
        // the model is not a field of Pkcs11Uri, it is kept with the other attributes
        && uri
            .other
            .get("model")
            .is_none_or(|model| token_info.model() == model)
}

/// Generates PKCS11 URI of the selected token.
///
/// The generated URI attempts to be similar to URIs generated by gnutls. Notably, "slot-description", "slot-id", and
/// "slot-manufacturer" attributes are missing from gnutls URIs, perhaps for portability (URI points to the same thing
/// even if token is reinserted into a different slot).
fn export_session_uri(token_info: &TokenInfo) -> String {
    let mut uri = String::from("pkcs11:");

    uri.push_str("model=");
    let model = uri::percent_encode(token_info.model());
    uri.push_str(&model);

    uri.push(';');
    uri.push_str("manufacturer=");
    let manufacturer = uri::percent_encode(token_info.manufacturer_id());
    uri.push_str(&manufacturer);

    uri.push(';');
    uri.push_str("serial=");
    let serial = uri::percent_encode(token_info.serial_number());
    uri.push_str(&serial);

    uri.push(';');
    uri.push_str("token=");
    let token = uri::percent_encode(token_info.label());
    uri.push_str(&token);

    uri
}

#[cfg(test)]
mod tests {
    use super::*;
    use cryptoki::context::Function;

    fn login_error(rv: RvError) -> anyhow::Error {
        anyhow::Error::from(Error::Pkcs11(rv, Function::Login))
            .context("Failed to find a signing key")
    }

    #[test]
    fn missing_slot_or_key_is_key_not_found() {
        let err = anyhow::anyhow!("Didn't find a slot to use. The device may be disconnected.");
        assert!(is_key_not_found(&err));
        assert!(!is_module_failure(&err));
        let err = anyhow::anyhow!("Failed to find a key").context("Failed to find a signing key");
        assert!(is_key_not_found(&err));
        assert!(!is_module_failure(&err));
    }

    #[test]
    fn broken_module_state_is_module_failure() {
        // e.g. tpm2-pkcs11 with an out-of-sequence ESYS context
        for rv in [
            RvError::GeneralError,
            RvError::DeviceError,
            RvError::SessionHandleInvalid,
        ] {
            let err = login_error(rv);
            assert!(is_module_failure(&err), "{err:#}");
            assert!(!is_key_not_found(&err), "{err:#}");
        }
    }

    #[test]
    fn request_errors_are_not_module_failures() {
        // retrying a login with a wrong PIN could lock the token
        assert!(!is_module_failure(&login_error(RvError::PinIncorrect)));
        assert!(!is_module_failure(&login_error(RvError::PinLocked)));
        assert!(!is_module_failure(&anyhow::anyhow!(
            "Failed to parse PKCS #11 URI"
        )));
    }
}
