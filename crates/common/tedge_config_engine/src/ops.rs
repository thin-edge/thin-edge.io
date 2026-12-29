use std::collections::HashMap;

use camino::Utf8Path;
use facet::Facet;
use tedge_utils::paths::ManagedFile;

use crate::defaults::AppliedEnv;
use crate::defaults::EnvNote;
use crate::defaults::EnvOverrides;
use crate::defaults::RejectedKey;
use crate::defaults::ResolvedValue;
use crate::defaults::RootDependency;
use crate::defaults::RootResolver;
use crate::defaults::ValueOrigin;
use crate::manager::ConfigManager;
use crate::reflect::list_file_aliases;
use crate::reflect::ConfigError;
use crate::reflect::KeyEntry;

/// A write operation routed through the generic config backend.
#[derive(Clone)]
pub enum Action {
    Set(String),
    Unset,
    Add(String),
    Remove(String),
}

/// Object-safe boundary used to mount different DTO types in one config space.
#[async_trait::async_trait]
pub trait ConfigOps: Send + Sync {
    /// Reads the effective value, formatted as the type of `key`, along with
    /// where the value came from
    ///
    /// The source key is local to this source, except for a value with
    /// [ValueOrigin::Root], whose source key is a key of the root config.
    fn resolve(
        &self,
        key: &str,
        root: RootResolver<'_>,
    ) -> Result<Option<ResolvedValue>, ConfigError>;
    /// Reads the effective value
    fn read(&self, key: &str, root: RootResolver<'_>) -> Result<Option<String>, ConfigError> {
        Ok(self.resolve(key, root)?.map(|resolved| resolved.value))
    }
    /// Reads the value set in the file or the environment, without defaults
    fn read_explicit(&self, key: &str) -> Result<Option<String>, ConfigError>;
    /// Lists the environment variables that were ignored for `key` or that
    /// unset `key`
    ///
    /// A variable with an invalid value is ignored. An empty variable unsets
    /// `key` and hides any value in the file, unless a later variable sets
    /// `key` again.
    fn env_notes(&self, key: &str) -> Result<Vec<EnvNote>, ConfigError>;
    /// Reloads the persisted configuration, applies `action`, and saves it.
    ///
    /// Any environment overrides previously applied to this source are
    /// deliberately discarded before the mutation so they cannot affect the
    /// value being changed or leak into the backing file.
    async fn mutate(&mut self, key: &str, action: Action) -> Result<(), ConfigError>;
    fn entries(&self) -> Vec<KeyEntry>;
    /// The root references this source's schema declares.
    fn root_dependencies(&self) -> Vec<RootDependency>;
}

/// File-backed config operations for a single concrete DTO type.
pub struct TypedConfigOps<T> {
    manager: ConfigManager,
    dto: T,
    file: ManagedFile,
    /// The environment variable that last set or unset each key overridden in
    /// `dto`
    env_variables: HashMap<String, String>,
    /// Keys whose variable has a value that is not valid for that key
    rejected_keys: Vec<RejectedKey>,
    /// Why the file could not be loaded, returned by reads so one broken file
    /// doesn't stop other sources mounted alongside it from loading
    load_error: Option<ConfigError>,
}

impl<T> TypedConfigOps<T>
where
    T: for<'a> Facet<'a> + Default,
{
    /// Loads a DTO from `file`, or starts from `T::default()` if it does not exist.
    ///
    /// A file that cannot be loaded is not an error here: reads from this
    /// source return the load error instead, and writes reload the file.
    pub async fn load(manager: ConfigManager, file: ManagedFile) -> Self {
        let (dto, load_error) = match load_dto(&file, &manager, None).await {
            Ok(dto) => (dto, None),
            Err(e) => (T::default(), Some(e)),
        };
        Self {
            manager,
            dto,
            file,
            env_variables: HashMap::new(),
            rejected_keys: Vec::new(),
            load_error,
        }
    }

    /// Starts from `T::default()` without reading `file`, for a file that doesn't exist yet
    pub fn empty(manager: ConfigManager, file: ManagedFile) -> Self {
        Self {
            manager,
            dto: T::default(),
            file,
            env_variables: HashMap::new(),
            rejected_keys: Vec::new(),
            load_error: None,
        }
    }

    fn check_loaded(&self) -> Result<(), ConfigError> {
        self.load_error.clone().map_or(Ok(()), Err)
    }

    /// Applies the manager's configured environment prefix to this DTO.
    ///
    /// Like the other `apply_env*` methods, returns a warning for each
    /// variable that names an unknown key or has an invalid value.
    pub fn apply_env(&mut self, env: &EnvOverrides) -> Vec<String> {
        self.apply_env_excluding(env, &[])
    }

    /// Applies environment overrides while leaving more specific prefixes untouched.
    pub fn apply_env_excluding(
        &mut self,
        env: &EnvOverrides,
        exclude_prefixes: &[&str],
    ) -> Vec<String> {
        let applied = self.manager.apply_env(&mut self.dto, env, exclude_prefixes);
        self.record_env(applied)
    }

    /// Applies environment overrides using a caller-provided prefix.
    pub fn apply_env_with_prefix(&mut self, prefix: &str, env: &EnvOverrides) -> Vec<String> {
        let all_keys = self.manager.keys::<T>();
        let applied = env.apply_with_prefix(&mut self.dto, prefix, &all_keys);
        self.record_env(applied)
    }

    /// Remembers which variable set or unset each key, returning the warnings
    fn record_env(&mut self, applied: AppliedEnv) -> Vec<String> {
        // A later variable for the same key replaces the earlier variable, just
        // as the later value replaced the earlier value in the DTO
        let overridden = applied.overridden.into_iter();
        self.env_variables
            .extend(overridden.map(|o| (o.key, o.variable)));
        self.rejected_keys.extend(applied.rejected);
        applied.warnings
    }

    /// Returns the in-memory DTO after file and environment inputs have been applied.
    pub fn dto(&self) -> &T {
        &self.dto
    }

    pub fn dto_mut(&mut self) -> &mut T {
        &mut self.dto
    }

    /// Returns the manager that owns this DTO's schema registries.
    pub fn manager(&self) -> &ConfigManager {
        &self.manager
    }

    async fn save(&self, dto: &T) -> Result<(), ConfigError> {
        let write_error = |reason: String| ConfigError::WriteFile {
            path: self.file.path().to_owned(),
            reason,
        };
        let content = facet_toml::to_string(dto).map_err(|e| write_error(e.to_string()))?;
        // facet_toml writes nested groups as inline tables; the toml crate writes
        // `[group]` sections, matching the docs and files written by tedge_config
        let mut table: toml::Table = content
            .parse()
            .map_err(|e: toml::de::Error| write_error(e.to_string()))?;
        // Unsetting the last key of a group leaves the group itself set, but
        // tedge_config doesn't write empty groups
        remove_empty_groups(&mut table);
        let content = toml::to_string(&table).map_err(|e| write_error(e.to_string()))?;
        // Like tedge_config, a file that can't be given tedge ownership is still written
        let file = self.file.clone().warn_and_ignore_permission_errors();
        let parent = file.parent();
        parent
            .ensure()
            .await
            .map_err(|e| write_error(format!("creating {parent}: {e}")))?;
        file.replace_atomic(content)
            .await
            .map_err(|e| write_error(e.to_string()))
    }
}

#[async_trait::async_trait]
impl<T> ConfigOps for TypedConfigOps<T>
where
    T: for<'a> Facet<'a> + Default + Send + Sync,
{
    fn resolve(
        &self,
        key: &str,
        root: RootResolver<'_>,
    ) -> Result<Option<ResolvedValue>, ConfigError> {
        self.check_loaded()?;
        let Some(mut resolved) = self.manager.resolve_with_root(&self.dto, key, root)? else {
            return Ok(None);
        };
        if resolved.origin == ValueOrigin::Explicit {
            resolved.origin = match self.env_variables.get(&resolved.source_key) {
                Some(variable) => ValueOrigin::Environment {
                    variable: variable.clone(),
                },
                None => ValueOrigin::File {
                    path: self.file.path().to_owned(),
                },
            };
            if resolved.source_key == key {
                return Ok(Some(resolved));
            }
        }
        // A default arrives as the string of another key, the root config or
        // the schema, which can be a different type: `c8y.url = example.com`
        // is the default of `c8y.http`, a host and port. Parsing it as this
        // key's type shows it as an explicit value of the key would be shown,
        // here `example.com:443`
        let mut rendered = T::default();
        self.manager
            .set(&mut rendered, key, &resolved.value)
            .map_err(|e| ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: match e {
                    ConfigError::ParseError(reason) => reason,
                    e => e.to_string(),
                },
                source_key: resolved.source_key.clone(),
                origin: resolved.origin.clone(),
                value: resolved.value.clone(),
            })?;
        Ok(self
            .manager
            .get(&rendered, key)?
            .map(|value| ResolvedValue { value, ..resolved }))
    }

    fn read_explicit(&self, key: &str) -> Result<Option<String>, ConfigError> {
        self.check_loaded()?;
        self.manager.get(&self.dto, key)
    }

    fn env_notes(&self, key: &str) -> Result<Vec<EnvNote>, ConfigError> {
        let unset_by = match self.read_explicit(key)? {
            Some(_) => None,
            None => self.env_variables.get(key).cloned(),
        };
        let unset = unset_by.map(|variable| EnvNote::Unset { variable });
        let rejected =
            self.rejected_keys
                .iter()
                .filter(|r| r.key == key)
                .map(|r| EnvNote::Rejected {
                    variable: r.variable.clone(),
                    value: r.value.clone(),
                    reason: r.reason.clone(),
                });
        Ok(unset.into_iter().chain(rejected).collect())
    }

    async fn mutate(&mut self, key: &str, action: Action) -> Result<(), ConfigError> {
        self.manager.check_read_only(key)?;
        // The DTO only holds schema keys, so saving it would delete any other key in the file
        let mut known_keys = self.manager.keys::<T>();
        known_keys.extend(list_file_aliases(T::SHAPE, ""));
        let mut dto = load_dto(&self.file, &self.manager, Some(&known_keys)).await?;
        match action {
            Action::Set(ref value) => self.manager.set(&mut dto, key, value)?,
            Action::Unset => self.manager.unset(&mut dto, key)?,
            Action::Add(ref value) => self.manager.add(&mut dto, key, value)?,
            Action::Remove(ref value) => self.manager.remove(&mut dto, key, value)?,
        }
        self.save(&dto).await?;
        self.dto = dto;
        self.env_variables.clear();
        self.rejected_keys.clear();
        self.load_error = None;
        Ok(())
    }

    fn entries(&self) -> Vec<KeyEntry> {
        self.manager.key_entries::<T>()
    }

    fn root_dependencies(&self) -> Vec<RootDependency> {
        self.manager.root_dependencies()
    }
}

/// Loads the DTO from `file`, first refusing a file with keys outside `known_keys` if given
async fn load_dto<T: for<'a> Facet<'a> + Default>(
    file: &ManagedFile,
    manager: &ConfigManager,
    known_keys: Option<&[String]>,
) -> Result<T, ConfigError> {
    let path = file.path();
    let Some(content) = file
        .read_to_string()
        .await
        .map_err(|e| invalid_file(path, e.to_string()))?
    else {
        return Ok(T::default());
    };
    let table = parse_file(path, &content)?;
    if let Some(known_keys) = known_keys {
        check_no_unknown_keys(path, &table, known_keys)?;
    }
    parse_dto(path, manager, &content, &table)
}

/// Parses the file as TOML, which facet_toml alone does not check strictly
/// (it reads `url = ` as an empty string)
fn parse_file(path: &Utf8Path, content: &str) -> Result<toml::Table, ConfigError> {
    content
        .parse()
        .map_err(|e: toml::de::Error| invalid_file(path, e.to_string()))
}

fn parse_dto<T: for<'a> Facet<'a> + Default>(
    path: &Utf8Path,
    manager: &ConfigManager,
    content: &str,
    table: &toml::Table,
) -> Result<T, ConfigError> {
    facet_toml::from_str(content).map_err(|e| {
        invalid_file(
            path,
            first_invalid_value::<T>(manager, table).unwrap_or_else(|| e.to_string()),
        )
    })
}

fn invalid_file(path: &Utf8Path, reason: String) -> ConfigError {
    ConfigError::InvalidFile {
        path: path.to_owned(),
        reason,
    }
}

/// Finds the first key whose value doesn't parse, as facet_toml's error names
/// neither the full key nor the values it accepts
fn first_invalid_value<T: for<'a> Facet<'a> + Default>(
    manager: &ConfigManager,
    table: &toml::Table,
) -> Option<String> {
    manager.keys::<T>().into_iter().find_map(|key| {
        let value = match toml_value_at(table, &key)? {
            toml::Value::String(s) => s.clone(),
            toml::Value::Array(_) | toml::Value::Table(_) => return None,
            other => other.to_string(),
        };
        let reason = match manager.set(&mut T::default(), &key, &value).err()? {
            ConfigError::ParseError(reason) => reason,
            e => e.to_string(),
        };
        Some(format!("{key}: {reason}"))
    })
}

fn toml_value_at<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let mut segments = key.split('.');
    let mut value = table.get(segments.next()?)?;
    for segment in segments {
        value = value.as_table()?.get(segment)?;
    }
    Some(value)
}

fn check_no_unknown_keys(
    path: &Utf8Path,
    table: &toml::Table,
    known_keys: &[String],
) -> Result<(), ConfigError> {
    let mut unknown = Vec::new();
    collect_unknown_keys(table, "", known_keys, &mut unknown);
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(ConfigError::UnknownKeysInFile {
            path: path.to_owned(),
            keys: unknown,
        })
    }
}

fn collect_unknown_keys(
    table: &toml::Table,
    prefix: &str,
    known_keys: &[String],
    unknown: &mut Vec<String>,
) {
    for (name, value) in table {
        let key = format!("{prefix}{name}");
        if known_keys.contains(&key) {
            continue;
        }
        match value {
            toml::Value::Table(group) => {
                collect_unknown_keys(group, &format!("{key}."), known_keys, unknown)
            }
            _ => unknown.push(key),
        }
    }
}

/// Removes the tables of `table` that hold no values, including ones that
/// only hold empty tables
fn remove_empty_groups(table: &mut toml::Table) {
    table.retain(|_, value| match value {
        toml::Value::Table(group) => {
            remove_empty_groups(group);
            !group.is_empty()
        }
        _ => true,
    });
}
