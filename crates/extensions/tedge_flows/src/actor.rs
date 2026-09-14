use crate::connected_flow::watch_request_topic;
use crate::connected_flow::ConnectedFlowRegistry;
use crate::file_output::check_output_file;
use crate::file_output::prepare_output_file;
use crate::flow::FileOutputFormat;
use crate::flow::FlowError;
use crate::flow::FlowOutput;
use crate::flow::FlowResult;
use crate::flow::Message;
use crate::flow::SourceTag;
use crate::params::is_params_file;
use crate::registry::FlowRegistryExt;
use crate::registry::RegistrationStatus;
use crate::runtime::MessageProcessor;
use crate::FlowsMapperConfig;
use crate::InputMessage;
use crate::Tick;
use async_trait::async_trait;
use camino::Utf8Path;
use camino::Utf8PathBuf;
use serde_json::json;
use std::cmp::min;
use std::collections::HashSet;
use std::time::Duration;
use std::time::SystemTime;
use tedge_actors::Actor;
use tedge_actors::DynSender;
use tedge_actors::MessageReceiver;
use tedge_actors::RuntimeError;
use tedge_actors::Sender;
use tedge_actors::SimpleMessageBox;
use tedge_file_system_ext::FsWatchEvent;
use tedge_mqtt_ext::MqttMessage;
use tedge_mqtt_ext::QoS;
use tedge_mqtt_ext::SubscriptionDiff;
use tedge_mqtt_ext::TopicFilter;
use tedge_utils::fs::atomically_write_file_async;
use tedge_watch_ext::WatchEvent;
use tedge_watch_ext::WatchRequest;
use time::OffsetDateTime;
use tokio::io::AsyncWriteExt;
use tokio::time::sleep_until;
use tokio::time::Instant;
use tracing::error;
use tracing::info;
use tracing::warn;
use tracing::Instrument;

pub struct FlowsMapper {
    config: FlowsMapperConfig,
    messages: SimpleMessageBox<InputMessage, SubscriptionDiff>,
    mqtt_sender: DynSender<MqttMessage>,
    watch_request_sender: DynSender<WatchRequest>,
    subscriptions: TopicFilter,
    watched_commands: HashSet<String>,
    processor: MessageProcessor<ConnectedFlowRegistry>,
    next_dump: Instant,
    deferred_tick: bool,
}

impl FlowsMapper {
    pub fn new(
        config: FlowsMapperConfig,
        messages: SimpleMessageBox<InputMessage, SubscriptionDiff>,
        mqtt_sender: DynSender<MqttMessage>,
        watch_request_sender: DynSender<WatchRequest>,
        subscriptions: TopicFilter,
        processor: MessageProcessor<ConnectedFlowRegistry>,
    ) -> Self {
        let watched_commands = HashSet::new();
        let next_dump = Instant::now() + config.stats_dump_interval;
        FlowsMapper {
            config,
            messages,
            mqtt_sender,
            watch_request_sender,
            subscriptions,
            watched_commands,
            processor,
            next_dump,
            deferred_tick: false,
        }
    }
}

#[async_trait]
impl Actor for FlowsMapper {
    fn name(&self) -> &str {
        "FlowsMapper"
    }

    async fn run(mut self) -> Result<(), RuntimeError> {
        self.send_updated_subscriptions().await?;
        self.notify_flows_status().await?;
        self.on_startup().await?;

        loop {
            self.on_context_update().await?;
            let Some(message) = self.next_message().await else {
                break;
            };
            match message {
                InputMessage::Tick(_) => {
                    self.on_source_poll().await?;
                    self.on_interval().await?;
                }
                InputMessage::MqttMessage(message) => {
                    let source = SourceTag::Mqtt;
                    self.on_message(source, Message::from(message)).await?
                }
                InputMessage::WatchEvent(event) => {
                    self.on_input_event(event).await?;
                }
                InputMessage::FsWatchEvent(event) => {
                    self.handle_fs_event(event).await?;
                    self.on_startup().await?;
                }
            }
        }

        Ok(())
    }
}

impl FlowsMapper {
    async fn next_message(&mut self) -> Option<InputMessage> {
        let deadline = self
            .processor
            .next_interval_deadline()
            .map_or(self.next_dump, |deadline| min(deadline, self.next_dump));

        tokio::select! {
            message = self.messages.recv() => {
                self.deferred_tick = false;
                message
            }
            _ = sleep_until(deadline) => Some(InputMessage::Tick(Tick)),
        }
    }

    async fn send_updated_subscriptions(&mut self) -> Result<(), RuntimeError> {
        let diff = self.update_subscriptions();
        self.messages.send(diff).await?;

        for watch_request in self.update_watched_commands() {
            self.watch_request_sender.send(watch_request).await?;
        }
        Ok(())
    }

    fn update_subscriptions(&mut self) -> SubscriptionDiff {
        let new_subscriptions = self.processor.subscriptions();
        let diff = SubscriptionDiff::new(&new_subscriptions, &self.subscriptions);
        self.subscriptions = new_subscriptions;
        diff
    }

    fn update_watched_commands(&mut self) -> Vec<WatchRequest> {
        let mut watch_requests = Vec::new();
        let mut new_watched_commands = HashSet::new();
        for flow in self.processor.registry.flows() {
            for request in flow.watch_requests() {
                let watch_topic = watch_request_topic(&request).to_string();
                if !self.watched_commands.contains(&watch_topic) {
                    info!(target: "flows", "Adding input: {}", flow.as_ref().input_description());
                    watch_requests.push(request);
                }
                self.watched_commands.remove(&watch_topic);
                new_watched_commands.insert(watch_topic);
            }
        }
        for old_command in self.watched_commands.drain() {
            info!(target: "flows", "Removing input: {}", old_command);
            watch_requests.push(WatchRequest::UnWatch { topic: old_command });
        }
        self.watched_commands = new_watched_commands;
        watch_requests
    }

    fn flow_watch_request(&self, flow_path: &Utf8Path, watch_topic: &str) -> Option<WatchRequest> {
        self.processor
            .registry
            .flow(flow_path)
            .and_then(|flow| flow.watch_request(watch_topic))
    }

    async fn notify_flows_status(&mut self) -> Result<(), RuntimeError> {
        let status = "enabled";
        let now = OffsetDateTime::now_utc();
        for flow in self.processor.registry.flows() {
            let status = self.flow_status(flow.source_path(), status, &now);
            self.mqtt_sender.send(status).await?;
        }
        Ok(())
    }

    async fn update_all_flow_status(
        &mut self,
        flows: Vec<Utf8PathBuf>,
    ) -> Result<(), RuntimeError> {
        for flow in flows {
            self.update_flow_status(&flow).await?;
        }
        Ok(())
    }

    async fn update_flow_status(&mut self, flow: &Utf8Path) -> Result<(), RuntimeError> {
        let now = OffsetDateTime::now_utc();
        let status = match self.processor.registry.registration_status(flow) {
            RegistrationStatus::Unregistered => "removed",
            RegistrationStatus::Registered => "updated",
            RegistrationStatus::Broken => "broken",
        };
        let status = self.flow_status(flow, status, &now);
        self.mqtt_sender.send(status).await?;
        Ok(())
    }

    fn flow_status(&self, flow: &Utf8Path, status: &str, time: &OffsetDateTime) -> MqttMessage {
        let payload = json!({
            "flow": flow.as_str(),
            "status": status,
            "time": time.unix_timestamp(),
        });
        MqttMessage::new(&self.config.status_topic, payload.to_string()).with_qos(QoS::AtLeastOnce)
    }

    async fn on_source_poll(&mut self) -> Result<(), RuntimeError> {
        let now = Instant::now();
        let timestamp = SystemTime::now();

        let mut in_messages = vec![];
        for flow in self.processor.registry.flows_mut() {
            in_messages.push(flow.on_source_poll(timestamp, now).await);
        }

        for messages in in_messages {
            match messages {
                FlowResult::Ok { flow, messages, .. } => {
                    for message in messages {
                        if let Some(flow_output) = self
                            .processor
                            .on_flow_input(&flow, timestamp, &message)
                            .await
                        {
                            self.publish_result(flow_output).await?;
                        }
                    }
                }
                poll_error => {
                    self.publish_result(poll_error).await?;
                }
            }
        }

        Ok(())
    }

    async fn on_message(
        &mut self,
        source: SourceTag,
        message: Message,
    ) -> Result<(), RuntimeError> {
        let timestamp = SystemTime::now();
        for messages in self
            .processor
            .on_message(timestamp, &source, &message)
            .await
        {
            self.publish_result(messages).await?;
        }

        Ok(())
    }

    async fn on_interval(&mut self) -> Result<(), RuntimeError> {
        let now = Instant::now();
        let timestamp = SystemTime::now();
        if self.next_dump <= now {
            info!(target: "flows", "Collect memory usage and processing statistics");
            if let Some(record) = self
                .processor
                .dump_memory_stats(&self.config.stats_publisher)
                .await
            {
                self.mqtt_sender.send(record).await?;
            }
            for record in self
                .processor
                .dump_processing_stats(&self.config.stats_publisher, &self.config.stats_filter)
                .await
            {
                self.mqtt_sender.send(record).await?;
            }
            self.next_dump = now + self.config.stats_dump_interval;
        }

        for messages in self.processor.on_interval(timestamp, now).await {
            self.publish_result(messages).await?;
        }

        Ok(())
    }

    async fn on_startup(&mut self) -> Result<(), RuntimeError> {
        let timestamp = SystemTime::now();
        for messages in self.processor.on_startup(timestamp).await {
            self.publish_result(messages).await?;
        }
        Ok(())
    }

    async fn on_context_update(&mut self) -> Result<(), RuntimeError> {
        let timestamp = SystemTime::now();
        for messages in self.processor.on_context_update(timestamp).await {
            self.publish_result(messages).await?;
        }
        Ok(())
    }

    async fn on_input_event(&mut self, event: WatchEvent) -> Result<(), RuntimeError> {
        match event {
            WatchEvent::StdoutLine { topic, line } => {
                let flow_path = flow_path_from_watch_topic(&topic);
                self.on_input_message(&topic, Utf8Path::new(flow_path), line)
                    .await?;
            }
            WatchEvent::StderrLine { topic, line } => {
                warn!(target: "flows", "Input command {topic}: {line}");
            }
            WatchEvent::Error { topic, error } => {
                error!(target: "flows", "Cannot monitor command: {error}");
                let flow_path = flow_path_from_watch_topic(&topic);
                self.on_input_error(&topic, Utf8Path::new(flow_path), error.into())
                    .await?;
            }
            WatchEvent::EndOfStream { topic } => {
                error!(target: "flows", "End of input stream: {topic}");
                let flow_path = flow_path_from_watch_topic(&topic);
                self.on_input_eos(&topic, Utf8Path::new(flow_path)).await?
            }
        }
        Ok(())
    }

    async fn on_input_message(
        &mut self,
        watch_topic: &str,
        flow_path: &Utf8Path,
        line: String,
    ) -> Result<(), RuntimeError> {
        if let Some(flow) = self.processor.registry.flow(flow_path) {
            let topic = flow.input_topic_for_watch(watch_topic).to_string();
            let timestamp = SystemTime::now();
            let message = Message::new(topic, line);
            if let Some(result) = self
                .processor
                .on_flow_input(flow_path, timestamp, &message)
                .await
            {
                self.publish_result(result).await?;
            }
        }

        Ok(())
    }

    async fn on_input_error(
        &mut self,
        watch_topic: &str,
        flow_path: &Utf8Path,
        error: FlowError,
    ) -> Result<(), RuntimeError> {
        let Some((info, flow_error)) = self.processor.registry.flow(flow_path).map(|flow| {
            (
                format!(
                    "Reconnecting input: {flow_path}: {}",
                    flow.as_ref().input_description()
                ),
                flow.on_error(error),
            )
        }) else {
            return Ok(());
        };
        self.publish_result(flow_error).await?;

        let Some(request) = self.flow_watch_request(flow_path, watch_topic) else {
            return Ok(());
        };
        let mut watch_request_sender = self.watch_request_sender.sender_clone();
        tokio::spawn(
            async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                info!(target: "flows", info);
                let _ = watch_request_sender.send(request).await;
            }
            .instrument(tracing::Span::current()),
        );

        Ok(())
    }

    async fn on_input_eos(
        &mut self,
        watch_topic: &str,
        flow_path: &Utf8Path,
    ) -> Result<(), RuntimeError> {
        let Some(request) = self.flow_watch_request(flow_path, watch_topic) else {
            return Ok(());
        };
        if let Some(flow) = self.processor.registry.flow(flow_path) {
            info!(
                target: "flows",
                "Reconnecting input: {flow_path}: {}",
                flow.as_ref().input_description()
            );
        }
        self.watch_request_sender.send(request).await?;
        Ok(())
    }

    async fn publish_result(&mut self, result: FlowResult) -> Result<(), RuntimeError> {
        match result {
            FlowResult::Ok {
                flow,
                messages,
                output,
            } => self.publish(&flow, messages, &output).await,
            FlowResult::Err {
                flow,
                error,
                output,
            } => self.publish_error(&flow, error, &output).await,
        }
    }

    async fn publish(
        &mut self,
        flow: &Utf8Path,
        messages: Vec<Message>,
        output: &FlowOutput,
    ) -> Result<(), RuntimeError> {
        match output {
            FlowOutput::Mqtt { topic } => {
                for mut message in messages {
                    if let Some(output_topic) = topic {
                        message.topic = output_topic.name.clone();
                    }
                    match MqttMessage::try_from(message) {
                        Ok(message) => self.mqtt_sender.send(message).await?,
                        Err(err) => {
                            error!(target: "flows", "{flow}: cannot publish transformed message: {err}")
                        }
                    }
                }
            }
            FlowOutput::File { path, format } => {
                Self::write_to_file(flow, path, *format, &messages).await;
            }
            FlowOutput::Directory { dir, format } => {
                for message in &messages {
                    let Some(file) = &message.file else {
                        error!(target: "flows", "{flow}: cannot write message to {dir}: the message has no file name");
                        continue;
                    };
                    match prepare_output_file(dir, &file.name).await {
                        Ok(path) => {
                            Self::write_to_file(flow, &path, *format, std::slice::from_ref(message))
                                .await
                        }
                        Err(err) => {
                            error!(target: "flows", "{flow}: cannot write message to {dir}: {err}")
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Writes messages to a file, errors being logged
    async fn write_to_file(
        flow: &Utf8Path,
        path: &Utf8Path,
        format: FileOutputFormat,
        messages: &[Message],
    ) {
        match format {
            FileOutputFormat::Lines => {
                let Ok(file) = tokio::fs::File::options()
                    .create(true)
                    .append(true)
                    .open(path)
                    .await
                    .map_err(|err| {
                        error!(target: "flows", "{flow}: cannot open {path}: {err}");
                    })
                else {
                    return;
                };
                let mut file = tokio::io::BufWriter::new(file);
                for message in messages {
                    if let Err(err) = file.write_all(format!("{message}\n").as_bytes()).await {
                        error!(target: "flows", "{flow}: cannot append to {path}: {err}");
                    }
                }
                if let Err(err) = file.flush().await {
                    error!(target: "flows", "{flow}: cannot flush {path}: {err}");
                }
            }
            FileOutputFormat::Bytes => {
                // Each message replaces the file content, so only the last message of a batch is written
                if messages.len() > 1 {
                    warn!(target: "flows", "{flow}: only the last of {} messages is written to {path}", messages.len());
                }
                // A symbolic link would be followed by the atomic write, possibly outside of the intended directory
                if let Err(err) = check_output_file(path).await {
                    error!(target: "flows", "{flow}: {err}");
                    return;
                }
                if let Some(message) = messages.last() {
                    if let Err(err) = atomically_write_file_async(path, &message.payload).await {
                        error!(target: "flows", "{flow}: cannot write to {path}: {err}");
                    }
                }
            }
        }
    }

    async fn publish_error(
        &mut self,
        flow: &Utf8Path,
        error: FlowError,
        output: &FlowOutput,
    ) -> Result<(), RuntimeError> {
        let message = Message::new("", format!("Error in {flow}: {error}"));
        self.publish(flow, vec![message], output).await
    }

    async fn handle_fs_event(&mut self, event: FsWatchEvent) -> Result<(), RuntimeError> {
        match event {
            FsWatchEvent::DirectoryCreated(path) | FsWatchEvent::Modified(path) => {
                // note: when a directory is moved into the watched directory, it triggers Modified in the project's dev
                // container, but (only) DirectoryCreated in debian-systemd test image
                let Ok(path) = Utf8PathBuf::try_from(path) else {
                    return Ok(());
                };
                self.on_path_updated(path.as_path()).await?;
            }
            FsWatchEvent::FileDeleted(path) | FsWatchEvent::DirectoryDeleted(path) => {
                let Ok(path) = Utf8PathBuf::try_from(path) else {
                    return Ok(());
                };
                self.on_path_removed(path.as_path()).await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Update/remove files as required after a path was modified.
    async fn on_path_updated(&mut self, path: &Utf8Path) -> Result<(), RuntimeError> {
        if path.is_dir() {
            self.on_directory_updated(path).await?;
        } else if is_params_file(path) {
            self.on_params_updated(path).await?;
        } else if path.is_file() {
            self.on_file_updated(path).await?;
        } else if !path.exists() {
            self.on_path_removed(path).await?;
        }

        Ok(())
    }

    /// Remove all flows and scripts that are currently loaded if they are prefixed by the path.
    async fn on_path_removed(&mut self, path: &Utf8Path) -> Result<(), RuntimeError> {
        if is_params_file(path) {
            return self.on_params_updated(path).await;
        }

        // first, remove flows that use any scripts that just got removed
        // need to remove flows before the scripts or else we get a warning
        let (mut removed_flows, mut removed_scripts): (Vec<_>, Vec<_>) = self
            .processor
            .registry
            .flows()
            .flat_map(|f| {
                f.flow.steps.iter().filter_map(|s| {
                    s.path()
                        .filter(|p| p.starts_with(path))
                        .map(|p| (f.flow.source.clone(), p.to_path_buf()))
                })
            })
            .collect();
        removed_scripts.sort_unstable();
        removed_scripts.dedup();

        // after that, remove flows whose .toml definition files were removed
        removed_flows.extend(
            self.processor
                .registry
                .flows()
                .map(|f| f.source_path().to_path_buf())
                .filter(|p| p.starts_with(path)),
        );
        removed_flows.sort_unstable();
        removed_flows.dedup();

        for file in removed_flows {
            self.on_file_removed(&file).await?;
        }
        for file in removed_scripts {
            self.on_file_removed(&file).await?;
        }

        Ok(())
    }

    async fn on_file_updated(&mut self, path: &Utf8Path) -> Result<(), RuntimeError> {
        if matches!(path.extension(), Some("js" | "ts" | "mjs")) {
            let reloaded_flows = self.processor.reload_script(path).await;
            self.send_updated_subscriptions().await?;
            self.update_all_flow_status(reloaded_flows).await?;
        } else if path.extension() == Some("toml") {
            self.processor.add_flow(path).await;
            self.send_updated_subscriptions().await?;
            self.update_flow_status(path).await?;
        }
        Ok(())
    }

    async fn on_file_removed(&mut self, path: &Utf8Path) -> Result<(), RuntimeError> {
        // A FileDeleted event can arrive after the file has already been re-created
        // (e.g. during a package update that deletes then recreates the file within the
        // 50 ms debounce window).  In that case the file is already loaded via a
        // subsequent Modified event, so we must not remove it here.
        if path.exists() {
            return Ok(());
        }

        if matches!(path.extension(), Some("js" | "ts" | "mjs")) {
            self.processor.remove_script(path).await;
        } else if path.extension() == Some("toml") {
            self.processor.remove_flow(path).await;
        }
        self.send_updated_subscriptions().await?;
        self.update_flow_status(path).await?;
        Ok(())
    }

    async fn on_directory_updated(&mut self, path: &Utf8Path) -> Result<(), RuntimeError> {
        self.processor.load_all_flows_from_dir(path).await;

        self.send_updated_subscriptions().await?;

        // after new flows from a dir are loaded, need to upload status only for these flows
        let updated_flows = self
            .processor
            .registry
            .flows()
            .filter(|f| f.source_path().starts_with(path))
            .map(|f| f.source_path().to_path_buf())
            .collect();
        self.update_all_flow_status(updated_flows).await?;

        Ok(())
    }

    async fn on_params_updated(&mut self, path: &Utf8Path) -> Result<(), RuntimeError> {
        let Some(directory) = path.parent() else {
            return Ok(());
        };
        self.on_directory_updated(directory).await
    }
}

pub(crate) fn flow_path_from_watch_topic(topic: &str) -> &str {
    topic.split_once("#input-").map_or(topic, |(flow, _)| flow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_watch_topic_returned_unchanged() {
        assert_eq!(
            flow_path_from_watch_topic("/flows/test.toml"),
            "/flows/test.toml"
        );
    }

    #[test]
    fn input_index_suffix_is_stripped_to_yield_flow_path() {
        assert_eq!(
            flow_path_from_watch_topic("/flows/test.toml#input-0"),
            "/flows/test.toml"
        );
        assert_eq!(
            flow_path_from_watch_topic("/flows/test.toml#input-2"),
            "/flows/test.toml"
        );
    }
}
