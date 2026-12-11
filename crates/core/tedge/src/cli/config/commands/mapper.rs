use crate::command::Command;
use crate::log::Fancy;
use crate::log::MaybeFancy;
use camino::Utf8Path;
use tedge_config::TEdgeConfig;
use tedge_config_engine::ops::Action;
use tedge_config_engine::ConfigError;
use yansi::Paint as _;

pub struct MapperGetConfigCommand {
    pub key: String,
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
        match fed.read(&self.key).map_err(anyhow::Error::new)? {
            Some(value) => println!("{value}"),
            None => {
                eprintln!("The provided config key: '{}' is not set", self.key);
                std::process::exit(1);
            }
        }
        Ok(())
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
