use crate::command::Command;
use crate::log::Fancy;
use crate::log::MaybeFancy;
use camino::Utf8Path;
use tedge_config::TEdgeConfig;
use tedge_config_engine::federated::FederatedConfig;
use tedge_config_engine::ops::Action;
use tedge_config_engine::ConfigError;
use tedge_config_engine::EnvNote;
use tedge_config_engine::ResolvedValue;
use tedge_config_engine::ValueOrigin;
use yansi::Paint as _;

pub struct MapperGetConfigCommand {
    pub key: String,
    /// Whether to print where the value came from
    pub verbose: bool,
}

#[async_trait::async_trait]
impl Command for MapperGetConfigCommand {
    fn description(&self) -> String {
        format!("get the configuration value for key: '{}'", self.key)
    }

    async fn execute(&self, tedge_config: TEdgeConfig) -> Result<(), MaybeFancy<anyhow::Error>> {
        let fed = tedge_mapper_config::load_federated_config(&tedge_config.config_root())
            .await
            .map_err(anyhow::Error::new)?;
        match fed.resolve(&self.key).map_err(anyhow::Error::new)? {
            Some(resolved) => {
                println!("{}", resolved.value);
                if self.verbose {
                    // On stderr, so a script capturing stdout gets only the
                    // value
                    let source =
                        describe_source(&fed, &self.key, &resolved).map_err(anyhow::Error::new)?;
                    eprintln!("{source}");
                }
            }
            None => {
                eprintln!("The provided config key: '{}' is not set", self.key);
                if self.verbose {
                    let notes = fed.env_notes(&self.key).map_err(anyhow::Error::new)?;
                    for note in notes {
                        eprintln!("  {}", describe_note(&note));
                    }
                }
                std::process::exit(1);
            }
        }
        Ok(())
    }
}

/// Describes where the value of `key` came from, one step per line, each
/// indented one level further than the step before
///
/// For example, a device id derived from a certificate whose path is
/// inherited from the root configuration:
///
/// ```text
///   derived from mappers.c8y.device.cert_path = /etc/tedge/device-certs/tedge-certificate.pem
///     inherited from device.cert_path
///       built-in default
/// ```
///
/// On a terminal, keys are yellow, files and values blue, and environment
/// variables cyan.
fn describe_source(
    fed: &FederatedConfig,
    key: &str,
    resolved: &ResolvedValue,
) -> Result<String, ConfigError> {
    let mut steps = Vec::new();
    push_steps(fed, key, resolved, &mut steps)?;
    let lines: Vec<_> = (1..)
        .zip(steps)
        .map(|(depth, step)| format!("{}{step}", "  ".repeat(depth)))
        .collect();
    Ok(lines.join("\n"))
}

/// Pushes how `key` got its value, then, for each key that `key` took the
/// value from, how that key got its own value
fn push_steps(
    fed: &FederatedConfig,
    key: &str,
    resolved: &ResolvedValue,
    steps: &mut Vec<String>,
) -> Result<(), ConfigError> {
    let notes = notes_suffix(fed, key)?;
    let source_key = &resolved.source_key;
    if source_key == key {
        steps.push(format!("{}{notes}", describe_origin(&resolved.origin)));
        return Ok(());
    }
    let obtained = match &resolved.origin {
        ValueOrigin::Derived { source_value } => {
            format!(
                "derived from {} = {}",
                source_key.yellow(),
                source_value.blue()
            )
        }
        _ => format!("inherited from {}", source_key.yellow()),
    };
    steps.push(format!("{obtained}{notes}"));
    if let Some(source) = fed.resolve(source_key)? {
        push_steps(fed, source_key, &source, steps)?;
    }
    Ok(())
}

fn describe_origin(origin: &ValueOrigin) -> String {
    match origin {
        ValueOrigin::File { path } => format!("set in {}", path.blue()),
        ValueOrigin::Environment { variable } => format!("set by {}", variable.cyan()),
        ValueOrigin::SchemaDefault => "built-in default".to_owned(),
        ValueOrigin::Derived { source_value } => format!("derived from {}", source_value.blue()),
        // `FederatedConfig::resolve` replaces `Explicit` and `Root` with the
        // file or variable that set the value
        ValueOrigin::Explicit => "set in the configuration".to_owned(),
        ValueOrigin::Root => "from the root configuration".to_owned(),
    }
}

/// Describes, in brackets, the environment variables for `key` that did not
/// give `key` its value
fn notes_suffix(fed: &FederatedConfig, key: &str) -> Result<String, ConfigError> {
    let notes = fed.env_notes(key)?;
    Ok(notes
        .iter()
        .map(|note| format!(" ({})", describe_note(note)))
        .collect())
}

fn describe_note(note: &EnvNote) -> String {
    match note {
        EnvNote::Unset { variable } => format!("{} is empty", variable.cyan()),
        EnvNote::Rejected {
            variable,
            value,
            reason,
        } => format!("{}={value} is not valid: {reason}", variable.cyan()),
    }
}

pub struct MapperMutateConfigCommand {
    pub key: String,
    pub action: Action,
    /// Whether a `cloud_type` change may delete keys the new schema lacks
    pub force: bool,
}

impl MapperMutateConfigCommand {
    pub fn set(key: String, value: String) -> Self {
        Self {
            key,
            action: Action::Set(value),
            force: false,
        }
    }

    pub fn unset(key: String) -> Self {
        Self {
            key,
            action: Action::Unset,
            force: false,
        }
    }

    pub fn add(key: String, value: String) -> Self {
        Self {
            key,
            action: Action::Add(value),
            force: false,
        }
    }

    pub fn with_force(self, force: bool) -> Self {
        Self { force, ..self }
    }

    pub fn remove(key: String, value: String) -> Self {
        Self {
            key,
            action: Action::Remove(value),
            force: false,
        }
    }
}

#[async_trait::async_trait]
impl Command for MapperMutateConfigCommand {
    fn description(&self) -> String {
        match &self.action {
            Action::Set(v) => format!("set '{}' to '{v}'", self.key),
            Action::Unset => format!("unset '{}'", self.key),
            Action::Add(v) => format!("add '{v}' to '{}'", self.key),
            Action::Remove(v) => format!("remove '{v}' from '{}'", self.key),
        }
    }

    async fn execute(&self, tedge_config: TEdgeConfig) -> Result<(), MaybeFancy<anyhow::Error>> {
        let result = tedge_mapper_config::mutate_mapper_key(
            &tedge_config.config_root(),
            &self.key,
            self.action.clone(),
            self.force,
        )
        .await;
        match result {
            Err(ConfigError::ChangeDeletesKeys { key, path, deleted }) => {
                let command: Vec<_> = std::env::args().collect();
                let report =
                    refused_change_report(&self.description(), &command, &key, &path, &deleted);
                eprintln!("{report}");
                let error = ConfigError::ChangeDeletesKeys { key, path, deleted };
                Err(Fancy::printed_by_caller(anyhow::Error::new(error)).into())
            }
            result => result.map_err(|e| anyhow::Error::new(e).into()),
        }
    }
}

/// Describes a change refused because it would delete keys, laid out like any
/// other error but with the way to go ahead as a separate hint
///
/// `command` is the command line that was refused; the hint repeats it with
/// `--force`, so it keeps options such as `--config-dir`. On a terminal, keys
/// are yellow like the keys of `tedge config list --doc`, the file is blue
/// and the command is green.
fn refused_change_report(
    description: &str,
    command: &[String],
    key: &str,
    path: &Utf8Path,
    deleted: &[(String, String)],
) -> String {
    let mut report = format!(
        "Error: failed to {description}\n\n\
         Caused by:\n    \
         Changing '{}' would delete these settings from {}:",
        key.yellow(),
        path.blue()
    );
    for (key, reason) in deleted {
        report.push_str(&format!("\n      {}: {reason}", key.yellow()));
    }
    let forced_command = format!("{} --force", shell_words::join(command));
    report.push_str(&format!(
        "\n\nHint: To delete them, run:\n    {}",
        forced_command.green()
    ));
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::bridge::common::strip_ansi;
    use tedge_test_utils::fs::TempTedgeDir;
    use tedge_utils::paths::TedgePaths;

    #[rstest::rstest]
    #[case::unknown_key("mappers.c8y.prod.url", "c8y.example.com")]
    #[case::unknown_mapper("mappers.thingsboard.url", "tb.example.com:8883")]
    #[case::invalid_value("mappers.c8y.auth_method", "token")]
    #[case::invalid_profile_value("mappers.c8y.profiles.prod.auth_method", "token")]
    #[tokio::test]
    async fn a_rejected_write_creates_no_mapper_directory(#[case] key: &str, #[case] value: &str) {
        let dir = TempTedgeDir::new();

        mutate(&dir, key, Action::Set(value.into()))
            .await
            .unwrap_err();

        assert!(
            !dir.path().join("mappers").exists(),
            "a failed write should leave no mappers directory behind"
        );
    }

    #[tokio::test]
    async fn a_rejected_write_keeps_an_existing_mapper_directory() {
        let dir = TempTedgeDir::new();
        dir.dir("mappers").dir("c8y");

        mutate(&dir, "mappers.c8y.auth_method", Action::Set("token".into()))
            .await
            .unwrap_err();

        assert!(dir.path().join("mappers/c8y").is_dir());
    }

    #[tokio::test]
    async fn a_write_creates_the_mapper_file() {
        let dir = TempTedgeDir::new();

        mutate(
            &dir,
            "mappers.c8y.url",
            Action::Set("c8y.example.com".into()),
        )
        .await
        .unwrap();

        assert!(dir.path().join("mappers/c8y/mapper.toml").is_file());
    }

    #[tokio::test]
    async fn a_write_to_a_profile_creates_only_the_profiled_mapper_file() {
        let dir = TempTedgeDir::new();

        mutate(
            &dir,
            "mappers.c8y.profiles.prod.url",
            Action::Set("c8y.example.com".into()),
        )
        .await
        .unwrap();

        assert!(dir.path().join("mappers/c8y.prod/mapper.toml").is_file());
        assert!(!dir.path().join("mappers/c8y").exists());
    }

    #[test]
    fn refused_change_report_ends_with_the_command_that_forces_the_change() {
        let report = refused_change_report(
            "set 'mappers.tb.cloud_type' to 'az'",
            &["tedge", "config", "set", "mappers.tb.cloud_type", "az"].map(String::from),
            "mappers.tb.cloud_type",
            Utf8Path::new("/etc/tedge/mappers/tb/mapper.toml"),
            &[("mappers.tb.url".into(), "no such az setting".into())],
        );

        assert_eq!(
            strip_ansi(&report),
            "Error: failed to set 'mappers.tb.cloud_type' to 'az'\n\n\
             Caused by:\n    \
             Changing 'mappers.tb.cloud_type' would delete these settings from /etc/tedge/mappers/tb/mapper.toml:\n      \
             mappers.tb.url: no such az setting\n\n\
             Hint: To delete them, run:\n    \
             tedge config set mappers.tb.cloud_type az --force"
        );
    }

    async fn mutate(
        dir: &TempTedgeDir,
        key: &str,
        action: Action,
    ) -> Result<(), tedge_config_engine::ConfigError> {
        tedge_mapper_config::mutate_mapper_key(&config_root(dir), key, action, false).await
    }

    fn config_root(dir: &TempTedgeDir) -> TedgePaths {
        TedgePaths::from_root_with_defaults(dir.path(), "", "")
    }
}
