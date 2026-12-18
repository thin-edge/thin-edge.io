use crate::input_source::PollingSourceError;
use crate::js_runtime::JsRuntime;
use crate::stats::Counter;
use crate::steps::FlowStep;
use crate::FlowContextUpdate;
use crate::LoadError;
use camino::Utf8PathBuf;
use serde_json::json;
use serde_json::Value;
use std::fmt::Display;
use std::fmt::Formatter;
use std::time::Duration;
use std::time::SystemTime;
use tedge_mqtt_ext::MqttMessage;
use tedge_mqtt_ext::QoS;
use tedge_mqtt_ext::Topic;
use tedge_mqtt_ext::TopicFilter;
use tedge_watch_ext::WatchError;
use tokio::time::Instant;
use tracing::error;

/// A chain of message transformations
///
/// A flow consumes messages from a source of type [FlowInput],
/// processes those along a chain of transformation steps,
/// and finally produces the derived messages to a sink of type [FlowOutput].
pub struct Flow {
    // Name
    pub name: String,

    /// Version
    pub version: Option<String>,

    /// Description of the purpose
    pub description: Option<String>,

    /// User-defined tags
    pub tags: Option<Vec<String>>,

    /// The message sources
    pub input: Vec<FlowInput>,

    /// Transformation steps to apply in order to the messages
    pub steps: Vec<FlowStep>,

    /// The target for the transformed messages
    pub output: FlowOutput,

    /// The target for error messages
    pub errors: FlowOutput,

    /// Path to the configuration file for this flow
    pub source: Utf8PathBuf,

    /// Whether to allow output messages to loop back to the input
    pub expect_loop: bool,
}

pub enum SourceTag {
    /// The message has been received from MQTT
    Mqtt,

    /// The message has been received from a bg process launched by the flow
    Process { flow: String },

    /// The message has been poll by the flow
    Poll { flow: String },
}

#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub enum FlowInput {
    Mqtt {
        topics: TopicFilter,
    },
    PollFile {
        topic: String,
        path: Utf8PathBuf,
        interval: Duration,
    },
    PollCommand {
        topic: String,
        command: String,
        interval: Duration,
        cwd: Utf8PathBuf,
    },
    StreamFile {
        topic: String,
        path: Utf8PathBuf,
    },
    StreamCommand {
        topic: String,
        command: String,
        cwd: Utf8PathBuf,
    },
}

#[derive(Clone, Debug)]
pub enum FlowOutput {
    Mqtt {
        topic: Option<Topic>,
    },
    File {
        path: Utf8PathBuf,
        format: FileOutputFormat,
    },
    /// Messages are written to the file of the directory named by each message
    Directory {
        dir: Utf8PathBuf,
        format: FileOutputFormat,
    },
}

/// How messages are written to an output file
#[derive(Clone, Copy, Debug, Default, serde::Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum FileOutputFormat {
    /// Appends each message to the file as a line of text: `[topic] payload`
    #[default]
    Lines,

    /// Replaces the content of the file with the message payload bytes
    Bytes,
}

/// The final outcome of a sequence of transformations applied by a flow to a message
pub enum FlowResult {
    Ok {
        flow: Utf8PathBuf,
        messages: Vec<Message>,
        output: FlowOutput,
    },
    Err {
        flow: Utf8PathBuf,
        error: FlowError,
        output: FlowOutput,
    },
}

impl FlowResult {
    pub fn is_err(&self) -> bool {
        match self {
            FlowResult::Ok { .. } => false,
            FlowResult::Err { .. } => true,
        }
    }
}

#[derive(Clone, serde::Deserialize, serde::Serialize, Eq, PartialEq)]
pub struct Message {
    pub topic: String,
    pub payload: Vec<u8>,
    pub timestamp: Option<SystemTime>,
    pub transport: Option<Transport>,
    /// The file where the message is written, when the flow output is a directory
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<MessageFile>,
}

/// File properties of a message
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, Eq, PartialEq, Hash)]
pub struct MessageFile {
    /// Path of the file, relative to the directory of the file output
    pub name: String,
}

#[derive(Clone, serde::Deserialize, serde::Serialize, Eq, PartialEq)]
pub enum Transport {
    #[serde(rename = "mqtt")]
    Mqtt {
        #[serde(
            serialize_with = "tedge_mqtt_ext::serialize_qos",
            deserialize_with = "tedge_mqtt_ext::deserialize_qos"
        )]
        #[serde(default = "qos_default")]
        qos: QoS,
        #[serde(default)]
        retain: bool,
    },
}

fn qos_default() -> QoS {
    QoS::AtLeastOnce
}

#[derive(thiserror::Error, Debug)]
pub enum FlowError {
    #[error("Input message cannot be processed: {0}")]
    UnsupportedMessage(String),

    #[error("No messages can be processed due to an incorrect setting: {0}")]
    IncorrectSetting(String),

    #[error(transparent)]
    PollingSourceError(#[from] PollingSourceError),

    #[error(transparent)]
    StreamingSourceError(#[from] WatchError),

    #[error(transparent)]
    Anyhow(#[from] anyhow::Error),
}

impl AsRef<Flow> for Flow {
    fn as_ref(&self) -> &Flow {
        self
    }
}

impl AsMut<Flow> for Flow {
    fn as_mut(&mut self) -> &mut Flow {
        self
    }
}

impl Flow {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn topics(&self) -> TopicFilter {
        let mut topics = TopicFilter::empty();
        for input in &self.input {
            topics.add_all(input.topics());
        }
        topics
    }

    pub fn accept_message(&self, _source: &SourceTag, message: &Message) -> bool {
        self.input.iter().any(|input| input.accept_message(message))
    }

    pub async fn on_message(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
        message: &Message,
    ) -> FlowResult {
        let started_at = stats.flow_on_message_start(self.name());
        let result = self
            .on_message_steps(js_runtime, stats, timestamp, message)
            .await;
        match &result {
            Ok(messages) => {
                stats.flow_on_message_done(self.name(), started_at, messages.len());
            }
            Err(_) => stats.flow_on_message_failed(self.name()),
        }
        self.publish(result)
    }

    async fn on_message_steps(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
        message: &Message,
    ) -> Result<Vec<Message>, FlowError> {
        let mut messages = vec![message.clone()];
        for step in self.steps.iter_mut() {
            let js = step.source().to_string();
            let mut transformed_messages = vec![];
            for message in messages.iter() {
                let step_started_at = stats.flow_step_start(&js, "onMessage");
                let step_output = step.on_message(js_runtime, timestamp, message).await;
                match &step_output {
                    Ok(messages) => {
                        stats.flow_step_done(&js, "onMessage", step_started_at, messages.len())
                    }
                    Err(_) => stats.flow_step_failed(&js, "onMessage"),
                }
                transformed_messages.extend(step_output?);
            }
            messages = transformed_messages;
        }

        Ok(messages)
    }

    pub async fn on_interval(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
        now: Instant,
    ) -> FlowResult {
        let started_at = stats.flow_on_interval_start(self.name());
        let result = self
            .on_interval_steps(js_runtime, stats, timestamp, now)
            .await;
        match &result {
            Ok(messages) => {
                stats.flow_on_interval_done(self.name(), started_at, messages.len());
            }
            Err(_) => stats.flow_on_interval_failed(self.name()),
        }
        self.publish(result)
    }

    async fn on_interval_steps(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
        now: Instant,
    ) -> Result<Vec<Message>, FlowError> {
        let mut messages = vec![];
        for step in self.steps.iter_mut() {
            let js = step.source().to_string();
            // Process first the messages triggered upstream by the tick
            let mut transformed_messages = vec![];
            for message in messages.iter() {
                let step_started_at = stats.flow_step_start(&js, "onMessage");
                let step_output = step.on_message(js_runtime, timestamp, message).await;
                match &step_output {
                    Ok(messages) => {
                        stats.flow_step_done(&js, "onMessage", step_started_at, messages.len())
                    }
                    Err(_) => stats.flow_step_failed(&js, "onMessage"),
                }
                transformed_messages.extend(step_output?);
            }

            // Only then process the tick if it's time to execute
            if step.should_execute_interval(now) {
                let step_started_at = stats.flow_step_start(&js, "onInterval");
                let tick_output = step.on_interval(js_runtime, timestamp).await;
                step.update_after_interval(Instant::now());
                match &tick_output {
                    Ok(messages) => {
                        stats.flow_step_done(&js, "onInterval", step_started_at, messages.len())
                    }
                    Err(_) => stats.flow_step_failed(&js, "onInterval"),
                }
                transformed_messages.extend(tick_output?);
            }

            // Iterate with all the messages collected at this step
            messages = transformed_messages;
        }
        Ok(messages)
    }

    /// Calls onStartup functions of steps of this flow that are starting.
    ///
    /// If the entire flow starts, we call onStartup of all steps, from the first to the last.
    /// If some step got reloaded, we call onStartup for this step and all successive ones.
    /// Messages published by onStartup functions are not passed down to next steps' onMessage like
    /// with onInterval, but are instead published individually.
    pub async fn on_startup(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
    ) -> FlowResult {
        let started_at = stats.flow_on_startup_start(self.name());
        let result = self.on_startup_steps(js_runtime, stats, timestamp).await;
        match &result {
            Ok(messages) => {
                stats.flow_on_startup_done(self.name(), started_at, messages.len());
            }
            Err(_) => stats.flow_on_startup_failed(self.name()),
        }
        self.publish(result)
    }

    async fn on_startup_steps(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
    ) -> Result<Vec<Message>, FlowError> {
        let mut messages = vec![];

        // started steps might publish messages that we need to handle in next steps' on_message
        let steps_affected = self
            .steps
            .iter_mut()
            .skip_while(|s| !s.should_execute_startup());

        for step in steps_affected {
            let js = step.source().to_string();

            // First process startup for the current step if it should be run
            let mut current_startup_messages = vec![];
            if step.should_execute_startup() {
                let step_started_at = stats.flow_step_start(&js, "onStartup");
                let output = step.on_startup(js_runtime, timestamp).await;
                match &output {
                    Ok(messages) => {
                        stats.flow_step_done(&js, "onStartup", step_started_at, messages.len())
                    }
                    Err(_) => stats.flow_step_failed(&js, "onStartup"),
                };
                current_startup_messages = output?;
            }

            // Then on_message messages from the previous step, if any
            let mut transformed_messages = vec![];
            for message in &messages {
                let step_started_at = stats.flow_step_start(&js, "onMessage");
                let step_output = step.on_message(js_runtime, timestamp, message).await;
                match &step_output {
                    Ok(messages) => {
                        stats.flow_step_done(&js, "onMessage", step_started_at, messages.len())
                    }
                    Err(_) => stats.flow_step_failed(&js, "onMessage"),
                }
                transformed_messages.extend(step_output?);
            }

            current_startup_messages.extend(transformed_messages);
            messages = current_startup_messages;
        }

        Ok(messages)
    }

    pub async fn on_context_update(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
        update: &FlowContextUpdate,
    ) -> Vec<FlowResult> {
        let (messages, errors) = self
            .on_context_update_steps(js_runtime, stats, timestamp, update)
            .await;

        // Publish the valid messages as one result, then one result per error, so a
        // malformed message replayed alongside valid ones is reported without discarding
        // its siblings.
        let mut results = Vec::with_capacity(errors.len() + 1);
        if !messages.is_empty() {
            results.push(self.publish(Ok(messages)));
        }
        for error in errors {
            results.push(self.publish(Err(error)));
        }
        results
    }

    async fn on_context_update_steps(
        &mut self,
        js_runtime: &JsRuntime,
        stats: &mut Counter,
        timestamp: SystemTime,
        update: &FlowContextUpdate,
    ) -> (Vec<Message>, Vec<FlowError>) {
        let mut messages = vec![];
        let mut errors = vec![];
        for step in self.steps.iter_mut() {
            // React on the context update
            let mut transformed_messages =
                match step.on_context_update(js_runtime, timestamp, update).await {
                    Ok(output) => output,
                    Err(err) => {
                        errors.push(err);
                        vec![]
                    }
                };

            // Process then the messages triggered upstream by the context update.
            //
            // A batch of cached messages replayed on entity birth is fed through the
            // remaining steps here. If one message is malformed (e.g. bad JSON), its
            // error must be reported without discarding the valid messages batched with
            // it — otherwise a single bad message silently drops its siblings.
            let js = step.source().to_string();
            for message in messages.iter() {
                let step_started_at = stats.flow_step_start(&js, "onMessage");
                match step.on_message(js_runtime, timestamp, message).await {
                    Ok(step_output) => {
                        stats.flow_step_done(&js, "onMessage", step_started_at, step_output.len());
                        transformed_messages.extend(step_output);
                    }
                    Err(err) => {
                        stats.flow_step_failed(&js, "onMessage");
                        errors.push(err);
                    }
                }
            }

            // Iterate with all the messages collected at this step
            messages = transformed_messages;
        }
        (messages, errors)
    }

    pub fn on_error(&self, error: FlowError) -> FlowResult {
        self.publish(Err(error))
    }

    pub fn publish(&self, result: Result<Vec<Message>, FlowError>) -> FlowResult {
        match result {
            Ok(mut messages) => {
                self.filter_looping_messages(&mut messages);
                FlowResult::Ok {
                    flow: self.source.clone(),
                    messages,
                    output: self.output.clone(),
                }
            }
            Err(error) => FlowResult::Err {
                flow: self.source.clone(),
                error,
                output: self.errors.clone(),
            },
        }
    }

    /// Filter any output message that matches the input filter of this flow
    fn filter_looping_messages(&self, messages: &mut Vec<Message>) {
        if self.expect_loop {
            return;
        }
        if let FlowOutput::Mqtt { topic: None } = &self.output {
            messages.retain(|msg| {
                if self.input.iter().any(|input| {
                    matches!(input, FlowInput::Mqtt { .. }) && input.accept_message(msg)
                }) {
                    error!(
                        target: "flows",
                        "Flow '{}' is dropping output message to '{}' to prevent an infinite loop",
                        self.name(),
                        msg.topic
                    );
                    false
                } else {
                    true
                }
            });
        }
    }

    pub fn input_description(&self) -> String {
        self.input
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Display for FlowInput {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            FlowInput::Mqtt { topics } => {
                write!(f, "MQTT topics: {:?}", topics)
            }
            FlowInput::PollFile { path, .. } => {
                write!(f, "Polling file: {path}")
            }
            FlowInput::PollCommand { command, .. } => {
                write!(f, "Polling command: {command}")
            }
            FlowInput::StreamFile { path, .. } => {
                write!(f, "Streaming file: {path}")
            }
            FlowInput::StreamCommand { command, .. } => {
                write!(f, "Streaming command: {command}")
            }
        }
    }
}

impl FlowInput {
    pub fn topics(&self) -> TopicFilter {
        match self {
            FlowInput::Mqtt { topics } => topics.clone(),
            _ => TopicFilter::empty(),
        }
    }

    pub fn enforced_topic(&self) -> Option<&str> {
        match self {
            FlowInput::Mqtt { .. } => None,
            FlowInput::PollFile { topic, .. }
            | FlowInput::PollCommand { topic, .. }
            | FlowInput::StreamFile { topic, .. }
            | FlowInput::StreamCommand { topic, .. } => Some(topic),
        }
    }

    pub fn is_streaming(&self) -> bool {
        matches!(
            self,
            FlowInput::StreamFile { .. } | FlowInput::StreamCommand { .. }
        )
    }

    pub fn accept_message(&self, message: &Message) -> bool {
        match self {
            FlowInput::Mqtt { topics } => topics.accept_topic_name(&message.topic),
            FlowInput::PollFile { topic, .. }
            | FlowInput::PollCommand { topic, .. }
            | FlowInput::StreamFile { topic, .. }
            | FlowInput::StreamCommand { topic, .. } => topic == &message.topic,
        }
    }
}

impl Message {
    pub fn new(topic: impl ToString, payload: impl Into<Vec<u8>>) -> Self {
        Message {
            topic: topic.to_string(),
            payload: payload.into(),
            timestamp: None,
            transport: None,
            file: None,
        }
    }

    /// Builds a message from this one with a new topic and payload,
    /// keeping the file where the message is written when the flow output is a directory.
    ///
    /// Builtin steps use it to transform a message, so a flow keeps writing to the file chosen by a previous step.
    pub fn derive(&self, topic: impl ToString, payload: impl Into<Vec<u8>>) -> Self {
        Message {
            file: self.file.clone(),
            ..Message::new(topic, payload)
        }
    }

    pub fn with_timestamp(
        topic: impl ToString,
        payload: impl Into<Vec<u8>>,
        timestamp: SystemTime,
    ) -> Self {
        Message {
            topic: topic.to_string(),
            payload: payload.into(),
            timestamp: Some(timestamp),
            transport: None,
            file: None,
        }
    }

    pub fn json(&self) -> Value {
        if let Some(timestamp) = &self.timestamp {
            json!({"topic": self.topic, "payload": self.payload, "timestamp": epoch_ms(timestamp)})
        } else {
            json!({"topic": self.topic, "payload": self.payload, "timestamp": null})
        }
    }

    pub fn payload_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.payload).ok()
    }
}

impl Display for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] ", self.topic)?;
        match &self.payload_str() {
            Some(str) => write!(f, "{str}"),
            None => write!(f, "{:?}", self.payload),
        }
    }
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(timestamp) = &self.timestamp {
            write!(
                f,
                "@{} ",
                timestamp
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_millis()
            )?;
        };
        write!(
            f,
            "[{}] {}",
            self.topic,
            String::from_utf8_lossy(self.payload.as_ref())
        )
    }
}

impl Message {
    /// The size, in bytes, this message occupies as an MQTT PUBLISH packet on the wire
    pub fn wire_size(&self) -> usize {
        let qos = match &self.transport {
            Some(Transport::Mqtt { qos, .. }) => *qos,
            None => qos_default(),
        };
        tedge_mqtt_ext::publish_packet_size(&self.topic, qos, self.payload.len())
    }
}

impl From<MqttMessage> for Message {
    fn from(message: MqttMessage) -> Self {
        let transport = Transport::Mqtt {
            qos: message.qos,
            retain: message.retain,
        };
        let (topic, payload) = message.split();
        Message {
            topic,
            payload,
            timestamp: None,
            transport: Some(transport),
            file: None,
        }
    }
}

impl TryFrom<Message> for MqttMessage {
    type Error = FlowError;

    fn try_from(message: Message) -> Result<Self, Self::Error> {
        let topic = message.topic.as_str().try_into().map_err(|_| {
            FlowError::UnsupportedMessage(format!("invalid topic {}", message.topic))
        })?;

        let mqtt_message = MqttMessage::new(&topic, message.payload);
        match message.transport {
            Some(Transport::Mqtt { qos, retain }) => {
                Ok(mqtt_message.with_qos(qos).with_retain_flag(retain))
            }
            _ => Ok(mqtt_message),
        }
    }
}

pub(crate) fn epoch_ms(time: &SystemTime) -> u128 {
    let duration = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("SystemTime after UNIX EPOCH");
    duration.as_millis()
}

pub(crate) fn from_epoch_ms(epoch_ms: u128) -> Option<SystemTime> {
    let secs = epoch_ms / 1000;
    let millis = epoch_ms % 1000;
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(secs as u64))
        .and_then(|time| time.checked_add(Duration::from_millis(millis as u64)))
}

pub fn error_from_js(err: LoadError) -> FlowError {
    FlowError::IncorrectSetting(format!("{err:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigError;
    use crate::js_runtime::JsRuntime;
    use crate::js_value::JsonValue;
    use crate::stats::Counter;
    use crate::steps::FlowStep;
    use crate::transformers::Transformer;
    use crate::FlowContextUpdate;
    use camino::Utf8PathBuf;

    #[test]
    fn looped_messages_filtered() {
        let input = FlowInput::Mqtt {
            topics: TopicFilter::new_unchecked("te/loop/+"),
        };
        let output = FlowOutput::Mqtt { topic: None };

        let flow = test_flow(input, output, false);
        let mut messages = vec![
            Message::new("te/loop/test", b"{}"),
            Message::new("te/other", b"{}"),
        ];
        flow.filter_looping_messages(&mut messages);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].topic, "te/other");
    }

    #[test]
    fn messages_without_loops_passthrough() {
        let input = FlowInput::Mqtt {
            topics: TopicFilter::new_unchecked("te/loop/+"),
        };
        let output = FlowOutput::Mqtt { topic: None };

        let flow = test_flow(input, output, false);
        let mut messages = vec![
            Message::new("te/foo", b"{}"),
            Message::new("te/bar", b"{}"),
            Message::new("te/baz", b"{}"),
        ];
        flow.filter_looping_messages(&mut messages);
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].topic, "te/foo");
        assert_eq!(messages[1].topic, "te/bar");
        assert_eq!(messages[2].topic, "te/baz");
    }

    #[test]
    fn expect_loop_allows_looped_messages() {
        let input = FlowInput::Mqtt {
            topics: TopicFilter::new_unchecked("te/loop/+"),
        };
        let output = FlowOutput::Mqtt { topic: None };

        let flow = test_flow(input, output, true);
        let mut messages = vec![
            Message::new("te/loop/test", b"{}"),
            Message::new("te/other", b"{}"),
        ];
        flow.filter_looping_messages(&mut messages);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].topic, "te/loop/test");
        assert_eq!(messages[1].topic, "te/other");
    }

    #[test]
    fn flow_input_keeps_trailing_null_char() {
        let topic = Topic::new_unchecked("binary/in");
        let message = Message::from(MqttMessage::new(&topic, &b"AB\0"[..]));

        assert_eq!(message.payload, b"AB\0");
    }

    #[test]
    fn flow_output_keeps_trailing_null_char() {
        let message = Message::new("binary/out", &b"AB\0"[..]);

        let mqtt_message = MqttMessage::try_from(message).unwrap();

        assert_eq!(mqtt_message.payload_bytes(), b"AB\0");
    }

    /// A malformed message and a valid message for the same not-yet-registered entity are
    /// both cached, then replayed together in a single batch when the entity is born. The
    /// malformed message must yield an error WITHOUT discarding the valid message batched
    /// with it
    #[tokio::test]
    async fn valid_message_survives_a_bad_sibling_in_a_replayed_batch() {
        let js_runtime = JsRuntime::with_default().await.unwrap();
        let mut stats = Counter::default();
        let timestamp = SystemTime::UNIX_EPOCH;
        let mut flow = cache_then_convert_flow();

        // Both messages arrive before the entity is registered: they get cached,
        // so nothing is forwarded yet.
        let bad = Message::new("te/device/child///e/event_001", "bad");
        let good = Message::new("te/device/child///e/event_001", "good");
        let assert_nothing_forwarded = |result: FlowResult| match result {
            FlowResult::Ok { messages, .. } => assert!(messages.is_empty()),
            FlowResult::Err { .. } => panic!("cached message should not raise an error"),
        };
        assert_nothing_forwarded(
            flow.on_message(&js_runtime, &mut stats, timestamp, &bad)
                .await,
        );
        assert_nothing_forwarded(
            flow.on_message(&js_runtime, &mut stats, timestamp, &good)
                .await,
        );

        // The entity is born: the cached [bad, good] batch is replayed at once.
        let birth = FlowContextUpdate::Inserted {
            key: "device/child//".to_string(),
        };
        let results = flow
            .on_context_update(&js_runtime, &mut stats, timestamp, &birth)
            .await;

        let mut converted = vec![];
        let mut errors = 0;
        for result in &results {
            match result {
                FlowResult::Ok { messages, .. } => converted.extend(messages.clone()),
                FlowResult::Err { .. } => errors += 1,
            }
        }

        // The bad payload is reported as an error...
        assert_eq!(errors, 1, "the malformed message should raise one error");
        // ...but the valid event is NOT dropped: it is converted and forwarded.
        assert_eq!(
            converted.len(),
            1,
            "the valid message must survive its bad sibling"
        );
        assert_eq!(converted[0].topic, "c8y/out");
        assert_eq!(converted[0].payload_str(), Some("good"));
    }

    fn test_flow(input: FlowInput, output: FlowOutput, expect_loop: bool) -> Flow {
        Flow {
            name: "test-flow".to_string(),
            version: None,
            description: None,
            tags: None,
            input: vec![input],
            steps: vec![],
            output,
            errors: FlowOutput::Mqtt { topic: None },
            source: Utf8PathBuf::from("test.toml"),
            expect_loop,
        }
    }

    /// A step that caches every message for an unregistered entity and releases
    /// the whole batch when the entity is born (context update). This mirrors the
    /// `MessageCache` transformer used by the c8y mapper's telemetry flows.
    #[derive(Default)]
    struct CacheUntilBirth {
        cached: Vec<Message>,
        birthed: bool,
    }

    impl Transformer for CacheUntilBirth {
        fn name(&self) -> &str {
            "cache-until-birth"
        }

        fn set_config(&mut self, _config: JsonValue) -> Result<(), ConfigError> {
            Ok(())
        }

        fn on_message(
            &mut self,
            _timestamp: SystemTime,
            message: &Message,
            _context: &crate::FlowContextHandle,
        ) -> Result<Vec<Message>, FlowError> {
            if self.birthed {
                Ok(vec![message.clone()])
            } else {
                self.cached.push(message.clone());
                Ok(vec![])
            }
        }

        fn on_context_update(
            &mut self,
            _timestamp: SystemTime,
            _update: &FlowContextUpdate,
            _context: &crate::FlowContextHandle,
        ) -> Result<Vec<Message>, FlowError> {
            self.birthed = true;
            Ok(std::mem::take(&mut self.cached))
        }
    }

    /// A step that fails to parse a `bad` payload but converts anything else.
    #[derive(Default)]
    struct FailOnBadPayload;

    impl Transformer for FailOnBadPayload {
        fn name(&self) -> &str {
            "fail-on-bad-payload"
        }

        fn set_config(&mut self, _config: JsonValue) -> Result<(), ConfigError> {
            Ok(())
        }

        fn on_message(
            &mut self,
            _timestamp: SystemTime,
            message: &Message,
            _context: &crate::FlowContextHandle,
        ) -> Result<Vec<Message>, FlowError> {
            if message.payload_str() == Some("bad") {
                Err(FlowError::UnsupportedMessage(
                    "not an event payload".to_string(),
                ))
            } else {
                Ok(vec![Message::new("c8y/out", message.payload.clone())])
            }
        }
    }

    fn cache_then_convert_flow() -> Flow {
        Flow {
            name: "cache-then-convert".to_string(),
            version: None,
            description: None,
            tags: None,
            input: vec![FlowInput::Mqtt {
                topics: TopicFilter::new_unchecked("te/device/+/+/+/e/+"),
            }],
            steps: vec![
                FlowStep::new_transformer(
                    "cache-until-birth".to_string(),
                    Box::new(CacheUntilBirth::default()),
                ),
                FlowStep::new_transformer(
                    "fail-on-bad-payload".to_string(),
                    Box::new(FailOnBadPayload),
                ),
            ],
            output: FlowOutput::Mqtt { topic: None },
            errors: FlowOutput::Mqtt {
                topic: Some(Topic::new_unchecked("te/errors")),
            },
            source: Utf8PathBuf::from("events.toml"),
            expect_loop: false,
        }
    }
}
