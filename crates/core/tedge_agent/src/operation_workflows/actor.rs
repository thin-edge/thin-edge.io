use crate::operation_workflows::entity_store_client::EntityData;
use crate::operation_workflows::entity_store_client::EntityStoreClient;
use crate::operation_workflows::entity_store_client::EntityStoreClientError;
use crate::operation_workflows::message_box::CommandDispatcher;
use crate::operation_workflows::message_box::SyncSignalDispatcher;
use crate::operation_workflows::persist::WorkflowRepository;
use crate::shell_execute::SHELL_EXECUTE_OPERATION;
use crate::state_repository::state::AgentStateRepository;
use crate::Capabilities;
use async_trait::async_trait;
use camino::Utf8PathBuf;
use serde_json::json;
use std::collections::HashMap;
use std::process::Output;
use std::time::Duration;
use tedge_actors::fan_in_message_type;
use tedge_actors::Actor;
use tedge_actors::ClientMessageBox;
use tedge_actors::DynSender;
use tedge_actors::LoggingSender;
use tedge_actors::MessageReceiver;
use tedge_actors::RuntimeError;
use tedge_actors::Sender;
use tedge_actors::UnboundedLoggingReceiver;
use tedge_api::entity::EntityType;
use tedge_api::mqtt_topics::Channel;
use tedge_api::mqtt_topics::EntityTopicError;
use tedge_api::mqtt_topics::EntityTopicId;
use tedge_api::mqtt_topics::MqttSchema;
use tedge_api::mqtt_topics::OperationType;
use tedge_api::mqtt_topics::SignalType;
use tedge_api::script::ShellScript;
use tedge_api::workflow::extract_json_output;
use tedge_api::workflow::log::log_dir::OperationLogs;
use tedge_api::workflow::CommandBoard;
use tedge_api::workflow::CommandId;
use tedge_api::workflow::Elevation;
use tedge_api::workflow::GenericCommandData;
use tedge_api::workflow::GenericCommandMetadata;
use tedge_api::workflow::GenericCommandState;
use tedge_api::workflow::GenericStateUpdate;
use tedge_api::workflow::OperationAction;
use tedge_api::workflow::OperationName;
use tedge_api::workflow::OperationStep;
use tedge_api::workflow::OperationStepRequest;
use tedge_api::workflow::OperationStepResponse;
use tedge_api::workflow::WorkflowExecutionError;
use tedge_api::CommandLog;
use tedge_config::SudoCommandBuilder;
use tedge_config::SudoResolution;
use tedge_downloader_ext::DownloadRequest;
use tedge_downloader_ext::DownloadResult;
use tedge_file_system_ext::FsWatchEvent;
use tedge_mqtt_ext::MqttMessage;
use tedge_mqtt_ext::QoS;
use tedge_script_ext::Execute;
use tedge_uploader_ext::UploadRequest;
use tedge_uploader_ext::UploadResult;
use tokio::time::sleep;
use tracing::debug;
use tracing::error;
use tracing::info;
use tracing::warn;

type DownloaderRequest = (String, DownloadRequest);
type DownloaderResult = (String, DownloadResult);
type UploaderRequest = (String, UploadRequest);
type UploaderResult = (String, UploadResult);

/// A generic command state that is published by the [TedgeOperationConverterActor]
/// to itself for further processing .i.e. after a state update
#[derive(Debug)]
pub struct InternalCommandState(GenericCommandState);

#[derive(Debug)]
pub struct ResolvedCommandTarget {
    command_topic: String,
    lookup: TargetLookup,
}

#[derive(Debug)]
enum TargetLookup {
    /// The command is executed by another agent, or its target cannot be confirmed
    Ignored,
    Resolved(EntityType),
    ResolvedWithEntityData(EntityType, EntityData),
    EntityDataUnreadable(EntityType, EntityStoreClientError),
}

pub(crate) struct CommandAwaitingLookup {
    operation: OperationType,
    cmd_id: String,
    state: GenericCommandState,
}

fan_in_message_type!(AgentInput[MqttMessage, InternalCommandState, GenericCommandData, FsWatchEvent, ResolvedCommandTarget] : Debug);

pub struct WorkflowActor {
    pub(crate) mqtt_schema: MqttSchema,
    pub(crate) device_topic_id: EntityTopicId,
    pub(crate) workflow_repository: WorkflowRepository,
    pub(crate) state_repository: AgentStateRepository<CommandBoard>,
    pub(crate) log_dir: OperationLogs,
    pub(crate) capabilities: Capabilities,
    pub(crate) input_receiver: UnboundedLoggingReceiver<AgentInput>,
    pub(crate) builtin_command_dispatcher: CommandDispatcher,
    pub(crate) builtin_operation_step_executor: HashMap<
        (OperationType, OperationStep),
        ClientMessageBox<OperationStepRequest, OperationStepResponse>,
    >,
    pub(crate) sync_signal_dispatcher: SyncSignalDispatcher,
    pub(crate) command_sender: DynSender<InternalCommandState>,
    pub(crate) resolved_target_sender: DynSender<ResolvedCommandTarget>,
    pub(crate) mqtt_publisher: LoggingSender<MqttMessage>,
    pub(crate) script_runner: ClientMessageBox<Execute, std::io::Result<Output>>,
    pub(crate) downloader: ClientMessageBox<DownloaderRequest, DownloaderResult>,
    pub(crate) uploader: ClientMessageBox<UploaderRequest, UploaderResult>,
    pub(crate) entity_store: EntityStoreClient,
    pub(crate) pending_lookups: HashMap<String, CommandAwaitingLookup>,
    pub(crate) tmp_dir: Utf8PathBuf,
    pub(crate) sudo: SudoCommandBuilder,
}

#[async_trait]
impl Actor for WorkflowActor {
    fn name(&self) -> &str {
        "WorkflowActor"
    }

    async fn run(mut self) -> Result<(), RuntimeError> {
        self.workflow_repository.load().await;
        self.publish_operation_capabilities().await?;
        self.load_command_board().await?;

        while let Some(input) = self.input_receiver.recv().await {
            match input {
                AgentInput::MqttMessage(message) => {
                    self.process_mqtt_message(message).await?;
                }
                AgentInput::ResolvedCommandTarget(resolved) => {
                    self.process_resolved_command_target(resolved).await?;
                }
                AgentInput::InternalCommandState(InternalCommandState(command_state)) => {
                    self.process_command_update(command_state).await?;
                }
                AgentInput::GenericCommandData(GenericCommandData::State(new_state)) => {
                    self.process_builtin_command_update(new_state).await?;
                }
                AgentInput::GenericCommandData(GenericCommandData::Metadata(
                    GenericCommandMetadata { operation, payload },
                )) => {
                    self.publish_builtin_capability(operation, payload).await?;
                }
                AgentInput::FsWatchEvent(file_update) => {
                    for updated_capability in self
                        .workflow_repository
                        .update_operation_workflows(
                            &self.mqtt_schema,
                            &self.device_topic_id,
                            file_update,
                        )
                        .await
                    {
                        self.mqtt_publisher.send(updated_capability).await?
                    }
                }
            }
        }
        Ok(())
    }
}

impl WorkflowActor {
    /// The script to launch for a workflow step, through sudo when the step asks for it
    ///
    /// Also returns whether the script is actually launched through sudo.
    async fn launched_script(
        &self,
        script: ShellScript,
        elevation: Elevation,
        log_file: &mut CommandLog,
    ) -> (ShellScript, bool) {
        if elevation == Elevation::None {
            return (script, false);
        }
        let (launched, sudo) = self.sudo.script(script);
        if let Some(warning) = sudo.warning(&launched.command) {
            log_file.log_warning(&warning).await;
        }
        (launched, matches!(sudo, SudoResolution::Sudo(_)))
    }

    /// Check that the sudoers rules allow a script to be run through sudo
    async fn sudo_authorizes(&self, script: &ShellScript) -> bool {
        let sudo = self.sudo.clone();
        let listed = script.clone();
        tokio::task::spawn_blocking(move || sudo.is_authorized(&listed.command, &listed.args))
            .await
            .unwrap_or_else(|err| {
                warn!("Cannot check if sudo allows '{}': {err}", script.command);
                true
            })
    }

    async fn publish_operation_capabilities(&mut self) -> Result<(), RuntimeError> {
        for capability in self
            .workflow_repository
            .capability_messages(&self.mqtt_schema, &self.device_topic_id)
        {
            self.mqtt_publisher.send(capability).await?
        }
        Ok(())
    }

    async fn publish_builtin_capability(
        &mut self,
        operation: OperationName,
        payload: serde_json::Value,
    ) -> Result<(), RuntimeError> {
        let operation = operation.parse().unwrap();
        let meta_topic = self
            .mqtt_schema
            .capability_topic_for(&self.device_topic_id, operation);
        let message = MqttMessage::new(&meta_topic, payload.to_string())
            .with_retain()
            .with_qos(QoS::AtLeastOnce);
        self.mqtt_publisher.send(message).await?;
        Ok(())
    }

    /// Process a command update received from MQTT
    ///
    /// Beware, these updates are coming from external components (the mapper inits and clears commands),
    /// but also from *this* actor as all its state transitions are published over MQTT.
    /// Only the former will be actually processed with [Self::process_command_update].
    async fn process_mqtt_message(&mut self, message: MqttMessage) -> Result<(), RuntimeError> {
        let Ok((target, channel)) = self.mqtt_schema.entity_channel_of(&message.topic) else {
            error!("Unknown topic: {}", message.topic.name);
            return Ok(());
        };
        match channel {
            Channel::Command { operation, cmd_id } => {
                self.process_command_message(message, target, operation, cmd_id)
                    .await
            }
            Channel::Signal { signal_type } => {
                self.process_signal_message(message, signal_type).await
            }
            _ => {
                error!("Unsupported channel: {}", channel);
                Ok(())
            }
        }
    }

    async fn process_signal_message(
        &mut self,
        _message: MqttMessage,
        signal_type: SignalType,
    ) -> Result<(), RuntimeError> {
        match signal_type {
            SignalType::Sync => {
                info!("Received sync signal, requesting all builtin actors to sync");
                self.sync_signal_dispatcher.sync_all().await?;
            }
            SignalType::SyncOperation(operation) => match operation {
                OperationType::ConfigSnapshot | OperationType::ConfigUpdate => {
                    warn!("Sync signal for sync_config_snapshot or sync_config_update isn't supported. Use 'sync_config' signal instead.");
                }
                operation => {
                    info!(
                        "Received sync signal for {}, requesting the corresponding actor to sync",
                        operation
                    );
                    self.sync_signal_dispatcher.sync(operation).await?;
                }
            },
            SignalType::Custom(signal) => {
                match signal.as_str() {
                    "sync_config" => {
                        info!("Received sync_config signal, requesting the builtin config actor to sync");
                        // Sending sync signal ConfigSnapshot but not ConfigUpdate is fine
                        // as the actor syncs the cmd metadata for both on receipt of either signal
                        self.sync_signal_dispatcher
                            .sync(OperationType::ConfigSnapshot)
                            .await?;
                    }
                    _ => {
                        // Custom signal types are not handled yet
                    }
                }
            }
        }
        Ok(())
    }

    async fn process_command_message(
        &mut self,
        message: MqttMessage,
        target: EntityTopicId,
        operation: OperationType,
        cmd_id: String,
    ) -> Result<(), RuntimeError> {
        if !self.is_operation_enabled(&operation) {
            info!("Ignoring {operation} operation because it is disabled in agent capabilities");
            return Ok(());
        }
        let Ok(state) = GenericCommandState::from_command_message(&message) else {
            error!("Invalid command payload: {}", message.topic.name);
            return Ok(());
        };

        if state.is_init() {
            self.process_new_command(target, operation, cmd_id, state)
                .await
        } else {
            self.process_running_command(target, operation, cmd_id, state)
                .await
        }
    }

    async fn process_new_command(
        &mut self,
        target: EntityTopicId,
        operation: OperationType,
        cmd_id: String,
        state: GenericCommandState,
    ) -> Result<(), RuntimeError> {
        let own_device = target == self.device_topic_id;
        // Workflows with `type = "device"` are looked up with the key `EntityType::MainDevice`,
        // even when the agent is running on a child device.
        let entity_type = if own_device {
            EntityType::MainDevice
        } else {
            EntityType::Service
        };
        self.workflow_repository
            .load_latest_version(entity_type, &operation.name())
            .await;
        let needs_entity_data = self
            .workflow_repository
            .uses_entity_data(entity_type, &operation);
        if own_device && !needs_entity_data {
            return self
                .process_external_update(entity_type, operation, cmd_id, state)
                .await;
        }
        let command = CommandAwaitingLookup {
            operation,
            cmd_id,
            state,
        };
        self.start_target_lookup(target, command, needs_entity_data);
        Ok(())
    }

    async fn process_running_command(
        &mut self,
        target: EntityTopicId,
        operation: OperationType,
        cmd_id: String,
        state: GenericCommandState,
    ) -> Result<(), RuntimeError> {
        // Without removing the command from pending_lookups here, the agent would start it when its lookup completes,
        // even if it has been cleared meanwhile, and publish states such as `executing` on the cleared topic.
        self.pending_lookups.remove(&state.topic.name);

        let entity_type = if target == self.device_topic_id {
            EntityType::MainDevice
        } else if let Some(command) = self
            .workflow_repository
            .pending_commands()
            .entry(&state.topic.name)
        {
            // If the command is in progress on this device, the entity type is already recorded in the command board
            command.entity_type
        } else {
            // A non-init state command that is not registered in the command board means it was not started by this agent, so it must be ignored
            return Ok(());
        };
        self.process_external_update(entity_type, operation, cmd_id, state)
            .await
    }

    /// Look up the target of a command in a background task, not to block the processing of other messages
    fn start_target_lookup(
        &mut self,
        target: EntityTopicId,
        command: CommandAwaitingLookup,
        needs_entity_data: bool,
    ) {
        let command_topic = command.state.topic.name.clone();
        // A lookup already running for this command applies to the latest state of the command
        if self
            .pending_lookups
            .insert(command_topic.clone(), command)
            .is_some()
        {
            return;
        }

        let mut entity_store = self.entity_store.clone();
        let mut sender = self.resolved_target_sender.sender_clone();
        let own_device = self.device_topic_id.clone();
        tokio::spawn(async move {
            let resolved = ResolvedCommandTarget {
                command_topic,
                lookup: resolve_command_target(
                    &mut entity_store,
                    &own_device,
                    &target,
                    needs_entity_data,
                )
                .await,
            };
            if sender.send(resolved).await.is_err() {
                debug!("The command addressed to {target} is dropped, as the workflow actor has stopped");
            }
        });
    }

    async fn process_resolved_command_target(
        &mut self,
        resolved: ResolvedCommandTarget,
    ) -> Result<(), RuntimeError> {
        let Some(CommandAwaitingLookup {
            operation,
            cmd_id,
            state,
        }) = self.pending_lookups.remove(&resolved.command_topic)
        else {
            return Ok(());
        };
        match resolved.lookup {
            TargetLookup::Ignored => Ok(()),
            TargetLookup::Resolved(entity_type) => {
                self.process_external_update(entity_type, operation, cmd_id, state)
                    .await
            }
            TargetLookup::ResolvedWithEntityData(entity_type, data) => {
                let state = state.with_entity_data(&data.registration, data.twin);
                self.process_external_update(entity_type, operation, cmd_id, state)
                    .await
            }
            TargetLookup::EntityDataUnreadable(entity_type, err) => {
                let Some((state, mut log_file)) = self
                    .apply_external_update(entity_type, operation, cmd_id, state)
                    .await?
                else {
                    return Ok(());
                };
                let reason = format!("Failed to read the data of the target entity: {err}");
                error!("Command {} cannot be processed: {reason}", state.topic.name);
                let failed_state = state.update(GenericStateUpdate::failed(reason));
                self.publish_command_state(failed_state, &mut log_file)
                    .await
            }
        }
    }

    async fn process_external_update(
        &mut self,
        entity_type: EntityType,
        operation: OperationType,
        cmd_id: String,
        state: GenericCommandState,
    ) -> Result<(), RuntimeError> {
        if let Some((state, _)) = self
            .apply_external_update(entity_type, operation, cmd_id, state)
            .await?
        {
            self.process_command_update(state).await?;
        }
        Ok(())
    }

    async fn apply_external_update(
        &mut self,
        entity_type: EntityType,
        operation: OperationType,
        cmd_id: String,
        state: GenericCommandState,
    ) -> Result<Option<(GenericCommandState, CommandLog)>, RuntimeError> {
        let step = state.status.clone();

        let mut log_file = self.open_command_log(&state, &operation, &cmd_id).await;

        match self
            .workflow_repository
            .apply_external_update(entity_type, &operation, state)
            .await
        {
            Ok(None) => (),
            Ok(Some(new_state)) => {
                self.persist_command_board().await?;
                if new_state.is_init() {
                    let new_state = new_state.with_log_path(&log_file.path);
                    return Ok(Some((new_state, log_file)));
                }
            }
            Err(WorkflowExecutionError::UnknownOperation { operation }) => {
                info!("Ignoring {operation} operation which is not registered");
            }
            Err(WorkflowExecutionError::DuplicatedRequest { topic }) => {
                error!(
                    "{operation} operation request cannot be processed: Two concurrent requests are under execution on the same topic: {topic}"
                );
            }
            Err(err) => {
                error!("{operation} operation request cannot be processed: {err}");
                log_file.log_step(&step, &format!("Error: {err}\n")).await;
            }
        }

        Ok(None)
    }

    /// Process a command state update taking any action as defined by the workflow
    ///
    /// A new state can be received:
    /// - from MQTT as for init and clear messages
    /// - from the engine itself when a progress is made
    /// - from one of the builtin operation actors
    async fn process_command_update(
        &mut self,
        state: GenericCommandState,
    ) -> Result<(), RuntimeError> {
        let Ok((target, operation, cmd_id)) = self.extract_command_identifiers(&state.topic.name)
        else {
            error!("Unknown command channel: {}", state.topic.name);
            return Ok(());
        };
        if !self.is_operation_enabled(&operation) {
            info!("Ignoring {operation} operation because it is disabled in agent capabilities");
            return Ok(());
        }

        // Notify actors listening for the completion of this operation.
        // Workflow operations built from `builtin:<op>:<step>` actions (e.g. the default
        // config_update) never flow through `process_builtin_command_update`, so their
        // completion must be signalled here; otherwise listeners such as the log manager
        // (which re-scans supported log types on config/software updates) are never notified.
        if state.is_finished() {
            self.sync_listener_actors(&state).await?;
        }

        let mut log_file = self.open_command_log(&state, &operation, &cmd_id).await;

        let action = match self.workflow_repository.get_action(&state) {
            Ok(action) => action,
            Err(WorkflowExecutionError::UnknownStep { operation, step }) => {
                info!("No action defined for {operation} operation {step} step");
                log_file.log_step(&step, "No action defined").await;
                return Ok(());
            }
            Err(err) => {
                error!("{operation} operation request cannot be processed: {err}");
                log_file
                    .log_step(&state.status, &format!("Error: {err}\n"))
                    .await;
                return Ok(());
            }
        };

        log_file.log_state_action(&state, &action).await;

        match action {
            OperationAction::Clear => {
                if let Some(invoking_command) =
                    self.workflow_repository.invoking_command_state(&state)
                {
                    log_file
                        .log_info(&format!(
                            "Resuming invoking command {}",
                            invoking_command.topic.as_ref()
                        ))
                        .await;
                    self.command_sender
                        .send(InternalCommandState(invoking_command.clone()))
                        .await?;
                } else {
                    info!(
                        "Waiting {} {operation} operation to be cleared",
                        state.status
                    );
                }
                Ok(())
            }
            OperationAction::MoveTo(next_step) => {
                info!("Moving {operation} operation to state: {next_step}");
                let new_state = state.move_to(next_step);
                self.publish_command_state(new_state, &mut log_file).await
            }
            OperationAction::BuiltIn(_, _) => {
                let step = &state.status;
                info!("Processing {operation} operation {step} step");

                Ok(self.builtin_command_dispatcher.send(state).await?)
            }
            OperationAction::BuiltInOperation(ref builtin_op, ref handlers) => {
                let step = &state.status;
                info!("Executing builtin:{builtin_op} operation {step} step");

                // Fork a builtin state
                let builtin_state = action.adapt_builtin_request(state.clone());

                // Move to the next state to await the builtin operation outcome
                let new_state = state.update(handlers.on_exec.clone());
                self.publish_command_state(new_state, &mut log_file).await?;

                // Forward the command to the builtin operation actor
                Ok(self.builtin_command_dispatcher.send(builtin_state).await?)
            }
            OperationAction::RestartAgent(handlers) => {
                let next_state = &handlers.on_exec.status;
                info!("Moving {operation} operation to {next_state} state before restarting agent");

                // First, move to the on_exec state and persist it
                let new_state = state.clone().update(handlers.on_exec);
                self.publish_command_state(new_state, &mut log_file).await?;

                // Now request a shutdown to the runtime for a graceful shutdown
                // The agent will be restarted by systemd and resume from the persisted state
                log_file.log_info("Shutting down agent for restart").await;

                Err(RuntimeError::RestartRequired)
            }
            OperationAction::AwaitingAgentRestart(handlers) => {
                let step = &state.status;
                info!("{operation} operation {step} waiting for agent restart");
                // The following sleep is expected to be interrupted by a restart
                sleep(handlers.timeout.unwrap_or_default() + Duration::from_secs(60)).await;
                // As the sleep completes, it means the agent was not restarted
                // hence the operation is moved to its `on_timeout` target state
                let new_state = state.update(handlers.on_timeout);
                self.publish_command_state(new_state, &mut log_file).await
            }
            OperationAction::Script(script, elevation, handlers) => {
                let step = &state.status;
                info!("Processing {operation} operation {step} step with script: {script}");

                let original = script.clone();
                let (script, through_sudo) =
                    self.launched_script(script, elevation, &mut log_file).await;
                let launched_program = script.command.clone();
                let command_line = script.to_string();
                let command = {
                    let command = Execute::new(script.command, script.args);
                    match (
                        handlers.graceful_timeout(),
                        handlers.forceful_timeout_extension(),
                    ) {
                        (Some(timeout), Some(extra)) => command
                            .with_graceful_timeout(timeout)
                            .with_forceful_timeout_extension(extra),
                        (Some(timeout), None) => command.with_graceful_timeout(timeout),
                        (None, _) => command,
                    }
                };
                let output = self.script_runner.await_response(command).await?;
                log_file
                    .log_command_and_output(&command_line, output.as_ref())
                    .await;

                // sudo exits with 1 when it refuses to run a command,
                // which cannot be told apart from the script itself exiting with 1
                // without asking sudo whether the script is allowed.
                let refused_by_sudo = through_sudo
                    && matches!(&output, Ok(output) if output.status.code() == Some(1))
                    && !self.sudo_authorizes(&original).await;

                // Failure reasons name the script, unless sudo refused to run it
                let script_name = if refused_by_sudo {
                    log_file
                        .log_error(&format!(
                            "sudo refused to run '{}': the command is not found, or not allowed by the sudoers rules",
                            original.command
                        ))
                        .await;
                    launched_program
                } else {
                    original.command
                };
                let new_state = state.update_with_script_output(script_name, output, handlers);
                self.publish_command_state(new_state, &mut log_file).await
            }
            OperationAction::BgScript(script, elevation, handlers) => {
                let next_state = &handlers.on_exec.status;
                info!(
                    "Moving {operation} operation to {next_state} state before running: {script}"
                );
                let new_state = state.update(handlers.on_exec);
                self.publish_command_state(new_state, &mut log_file).await?;

                // Run the command, but ignore its result
                let (script, _) = self.launched_script(script, elevation, &mut log_file).await;
                let command_line = script.to_string();
                let command = Execute::new(script.command, script.args);
                let output = self.script_runner.await_response(command).await?;
                log_file
                    .log_command_and_output(&command_line, output.as_ref())
                    .await;
                Ok(())
            }
            OperationAction::Download(input_excerpt, handlers) => {
                let step = &state.status;
                info!("Processing {operation} operation {step} step with download builtin action");

                let input = input_excerpt.extract_value_from(&state);
                let (url, url_source) =
                    if let Some(url) = GenericCommandState::extract_text_property(&input, "url") {
                        (url, "input.url")
                    } else if let Some(url) = state.get_text_property("tedgeUrl") {
                        (url, "tedgeUrl")
                    } else if let Some(url) = state.get_text_property("remoteUrl") {
                        (url, "remoteUrl")
                    } else {
                        let err_state = state
                            .update_with_builtin_action_result(
                                "download",
                                Err("No valid URL found in input.url, tedgeUrl, or remoteUrl"
                                    .to_string()),
                                handlers,
                                &mut log_file,
                            )
                            .await;
                        return self.publish_command_state(err_state, &mut log_file).await;
                    };

                log_file
                    .log_info(&format!("Using URL from {}: {}", url_source, url))
                    .await;

                let temp_filename = format!("{operation}_{cmd_id}");
                let temp_path = self.tmp_dir.join(&temp_filename);

                let download_request = DownloadRequest::new(url, &temp_path);
                let (_topic, download_result) = self
                    .downloader
                    .await_response((state.topic.name.clone(), download_request))
                    .await?;

                let result = match download_result {
                    Ok(download_response) => {
                        let downloaded_path = download_response.file_path;
                        log_file
                            .log_info(&format!("Downloaded to: {downloaded_path}"))
                            .await;

                        Ok(json!({"downloadedPath": downloaded_path.as_str()}))
                    }
                    Err(err) => Err(format!("Download failed: {}", err)),
                };
                let new_state = state
                    .update_with_builtin_action_result("download", result, handlers, &mut log_file)
                    .await;
                self.publish_command_state(new_state, &mut log_file).await
            }
            OperationAction::Upload(input_excerpt, handlers) => {
                let step = &state.status;
                info!("Processing {operation} operation {step} step with upload builtin action");

                let input = input_excerpt.extract_value_from(&state);
                let (url, url_source) =
                    if let Some(url) = GenericCommandState::extract_text_property(&input, "url") {
                        (url, "input.url")
                    } else if let Some(url) = state.get_text_property("tedgeUrl") {
                        (url, "tedgeUrl")
                    } else {
                        let err_state = state
                            .update_with_builtin_action_result(
                                "upload",
                                Err("No valid URL found in input.url or tedgeUrl".to_string()),
                                handlers,
                                &mut log_file,
                            )
                            .await;
                        return self.publish_command_state(err_state, &mut log_file).await;
                    };

                let (file_path, path_source) = if let Some(path) =
                    GenericCommandState::extract_text_property(&input, "path")
                {
                    (path, "input.path")
                } else if let Some(path) = state.get_text_property("path") {
                    (path, "path")
                } else {
                    let err_state = state
                        .update_with_builtin_action_result(
                            "upload",
                            Err("No valid file path found in input.path or path".to_string()),
                            handlers,
                            &mut log_file,
                        )
                        .await;
                    return self.publish_command_state(err_state, &mut log_file).await;
                };

                log_file
                    .log_info(&format!(
                        "Uploading file from {} ({}) to URL from {} ({})",
                        path_source, file_path, url_source, url
                    ))
                    .await;

                let upload_path = match Utf8PathBuf::from(file_path) {
                    path if path.as_str().is_empty() => {
                        let err_state = state
                            .update_with_builtin_action_result(
                                "upload",
                                Err("Upload file path is empty".to_string()),
                                handlers,
                                &mut log_file,
                            )
                            .await;
                        return self.publish_command_state(err_state, &mut log_file).await;
                    }
                    path => path,
                };

                let upload_request = UploadRequest::new(url, &upload_path);
                let (_topic, upload_result) = self
                    .uploader
                    .await_response((state.topic.name.clone(), upload_request))
                    .await?;

                let result = match upload_result {
                    Ok(upload_response) => {
                        log_file
                            .log_info(&format!(
                                "Uploaded {} to {}",
                                upload_response.file_path, upload_response.url
                            ))
                            .await;

                        // Keep `path` on the payload so config_snapshot can report it as successful
                        Ok(json!({"path": upload_response.file_path}))
                    }
                    Err(err) => Err(format!("Upload failed: {}", err)),
                };
                let new_state = state
                    .update_with_builtin_action_result("upload", result, handlers, &mut log_file)
                    .await;
                self.publish_command_state(new_state, &mut log_file).await
            }
            OperationAction::BuiltInOperationStep(
                operation_name,
                operation_step,
                input_excerpt,
                handlers,
            ) => {
                let action = format!("builtin:{operation_name}:{operation_step}");
                let input = input_excerpt.extract_value_from(&state);
                let state = state.update_with_json(input);
                let step_request = OperationStepRequest {
                    command_step: operation_step.clone(),
                    command_state: state.clone(),
                };

                info!("Processing builtin operation step: {action}");

                let operation_type: OperationType = operation_name.as_str().into();
                let result = if let Some(handle) = self
                    .builtin_operation_step_executor
                    .get_mut(&(operation_type, operation_step.clone()))
                {
                    handle.await_response(step_request).await?
                } else {
                    Err(format!(
                        "No builtin operation step handler registered for {operation} operation {operation_step} step"
                    ))
                };

                let new_state = state
                    .update_with_builtin_action_result(&action, result, handlers, &mut log_file)
                    .await;
                self.publish_command_state(new_state, &mut log_file).await
            }
            OperationAction::Operation(sub_operation, input_script, input_excerpt, handlers) => {
                let next_state = &handlers.on_exec.status;
                info!(
                    "Triggering {sub_operation} command, and moving {operation} operation to {next_state} state"
                );

                // Run the input script, if any, to generate the init state of the sub-operation
                let generated_init_state = match input_script {
                    None => GenericStateUpdate::empty_payload(),
                    Some(script) => {
                        let command_line = script.to_string();
                        let command = Execute::new(script.command.clone(), script.args);
                        let output = self.script_runner.await_response(command).await?;
                        log_file
                            .log_command_and_output(&command_line, output.as_ref())
                            .await;
                        match extract_json_output(&script.command, output) {
                            Ok(init_state) => init_state,
                            Err(reason) => {
                                let err_state = state.update(GenericStateUpdate::failed(reason));
                                self.publish_command_state(err_state, &mut log_file).await?;
                                return Ok(());
                            }
                        }
                    }
                };

                // Create the sub-operation init state with a reference to its invoking command
                let sub_cmd_input = input_excerpt.extract_value_from(&state);
                let sub_cmd_init_state = GenericCommandState::sub_command_init_state(
                    &self.mqtt_schema,
                    &target,
                    operation,
                    cmd_id,
                    sub_operation,
                )
                .update_with_json(generated_init_state)
                .update_with_json(sub_cmd_input)
                .update_with_json(GenericStateUpdate::init_payload());

                // Persist the new state for this command
                let new_state = state.update(handlers.on_exec);
                self.publish_command_state(new_state, &mut log_file).await?;

                // Finally, init the sub-operation
                self.mqtt_publisher
                    .send(sub_cmd_init_state.into_message())
                    .await?;
                Ok(())
            }
            OperationAction::AwaitOperationCompletion(handlers, output_excerpt) => {
                let step = &state.status;
                info!("{operation} operation {step}: waiting for sub-operation completion");

                // Get the sub-operation state and resume this command when the sub-operation is in a terminal state
                if let Some(sub_state) = self
                    .workflow_repository
                    .sub_command_state(&state)
                    .map(|s| s.to_owned())
                {
                    let sub_operation = sub_state.operation().unwrap_or_default();
                    if sub_state.is_finished() {
                        let new_state = if sub_state.is_successful() {
                            log_file
                                .log_info(&format!(
                                    "=> {sub_operation} sub-operation is successful"
                                ))
                                .await;
                            // A sub-command holds entity data only when its own workflow reads it.
                            // The data is the same, because a sub-command targets the same entity.
                            let sub_cmd_output = output_excerpt.extract_value_from(
                                &sub_state
                                    .clone()
                                    .with_entity_data_value(state.entity_data().cloned()),
                            );
                            state
                                .update_with_json(sub_cmd_output)
                                .update(handlers.on_success)
                        } else {
                            log_file
                                .log_info(&format!(
                                    "=> {sub_operation} sub-operation failed: {}",
                                    sub_state.failure_reason().unwrap_or_default()
                                ))
                                .await;
                            state.update(handlers.on_error)
                        };
                        self.publish_command_state(new_state, &mut log_file).await?;
                        self.publish_command_state(sub_state.clear(), &mut log_file)
                            .await?;
                    } else {
                        // Nothing specific has to be done: the current state has been persisted
                        // and will be resumed on completion of the sub-operation
                        // TODO: Register a timeout event
                        log_file
                            .log_info(&format!(
                                "=> {sub_operation} sub-operation is still running"
                            ))
                            .await;
                    }
                };

                Ok(())
            }
            OperationAction::Iterate(target_json_path, handlers) => {
                match OperationAction::process_iterate(
                    state.clone(),
                    &target_json_path,
                    handlers.clone(),
                ) {
                    Ok(next_state) => {
                        self.publish_command_state(next_state, &mut log_file)
                            .await?
                    }
                    Err(err) => {
                        error!("Iteration failed due to: {err}");
                        let new_state = state.update(handlers.on_error);
                        self.publish_command_state(new_state, &mut log_file).await?;
                    }
                }
                Ok(())
            }
        }
    }

    /// Pre-process an update received from a builtin operation actor
    ///
    /// The actual work will be done by [Self::process_command_update].
    async fn process_builtin_command_update(
        &mut self,
        new_state: GenericCommandState,
    ) -> Result<(), RuntimeError> {
        if new_state.is_finished() {
            self.finalize_builtin_command_update(new_state).await
        } else {
            // As not finalized, the builtin state is sent back
            // to the builtin operation actor for further processing.
            let builtin_state = new_state.clone();
            Ok(self.builtin_command_dispatcher.send(builtin_state).await?)
        }
    }

    /// Finalize a builtin operation
    ///
    /// Moving to the next step calling [Self::process_command_update].
    async fn finalize_builtin_command_update(
        &mut self,
        new_state: GenericCommandState,
    ) -> Result<(), RuntimeError> {
        let adapted_state = self.workflow_repository.adapt_builtin_response(new_state);
        if let Err(err) = self
            .workflow_repository
            .apply_internal_update(adapted_state.clone())
        {
            error!("Fail to persist workflow operation state: {err}");
        }
        self.persist_command_board().await?;
        self.mqtt_publisher
            .send(adapted_state.clone().into_message())
            .await?;
        self.process_command_update(adapted_state).await
    }

    async fn sync_listener_actors(
        &mut self,
        command: &GenericCommandState,
    ) -> Result<(), RuntimeError> {
        if let Some(command) = command.operation() {
            // Notifying listeners is best-effort: a listener that has shut down must not
            // bring down the whole operation-processing actor.
            if let Err(err) = self
                .sync_signal_dispatcher
                .sync_listener(command.as_str().into())
                .await
            {
                warn!("Failed to notify listeners on completion of {command} operation: {err}");
            }
        }
        Ok(())
    }

    async fn open_command_log(
        &mut self,
        state: &GenericCommandState,
        operation: &OperationType,
        cmd_id: &str,
    ) -> CommandLog {
        let (root_operation, root_cmd_id) = match self
            .workflow_repository
            .root_invoking_command_state(state)
            .map(|s| s.topic.as_ref())
            .and_then(|root_topic| self.extract_command_identifiers(root_topic).ok())
        {
            None => (None, None),
            Some((_, op, id)) => (Some(op.to_string()), Some(id)),
        };

        self.log_dir
            .new_command_log(
                operation.to_string(),
                cmd_id.to_string(),
                state.invoking_operation_names(),
                root_operation,
                root_cmd_id,
            )
            .await
    }

    async fn publish_command_state(
        &mut self,
        new_state: GenericCommandState,
        log_file: &mut CommandLog,
    ) -> Result<(), RuntimeError> {
        if let Err(err) = self
            .workflow_repository
            .apply_internal_update(new_state.clone())
        {
            error!("Fail to persist workflow operation state: {err}");
        }
        self.persist_command_board().await?;
        if !new_state.is_cleared() {
            log_file.log_next_step(&new_state.status).await;
            self.command_sender
                .send(InternalCommandState(new_state.clone()))
                .await?;
        }
        self.mqtt_publisher.send(new_state.into_message()).await?;
        Ok(())
    }

    /// Reload from disk the current state of the pending command requests
    async fn load_command_board(&mut self) -> Result<(), RuntimeError> {
        match self.state_repository.load().await {
            Ok(Some(pending_commands)) => {
                for command in self
                    .workflow_repository
                    .load_pending_commands(pending_commands)
                    .await
                {
                    // Skip the commands which have been finalized and cleared
                    // as a side effect of resuming a previous command
                    if self
                        .workflow_repository
                        .get_state(command.command_topic())
                        .is_none()
                    {
                        continue;
                    }

                    // Make sure the latest state is visible over MQTT
                    self.mqtt_publisher
                        .send(command.clone().into_message())
                        .await?;
                    self.process_command_update(command.clone()).await?;
                }
            }
            Ok(None) => {}
            Err(err) => {
                error!(
                    "Fail to reload pending command requests from {} due to: {}",
                    self.state_repository.state_repo_path, err
                );
            }
        }
        Ok(())
    }

    /// Persist on-disk the current state of the pending command requests
    async fn persist_command_board(&mut self) -> Result<(), RuntimeError> {
        let pending_commands = self.workflow_repository.pending_commands();
        if let Err(err) = self.state_repository.store(pending_commands).await {
            error!(
                "Fail to persist pending command requests in {} due to: {}",
                self.state_repository.state_repo_path, err
            );
        }

        Ok(())
    }

    fn extract_command_identifiers(
        &self,
        topic: impl AsRef<str>,
    ) -> Result<(EntityTopicId, OperationType, CommandId), CommandTopicError> {
        let (entity, channel) = self.mqtt_schema.entity_channel_of(topic)?;
        match channel {
            Channel::Command { operation, cmd_id } => Ok((entity, operation, cmd_id)),
            _ => Err(CommandTopicError::InvalidCommandTopic),
        }
    }

    fn is_operation_enabled(&self, operation: &OperationType) -> bool {
        match operation {
            OperationType::ConfigUpdate => self.capabilities.config_update,
            OperationType::ConfigSnapshot => self.capabilities.config_snapshot,
            OperationType::LogUpload => self.capabilities.log_upload,
            OperationType::Custom(operation) if operation == SHELL_EXECUTE_OPERATION => {
                self.capabilities.shell_execute
            }
            _ => true,
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum CommandTopicError {
    #[error(transparent)]
    InvalidTopic(#[from] EntityTopicError),

    #[error("Not a command topic")]
    InvalidCommandTopic,
}

async fn resolve_command_target(
    entity_store: &mut EntityStoreClient,
    own_device: &EntityTopicId,
    target: &EntityTopicId,
    needs_entity_data: bool,
) -> TargetLookup {
    let entity_type = if target == own_device {
        EntityType::MainDevice
    } else {
        let Some(entity_type) = service_of_device(entity_store, own_device, target).await else {
            return TargetLookup::Ignored;
        };
        entity_type
    };
    if !needs_entity_data {
        return TargetLookup::Resolved(entity_type);
    }
    match entity_store.get_entity_data_with_retries(target).await {
        Ok(data) => TargetLookup::ResolvedWithEntityData(entity_type, data),
        Err(err) => TargetLookup::EntityDataUnreadable(entity_type, err),
    }
}

async fn service_of_device(
    entity_store: &mut EntityStoreClient,
    own_device: &EntityTopicId,
    target: &EntityTopicId,
) -> Option<EntityType> {
    match entity_store.get_with_retries(target).await {
        Ok(Some(entity))
            if entity.r#type == EntityType::Service
                && entity.parent.as_ref() == Some(own_device) =>
        {
            Some(EntityType::Service)
        }
        Ok(Some(entity)) => {
            debug!(
                "Ignoring the command addressed to {target}: a {} is not a service of {own_device}",
                entity.r#type
            );
            None
        }
        Ok(None) => {
            info!("Ignoring the command addressed to {target}: no such entity is registered");
            None
        }
        Err(err) => {
            error!("Not executing the command addressed to {target}, as its registration data cannot be read: {err}");
            None
        }
    }
}
