//! Chooses the schema that governs a mapper's `mapper.toml`

use camino::Utf8Path;
use facet::Facet;
use std::fmt;
use tedge_config_engine::list_file_aliases;
use tedge_config_engine::ops::ConfigOps;
use tedge_config_engine::ops::TypedConfigOps;
use tedge_config_engine::ConfigError;
use tedge_config_engine::ConfigManager;
use tedge_config_engine::ConfigSchema;
use tedge_config_engine::EnvOverrides;
use tedge_config_engine::KeyEntry;
use tedge_utils::paths::ManagedFile;

use crate::aws::AwsMapperConfig;
use crate::az::AzMapperConfig;
use crate::c8y::C8yMapperConfig;
use crate::schema::MapperConfig;
use crate::CloudType;

/// The schema a mapper's `cloud_type` selects
///
/// Every operation that depends on the DTO type a mapper is read with is a
/// method here, so the choice of schema is made in one place
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudSchema {
    Generic,
    C8y,
    Az,
    Aws,
}

impl CloudSchema {
    /// Returns the schema for the mapper directory `name` whose file is `file`
    ///
    /// The file's `cloud_type` decides; a file without one falls back to the
    /// directory name, so `mappers/c8y.prod/` is a c8y mapper. A file that
    /// can't be read falls back the same way, and loading it reports why.
    pub async fn resolve(name: &str, file: &ManagedFile) -> Self {
        match cloud_type_in_file(file).await {
            Some(cloud_type) => Self::from(cloud_type),
            None => Self::from_name(name),
        }
    }

    /// Returns the schema a mapper directory without a `cloud_type` uses
    pub fn from_name(name: &str) -> Self {
        let base = name.split_once('.').map_or(name, |(base, _)| base);
        match base.parse::<CloudType>() {
            Ok(cloud_type) if crate::is_builtin_mapper_name(name) => Self::from(cloud_type),
            _ => Self::Generic,
        }
    }

    /// Loads `file` under this schema, applying the environment variables
    /// that start with each of `env_prefixes` in turn, so a variable under a
    /// later prefix overrides one under an earlier prefix
    pub async fn load(
        self,
        config_dir: &Utf8Path,
        file: ManagedFile,
        env_prefixes: &[&str],
        env: &EnvOverrides,
    ) -> Box<dyn ConfigOps> {
        match self {
            Self::C8y => load::<C8yMapperConfig>(config_dir, file, env_prefixes, env).await,
            Self::Az => load::<AzMapperConfig>(config_dir, file, env_prefixes, env).await,
            Self::Aws => load::<AwsMapperConfig>(config_dir, file, env_prefixes, env).await,
            Self::Generic => load::<MapperConfig>(config_dir, file, env_prefixes, env).await,
        }
    }

    /// Starts an empty source under this schema, for a file not written yet
    pub fn empty(self, config_dir: &Utf8Path, file: ManagedFile) -> Box<dyn ConfigOps> {
        match self {
            Self::C8y => empty::<C8yMapperConfig>(config_dir, file),
            Self::Az => empty::<AzMapperConfig>(config_dir, file),
            Self::Aws => empty::<AwsMapperConfig>(config_dir, file),
            Self::Generic => empty::<MapperConfig>(config_dir, file),
        }
    }

    /// Lists the keys of this schema with their docs and examples
    pub fn entries(self, config_dir: &Utf8Path) -> Vec<KeyEntry> {
        match self {
            Self::C8y => entries::<C8yMapperConfig>(config_dir),
            Self::Az => entries::<AzMapperConfig>(config_dir),
            Self::Aws => entries::<AwsMapperConfig>(config_dir),
            Self::Generic => entries::<MapperConfig>(config_dir),
        }
    }

    /// Why this schema can't keep the leaf `key` with its `value`, or `None`
    /// if it can; `table` is a file holding only that key
    pub(crate) fn rejection(
        self,
        config_dir: &Utf8Path,
        key: &str,
        value: &toml::Value,
        table: &toml::Table,
    ) -> Option<Rejection> {
        match self {
            Self::C8y => rejection::<C8yMapperConfig>(config_dir, key, value, table),
            Self::Az => rejection::<AzMapperConfig>(config_dir, key, value, table),
            Self::Aws => rejection::<AwsMapperConfig>(config_dir, key, value, table),
            Self::Generic => rejection::<MapperConfig>(config_dir, key, value, table),
        }
    }
}

/// Why a schema can't keep a key that another schema's file has
pub(crate) enum Rejection {
    /// The schema has no such key
    UnknownKey,
    /// The schema has the key, but doesn't accept its value for this reason
    InvalidValue(String),
}

impl fmt::Display for CloudSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Generic => f.write_str("generic mapper"),
            Self::C8y => f.write_str("c8y"),
            Self::Az => f.write_str("az"),
            Self::Aws => f.write_str("aws"),
        }
    }
}

impl From<CloudType> for CloudSchema {
    fn from(cloud_type: CloudType) -> Self {
        match cloud_type {
            CloudType::C8y => Self::C8y,
            CloudType::Az => Self::Az,
            CloudType::Aws => Self::Aws,
        }
    }
}

async fn cloud_type_in_file(file: &ManagedFile) -> Option<CloudType> {
    let content = file.read_to_string().await.ok()??;
    let table: toml::Table = content.parse().ok()?;
    table.get("cloud_type")?.as_str()?.parse().ok()
}

async fn load<S>(
    config_dir: &Utf8Path,
    file: ManagedFile,
    env_prefixes: &[&str],
    env: &EnvOverrides,
) -> Box<dyn ConfigOps>
where
    S: ConfigSchema,
    S::Dto: for<'a> Facet<'a> + Default + Send + Sync + 'static,
{
    let mut ops = TypedConfigOps::<S::Dto>::load(manager::<S>(config_dir), file).await;
    for prefix in env_prefixes {
        ops.apply_env_with_prefix(prefix, env);
    }
    Box::new(ops)
}

fn empty<S>(config_dir: &Utf8Path, file: ManagedFile) -> Box<dyn ConfigOps>
where
    S: ConfigSchema,
    S::Dto: for<'a> Facet<'a> + Default + Send + Sync + 'static,
{
    Box::new(TypedConfigOps::<S::Dto>::empty(
        manager::<S>(config_dir),
        file,
    ))
}

fn entries<S: ConfigSchema>(config_dir: &Utf8Path) -> Vec<KeyEntry> {
    manager::<S>(config_dir).key_entries::<S::Dto>()
}

fn rejection<S>(
    config_dir: &Utf8Path,
    key: &str,
    value: &toml::Value,
    table: &toml::Table,
) -> Option<Rejection>
where
    S: ConfigSchema,
    S::Dto: for<'a> Facet<'a> + Default,
{
    let manager = manager::<S>(config_dir);
    let known = manager.keys::<S::Dto>().iter().any(|k| k == key)
        || list_file_aliases(<S::Dto as Facet>::SHAPE, "")
            .iter()
            .any(|k| k == key);
    if !known {
        return Some(Rejection::UnknownKey);
    }
    let content = match toml::to_string(table) {
        Ok(content) => content,
        Err(e) => return Some(Rejection::InvalidValue(e.to_string())),
    };
    let toml_error = facet_toml::from_str::<S::Dto>(&content).err()?;
    // facet_toml describes the failure in terms of the value type's fields.
    // Setting the value as `tedge config set` would gives the type's own
    // message, which is written for the user.
    let value = match value {
        toml::Value::String(value) => value.clone(),
        other => other.to_string(),
    };
    let reason = match manager.set(&mut S::Dto::default(), key, &value) {
        Err(ConfigError::ParseError(reason)) => reason,
        _ => toml_error.to_string(),
    };
    Some(Rejection::InvalidValue(reason))
}

fn manager<S: ConfigSchema>(config_dir: &Utf8Path) -> ConfigManager {
    ConfigManager::from_schema::<S>(config_dir.as_std_path())
}
