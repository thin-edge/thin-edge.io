use std::path::Path;
use std::path::PathBuf;

use crate::defaults::validate_root_dependencies;
use crate::defaults::EnvNote;
use crate::defaults::ResolvedValue;
use crate::defaults::RootRead;
use crate::defaults::RootResolver;
use crate::defaults::ValueOrigin;
use crate::ops::Action;
use crate::ops::ConfigOps;
use crate::reflect::ConfigError;
use crate::reflect::KeyEntry;

/// A config source mounted below a key prefix such as `mappers.c8y.`.
pub struct ConfigMount {
    pub prefix: String,
    pub source: Box<dyn ConfigOps>,
}

/// Routes config keys across the root config and mounted mapper configs.
pub struct FederatedConfig {
    mounts: Vec<ConfigMount>,
    config_dir: PathBuf,
}

impl FederatedConfig {
    /// Creates an empty federated config using `config_dir` for diagnostics.
    pub fn new(config_dir: &Path) -> Self {
        Self {
            mounts: Vec::new(),
            config_dir: config_dir.to_owned(),
        }
    }

    /// Adds a source under `prefix`; longer prefixes are matched first.
    ///
    /// A source with root references (see `RootDependency`) can only be mounted
    /// once the root config (empty prefix) is mounted, and every reference is
    /// checked against the root config's keys, so a schema referencing a
    /// nonexistent root key is a mount-time error rather than a value that
    /// silently reads as unset.
    pub fn mount(&mut self, prefix: &str, source: Box<dyn ConfigOps>) -> Result<(), ConfigError> {
        if self.mounts.iter().any(|m| m.prefix == prefix) {
            return Err(ConfigError::DuplicatePrefix(prefix.to_owned()));
        }
        let dependencies = source.root_dependencies();
        if prefix.is_empty() {
            if let Some(dep) = dependencies.first() {
                return Err(ConfigError::FromRootInRootConfig {
                    key: dep.key.clone().into_owned(),
                    root_key: dep.root_key.to_owned(),
                });
            }
        } else if let Some(dep) = dependencies.first() {
            let Some(root) = self.root_mount() else {
                return Err(ConfigError::NoRootConfig {
                    key: format!("{prefix}{}", dep.key),
                    root_key: dep.root_key.to_owned(),
                });
            };
            let root_keys: Vec<String> = root.source.entries().into_iter().map(|e| e.key).collect();
            validate_root_dependencies(&dependencies, &root_keys, prefix)?;
        }
        self.mounts.push(ConfigMount {
            prefix: prefix.to_owned(),
            source,
        });
        self.mounts
            .sort_by_key(|a| std::cmp::Reverse(a.prefix.len()));
        Ok(())
    }

    /// Reads the effective value, including defaults that may fall back to root config.
    pub fn read(&self, full_key: &str) -> Result<Option<String>, ConfigError> {
        Ok(self.resolve(full_key)?.map(|resolved| resolved.value))
    }

    /// Reads the effective value along with where it came from
    ///
    /// The source key is a full key, such as `mappers.c8y.url`. For a value
    /// inherited from the root config, the origin is where the root config got
    /// that value, so the origin is never [ValueOrigin::Root].
    pub fn resolve(&self, full_key: &str) -> Result<Option<ResolvedValue>, ConfigError> {
        let (mount, local_key) = self.route(full_key)?;
        let root_mount = self.root_mount();
        let resolve_root = |key: &str, read: RootRead| match (root_mount, read) {
            (Some(m), RootRead::WithDefaults) => m.source.read(key, None),
            (Some(m), RootRead::Explicit) => m.source.read_explicit(key),
            (None, _) => Ok(None),
        };
        // The root config has no root references of its own (mount
        // rejects them), so it never needs (and must not recurse into) a
        // root resolver. Without a root mount no resolver is offered, so a
        // root reference fails loudly instead of reading as unset.
        let resolver: RootResolver = if mount.prefix.is_empty() || root_mount.is_none() {
            None
        } else {
            Some(&resolve_root)
        };
        let resolved = mount
            .source
            .resolve(&local_key, resolver)
            .map_err(|e| self.contextualize(full_key, e))?;
        let Some(resolved) = resolved else {
            return Ok(None);
        };
        let (source_key, origin) = match (resolved.origin, root_mount) {
            (ValueOrigin::Root, Some(root)) => {
                let in_root = root
                    .source
                    .resolve(&resolved.source_key, None)?
                    .expect("the root config just supplied a value for this key");
                (in_root.source_key, in_root.origin)
            }
            (origin, _) => (format!("{}{}", mount.prefix, resolved.source_key), origin),
        };
        Ok(Some(ResolvedValue {
            value: resolved.value,
            source_key,
            origin,
        }))
    }

    /// Returns the environment variables for `full_key` that did not give
    /// `full_key` its value, as described on [ConfigOps::env_notes]
    pub fn env_notes(&self, full_key: &str) -> Result<Vec<EnvNote>, ConfigError> {
        let (mount, local_key) = self.route(full_key)?;
        mount
            .source
            .env_notes(&local_key)
            .map_err(|e| self.contextualize(full_key, e))
    }

    /// Routes a write operation to the mounted source and persists that source.
    pub async fn mutate(&mut self, full_key: &str, action: Action) -> Result<(), ConfigError> {
        let err_key = full_key.to_owned();
        let (mount, local_key) = self.route_mut(full_key)?;
        mount
            .source
            .mutate(&local_key, action)
            .await
            .map_err(|e| Self::contextualize_with(&err_key, e, &self.config_dir, &self.mounts))
    }

    /// Lists keys from every mounted source with each mount prefix applied.
    pub fn all_entries(&self) -> Vec<KeyEntry> {
        self.mounts
            .iter()
            .rev()
            .flat_map(|m| {
                m.source.entries().into_iter().map(|e| KeyEntry {
                    key: format!("{}{}", m.prefix, e.key),
                    doc: e.doc,
                    examples: e.examples,
                    exposable: e.exposable,
                })
            })
            .collect()
    }

    /// Returns the currently mounted prefixes in routing order.
    pub fn mount_prefixes(&self) -> Vec<String> {
        self.mounts.iter().map(|m| m.prefix.clone()).collect()
    }

    fn root_mount(&self) -> Option<&ConfigMount> {
        self.mounts.iter().find(|m| m.prefix.is_empty())
    }

    fn route(&self, key: &str) -> Result<(&ConfigMount, String), ConfigError> {
        for mount in &self.mounts {
            if let Some(local) = key.strip_prefix(&mount.prefix) {
                return Ok((mount, local.to_owned()));
            }
        }
        Err(self.unknown_key_error(key))
    }

    fn route_mut(&mut self, key: &str) -> Result<(&mut ConfigMount, String), ConfigError> {
        // Index lookup avoids computing the error (which hits the filesystem) on success,
        // and sidesteps a mutable-vs-shared borrow conflict a direct loop would cause
        let found = self.mounts.iter().enumerate().find_map(|(i, mount)| {
            let local_key = key.strip_prefix(&mount.prefix)?.to_owned();
            Some((i, local_key))
        });
        match found {
            Some((i, local)) => Ok((&mut self.mounts[i], local)),
            None => Err(make_unknown_key_error(key, &self.config_dir, &self.mounts)),
        }
    }

    fn contextualize(&self, full_key: &str, err: ConfigError) -> ConfigError {
        Self::contextualize_with(full_key, err, &self.config_dir, &self.mounts)
    }

    fn contextualize_with(
        full_key: &str,
        err: ConfigError,
        config_dir: &Path,
        mounts: &[ConfigMount],
    ) -> ConfigError {
        match err {
            ConfigError::UnknownKey(_) => make_unknown_key_error(full_key, config_dir, mounts),
            // The source only knows its local key, which isn't what the user typed
            ConfigError::ParseError(reason) => ConfigError::InvalidKeyValue {
                key: full_key.to_owned(),
                reason,
            },
            other => other,
        }
    }

    fn unknown_key_error(&self, key: &str) -> ConfigError {
        make_unknown_key_error(key, &self.config_dir, &self.mounts)
    }
}

fn make_unknown_key_error(key: &str, config_dir: &Path, _mounts: &[ConfigMount]) -> ConfigError {
    if let Some(rest) = key.strip_prefix("mappers.") {
        if let Some(dot) = rest.find('.') {
            let mapper_name = &rest[..dot];
            let mappers_dir = config_dir.join("mappers");
            let mut known = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&mappers_dir) {
                for entry in entries.flatten() {
                    if entry.path().is_dir() {
                        if let Some(name) = entry.file_name().to_str() {
                            known.push(name.to_owned());
                        }
                    }
                }
            }
            known.sort();
            if !known.contains(&mapper_name.to_owned()) {
                return ConfigError::UnknownMapper {
                    name: mapper_name.to_owned(),
                    mappers_dir,
                    known,
                };
            }
        }
    }
    ConfigError::UnknownKey(key.to_owned())
}
