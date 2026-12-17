use crate::reflect::config_get;
use crate::reflect::config_set;
use crate::reflect::config_unset;
use crate::reflect::ConfigError;
use camino::Utf8PathBuf;
use facet::Facet;
use std::borrow::Cow;

/// Describes how to produce a value when a config key is not set directly.
#[derive(Debug)]
pub enum DefaultSpec {
    /// A fixed default value stored as the same string accepted by `config set`.
    Value(String),

    /// A fresh default computed each time the key is read.
    Function(fn() -> String),

    /// A required fallback to another key in the same schema.
    FromKey(Cow<'static, str>),

    /// An optional fallback to another key in the same schema.
    FromOptionalKey(Cow<'static, str>),

    /// An optional fallback computed from another key's resolved value
    ///
    /// The source key is resolved with defaults applied, then passed to
    /// `function`. The default is absent if the source key resolves to
    /// nothing or `function` returns `Ok(None)`; an `Err` surfaces as a
    /// [ConfigError::DerivedValue] naming the key, source and reason.
    ///
    /// The function only runs when the key is read, and its result is
    /// memoized per source value for the lifetime of the registry.
    FromKeyVia {
        key: Cow<'static, str>,
        function: DeriveFn,
    },

    /// A fallback to a key owned by the root config.
    ///
    /// Unlike the same-schema fallbacks above, the key always names a key of
    /// the root config, so mounting a schema under a prefix never rewrites it.
    FromRoot(&'static str),

    /// A fallback to a key owned by the root config, only when that key is set
    /// in the root config file or the environment
    ///
    /// The root key's own defaults are not applied, so a root default never
    /// hides why the sources before this one gave nothing.
    FromRootExplicit(&'static str),

    /// The first of several sources that gives a value
    ///
    /// A source whose function fails is skipped like one that gives nothing,
    /// and its error surfaces only if no later source gives a value.
    ///
    /// Only the last source may always give a value: `define_config!` rejects
    /// a source listed after one that does, as it would never be tried.
    FirstOf(Vec<DefaultSpec>),
}

impl DefaultSpec {
    /// The single sources this rule is made of, in the order they are tried
    fn sources(&self) -> &[DefaultSpec] {
        match self {
            Self::FirstOf(sources) => sources,
            single => std::slice::from_ref(single),
        }
    }

    /// The keys of the same schema this rule falls back to
    fn source_keys(&self) -> impl Iterator<Item = &str> {
        self.sources().iter().filter_map(|source| match source {
            Self::FromKey(key) | Self::FromOptionalKey(key) | Self::FromKeyVia { key, .. } => {
                Some(key.as_ref())
            }
            Self::Value(_)
            | Self::Function(_)
            | Self::FromRoot(_)
            | Self::FromRootExplicit(_)
            | Self::FirstOf(_) => None,
        })
    }

    /// The root key this single source falls back to, and which of its values
    fn root_key(&self) -> Option<(&'static str, RootRead)> {
        match self {
            Self::FromRoot(root_key) => Some((root_key, RootRead::WithDefaults)),
            Self::FromRootExplicit(root_key) => Some((root_key, RootRead::Explicit)),
            _ => None,
        }
    }
}

/// A fallible derivation used by [DefaultSpec::FromKeyVia].
pub type DeriveFn = fn(&str) -> Result<Option<String>, String>;

/// A resolved config value together with where it came from
///
/// Resolution turns every value into a string before the reader parses it into
/// the field's type. Carrying the provenance alongside the string lets a parse
/// failure say whether the offending value was written by the user or supplied
/// by the schema, and which key it ultimately came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedValue {
    pub value: String,

    /// The key that supplied the value: the requested key itself, or the end
    /// of a fallback chain
    pub source_key: String,

    pub origin: ValueOrigin,
}

/// How a resolved value was produced
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueOrigin {
    /// Set in the config, without saying whether by the file or the environment
    ///
    /// `TypedConfigOps` knows which, so it reports [Self::File] or
    /// [Self::Environment] instead.
    Explicit,

    /// Set in the config file at `path`
    File { path: Utf8PathBuf },

    /// Set by the environment variable `variable`, overriding the config file
    Environment { variable: String },

    /// A fixed or computed default declared by the schema
    SchemaDefault,

    /// Computed by a `from_key_via` function from `source_value`
    Derived { source_value: String },

    /// Read from the root config
    Root,
}

impl ResolvedValue {
    /// A value the requested key supplied itself, rather than inheriting
    fn own(key: &str, value: String, origin: ValueOrigin) -> Self {
        Self {
            value,
            source_key: key.to_owned(),
            origin,
        }
    }
}

/// Calls a typed derivation and stringifies its value for the defaults engine
///
/// `define_config!` routes `from_key_via` functions through this, so a
/// function with the wrong return type fails to compile with an error
/// stating the expected signature
pub fn derive_to_string<T: std::fmt::Display>(
    function: fn(&str) -> Result<Option<T>, String>,
    source: &str,
) -> Result<Option<String>, String> {
    Ok(function(source)?.map(|value| value.to_string()))
}

/// Memoized [DefaultSpec::FromKeyVia] results, keyed by (field key, source value).
type DerivedCache = std::collections::HashMap<(String, String), Result<Option<String>, String>>;

/// Associates a config key with its defaulting rule.
#[derive(Debug)]
pub struct FieldDefault {
    pub key: Cow<'static, str>,
    pub spec: DefaultSpec,
}

/// Defaulting rules for one config schema.
pub struct DefaultsRegistry {
    defaults: Vec<FieldDefault>,
    derived: std::sync::Mutex<DerivedCache>,
}

/// Callback used by mounted configs to read fallback values from the root config.
///
/// Resolution is fallible so that a broken root reference (see
/// [RootDependency]) surfaces as an error instead of silently reading as unset.
pub type RootResolver<'a> =
    Option<&'a dyn Fn(&str, RootRead) -> Result<Option<String>, ConfigError>>;

/// Which value of a root key a [RootResolver] returns
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootRead {
    /// The value with the root key's defaults applied, for `from_root`
    WithDefaults,

    /// Only a value set in the root config file or the environment, for
    /// `from_root_explicit`
    Explicit,
}

/// A root reference declared by a config schema: `key` in the mounted config
/// falls back to `root_key` in the root config, through a `from_root` or a
/// `from_root_explicit` default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootDependency {
    pub key: Cow<'static, str>,
    pub root_key: &'static str,
}

/// Rejects root references to keys the root config does not define
///
/// `display_prefix` (such as `mappers.c8y.`) is prepended to the offending
/// key in the error so it names the full user-facing key
pub fn validate_root_dependencies(
    dependencies: &[RootDependency],
    root_keys: &[String],
    display_prefix: &str,
) -> Result<(), ConfigError> {
    for dep in dependencies {
        if !root_keys.iter().any(|k| k == dep.root_key) {
            return Err(ConfigError::UnknownRootKey {
                key: format!("{display_prefix}{}", dep.key),
                root_key: dep.root_key.to_owned(),
            });
        }
    }
    Ok(())
}

/// Environment variables captured as data before being applied to a config DTO.
pub struct EnvOverrides {
    vars: Vec<(String, String)>,
}

/// A key set or unset by an environment variable
#[derive(Debug, PartialEq, Eq)]
pub struct OverriddenKey {
    pub key: String,
    pub variable: String,
}

/// A key that keeps its earlier value because its environment variable has a
/// value that is not valid for the key
#[derive(Debug, PartialEq, Eq)]
pub struct RejectedKey {
    pub key: String,
    pub variable: String,
    pub value: String,
    pub reason: String,
}

/// An environment variable that did not give a key its value
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvNote {
    /// The empty variable unset the key, hiding any value the file has for the
    /// key
    Unset { variable: String },
    /// The variable's value is not valid for the key, so the variable had no
    /// effect
    Rejected {
        variable: String,
        value: String,
        reason: String,
    },
}

/// The outcome of applying [EnvOverrides] to a config DTO
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AppliedEnv {
    /// Each key set or unset, with the variable that did so, in the order
    /// applied
    ///
    /// A variable set to the empty string unsets its key.
    pub overridden: Vec<OverriddenKey>,

    /// Each key whose variable has a value that is not valid for that key,
    /// also reported in `warnings`
    pub rejected: Vec<RejectedKey>,

    /// Variables that name an unknown key, or whose value is not valid for the
    /// key they name
    pub warnings: Vec<String>,
}

impl DefaultsRegistry {
    /// Creates a registry and rejects impossible required fallback chains.
    pub fn new(defaults: Vec<FieldDefault>) -> Result<Self, String> {
        let registry = Self {
            defaults,
            derived: <_>::default(),
        };
        registry.validate()?;
        Ok(registry)
    }

    /// Runs a [DefaultSpec::FromKeyVia] derivation, memoizing the result
    /// (including failures) per source value
    fn derive(
        &self,
        field_key: &str,
        source_value: &str,
        function: DeriveFn,
    ) -> Result<Option<String>, String> {
        self.derived
            .lock()
            .unwrap()
            .entry((field_key.to_owned(), source_value.to_owned()))
            .or_insert_with(|| function(source_value))
            .clone()
    }

    pub fn get(&self, key: &str) -> Option<&DefaultSpec> {
        self.defaults.iter().find(|d| d.key == key).map(|d| &d.spec)
    }

    /// Returns the root references this schema declares
    pub fn root_dependencies(&self) -> Vec<RootDependency> {
        self.defaults
            .iter()
            .flat_map(|d| {
                d.spec.sources().iter().filter_map(|source| {
                    let (root_key, _) = source.root_key()?;
                    Some(RootDependency {
                        key: d.key.clone(),
                        root_key,
                    })
                })
            })
            .collect()
    }

    /// Rejects same-schema fallbacks that name a key the schema does not define
    ///
    /// A misspelled `from_key`, `from_optional_key` or `from_key_via` source
    /// would otherwise read as unset forever rather than failing. `from_root`
    /// references name keys of the root config instead, and are checked
    /// separately by [validate_root_dependencies].
    pub fn validate_source_keys(&self, known_keys: &[String]) -> Result<(), String> {
        for field in &self.defaults {
            for source_key in field.spec.source_keys() {
                if !known_keys.iter().any(|k| k == source_key) {
                    return Err(format!(
                        "The default for '{}' falls back to '{source_key}', which is not a key in this schema",
                        field.key
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        for field in &self.defaults {
            // A cycle never reaches a concrete value, whether the keys it is
            // made of are required, optional or derived, so reject every kind
            // when the schema is built rather than when a key is read.
            if let Some(cycle) = self.find_cycle(&field.key) {
                return Err(ConfigError::DefaultCycle { cycle }.to_string());
            }
            if let DefaultSpec::FromKey(source_key) = &field.spec {
                if !self.is_resolvable(source_key) {
                    return Err(format!(
                        "FromKey default for '{}' references '{}', which has no default and may not be set",
                        field.key, source_key
                    ));
                }
            }
        }
        Ok(())
    }

    /// Returns a cycle `key`'s fallback chains run into, if any
    fn find_cycle(&self, key: &str) -> Option<Vec<String>> {
        self.find_cycle_from(key, &mut Vec::new())
    }

    fn find_cycle_from(&self, key: &str, path: &mut Vec<String>) -> Option<Vec<String>> {
        if let Some(start) = path.iter().position(|seen| seen == key) {
            let mut cycle = path[start..].to_vec();
            cycle.push(key.to_owned());
            return Some(cycle);
        }
        let spec = self.get(key)?;
        path.push(key.to_owned());
        let cycle = spec
            .source_keys()
            .find_map(|source| self.find_cycle_from(source, path));
        path.pop();
        cycle
    }

    /// Whether `key`'s chain reaches something that always produces a value
    ///
    /// Only sound on an acyclic chain; [find_cycle] rules that out first.
    fn is_resolvable(&self, key: &str) -> bool {
        self.get(key)
            .is_some_and(|spec| self.is_spec_resolvable(spec))
    }

    fn is_spec_resolvable(&self, spec: &DefaultSpec) -> bool {
        match spec {
            DefaultSpec::Value(_) | DefaultSpec::Function(_) => true,
            DefaultSpec::FromKey(source) => self.is_resolvable(source.as_ref()),
            DefaultSpec::FromOptionalKey(_)
            | DefaultSpec::FromRoot(_)
            | DefaultSpec::FromRootExplicit(_)
            | DefaultSpec::FromKeyVia { .. } => true,
            DefaultSpec::FirstOf(sources) => sources.iter().any(|s| self.is_spec_resolvable(s)),
        }
    }
}

impl EnvOverrides {
    /// Captures the current process environment.
    pub fn from_env() -> Self {
        Self {
            vars: std::env::vars().collect(),
        }
    }

    /// Builds overrides from explicit pairs, usually for tests or controlled callers.
    pub fn from_pairs(vars: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            vars: vars.into_iter().collect(),
        }
    }

    /// Applies variables under `prefix`, translating env-style names to known keys.
    pub fn apply_with_prefix<T: for<'a> Facet<'a>>(
        &self,
        dto: &mut T,
        prefix: &str,
        known_keys: &[String],
    ) -> AppliedEnv {
        self.apply_with_prefix_excluding(dto, prefix, known_keys, &[])
    }

    /// Applies variables under `prefix`, except names claimed by more specific prefixes.
    pub fn apply_with_prefix_excluding<T: for<'a> Facet<'a>>(
        &self,
        dto: &mut T,
        prefix: &str,
        known_keys: &[String],
        exclude_prefixes: &[&str],
    ) -> AppliedEnv {
        let mut applied = AppliedEnv::default();

        for (env_name, value) in &self.vars {
            let Some(raw_key) = env_name.strip_prefix(prefix) else {
                continue;
            };

            if exclude_prefixes.iter().any(|ep| env_name.starts_with(ep)) {
                continue;
            }

            let raw_key = raw_key.to_ascii_lowercase();

            let Some(resolved) = resolve_env_key(&raw_key, known_keys) else {
                applied.warnings.push(format!(
                    "Unknown configuration field \"{raw_key}\" from environment variable {env_name}"
                ));
                continue;
            };

            apply_env_value(dto, resolved, value, env_name, &mut applied);
        }

        applied
    }
}

/// Reads a value from a DTO, applying the key's default rule when unset.
pub fn config_get_with_defaults<T: for<'a> Facet<'a>>(
    dto: &T,
    key: &str,
    defaults: &DefaultsRegistry,
    root_resolver: RootResolver<'_>,
) -> Result<Option<String>, ConfigError> {
    Ok(config_resolve(dto, key, defaults, root_resolver)?.map(|resolved| resolved.value))
}

/// Reads a value from a DTO along with its provenance, applying the key's
/// default rule when unset
pub fn config_resolve<T: for<'a> Facet<'a>>(
    dto: &T,
    key: &str,
    defaults: &DefaultsRegistry,
    root_resolver: RootResolver<'_>,
) -> Result<Option<ResolvedValue>, ConfigError> {
    config_resolve_inner(dto, key, defaults, root_resolver, &mut Vec::new())
}

/// Resolves an env suffix by treating underscores as either literal `_` or `.`.
pub fn resolve_env_key(raw: &str, known_keys: &[String]) -> Option<String> {
    let underscores: Vec<usize> = raw
        .char_indices()
        .filter(|(_, c)| *c == '_')
        .map(|(i, _)| i)
        .collect();

    if underscores.is_empty() {
        return known_keys.iter().find(|k| k.as_str() == raw).cloned();
    }

    let mut candidate = raw.as_bytes().to_vec();
    substitute_underscores(&mut candidate, &underscores, 0, known_keys)
}

fn config_resolve_inner<T: for<'a> Facet<'a>>(
    dto: &T,
    key: &str,
    defaults: &DefaultsRegistry,
    root_resolver: RootResolver<'_>,
    chain: &mut Vec<String>,
) -> Result<Option<ResolvedValue>, ConfigError> {
    // Building the registry rejects cyclic fallbacks, so this is a backstop
    // against unbounded recursion rather than the primary check. Each rule
    // falls back to at most one key, so the keys visited so far form a path:
    // meeting one of them again is a cycle, and the path from that key onwards
    // is the cycle itself.
    if let Some(start) = chain.iter().position(|visited| visited == key) {
        let mut cycle = chain[start..].to_vec();
        cycle.push(key.to_owned());
        return Err(ConfigError::DefaultCycle { cycle });
    }
    chain.push(key.to_owned());

    if let Some(value) = config_get(dto, key)? {
        return Ok(Some(ResolvedValue::own(key, value, ValueOrigin::Explicit)));
    }

    let Some(spec) = defaults.get(key) else {
        return Ok(None);
    };
    resolve_spec(dto, key, spec, defaults, root_resolver, chain)
}

/// Resolves one default rule of `key`
fn resolve_spec<T: for<'a> Facet<'a>>(
    dto: &T,
    key: &str,
    spec: &DefaultSpec,
    defaults: &DefaultsRegistry,
    root_resolver: RootResolver<'_>,
    chain: &mut Vec<String>,
) -> Result<Option<ResolvedValue>, ConfigError> {
    match spec {
        DefaultSpec::Value(v) => Ok(Some(ResolvedValue::own(
            key,
            v.clone(),
            ValueOrigin::SchemaDefault,
        ))),
        DefaultSpec::Function(f) => Ok(Some(ResolvedValue::own(
            key,
            f(),
            ValueOrigin::SchemaDefault,
        ))),
        // A fallback keeps the provenance of whatever the chain ends at, so a
        // failure names the key that actually supplied the value.
        DefaultSpec::FromKey(source_key) => {
            let resolved =
                config_resolve_inner(dto, source_key.as_ref(), defaults, root_resolver, chain)?;
            Ok(Some(resolved.unwrap_or_else(|| {
                panic!("'{key}' defaults to '{source_key}', but '{source_key}' is also not set")
            })))
        }
        DefaultSpec::FromOptionalKey(source_key) => {
            config_resolve_inner(dto, source_key.as_ref(), defaults, root_resolver, chain)
        }
        DefaultSpec::FromKeyVia {
            key: source_key,
            function,
        } => {
            let resolved =
                config_resolve_inner(dto, source_key.as_ref(), defaults, root_resolver, chain)?;
            match resolved {
                None => Ok(None),
                Some(source) => {
                    let derived =
                        defaults
                            .derive(key, &source.value, *function)
                            .map_err(|reason| ConfigError::DerivedValue {
                                key: key.to_owned(),
                                source_key: source_key.to_string(),
                                source_value: source.value.clone(),
                                reason,
                            })?;
                    Ok(derived.map(|value| ResolvedValue {
                        value,
                        source_key: source_key.to_string(),
                        origin: ValueOrigin::Derived {
                            source_value: source.value,
                        },
                    }))
                }
            }
        }
        DefaultSpec::FromRoot(root_key) | DefaultSpec::FromRootExplicit(root_key) => {
            let (_, read) = spec.root_key().expect("both variants name a root key");
            match root_resolver {
                Some(resolve) => Ok(resolve(root_key, read)?.map(|value| ResolvedValue {
                    value,
                    source_key: (*root_key).to_owned(),
                    origin: ValueOrigin::Root,
                })),
                None => Err(ConfigError::NoRootConfig {
                    key: key.to_owned(),
                    root_key: (*root_key).to_owned(),
                }),
            }
        }
        DefaultSpec::FirstOf(sources) => {
            // tedge_config's device ids fall back to the set value when the
            // certificate can't be read, so a failing derivation must not
            // stop the later sources
            let mut derive_error = None;
            for source in sources {
                // Each source extends the chain separately, so a key two
                // sources fall back to is not mistaken for a cycle
                let depth = chain.len();
                let resolved = resolve_spec(dto, key, source, defaults, root_resolver, chain);
                chain.truncate(depth);
                match resolved {
                    Ok(Some(value)) => return Ok(Some(value)),
                    Ok(None) => {}
                    Err(e @ ConfigError::DerivedValue { .. }) => {
                        derive_error.get_or_insert(e);
                    }
                    Err(e) => return Err(e),
                }
            }
            derive_error.map_or(Ok(None), Err)
        }
    }
}

fn apply_env_value<T: for<'a> Facet<'a>>(
    dto: &mut T,
    key: String,
    value: &str,
    env_name: &str,
    applied: &mut AppliedEnv,
) {
    let result = if value.is_empty() {
        config_unset(dto, &key)
    } else {
        config_set(dto, &key, value)
    };
    match result {
        Ok(()) => applied.overridden.push(OverriddenKey {
            key,
            variable: env_name.to_owned(),
        }),
        Err(e) => {
            applied
                .warnings
                .push(format!("Failed to apply {env_name}={value}: {e}"));
            applied.rejected.push(RejectedKey {
                key,
                variable: env_name.to_owned(),
                value: value.to_owned(),
                reason: e.to_string(),
            });
        }
    }
}

fn substitute_underscores(
    candidate: &mut Vec<u8>,
    underscores: &[usize],
    idx: usize,
    known_keys: &[String],
) -> Option<String> {
    if idx == underscores.len() {
        let s = std::str::from_utf8(candidate).ok()?;
        return known_keys.iter().find(|k| k.as_str() == s).cloned();
    }

    let pos = underscores[idx];

    for replacement in *b"_." {
        candidate[pos] = replacement;
        let prefix = std::str::from_utf8(&candidate[..=pos]).ok()?;
        if known_keys.iter().any(|k| k.starts_with(prefix)) {
            if let Some(result) =
                substitute_underscores(candidate, underscores, idx + 1, known_keys)
            {
                return Some(result);
            }
        }
    }

    candidate[pos] = b'_';
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, facet::Facet)]
    struct ViaDto {
        source: Option<String>,
        derived: Option<String>,
    }

    #[test]
    fn from_key_via_derives_value_from_source_key() {
        let defaults = from_key_via_defaults(uppercased);
        let dto = ViaDto {
            source: Some("my-device".into()),
            ..<_>::default()
        };
        assert_eq!(
            config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
            Some("MY-DEVICE".into())
        );
    }

    #[test]
    fn from_key_via_resolves_source_through_its_own_default() {
        let defaults = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "source".into(),
                spec: DefaultSpec::Value("fallback".into()),
            },
            FieldDefault {
                key: "derived".into(),
                spec: DefaultSpec::FromKeyVia {
                    key: "source".into(),
                    function: uppercased,
                },
            },
        ])
        .unwrap();
        let dto = ViaDto::default();

        assert_eq!(
            config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
            Some("FALLBACK".into())
        );
    }

    #[test]
    fn from_key_via_is_unset_when_source_key_is_unset() {
        let defaults = from_key_via_defaults(uppercased);
        let dto = ViaDto::default();

        assert_eq!(
            config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
            None
        );
    }

    #[test]
    fn explicitly_set_value_wins_over_from_key_via_default() {
        let defaults = from_key_via_defaults(uppercased);
        let dto = ViaDto {
            source: Some("my-device".into()),
            derived: Some("explicit".into()),
        };

        assert_eq!(
            config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
            Some("explicit".into())
        );
    }

    #[derive(Debug, Default, facet::Facet)]
    struct RootFallbackDto {
        cert: Option<String>,
    }

    #[test]
    fn from_root_resolves_through_the_root_resolver() {
        let defaults = root_fallback_defaults();
        let dto = RootFallbackDto::default();
        let resolve = |key: &str, _| {
            assert_eq!(key, "device.cert_path");
            Ok(Some("/root/cert.pem".into()))
        };

        assert_eq!(
            config_get_with_defaults(&dto, "cert", &defaults, Some(&resolve)).unwrap(),
            Some("/root/cert.pem".into())
        );
    }

    #[test]
    fn from_root_without_root_config_is_an_error() {
        let defaults = root_fallback_defaults();
        let dto = RootFallbackDto::default();

        let err = config_get_with_defaults(&dto, "cert", &defaults, None).unwrap_err();

        assert_eq!(
            err.to_string(),
            "'cert' can fall back to the root config key 'device.cert_path', but no root config was supplied"
        );
    }

    #[test]
    fn from_root_resolver_errors_propagate() {
        let defaults = root_fallback_defaults();
        let dto = RootFallbackDto::default();
        let resolve = |key: &str, _| Err(ConfigError::UnknownKey(key.to_owned()));

        let err = config_get_with_defaults(&dto, "cert", &defaults, Some(&resolve)).unwrap_err();

        assert!(matches!(err, ConfigError::UnknownKey(key) if key == "device.cert_path"));
    }

    #[test]
    fn explicitly_set_value_needs_no_root_config() {
        let defaults = root_fallback_defaults();
        let dto = RootFallbackDto {
            cert: Some("/local/cert.pem".into()),
        };

        assert_eq!(
            config_get_with_defaults(&dto, "cert", &defaults, None).unwrap(),
            Some("/local/cert.pem".into())
        );
    }

    #[test]
    fn from_key_via_is_unset_when_function_returns_none() {
        let defaults = from_key_via_defaults(|_| Ok(None));
        let dto = ViaDto {
            source: Some("my-device".into()),
            ..<_>::default()
        };

        assert_eq!(
            config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
            None
        );
    }

    #[test]
    fn from_key_via_failure_names_the_key_source_and_reason() {
        let defaults = from_key_via_defaults(|_| Err("file is not a certificate".into()));
        let dto = ViaDto {
            source: Some("/etc/tedge/cert.pem".into()),
            ..<_>::default()
        };

        let err = config_get_with_defaults(&dto, "derived", &defaults, None).unwrap_err();

        assert_eq!(
            err.to_string(),
            "Failed to derive a value for 'derived' from source '/etc/tedge/cert.pem': file is not a certificate"
        );
    }

    #[test]
    fn from_key_via_function_runs_once_per_source_value() {
        let defaults = from_key_via_defaults(counted);
        let dto = ViaDto {
            source: Some("my-device".into()),
            ..<_>::default()
        };
        CALLS.store(0, std::sync::atomic::Ordering::SeqCst);

        for _ in 0..3 {
            assert_eq!(
                config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
                Some("MY-DEVICE".into())
            );
        }

        assert_eq!(CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn root_dependencies_lists_only_from_root_specs() {
        let defaults = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "cert".into(),
                spec: DefaultSpec::FromRoot("device.cert_path"),
            },
            FieldDefault {
                key: "port".into(),
                spec: DefaultSpec::Value("1883".into()),
            },
        ])
        .unwrap();

        assert_eq!(
            defaults.root_dependencies(),
            vec![RootDependency {
                key: "cert".into(),
                root_key: "device.cert_path",
            }]
        );
    }

    #[test]
    fn validate_root_dependencies_rejects_unknown_root_key() {
        let deps = [RootDependency {
            key: "device.cert_path".into(),
            root_key: "device.certificate_path",
        }];
        let root_keys = vec!["device.cert_path".to_owned(), "device.id".to_owned()];

        let err = validate_root_dependencies(&deps, &root_keys, "mappers.c8y.").unwrap_err();

        assert_eq!(
            err.to_string(),
            "'mappers.c8y.device.cert_path' falls back to 'device.certificate_path', which is not a key in the root config"
        );
    }

    #[test]
    fn validate_root_dependencies_accepts_known_root_keys() {
        let deps = [RootDependency {
            key: "device.cert_path".into(),
            root_key: "device.cert_path",
        }];
        let root_keys = vec!["device.cert_path".to_owned()];

        assert!(validate_root_dependencies(&deps, &root_keys, "mappers.c8y.").is_ok());
    }

    #[test]
    fn resolve_env_key_maps_underscore_to_dot_separator() {
        let keys = vec!["mqtt.port".into(), "mqtt.host".into()];

        assert_eq!(
            resolve_env_key("mqtt_port", &keys),
            Some("mqtt.port".into())
        );
    }

    #[test]
    fn underscore_in_key_name_is_preserved_when_it_matches_a_known_key() {
        let keys = vec!["mqtt.bind_address".into(), "mqtt.host".into()];

        assert_eq!(
            resolve_env_key("mqtt_bind_address", &keys),
            Some("mqtt.bind_address".into())
        );
    }

    #[test]
    fn resolve_env_key_handles_multiple_dot_levels() {
        let keys = vec![
            "c8y.proxy.bind.port".into(),
            "c8y.proxy.bind.address".into(),
        ];

        assert_eq!(
            resolve_env_key("c8y_proxy_bind_port", &keys),
            Some("c8y.proxy.bind.port".into())
        );
    }

    #[test]
    fn resolve_unknown_env_key_returns_none() {
        let keys = vec!["mqtt.port".into()];

        assert_eq!(resolve_env_key("unknown_key", &keys), None);
    }

    #[test]
    fn resolve_key_with_25_underscores() {
        let raw = "a_b_c_d_e_f_g_h_i_j_k_l_m_n_o_p_q_r_s_t_u_v_w_x_y_z";
        let dotted: String = raw.replace('_', ".");
        let keys = vec![dotted.clone()];

        assert_eq!(resolve_env_key_or_timeout(raw, &keys), Some(dotted));
    }

    #[test]
    fn no_match_with_25_underscores() {
        let raw = "a_b_c_d_e_f_g_h_i_j_k_l_m_n_o_p_q_r_s_t_u_v_w_x_y_z";
        let keys = vec!["not.a.match".into()];

        assert_eq!(resolve_env_key_or_timeout(raw, &keys), None);
    }

    #[test]
    fn an_explicitly_set_value_is_its_own_source() {
        let defaults = from_key_via_defaults(uppercased);
        let dto = ViaDto {
            source: Some("my-device".into()),
            ..<_>::default()
        };

        assert_eq!(
            config_resolve(&dto, "source", &defaults, None).unwrap(),
            Some(ResolvedValue {
                value: "my-device".into(),
                source_key: "source".into(),
                origin: ValueOrigin::Explicit,
            })
        );
    }

    #[test]
    fn a_fixed_default_is_its_own_source() {
        let defaults = DefaultsRegistry::new(vec![FieldDefault {
            key: "source".into(),
            spec: DefaultSpec::Value("fallback".into()),
        }])
        .unwrap();

        assert_eq!(
            config_resolve(&ViaDto::default(), "source", &defaults, None).unwrap(),
            Some(ResolvedValue {
                value: "fallback".into(),
                source_key: "source".into(),
                origin: ValueOrigin::SchemaDefault,
            })
        );
    }

    #[test]
    fn a_fallback_reports_the_key_at_the_end_of_the_chain() {
        let defaults = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "source".into(),
                spec: DefaultSpec::Value("fallback".into()),
            },
            FieldDefault {
                key: "derived".into(),
                spec: DefaultSpec::FromOptionalKey("source".into()),
            },
        ])
        .unwrap();

        assert_eq!(
            config_resolve(&ViaDto::default(), "derived", &defaults, None).unwrap(),
            Some(ResolvedValue {
                value: "fallback".into(),
                source_key: "source".into(),
                origin: ValueOrigin::SchemaDefault,
            })
        );
    }

    #[test]
    fn a_derived_value_reports_the_source_key_and_the_value_it_was_derived_from() {
        let defaults = from_key_via_defaults(uppercased);
        let dto = ViaDto {
            source: Some("my-device".into()),
            ..<_>::default()
        };

        assert_eq!(
            config_resolve(&dto, "derived", &defaults, None).unwrap(),
            Some(ResolvedValue {
                value: "MY-DEVICE".into(),
                source_key: "source".into(),
                origin: ValueOrigin::Derived {
                    source_value: "my-device".into()
                },
            })
        );
    }

    #[test]
    fn a_value_from_the_root_config_reports_the_root_key() {
        let defaults = root_fallback_defaults();
        let resolve = |_: &str, _| Ok(Some("/root/cert.pem".into()));

        assert_eq!(
            config_resolve(
                &RootFallbackDto::default(),
                "cert",
                &defaults,
                Some(&resolve)
            )
            .unwrap(),
            Some(ResolvedValue {
                value: "/root/cert.pem".into(),
                source_key: "device.cert_path".into(),
                origin: ValueOrigin::Root,
            })
        );
    }

    #[test]
    fn validate_source_keys_rejects_a_fallback_to_an_unknown_key() {
        let defaults = DefaultsRegistry::new(vec![FieldDefault {
            key: "derived".into(),
            spec: DefaultSpec::FromOptionalKey("surce".into()),
        }])
        .unwrap();

        let err = defaults
            .validate_source_keys(&["source".to_owned(), "derived".to_owned()])
            .unwrap_err();

        assert_eq!(
            err,
            "The default for 'derived' falls back to 'surce', which is not a key in this schema"
        );
    }

    #[test]
    fn validate_source_keys_accepts_a_fallback_to_a_known_key() {
        let defaults = from_key_via_defaults(uppercased);

        assert_eq!(
            defaults.validate_source_keys(&["source".to_owned(), "derived".to_owned()]),
            Ok(())
        );
    }

    #[test]
    fn validate_source_keys_ignores_root_and_fixed_defaults() {
        let defaults = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "cert".into(),
                spec: DefaultSpec::FromRoot("device.cert_path"),
            },
            FieldDefault {
                key: "port".into(),
                spec: DefaultSpec::Value("1883".into()),
            },
        ])
        .unwrap();

        assert_eq!(defaults.validate_source_keys(&[]), Ok(()));
    }

    #[test]
    fn a_required_fallback_whose_source_only_falls_back_to_defaultless_keys_is_rejected() {
        let registry = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "id".into(),
                spec: DefaultSpec::FromKey("name".into()),
            },
            FieldDefault {
                key: "name".into(),
                spec: DefaultSpec::FirstOf(vec![DefaultSpec::FromKey("host".into())]),
            },
        ]);

        assert_eq!(
            registry.err(),
            Some(
                "FromKey default for 'id' references 'name', which has no default and may not be set"
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_key_defaulting_to_itself_is_a_cycle() {
        let registry = DefaultsRegistry::new(vec![FieldDefault {
            key: "source".into(),
            spec: DefaultSpec::FromOptionalKey("source".into()),
        }]);

        assert_eq!(
            registry.err(),
            Some("The default for 'source' is cyclic: source -> source".to_owned())
        );
    }

    #[test]
    fn a_cycle_reached_through_a_lead_in_key_reports_only_the_cycle() {
        // `derived` is not part of the cycle it walks into
        let registry = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "derived".into(),
                spec: DefaultSpec::FromOptionalKey("source".into()),
            },
            FieldDefault {
                key: "source".into(),
                spec: DefaultSpec::FromOptionalKey("source".into()),
            },
        ]);

        assert_eq!(
            registry.err(),
            Some("The default for 'source' is cyclic: source -> source".to_owned())
        );
    }

    #[derive(Debug, Default, facet::Facet)]
    struct ChainDto {
        k0: Option<String>,
        k1: Option<String>,
        k2: Option<String>,
        k3: Option<String>,
        k4: Option<String>,
        k5: Option<String>,
        k6: Option<String>,
        k7: Option<String>,
        k8: Option<String>,
        k9: Option<String>,
        k10: Option<String>,
        k11: Option<String>,
    }

    #[test]
    fn a_long_fallback_chain_resolves_rather_than_being_taken_for_a_cycle() {
        let defaults = chain_defaults(DefaultSpec::Value("end".into())).unwrap();

        assert_eq!(
            config_get_with_defaults(&ChainDto::default(), "k0", &defaults, None).unwrap(),
            Some("end".into())
        );
    }

    #[test]
    fn a_long_chain_closing_on_itself_reports_every_key_in_the_cycle() {
        let registry = chain_defaults(DefaultSpec::FromOptionalKey("k0".into()));

        assert_eq!(
            registry.err(),
            Some("The default for 'k0' is cyclic: k0 -> k1 -> k2 -> k3 -> ... (6 more) -> k10 -> k11 -> k0".to_owned())
        );
    }

    #[test]
    fn a_required_fallback_cycle_is_rejected_when_the_registry_is_built() {
        let registry = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "a".into(),
                spec: DefaultSpec::FromKey("b".into()),
            },
            FieldDefault {
                key: "b".into(),
                spec: DefaultSpec::FromKey("a".into()),
            },
        ]);

        assert_eq!(
            registry.err(),
            Some("The default for 'a' is cyclic: a -> b -> a".to_owned())
        );
    }

    #[test]
    fn an_optional_fallback_cycle_is_rejected_when_the_registry_is_built() {
        let registry = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "a".into(),
                spec: DefaultSpec::FromOptionalKey("b".into()),
            },
            FieldDefault {
                key: "b".into(),
                spec: DefaultSpec::FromOptionalKey("a".into()),
            },
        ]);

        assert_eq!(
            registry.err(),
            Some("The default for 'a' is cyclic: a -> b -> a".to_owned())
        );
    }

    #[test]
    fn a_cycle_through_a_later_default_source_is_rejected_when_the_registry_is_built() {
        let registry = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "a".into(),
                spec: DefaultSpec::FirstOf(vec![
                    DefaultSpec::FromOptionalKey("b".into()),
                    DefaultSpec::FromOptionalKey("c".into()),
                ]),
            },
            FieldDefault {
                key: "c".into(),
                spec: DefaultSpec::FromOptionalKey("a".into()),
            },
        ]);

        assert_eq!(
            registry.err(),
            Some("The default for 'a' is cyclic: a -> c -> a".to_owned())
        );
    }

    #[test]
    fn two_default_sources_falling_back_to_the_same_key_are_not_a_cycle() {
        let defaults = DefaultsRegistry::new(vec![FieldDefault {
            key: "derived".into(),
            spec: DefaultSpec::FirstOf(vec![
                DefaultSpec::FromKeyVia {
                    key: "source".into(),
                    function: |_| Ok(None),
                },
                DefaultSpec::FromOptionalKey("source".into()),
            ]),
        }])
        .unwrap();
        let dto = ViaDto {
            source: Some("value".into()),
            ..<_>::default()
        };

        assert_eq!(
            config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
            Some("value".into())
        );
    }

    #[test]
    fn a_failing_default_source_falls_back_to_the_next_one() {
        let defaults = DefaultsRegistry::new(vec![FieldDefault {
            key: "derived".into(),
            spec: DefaultSpec::FirstOf(vec![
                DefaultSpec::FromKeyVia {
                    key: "source".into(),
                    function: |_| Err("unreadable".into()),
                },
                DefaultSpec::FromOptionalKey("source".into()),
            ]),
        }])
        .unwrap();
        let dto = ViaDto {
            source: Some("value".into()),
            ..<_>::default()
        };

        assert_eq!(
            config_get_with_defaults(&dto, "derived", &defaults, None).unwrap(),
            Some("value".into())
        );
    }

    #[test]
    fn a_failing_default_source_is_reported_when_no_later_source_gives_a_value() {
        let defaults = DefaultsRegistry::new(vec![FieldDefault {
            key: "derived".into(),
            spec: DefaultSpec::FirstOf(vec![
                DefaultSpec::FromKeyVia {
                    key: "source".into(),
                    function: |_| Err("unreadable".into()),
                },
                DefaultSpec::FromKeyVia {
                    key: "source".into(),
                    function: |_| Ok(None),
                },
            ]),
        }])
        .unwrap();
        let dto = ViaDto {
            source: Some("value".into()),
            ..<_>::default()
        };

        let err = config_get_with_defaults(&dto, "derived", &defaults, None).unwrap_err();

        assert!(
            matches!(err, ConfigError::DerivedValue { ref reason, .. } if reason == "unreadable"),
            "{err:?}"
        );
    }

    #[test]
    fn a_derivation_reading_a_key_derived_from_itself_is_rejected_when_the_registry_is_built() {
        let registry = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "a".into(),
                spec: DefaultSpec::FromKeyVia {
                    key: "b".into(),
                    function: uppercased,
                },
            },
            FieldDefault {
                key: "b".into(),
                spec: DefaultSpec::FromKeyVia {
                    key: "a".into(),
                    function: uppercased,
                },
            },
        ]);

        assert_eq!(
            registry.err(),
            Some("The default for 'a' is cyclic: a -> b -> a".to_owned())
        );
    }

    #[test]
    fn a_cycle_mixing_required_optional_and_derived_fallbacks_is_rejected() {
        let registry = DefaultsRegistry::new(vec![
            FieldDefault {
                key: "a".into(),
                spec: DefaultSpec::FromKey("b".into()),
            },
            FieldDefault {
                key: "b".into(),
                spec: DefaultSpec::FromOptionalKey("c".into()),
            },
            FieldDefault {
                key: "c".into(),
                spec: DefaultSpec::FromKeyVia {
                    key: "a".into(),
                    function: uppercased,
                },
            },
        ]);

        assert_eq!(
            registry.err(),
            Some("The default for 'a' is cyclic: a -> b -> c -> a".to_owned())
        );
    }

    /// `k0` through `k11` each falling back to the next, with `k11` ending the
    /// chain as `last`
    fn chain_defaults(last: DefaultSpec) -> Result<DefaultsRegistry, String> {
        let mut defaults: Vec<FieldDefault> = (0..11)
            .map(|n| FieldDefault {
                key: format!("k{n}").into(),
                spec: DefaultSpec::FromOptionalKey(format!("k{}", n + 1).into()),
            })
            .collect();
        defaults.push(FieldDefault {
            key: "k11".into(),
            spec: last,
        });
        DefaultsRegistry::new(defaults)
    }

    fn root_fallback_defaults() -> DefaultsRegistry {
        DefaultsRegistry::new(vec![FieldDefault {
            key: "cert".into(),
            spec: DefaultSpec::FromRoot("device.cert_path"),
        }])
        .unwrap()
    }

    fn from_key_via_defaults(function: DeriveFn) -> DefaultsRegistry {
        DefaultsRegistry::new(vec![FieldDefault {
            key: "derived".into(),
            spec: DefaultSpec::FromKeyVia {
                key: "source".into(),
                function,
            },
        }])
        .unwrap()
    }

    fn uppercased(value: &str) -> Result<Option<String>, String> {
        Ok(Some(value.to_uppercase()))
    }

    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn counted(value: &str) -> Result<Option<String>, String> {
        CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        uppercased(value)
    }

    fn resolve_env_key_or_timeout(raw: &str, keys: &[String]) -> Option<String> {
        let raw = raw.to_owned();
        let keys = keys.to_vec();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(resolve_env_key(&raw, &keys));
        });
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("resolve_env_key timed out — likely exponential blowup")
    }
}
