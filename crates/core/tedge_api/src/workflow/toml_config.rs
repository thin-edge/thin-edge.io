use crate::entity::EntityType;
use crate::mqtt_topics::OperationType;
use crate::script::ShellScript;
use crate::substitution::Record;
use crate::workflow::AwaitHandlers;
use crate::workflow::DefaultHandlers;
use crate::workflow::ExecHandlers;
use crate::workflow::ExitHandlers;
use crate::workflow::GenericCommandState;
use crate::workflow::GenericStateUpdate;
use crate::workflow::IterateHandlers;
use crate::workflow::OperationAction;
use crate::workflow::OperationWorkflow;
use crate::workflow::OperationWorkflows;
use crate::workflow::ScriptDefinitionError;
use crate::workflow::WorkflowDefinitionError;
use serde::de::Error;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::Serializer;
use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Write;
use std::num::ParseIntError;
use std::str::FromStr;
use std::time::Duration;

/// User-friendly representation of an [OperationWorkflow]
///
/// The user view of an operation workflow configured using a TOML file.
#[derive(Clone, Debug, Deserialize)]
pub struct TomlOperationWorkflow {
    /// The operations to which this workflow applies
    pub operation: TomlOperationNames,

    /// The type of the entity this workflow applies
    #[serde(rename = "type", default = "crate::workflow::default_entity_type")]
    pub entity_type: EntityType,

    /// Default handlers used to determine the next state from an action outcome
    #[serde(flatten)]
    pub handlers: TomlExitHandlers,

    /// The states of the state machine
    #[serde(flatten)]
    pub states: HashMap<String, TomlOperationState>,
}

/// The `operation` property of a workflow: a single operation name, or an array of names
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(
    untagged,
    expecting = "an operation name or an array of operation names"
)]
pub enum TomlOperationNames {
    Single(OperationType),
    Array(Vec<OperationType>),
}

impl TomlOperationNames {
    pub fn into_operations(self) -> Vec<OperationType> {
        match self {
            TomlOperationNames::Single(operation) => vec![operation],
            TomlOperationNames::Array(operations) => operations,
        }
    }
}

/// User-friendly representation of an [OperationAction] and associated handlers.
#[derive(Clone, Debug, Deserialize)]
pub struct TomlOperationState {
    /// The action driving the operation when in that state
    #[serde(default, flatten)]
    pub action: TomlOperationAction,

    /// Handlers used to determine the next state from the action outcome
    #[serde(flatten)]
    pub handlers: TomlExitHandlers,

    /// Script producing values to be injected into the sub-operation init state
    #[serde(default)]
    pub input_script: Option<ShellScript>,

    /// Values to be injected into the sub-operation init state
    #[serde(default)]
    pub input: Option<Value>,

    /// Values to be extracted from the sub-operation final state
    #[serde(default)]
    pub output: Option<Value>,

    /// Run the script of this state through sudo, when sudo is enabled and installed
    #[serde(default)]
    pub sudo: bool,
}

/// User-friendly representation of an [OperationAction]
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TomlOperationAction {
    Script(ShellScript),
    BackgroundScript(ShellScript),
    Action(String),
    Operation(String),
    Iterate(String),
}

impl Default for TomlOperationAction {
    fn default() -> Self {
        TomlOperationAction::Action("proceed".to_string())
    }
}

/// User-friendly representation of a [GenericStateUpdate]
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum TomlStateUpdate {
    /// In the simple format, only a status is specified, eg.
    /// `on_error = "<status>"`
    Simple(String),
    /// The simple format is equivalent to a detailed command update
    /// specifying only a status, eg.
    /// `on_error = { status = "<status>" }`
    Detailed(GenericStateUpdate),
}

impl From<TomlStateUpdate> for GenericStateUpdate {
    fn from(value: TomlStateUpdate) -> Self {
        match value {
            TomlStateUpdate::Simple(status) => GenericStateUpdate {
                status,
                reason: None,
            },
            TomlStateUpdate::Detailed(update) => update,
        }
    }
}

impl TryFrom<TomlOperationState> for OperationAction {
    type Error = WorkflowDefinitionError;

    fn try_from(value: TomlOperationState) -> Result<Self, Self::Error> {
        Self::try_from((value, DefaultHandlers::default()))
    }
}

impl TryFrom<(TomlOperationState, DefaultHandlers)> for OperationAction {
    type Error = WorkflowDefinitionError;

    fn try_from(
        (input, defaults): (TomlOperationState, DefaultHandlers),
    ) -> Result<Self, Self::Error> {
        match input.action {
            TomlOperationAction::Script(script) => {
                let handlers = ExitHandlers::try_from((input.handlers, defaults))?;
                Ok(OperationAction::Script(script, input.sudo.into(), handlers))
            }
            TomlOperationAction::BackgroundScript(script) => {
                let handlers = ExecHandlers::try_from((input.handlers, defaults))?;
                Ok(OperationAction::BgScript(
                    script,
                    input.sudo.into(),
                    handlers,
                ))
            }
            TomlOperationAction::Operation(operation) => match operation.strip_prefix("builtin:") {
                None => {
                    let handlers = ExecHandlers::try_from((input.handlers, defaults))?;
                    let input_script = input.input_script;
                    let cmd_input = input.input.try_into()?;
                    Ok(OperationAction::Operation(
                        operation,
                        input_script,
                        cmd_input,
                        handlers,
                    ))
                }
                Some(builtin_operation_name) => {
                    let handlers = ExecHandlers::try_from((input.handlers, defaults))?;
                    Ok(OperationAction::BuiltInOperation(
                        builtin_operation_name.to_string(),
                        handlers,
                    ))
                }
            },
            TomlOperationAction::Iterate(target_json_path) => {
                let handlers = IterateHandlers::try_from((input.handlers, defaults))?;
                let Some(json_path) = GenericCommandState::extract_path(&target_json_path) else {
                    return Err(WorkflowDefinitionError::InvalidPathExpression(
                        target_json_path,
                    ));
                };
                Ok(OperationAction::Iterate(json_path.to_string(), handlers))
            }
            TomlOperationAction::Action(command) => match command.as_str() {
                "cleanup" => Ok(OperationAction::Clear),
                "proceed" => {
                    let on_success: GenericStateUpdate = input
                        .handlers
                        .on_success
                        .map(|u| u.into())
                        .unwrap_or_else(GenericStateUpdate::successful);
                    Ok(OperationAction::MoveTo(on_success))
                }
                "await-agent-restart" => {
                    let handlers = AwaitHandlers::try_from((input.handlers, defaults))?;
                    Ok(OperationAction::AwaitingAgentRestart(handlers))
                }
                "restart-agent" => {
                    let handlers = ExecHandlers::try_new(input.handlers.on_exec.map(|u| u.into()))?;
                    Ok(OperationAction::RestartAgent(handlers))
                }
                "await-operation-completion" => {
                    let handlers = AwaitHandlers::try_from((input.handlers, defaults))?;
                    let cmd_output = input.output.try_into()?;
                    Ok(OperationAction::AwaitOperationCompletion(
                        handlers, cmd_output,
                    ))
                }
                "builtin" => {
                    let exec_handlers = ExecHandlers::try_from((
                        input.handlers.clone(),
                        ExecHandlers::builtin_default(),
                    ))?;
                    let await_handlers = AwaitHandlers::try_from((
                        input.handlers,
                        AwaitHandlers::builtin_default(),
                    ))?;
                    Ok(OperationAction::BuiltIn(exec_handlers, await_handlers))
                }
                "download" => {
                    let handlers = ExitHandlers::try_from(input.handlers)?;
                    let input_excerpt = input.input.try_into()?;
                    Ok(OperationAction::Download(input_excerpt, handlers))
                }
                "upload" => {
                    let handlers = ExitHandlers::try_from(input.handlers)?;
                    let input_excerpt = input.input.try_into()?;
                    Ok(OperationAction::Upload(input_excerpt, handlers))
                }
                _ => {
                    if let Some(builtin) = command.strip_prefix("builtin:") {
                        if let Some((operation, step)) = builtin.split_once(':') {
                            let handlers = ExitHandlers::try_from((input.handlers, defaults))?;
                            let input_excerpt = input.input.try_into()?;
                            return Ok(OperationAction::BuiltInOperationStep(
                                operation.to_string(),
                                step.to_string(),
                                input_excerpt,
                                handlers,
                            ));
                        }
                    }
                    Err(WorkflowDefinitionError::UnknownAction { action: command })
                }
            },
        }
    }
}

impl TryFrom<TomlOperationWorkflow> for OperationWorkflows {
    type Error = WorkflowDefinitionError;

    fn try_from(input: TomlOperationWorkflow) -> Result<Self, Self::Error> {
        let operations = input.operation.into_operations();
        if operations.is_empty() {
            return Err(WorkflowDefinitionError::NoOperation);
        }

        let default_handlers = DefaultHandlers::try_from(input.handlers)?;
        let mut states = HashMap::new();
        for (state, action_spec) in input.states.into_iter() {
            let sudo = action_spec.sudo;
            let action = OperationAction::try_from((action_spec, default_handlers.clone()))?;
            if sudo
                && !matches!(
                    action,
                    OperationAction::Script(..) | OperationAction::BgScript(..)
                )
            {
                return Err(WorkflowDefinitionError::InvalidAction {
                    state,
                    action: format!(
                        "{action} (with `sudo = true`, which applies only to `script` and `background_script`)"
                    ),
                });
            }
            states.insert(state, action);
        }

        let mut workflows: Vec<OperationWorkflow> = Vec::with_capacity(operations.len());
        for operation in operations {
            if workflows
                .iter()
                .any(|workflow| workflow.operation == operation)
            {
                return Err(WorkflowDefinitionError::DuplicatedOperation {
                    operation: operation.to_string(),
                });
            }
            workflows.push(OperationWorkflow::try_new(
                input.entity_type,
                operation,
                default_handlers.clone(),
                states.clone(),
            )?);
        }

        Ok(OperationWorkflows { workflows })
    }
}

/// User-Friendly representation of an [ExitHandlers]; as used in the operation TOML definition files
///
/// A user don't have to give a handler for all possible exit code.
/// - A handler can simply be a string used as the next state for the command.
/// - A handler can be attached to a range of exit code
/// - A wildcard handler can be defined as a default handler
/// - `on_success` is syntactic sugar for `on_exit.0`
/// - `on_error` is syntactic sugar for `on_exit._`
///
/// Some combinations are not valid and are rejected when the operation model is built from its TOML representation.
/// - `on_success` and `on_exit.0` are are synonyms and cannot be both provided
/// - `on_error` and `on_exit._` are are synonyms and cannot be both provided
/// - `on_success` and `on_stdout` are incompatible, as the next state is either determined from the script stdout or its exit codes
/// - `on_exec` is only meaningful in the context of a background script or a builtin action
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct TomlExitHandlers {
    #[serde(skip_serializing_if = "Option::is_none")]
    on_success: Option<TomlStateUpdate>,

    #[serde(skip_serializing_if = "Option::is_none")]
    on_error: Option<TomlStateUpdate>,

    #[serde(skip_serializing_if = "Option::is_none")]
    on_kill: Option<TomlStateUpdate>,

    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    on_exit: HashMap<ExitCodes, TomlStateUpdate>,

    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_second: Option<u64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    on_timeout: Option<TomlStateUpdate>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    on_stdout: Vec<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    on_exec: Option<TomlStateUpdate>,

    #[serde(skip_serializing_if = "Option::is_none")]
    on_next: Option<TomlStateUpdate>,
}

impl TryFrom<TomlExitHandlers> for ExitHandlers {
    type Error = ScriptDefinitionError;

    fn try_from(value: TomlExitHandlers) -> Result<Self, Self::Error> {
        Self::try_from((value, DefaultHandlers::default()))
    }
}

impl TryFrom<(TomlExitHandlers, DefaultHandlers)> for ExitHandlers {
    type Error = ScriptDefinitionError;

    fn try_from(
        (value, defaults): (TomlExitHandlers, DefaultHandlers),
    ) -> Result<Self, Self::Error> {
        let on_error = value.on_error.map(|u| u.into());
        let on_success = value.on_success.map(|u| u.into());
        let on_kill = value.on_kill.map(|u| u.into());
        let on_stdout = value.on_stdout;
        let wildcard = value
            .on_exit
            .get(&ExitCodes::AnyError)
            .map(|u| u.clone().into());
        let on_exit: Vec<(u8, u8, GenericStateUpdate)> = value
            .on_exit
            .into_iter()
            .filter_map(|(code, state)| {
                let state = state.into();
                match code {
                    ExitCodes::Code(x) => Some((x, x, state)),
                    ExitCodes::Range { from, to } => Some((from, to, state)),
                    ExitCodes::AnyError => None,
                }
            })
            .collect();

        // Inject defaults if no error state is given either with: on_error, on_exit._
        let on_error = if on_error.is_none() && wildcard.is_none() {
            Some(defaults.on_error)
        } else {
            on_error
        };

        let timeout = value
            .timeout_second
            .map(Duration::from_secs)
            .or(defaults.timeout);

        ExitHandlers::try_new(
            on_exit, on_success, on_error, on_kill, on_stdout, wildcard, timeout,
        )
    }
}

impl TryFrom<(TomlExitHandlers, DefaultHandlers)> for ExecHandlers {
    type Error = ScriptDefinitionError;

    fn try_from(
        (value, _defaults): (TomlExitHandlers, DefaultHandlers),
    ) -> Result<Self, Self::Error> {
        let on_exec = value.on_exec.map(|u| u.into());
        ExecHandlers::try_new(on_exec)
    }
}

impl TryFrom<(TomlExitHandlers, ExecHandlers)> for ExecHandlers {
    type Error = ScriptDefinitionError;

    fn try_from((value, defaults): (TomlExitHandlers, ExecHandlers)) -> Result<Self, Self::Error> {
        let on_exec = value.on_exec.map(|u| u.into()).or(Some(defaults.on_exec));
        ExecHandlers::try_new(on_exec)
    }
}

impl TryFrom<(TomlExitHandlers, DefaultHandlers)> for AwaitHandlers {
    type Error = ScriptDefinitionError;

    fn try_from(
        (handlers, defaults): (TomlExitHandlers, DefaultHandlers),
    ) -> Result<Self, Self::Error> {
        let timeout = handlers
            .timeout_second
            .map(Duration::from_secs)
            .or(defaults.timeout);
        let on_success: GenericStateUpdate = handlers
            .on_success
            .map(|u| u.into())
            .ok_or(ScriptDefinitionError::MissingOnSuccessHandler)?;
        let on_error = handlers
            .on_error
            .map(|u| u.into())
            .unwrap_or(defaults.on_error);
        let on_timeout = handlers
            .on_timeout
            .map(|u| u.into())
            .unwrap_or(defaults.on_timeout);

        Ok(AwaitHandlers {
            timeout,
            on_success,
            on_error,
            on_timeout,
        })
    }
}

impl TryFrom<(TomlExitHandlers, AwaitHandlers)> for AwaitHandlers {
    type Error = ScriptDefinitionError;

    fn try_from(
        (handlers, defaults): (TomlExitHandlers, AwaitHandlers),
    ) -> Result<Self, Self::Error> {
        let timeout = handlers
            .timeout_second
            .map(Duration::from_secs)
            .or(defaults.timeout);
        let on_success: GenericStateUpdate = handlers
            .on_success
            .map(|u| u.into())
            .unwrap_or(defaults.on_success);
        let on_error = handlers
            .on_error
            .map(|u| u.into())
            .unwrap_or(defaults.on_error);
        let on_timeout = handlers
            .on_timeout
            .map(|u| u.into())
            .unwrap_or(defaults.on_timeout);

        Ok(AwaitHandlers {
            timeout,
            on_success,
            on_error,
            on_timeout,
        })
    }
}

impl TryFrom<(TomlExitHandlers, DefaultHandlers)> for IterateHandlers {
    type Error = WorkflowDefinitionError;

    fn try_from(
        (value, default): (TomlExitHandlers, DefaultHandlers),
    ) -> Result<Self, Self::Error> {
        let on_next = value.on_next.map(|u| u.into()).ok_or_else(|| {
            WorkflowDefinitionError::MissingState {
                state: "on_next".to_string(),
            }
        })?;
        let on_success = value.on_success.map(|u| u.into()).ok_or_else(|| {
            WorkflowDefinitionError::MissingState {
                state: "on_success".to_string(),
            }
        })?;
        let on_error = value.on_error.map(|u| u.into()).unwrap_or(default.on_error);
        Ok(IterateHandlers {
            on_next,
            on_success,
            on_error,
        })
    }
}

impl TryFrom<TomlExitHandlers> for DefaultHandlers {
    type Error = ScriptDefinitionError;

    fn try_from(value: TomlExitHandlers) -> Result<Self, Self::Error> {
        let timeout = value.timeout_second.map(Duration::from_secs);
        let on_timeout = value.on_timeout.map(|u| u.into());
        let on_error = value.on_error.map(|u| u.into());

        Ok(DefaultHandlers::new(timeout, on_error, on_timeout))
    }
}

/// Represent either:
/// - a specific exit code
/// - a range of exit codes
/// - any non-zero code
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub enum ExitCodes {
    Code(u8),
    Range { from: u8, to: u8 },
    AnyError,
}

impl<'de> Deserialize<'de> for ExitCodes {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let exit_code = String::deserialize(deserializer)?;
        exit_code
            .parse()
            .map_err(|err| D::Error::custom(format!("invalid exit: {exit_code}: {err}")))
    }
}

impl Serialize for ExitCodes {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.to_string().serialize(serializer)
    }
}

impl Display for ExitCodes {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ExitCodes::Code(x) => x.fmt(f),
            ExitCodes::Range { from, to } => {
                from.fmt(f)?;
                f.write_char('-')?;
                to.fmt(f)
            }
            ExitCodes::AnyError => f.write_char('_'),
        }
    }
}

impl FromStr for ExitCodes {
    type Err = ParseIntError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "_" {
            return Ok(ExitCodes::AnyError);
        }

        match s.split_once('-') {
            None => Ok(ExitCodes::Code(s.parse()?)),
            Some((from, to)) => Ok(ExitCodes::Range {
                from: from.parse()?,
                to: to.parse()?,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::substitution::EntityDataPart;
    use crate::workflow::Elevation;
    use crate::workflow::GenericStateUpdate;
    use crate::workflow::StateExcerpt;
    use assert_matches::assert_matches;
    use serde_json::json;
    use std::ops::ControlFlow;
    use test_case::test_case;
    use ExitCodes::*;

    #[test]
    fn parse_exit_handlers() {
        let file = r#"
on_exit.0 = "next_state"                                  # next state for an exit status
on_exit.1 = { status = "retry_state", reason = "busy"}    # next status with fields
on_exit.2-5 = { status = "fatal_state", reason = "oops"}  # next state for a range of exit status
on_exit._ = "failed"                                      # wildcard for any other non successful exit
on_kill = { status = "failed", reason = "killed"}         # next status when killed
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        assert_eq!(
            input,
            TomlExitHandlers {
                on_success: None,
                on_error: None,
                on_kill: Some(TomlStateUpdate::Detailed(GenericStateUpdate {
                    status: "failed".to_string(),
                    reason: Some("killed".to_string())
                })),
                on_exit: HashMap::from_iter([
                    (Code(0), TomlStateUpdate::Simple("next_state".to_string())),
                    (
                        Code(1),
                        TomlStateUpdate::Detailed(GenericStateUpdate {
                            status: "retry_state".to_string(),
                            reason: Some("busy".to_string())
                        })
                    ),
                    (
                        Range { from: 2, to: 5 },
                        TomlStateUpdate::Detailed(GenericStateUpdate {
                            status: "fatal_state".to_string(),
                            reason: Some("oops".to_string())
                        })
                    ),
                    (AnyError, TomlStateUpdate::Simple("failed".to_string())),
                ]),
                timeout_second: None,
                on_timeout: None,
                on_stdout: Vec::new(),
                on_exec: None,
                on_next: None,
            }
        )
    }

    #[test]
    fn get_state_update_from_exit_status() {
        let file = r#"
on_exit.0 = "0"
on_exit.3-5 = "3-5"
on_exit._ = "wildcard"
on_kill = "killed"
on_exit.1 = "1"
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let handlers: ExitHandlers = input.try_into().unwrap();
        assert_eq!(handlers.state_update_on_exit("foo.sh", 0).status, "0");
        assert_eq!(handlers.state_update_on_exit("foo.sh", 1).status, "1");
        assert_eq!(
            handlers.state_update_on_exit("foo.sh", 2).status,
            "wildcard"
        );
        assert_eq!(handlers.state_update_on_exit("foo.sh", 3).status, "3-5");
        assert_eq!(handlers.state_update_on_exit("foo.sh", 4).status, "3-5");
        assert_eq!(handlers.state_update_on_exit("foo.sh", 5).status, "3-5");
        assert_eq!(
            handlers.state_update_on_exit("foo.sh", 6).status,
            "wildcard"
        );
        assert_eq!(handlers.state_update_on_kill("foo.sh", 9).status, "killed");
    }

    #[test]
    fn forbid_duplicated_success_handler() {
        let file = r#"
on_exit.0 = "0"
on_success = "success"
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let error = ExitHandlers::try_from(input).unwrap_err();
        assert_eq!(error, ScriptDefinitionError::DuplicatedOnSuccessHandler)
    }

    #[test]
    fn forbid_duplicated_error_handler() {
        let file = r#"
on_exit._ = "wildcard"
on_error = "error"
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let error = ExitHandlers::try_from(input).unwrap_err();
        assert_eq!(error, ScriptDefinitionError::DuplicatedOnErrorHandler)
    }

    #[test]
    fn forbid_overlapping_error_handler() {
        let file = r#"
on_exit.1-5 = "1-5"
on_exit.4-8 = "4-8"
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let error = ExitHandlers::try_from(input).unwrap_err();
        assert_eq!(
            error,
            ScriptDefinitionError::OverlappingHandler {
                first: "1-5".to_string(),
                second: "4-8".to_string()
            }
        )
    }

    #[test]
    fn forbid_ill_defined_range() {
        let file = r#"
on_exit.5-1 = "oops"
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let error = ExitHandlers::try_from(input).unwrap_err();
        assert_eq!(
            error,
            ScriptDefinitionError::IncorrectRange { from: 5, to: 1 }
        )
    }

    #[test]
    fn forbid_combination_of_on_success_and_on_stdout() {
        let file = r#"
on_success = "successful_state"
on_stdout = ["other_successful_state_extracted_from_json"]
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let error = ExitHandlers::try_from(input).unwrap_err();
        assert_eq!(error, ScriptDefinitionError::DuplicatedOnStdoutHandler)
    }

    #[test]
    fn forbid_combination_of_on_exit_0_and_on_stdout() {
        let file = r#"
on_exit.0 = "successful_state"
on_stdout = ["other_successful_state_extracted_from_json"]
        "#;
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let error = ExitHandlers::try_from(input).unwrap_err();
        assert_eq!(error, ScriptDefinitionError::DuplicatedOnStdoutHandler)
    }

    #[test]
    fn default_handlers() {
        let file = "";
        let input: TomlExitHandlers = toml::from_str(file).unwrap();
        let handlers = ExitHandlers::try_from(input).unwrap();
        assert_eq!(
            handlers.state_update_on_exit("foo.sh", 0).status,
            "successful"
        );
        assert_eq!(
            handlers.state_update_on_exit("foo.sh", 1).reason.unwrap(),
            "foo.sh returned exit code 1"
        );
        assert_eq!(
            handlers.state_update_on_kill("foo.sh", 9).reason.unwrap(),
            "foo.sh killed by signal 9"
        );
    }

    #[test]
    fn parse_operation_toml() {
        let file = r#"
operation = "check"
timeout_second = 3600
on_timeout = "timeout"

[step1]
script = "/home/pi/step1.sh"
on_success = "step2"

[step2]
background_script = "/home/pi/reboot.sh arg1 arg2"
on_next = "step3"

[step3]
action = "waiting /home/pi/reboot.sh"
on_success = "successful_reboot"
on_error = "failed_reboot"
"#;
        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        assert_eq!(
            input.operation,
            TomlOperationNames::Single("check".parse().unwrap())
        );
        assert_eq!(input.handlers.timeout_second, Some(3600));
        assert_eq!(
            input.handlers.on_timeout,
            Some(TomlStateUpdate::Simple("timeout".to_string()))
        );
    }

    #[test]
    fn a_workflow_with_no_type_applies_to_main_device() {
        let file = r#"operation = "restart""#;
        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        assert_eq!(input.entity_type, EntityType::MainDevice);
    }

    #[test_case("device", EntityType::MainDevice; "a device")]
    #[test_case("child-device", EntityType::ChildDevice; "a child device")]
    #[test_case("service", EntityType::Service; "a service")]
    fn a_workflow_can_be_typed(type_field: &str, expected: EntityType) {
        let file = format!(
            r#"
operation = "restart"
type = "{type_field}"

[init]
action = "proceed"
on_success = "successful"
"#
        );

        let workflow = OperationWorkflow::from_toml(&file);
        assert_eq!(workflow.entity_type, expected);
    }

    #[test]
    fn a_workflow_with_an_unknown_type_is_rejected() {
        let file = r#"
operation = "restart"
type = "gadget"
"#;
        let error = toml::from_str::<TomlOperationWorkflow>(file).unwrap_err();

        assert!(
            error.to_string().contains(
                "unknown variant `gadget`, expected one of `device`, `child-device`, `service`"
            ),
            "{error}"
        );
    }

    #[test]
    fn reject_script_on_the_failed_state() {
        let file = r#"
operation = "infinite-loop"

[init]
action = "proceed"
on_success = "failed"

[failed]
script = "/some/script/which/fails"
"#;

        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let error = OperationWorkflows::try_from(input).unwrap_err();
        assert_eq!(
            error,
            WorkflowDefinitionError::InvalidAction {
                state: "failed".to_string(),
                action: format!(
                    "{}",
                    OperationAction::Script(
                        ShellScript {
                            command: "/some/script/which/fails".to_string(),
                            args: vec![]
                        },
                        Elevation::None,
                        ExitHandlers::default()
                    )
                ),
            }
        )
    }

    #[test]
    fn a_workflow_can_be_defined_for_an_array_of_operations() {
        let file = r#"
operation = ["start", "stop"]
type = "service"

[init]
action = "proceed"
on_success = "successful"
"#;

        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let definition = OperationWorkflows::try_from(input).unwrap();
        let operations: Vec<_> = definition
            .workflows
            .iter()
            .map(|workflow| (workflow.entity_type, workflow.operation.to_string()))
            .collect();
        assert_eq!(
            operations,
            vec![
                (EntityType::Service, "start".to_string()),
                (EntityType::Service, "stop".to_string())
            ]
        );
        assert_eq!(
            definition.workflows[0].states,
            definition.workflows[1].states
        );
    }

    #[test]
    fn an_empty_array_of_operations_is_rejected() {
        let file = r#"
operation = []

[init]
action = "proceed"
on_success = "successful"
"#;

        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let error = OperationWorkflows::try_from(input).unwrap_err();
        assert_eq!(error, WorkflowDefinitionError::NoOperation);
    }

    #[test]
    fn an_operation_given_twice_is_rejected() {
        let file = r#"
operation = ["start", "stop", "start"]

[init]
action = "proceed"
on_success = "successful"
"#;

        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let error = OperationWorkflows::try_from(input).unwrap_err();
        assert_eq!(
            error,
            WorkflowDefinitionError::DuplicatedOperation {
                operation: "start".to_string()
            }
        );
    }

    #[test]
    fn a_builtin_operation_is_rejected_for_another_operation_awaited_from_a_shared_state() {
        let file = r#"
operation = "software_list"

[init]
script = "/etc/tedge/operations/pick-action.sh"
on_stdout = ["list_first", "update_first"]

[list_first]
operation = "builtin:software_list"
on_exec = "executing"

[update_first]
operation = "builtin:software_update"
on_exec = "executing"

[executing]
action = "await-operation-completion"
on_success = "successful"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let error = OperationWorkflows::try_from(input).unwrap_err();
        assert_eq!(
            error,
            WorkflowDefinitionError::InvalidBuiltinOperation {
                main_operation: "software_list".to_string(),
                builtin_operation: "software_update".to_string()
            }
        );
    }

    #[test]
    fn a_builtin_operation_is_rejected_for_the_other_operations_of_an_array() {
        let file = r#"
operation = ["software_update", "software_check"]

[init]
action = "proceed"
on_success = "scheduled"

[scheduled]
operation = "builtin:software_update"
on_exec = "successful"
"#;

        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let error = OperationWorkflows::try_from(input).unwrap_err();
        assert_eq!(
            error,
            WorkflowDefinitionError::InvalidBuiltinOperation {
                main_operation: "software_check".to_string(),
                builtin_operation: "software_update".to_string()
            }
        );
    }

    #[test]
    fn parse_iterate_toml() {
        let file = r#"
operation = "custom_operation"

[init]
action = "proceed"
on_success = "apply_operation"

[apply_operation]
iterate = "${.payload.target}"
on_next = "next_operation"
on_success = "successful"
on_error = "failed"

[next_operation]
action = "proceed"
on_success = "successful"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
        let workflow = OperationWorkflow::from_toml(file);

        match workflow.states.get("apply_operation").unwrap() {
            OperationAction::Iterate(
                target,
                IterateHandlers {
                    on_next,
                    on_success,
                    on_error,
                },
            ) => {
                assert_eq!(target, ".payload.target");
                assert_eq!(on_next, &"next_operation".into());
                assert_eq!(on_success, &"successful".into());
                assert_eq!(on_error, &"failed".into());
            }
            other => panic!("Expected iterate action, but got {other}"),
        }
    }

    #[test]
    fn iterate_parse_fails_without_on_next() {
        let file = r#"
operation = "custom_operation"

[apply_operation]
iterate = "{.payload.target}"
on_success = "successful"
on_error = "failed"
"#;
        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let res = OperationWorkflows::try_from(input);
        assert_matches!(res, Err(WorkflowDefinitionError::MissingState { state }) if state == *"on_next");
    }

    #[test]
    fn iterate_parse_fails_without_on_success() {
        let file = r#"
operation = "custom_operation"

[apply_operation]
iterate = "{.payload.target}"
on_next = "next_operation"
on_error = "failed"
"#;
        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let res = OperationWorkflows::try_from(input);
        assert_matches!(res, Err(WorkflowDefinitionError::MissingState { state }) if state == *"on_success");
    }

    #[test]
    fn iterate_parse_fails_with_invalid_json_path() {
        let file = r#"
operation = "custom_operation"

[apply_operation]
iterate = "{invalid.json.path}"
on_next = "next_operation"
on_success = "successful"
on_error = "failed"
"#;
        let input: TomlOperationWorkflow = toml::from_str(file).unwrap();
        let res = OperationWorkflows::try_from(input);
        assert_matches!(res, Err(WorkflowDefinitionError::InvalidPathExpression(_)));
    }

    #[test]
    fn parse_download_action() {
        let file = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "download"

[download]
action = "download"
input.url = "${.payload.remoteUrl}"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
        let workflow = OperationWorkflow::from_toml(file);

        match workflow.states.get("download").unwrap() {
            OperationAction::Download(input_excerpt, handlers) => {
                let expected_input = StateExcerpt::from(json!({
                    "url": "${.payload.remoteUrl}"
                }));
                assert_eq!(input_excerpt, &expected_input);
                // Verify handlers are present
                assert_eq!(
                    handlers.state_update_on_exit("download", 0).status,
                    "successful"
                );
            }
            other => panic!("Expected Download action, but got {:?}", other),
        }
    }

    #[test]
    fn parse_config_set_action() {
        let file = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "set"

[set]
action = "builtin:config_update:set"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
        let workflow = OperationWorkflow::from_toml(file);

        match workflow.states.get("set").unwrap() {
            OperationAction::BuiltInOperationStep(operation, step, input_excerpt, handlers) => {
                // Verify operation and step are correct
                assert_eq!(operation, "config_update");
                assert_eq!(step, "set");
                assert_eq!(input_excerpt, &StateExcerpt::try_from(None).unwrap());
                // Verify handlers are present
                assert_eq!(
                    handlers.state_update_on_exit("config_set", 0).status,
                    "successful"
                );
            }
            other => panic!("Expected BuiltInOperationStep action, but got {:?}", other),
        }
    }

    #[test]
    fn parse_upload_action() {
        let file = r#"
operation = "config_snapshot"

[init]
action = "proceed"
on_success = "upload"

[upload]
action = "upload"
input.url = "${.payload.tedgeUrl}"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
        let workflow = OperationWorkflow::from_toml(file);

        match workflow.states.get("upload").unwrap() {
            OperationAction::Upload(input_excerpt, handlers) => {
                let expected_input = StateExcerpt::from(json!({
                    "url": "${.payload.tedgeUrl}"
                }));
                assert_eq!(input_excerpt, &expected_input);
                assert_eq!(
                    handlers.state_update_on_exit("upload", 0).status,
                    "successful"
                );
            }
            other => panic!("Expected Upload action, but got {:?}", other),
        }
    }

    #[test]
    fn parse_config_snapshot_get_action() {
        let file = r#"
operation = "config_snapshot"

[init]
action = "proceed"
on_success = "get"

[get]
action = "builtin:config_snapshot:get"
on_success = "upload"
on_error = "failed"

[upload]
action = "upload"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
        let workflow = OperationWorkflow::from_toml(file);

        match workflow.states.get("get").unwrap() {
            OperationAction::BuiltInOperationStep(operation, step, input_excerpt, handlers) => {
                assert_eq!(operation, "config_snapshot");
                assert_eq!(step, "get");
                assert_eq!(input_excerpt, &StateExcerpt::try_from(None).unwrap());
                assert_eq!(
                    handlers.state_update_on_exit("config_get", 0).status,
                    "upload"
                );
            }
            other => panic!("Expected BuiltInOperationStep action, but got {:?}", other),
        }
    }

    #[test]
    fn sudo_elevates_a_script() {
        let workflow = OperationWorkflow::from_toml(&workflow_with_state(
            r#"
script = "tedge service restart nginx"
sudo = true
on_success = "successful"
"#,
        ));

        assert_matches!(
            workflow.states.get("test"),
            Some(OperationAction::Script(_, Elevation::Sudo, _))
        );
    }

    #[test]
    fn sudo_elevates_a_background_script() {
        let workflow = OperationWorkflow::from_toml(&workflow_with_state(
            r#"
background_script = "reboot"
sudo = true
on_exec = "successful"
"#,
        ));

        assert_matches!(
            workflow.states.get("test"),
            Some(OperationAction::BgScript(_, Elevation::Sudo, _))
        );
    }

    #[test]
    fn get_action_injects_the_payload_into_an_elevated_background_script() {
        let workflow = OperationWorkflow::from_toml(&workflow_with_state(
            r#"
background_script = "systemctl restart ${.payload.serviceName}"
sudo = true
on_exec = "successful"
"#,
        ));
        let state = GenericCommandState::new(
            "te/device/main///cmd/sudo-test/1".try_into().unwrap(),
            "test".to_string(),
            json!({"status": "test", "serviceName": "nginx"}),
        );

        let action = workflow
            .get_action(&state)
            .unwrap()
            .continue_value()
            .unwrap();

        assert_matches!(
            action,
            OperationAction::BgScript(script, Elevation::Sudo, _)
                if script.to_string() == "systemctl restart nginx"
        );
    }

    #[test_case(
        r#"
script = "/etc/tedge/operations/restart.sh ${.entity.twin.name}"
on_success = "successful"
"#;
        "script"
    )]
    #[test_case(
        r#"
background_script = "/etc/tedge/operations/restart.sh ${.entity.twin.name}"
on_exec = "successful"
"#;
        "background script"
    )]
    #[test_case(
        r#"
operation = "${.entity.twin.restartOperation}"
on_exec = "successful"
"#;
        "sub-operation name"
    )]
    #[test_case(
        r#"
operation = "restart"
input_script = "/etc/tedge/operations/restart-input.sh ${.entity.twin.name}"
on_exec = "successful"
"#;
        "sub-operation input script"
    )]
    #[test_case(
        r#"
operation = "restart"
input.name = "${.entity.twin.name}"
on_exec = "successful"
"#;
        "sub-operation input"
    )]
    #[test_case(
        r#"
action = "download"
input.url = "${.entity.twin.configUrl}"
on_success = "successful"
on_error = "failed"
"#;
        "download input"
    )]
    #[test_case(
        r#"
action = "upload"
input.url = "${.entity.twin.configUrl}"
on_success = "successful"
on_error = "failed"
"#;
        "upload input"
    )]
    #[test_case(
        r#"
action = "builtin:config_update:set"
input.setFrom = "${.entity.twin.configPath}"
on_success = "successful"
on_error = "failed"
"#;
        "builtin step input"
    )]
    fn get_action_returns_the_entity_data_part_not_read_yet(state: &str) {
        let workflow = OperationWorkflow::from_toml(&workflow_with_state(state));
        let state = GenericCommandState::new(
            "te/device/main///cmd/sudo-test/1".try_into().unwrap(),
            "test".to_string(),
            json!({"status": "test"}),
        );

        assert_eq!(
            workflow.get_action(&state).unwrap(),
            ControlFlow::Break(EntityDataPart::Twin)
        );
    }

    #[test_case("sudo = false")]
    #[test_case("")]
    fn a_script_is_not_elevated_by_default(sudo: &str) {
        let workflow = OperationWorkflow::from_toml(&workflow_with_state(&format!(
            r#"
script = "tedge service restart nginx"
{sudo}
on_success = "successful"
"#,
        )));

        assert_matches!(
            workflow.states.get("test"),
            Some(OperationAction::Script(_, Elevation::None, _))
        );
    }

    #[test]
    fn sudo_cannot_be_derived_from_the_payload() {
        let file = workflow_with_state(
            r#"
script = "tedge service restart nginx"
sudo = "${.payload.elevate}"
on_success = "successful"
"#,
        );

        assert!(toml::from_str::<TomlOperationWorkflow>(&file).is_err());
    }

    #[test]
    fn sudo_is_rejected_on_a_state_running_no_script() {
        let error = try_workflow_with_state(
            r#"
action = "proceed"
sudo = true
on_success = "successful"
"#,
        )
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "Invalid action on test state: move to successful state \
             (with `sudo = true`, which applies only to `script` and `background_script`)"
        );
    }

    #[test]
    fn sudo_is_rejected_on_a_sub_operation_with_an_input_script() {
        let error = try_workflow_with_state(
            r#"
operation = "restart"
input_script = "/some/script.sh"
sudo = true
on_exec = "successful"
"#,
        )
        .unwrap_err();

        assert_matches!(error, WorkflowDefinitionError::InvalidAction { state, .. } if state == "test");
    }

    #[test]
    fn sudo_false_is_accepted_on_a_state_running_no_script() {
        assert!(try_workflow_with_state(
            r#"
action = "proceed"
sudo = false
on_success = "successful"
"#,
        )
        .is_ok());
    }

    #[test]
    fn an_elevated_script_is_displayed_with_sudo() {
        let workflow = OperationWorkflow::from_toml(&workflow_with_state(
            r#"
script = "tedge service restart nginx"
sudo = true
on_success = "successful"
"#,
        ));

        assert_eq!(
            workflow.states.get("test").unwrap().to_string(),
            "tedge service restart nginx (sudo = true)"
        );
    }

    fn workflow_with_state(state: &str) -> String {
        format!(
            r#"
operation = "sudo-test"

[init]
action = "proceed"
on_success = "test"

[test]
{state}

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#
        )
    }

    fn try_workflow_with_state(state: &str) -> Result<OperationWorkflows, WorkflowDefinitionError> {
        let input: TomlOperationWorkflow = toml::from_str(&workflow_with_state(state)).unwrap();
        OperationWorkflows::try_from(input)
    }
}
