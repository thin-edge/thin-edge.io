use crate::flow;
use crate::flow::FlowError;
use crate::flow::Message;
use crate::js_runtime::JsRuntime;
use crate::js_value::JsonValue;
use camino::Utf8Path;
use camino::Utf8PathBuf;
use std::time::SystemTime;
use tracing::debug;

#[derive(Clone, Debug)]
pub struct JsScript {
    pub module_name: String,
    pub flow: Utf8PathBuf,
    pub path: Utf8PathBuf,
    pub is_defined: bool,
    pub is_periodic: bool,
    pub has_startup: bool,
}

impl JsScript {
    pub fn new(module_name: String, flow: Utf8PathBuf, path: Utf8PathBuf) -> Self {
        JsScript {
            module_name,
            flow,
            path,
            is_defined: false,
            is_periodic: false,
            has_startup: false,
        }
    }

    pub fn context(&self, config: &JsonValue) -> JsonValue {
        JsonValue::Context {
            flow: self.flow.to_string(),
            step: self.module_name.to_owned(),
            config: Box::new(config.clone()),
        }
    }

    pub fn path(&self) -> &Utf8Path {
        &self.path
    }

    /// Transform an input message into zero, one or more output messages
    ///
    /// The "onMessage" function of the JS module is passed 3 arguments
    /// - the message to be transformed
    /// - the flow step config (as configured in the flow toml)
    ///
    /// The returned value is expected to be an array of messages.
    pub async fn on_message(
        &self,
        js: &JsRuntime,
        timestamp: SystemTime,
        message: &Message,
        config: &JsonValue,
    ) -> Result<Vec<Message>, FlowError> {
        debug!(target: "flows", "{}: onMessage({timestamp:?}, {message})", &self.module_name);
        if !self.is_defined {
            return Ok(vec![message.clone()]);
        }

        let mut message = message.clone();
        if message.timestamp.is_none() {
            message.timestamp = Some(timestamp);
        }
        let input = vec![message.into(), self.context(config)];
        js.call_function(&self.module_name, "onMessage", input)
            .await
            .map_err(flow::error_from_js)?
            .try_into()
    }

    /// Trigger the onInterval function of the JS module
    ///
    /// The "onInterval" function is passed 2 arguments
    /// - the current timestamp
    /// - the current flow step config
    ///
    /// Return zero, one or more messages
    pub async fn on_interval(
        &self,
        js: &JsRuntime,
        timestamp: SystemTime,
        config: &JsonValue,
    ) -> Result<Vec<Message>, FlowError> {
        if !self.is_periodic {
            return Ok(vec![]);
        };
        debug!(target: "flows", "{}: onInterval({timestamp:?})", self.module_name);
        let input = vec![timestamp.into(), self.context(config)];
        js.call_function(&self.module_name, "onInterval", input)
            .await
            .map_err(flow::error_from_js)?
            .try_into()
    }

    /// Trigger the onStartup function of the JS module
    ///
    /// The "onStartup" function is passed 2 arguments
    /// - the current timestamp
    /// - the context object
    ///
    /// Return zero, one or more messages
    pub async fn on_startup(
        &self,
        js: &JsRuntime,
        timestamp: SystemTime,
        config: &JsonValue,
    ) -> Result<Vec<Message>, FlowError> {
        if !self.has_startup {
            return Ok(vec![]);
        };
        let input = vec![timestamp.into(), self.context(config)];
        debug!(target: "flows", "{}: onStartup()", self.module_name);
        js.call_function(&self.module_name, "onStartup", input)
            .await
            .map_err(flow::error_from_js)?
            .try_into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js_lib::kv_store::FlowContext;
    use crate::steps::FlowStep;
    use crate::JsRuntimeConfig;
    use serde_json::json;
    use std::time::Duration;
    use tedge_mqtt_ext::MqttMessage;
    use tedge_mqtt_ext::QoS::*;
    use tedge_mqtt_ext::Topic;

    #[tokio::test]
    async fn identity_script() {
        let js = "export function onMessage(msg) { return [msg]; };";
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("te/main/device///m/", "hello world");
        let output = input.clone();
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn identity_script_no_array() {
        let js = "export function onMessage(msg) { return msg; };";
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("te/main/device///m/", "hello world");
        let output = input.clone();
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn script_returning_null() {
        let js = "export function onMessage(msg) { return null; };";
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("te/main/device///m/", "hello world");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![]
        );
    }

    #[tokio::test]
    async fn script_returning_nothing() {
        let js = "export function onMessage(msg) { return; };";
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("te/main/device///m/", "hello world");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![]
        );
    }

    #[tokio::test]
    async fn error_script() {
        let js = r#"export function onMessage(msg) { throw new Error("Cannot process that message"); };"#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("te/main/device///m/", "hello world");
        let error = script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap_err();
        eprintln!("{:?}", error);
        assert!(error.to_string().contains("Cannot process that message"));
    }

    #[tokio::test]
    async fn collectd_script() {
        let js = r#"
export function onMessage(message, context) {
    const { topic = "topic/not/set" } = context.config
    const td = new globalThis.TextDecoder()
    let groups = message.topic.split( '/')
    let data = td.decode(message.payload).replace(/\0$/, '').split(':')

    let group = groups[2]
	let measurement = groups[3]
	let time = data[0]
	let value = data[1]

    return [ {
        topic: topic,
        payload: `{"time": ${time}, "${group}": {"${measurement}": ${value}}}`
    }]
}
        "#;
        let (runtime, script) = runtime_with(js).await;
        let mut script = script
            .with_config(Some(json!({
                "topic": "te/device/main///m/collectd"
            })))
            .unwrap();

        let input = Message::new(
            "collectd/h/memory/percent-used",
            "1748440192.104:19.9289468288182\0",
        );
        let output = Message::new(
            "te/device/main///m/collectd",
            r#"{"time": 1748440192.104, "memory": {"percent-used": 19.9289468288182}}"#,
        );
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn promise_script() {
        let js = r#"
export async function onMessage(message) {
    return [{topic:"foo/bar",payload:`{foo:"bar"}`}];
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("dummy", "content");
        let output = Message::new("foo/bar", r#"{foo:"bar"}"#);
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn using_date() {
        let js = r#"
export function onMessage(message) {
    let time = message.time;
    return {
        "topic": message.topic,
        "payload": JSON.stringify({
            "milliseconds": time.getTime(),
            "date": time.toUTCString(),
        })
    }
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let datetime = SystemTime::UNIX_EPOCH + Duration::from_secs(1763050414);
        let input = Message::new("clock", "");
        let output = Message::new(
            "clock",
            r#"{"milliseconds":1763050414000,"date":"Thu, 13 Nov 2025 16:13:34 GMT"}"#.to_string(),
        );
        assert_eq!(
            script.on_message(&runtime, datetime, &input).await.unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn setting_event_time() {
        let js = r#"
export function onMessage(message) {
    const processing_time = message.time;
    const event_time = new Date(1776944047373);
    return {
        "time": event_time.getTime(),    // serialized as a number of milliseconds
        "topic": "event",
        "payload": JSON.stringify({
            event_time,                  // serialized as a string
            processing_time,
        })
    }
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let event_time =
            SystemTime::UNIX_EPOCH + Duration::from_secs(1776944047) + Duration::from_millis(373);
        let processing_time = event_time + Duration::from_secs(20) + Duration::from_millis(122);
        let input = Message::new("tick", "");
        let output = Message::with_timestamp(
            "event",
            r#"{"event_time":"2026-04-23T11:34:07.373Z","processing_time":"2026-04-23T11:34:27.495Z"}"#.to_string(),
            event_time
        );
        assert_eq!(
            script
                .on_message(&runtime, processing_time, &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn setting_event_time_rfc3339() {
        let js = r#"
const utf8 = new TextDecoder();
export function onMessage(message) {
    const encodedText = message.payload;
    const event_time = utf8.decode(message.payload);
    message.time = event_time;
    return message;
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let event_time =
            SystemTime::UNIX_EPOCH + Duration::from_secs(1776944047) + Duration::from_millis(373);
        let input = Message::new("event", "2026-04-23T11:34:07.373Z");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap()
                .get(0)
                .unwrap()
                .timestamp,
            Some(event_time)
        );
    }

    #[tokio::test]
    async fn using_unknown_function() {
        let js = r#"
function transform(x) { return [x] }
export function onMessage(message) {
    return setTimeout(transform, 1000, message);
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("dummy", "content");
        let err = script.on_message(&runtime, SystemTime::now(), &input).await;
        assert!(format!("{:?}", err).contains("setTimeout is not defined"));
    }

    #[tokio::test]
    async fn while_loop() {
        let js = r#"export function onMessage(msg) { while(true); };"#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        let error = script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap_err();
        eprintln!("{:?}", error);
        assert!(error.to_string().contains("interrupted"));
    }

    #[tokio::test]
    async fn keeps_processing_messages_after_a_microtask_throws() {
        let js = r#"
export function onMessage(message) {
    queueMicrotask(() => { throw new Error("first"); });
    queueMicrotask(() => { throw new Error("second"); });
    return message;
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        for _ in 0..3 {
            assert_eq!(
                script
                    .on_message(&runtime, SystemTime::now(), &input)
                    .await
                    .unwrap(),
                vec![input.clone()]
            );
        }
    }

    #[tokio::test]
    async fn runs_the_remaining_microtasks_after_one_throws() {
        let js = r#"
let completed = 0;
export function onMessage(message) {
    const payload = `${completed}`;
    queueMicrotask(() => { throw new Error("oops"); });
    queueMicrotask(() => { completed += 1; });
    return { topic: message.topic, payload };
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        for completed in ["0", "1", "2"] {
            assert_eq!(
                script
                    .on_message(&runtime, SystemTime::now(), &input)
                    .await
                    .unwrap(),
                vec![Message::new("topic", completed)]
            );
        }
    }

    #[tokio::test]
    async fn returns_messages_even_if_a_microtask_throws_while_awaiting() {
        let js = r#"
export async function onMessage(message) {
    queueMicrotask(() => { throw new Error("oops"); });
    await null;
    return message;
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![input]
        );
    }

    #[tokio::test]
    async fn returns_messages_without_waiting_for_the_remaining_microtasks() {
        let js = r#"
export async function onMessage(message) {
    await null;
    const output = { topic: message.topic, payload: "returned" };
    queueMicrotask(() => { output.payload = "updated too late"; });
    return output;
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![Message::new("topic", "returned")]
        );
    }

    #[tokio::test]
    async fn returns_messages_even_if_a_microtask_throws_after_resolving_them() {
        let js = r#"
export function onMessage(message) {
    return new Promise((resolve) => {
        queueMicrotask(() => { resolve(message); throw new Error("oops"); });
    });
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![input]
        );
    }

    #[tokio::test]
    async fn reports_the_exception_that_prevents_a_promise_from_settling() {
        let js = r#"
export function onMessage(message) {
    return new Promise((resolve) => {
        queueMicrotask(() => { throw new Error("never resolved"); });
    });
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        let error = script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("never resolved"), "{error}");
    }

    #[tokio::test]
    async fn processes_waiting_messages_before_running_microtasks() {
        let js = r#"
let completed = 0;
export function onMessage() {
    queueMicrotask(() => { completed += 1; });
    return completed;
}
        "#;
        let (runtime, _) = runtime_with(js).await;
        let on_message = || runtime.call_function("toml|1|js", "onMessage", vec![]);

        // Both requests are sent before the JS worker has a chance to run
        let (first, second) = tokio::join!(on_message(), on_message());
        assert_eq!(first.unwrap(), JsonValue::Number(0.into()));
        assert_eq!(second.unwrap(), JsonValue::Number(0.into()));

        // The microtasks are run once there is no more waiting message
        assert_eq!(on_message().await.unwrap(), JsonValue::Number(2.into()));
    }

    #[tokio::test]
    async fn memory_eager_loop() {
        let js = r#"export function onMessage(msg) { const a = []; while(true) { a.push(new Uint8Array(1024 * 1024)); }; };"#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        let error = script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap_err();
        eprintln!("{:?}", error);
        assert!(error.to_string().contains("out of memory"));
    }

    #[tokio::test]
    async fn stack_eager_loop() {
        let js = r#"export function onMessage(msg) { return onMessage(msg); };"#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("topic", "payload");
        let error = script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap_err();
        eprintln!("{:?}", error);
        assert!(error
            .to_string()
            .contains("Maximum call stack size exceeded"));
    }

    #[tokio::test]
    async fn too_large_module() {
        // Given a small JS runtime
        let mut js_config = JsRuntimeConfig::default();
        js_config.heap_size /= 100;
        let mut runtime = JsRuntime::with_config(js_config).await.unwrap();

        // Build a large script (~160 KB) that mirrors a real protobuf decoder.
        let many_logs = "    console.log(`processing message`);\n".repeat(4000);
        let large_js = format!(
            "export function onMessage(message, context) {{\n{many_logs}    return [];\n}}"
        );

        let module_name = "test_module".to_string();
        let mut script = JsScript::new(module_name, "flow.toml".into(), "main.js".into());

        let error = runtime
            .load_script_literal(&mut script, large_js.as_bytes().to_vec())
            .await
            .unwrap_err();
        eprintln!("{:?}", error);
        assert!(error.to_string().contains("out of memory"));
    }

    #[tokio::test]
    async fn using_text_decoder() {
        let js = r#"
export async function onMessage(message) {
    const utf8decoder = new TextDecoder();
    const encodedText = message.payload;
    console.log(encodedText);
    const decodedText = utf8decoder.decode(encodedText);
    console.log(decodedText);
    return [{topic:"decoded", payload: decodedText}];
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("encoded", [240, 159, 146, 150]);
        let output = Message::new("decoded", "💖");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn using_text_encoder() {
        let js = r#"
export async function onMessage(message) {
    const utf8encoder = new TextEncoder();
    const utf8decoder = new TextDecoder();
    const payload = utf8decoder.decode(message.payload);
    console.log(payload);
    const encodedText = utf8encoder.encode(payload);
    console.log(encodedText);
    return [{topic:"encoded", payload: encodedText}];
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("decoded", "💖");
        let output = Message::new("encoded", [240, 159, 146, 150]);
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn decode_utf8_with_bom_and_invalid_chars() {
        let js = r#"
const utf8 = new TextDecoder();

export async function onMessage(message) {
    const encodedText = message.payload;
    const decodedText = utf8.decode(encodedText);
    return [{topic:"decoded", payload: decodedText}];
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let utf8_with_bom_and_invalid_chars = b"\xEF\xBB\xBFHello \xF0\x90\x80World";
        let input = Message::new("encoded", utf8_with_bom_and_invalid_chars);
        let output = Message::new("decoded", "Hello �World");
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn using_text_encoder_into() {
        let js = r#"
export async function onMessage(message) {
    const utf8encoder = new TextEncoder();
    const utf8decoder = new TextDecoder();
    const payload = utf8decoder.decode(message.payload);
    const u8array = new Uint8Array(8);
    const result = utf8encoder.encodeInto(payload, u8array);
    console.log(result);
    utf8encoder.encodeInto(payload, u8array.subarray(4));
    return [{topic:"encoded", payload: u8array}];
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("decoded", "💖");
        let output = Message::new("encoded", [240, 159, 146, 150, 240, 159, 146, 150]);
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn using_standard_built_in_objects() {
        let js = r#"
export async function onMessage(message) {
    const te = new globalThis.TextEncoder();
    const td = new globalThis.TextDecoder();

    const encodedText = message.payload;
    const decodedText = td.decode(encodedText);
    const finalPayload = te.encode(decodedText + decodedText);
    return [{topic:"decoded", payload: finalPayload}];
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("encoded", [240, 159, 146, 150]);
        let output = Message::new("decoded", [240, 159, 146, 150, 240, 159, 146, 150]);
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn reading_raw_integers() {
        let js = r#"
export async function onMessage(message) {
    const measurements = new Uint32Array(message.payload.buffer);

    const tedge_json = {
        time: measurements[0],
        value: measurements[1]
    }

    return [{topic:"decoded", payload: JSON.stringify(tedge_json)}];
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let time = 1758212648u32.to_le_bytes();
        let value = 12345u32.to_le_bytes();
        let input = Message::new("encoded", [time, value].as_flattened());
        let output = Message::new("decoded", r#"{"time":1758212648,"value":12345}"#);
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn using_the_context() {
        let js = r#"
export function onMessage(message, context) {
    let payload = context.mapper.get(message.topic);
    let fragment = context.script.get(message.topic);
    Object.assign(payload, fragment)
    return {
        topic: message.topic,
        payload: JSON.stringify(payload)
    }
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        runtime.context_handle().insert(
            &FlowContext::Mapper,
            "foo/bar",
            serde_json::json!({
                "guess": 42,
            }),
        );

        runtime.context_handle().insert(
            &FlowContext::script(script.step_name()),
            "foo/bar",
            serde_json::json!({
                "hello": "world",
            }),
        );

        let input = Message::new("foo/bar", "");
        let output = Message::new("foo/bar", r#"{"guess":42,"hello":"world"}"#);
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn listing_context_keys() {
        let js = r#"
export function onMessage(message, context) {
    let entities = {}
    for (const key of context.mapper.keys()) {
        const entity = context.mapper.get(key)
        entities[key] = entity["external_id"]
    }
    return {
        topic: message.topic,
        payload: JSON.stringify(entities)
    }
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        runtime.context_handle().insert(
            &FlowContext::Mapper,
            "device/main///",
            serde_json::json!({
                "external_id": "Raspberry-123",
            }),
        );
        runtime.context_handle().insert(
            &FlowContext::Mapper,
            "device/child-01///",
            serde_json::json!({
                "external_id": "Raspberry-123:child-01",
            }),
        );

        let input = Message::new("foo/bar", "");
        let output = Message::new(
            "foo/bar",
            r#"{"device/child-01///":"Raspberry-123:child-01","device/main///":"Raspberry-123"}"#,
        );
        assert_eq!(
            script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn updating_the_context() {
        let js = r#"
export function onMessage(message, context) {
    let count = context.script.get("count") || 0;
    context.script.set("count", count + 1);
    return message
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("foo/bar", "");
        let context = FlowContext::script(script.step_name());

        script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap();
        assert_eq!(
            runtime.context_handle().get(&context, "count"),
            JsonValue::Number(1.into())
        );

        script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap();
        assert_eq!(
            runtime.context_handle().get(&context, "count"),
            JsonValue::Number(2.into())
        );
    }

    #[tokio::test]
    async fn removing_keys_from_the_context() {
        let js = r#"
export function onMessage(message, context) {
    context.mapper.set("foo", null)
    context.mapper.remove("bar")
    return message
}
        "#;

        let (runtime, mut script) = runtime_with(js).await;
        runtime.context_handle().insert(
            &FlowContext::Mapper,
            "foo",
            serde_json::json!({
                "a": 1,
            }),
        );
        runtime.context_handle().insert(
            &FlowContext::Mapper,
            "bar",
            serde_json::json!({
                "b": 2,
            }),
        );

        let input = Message::new("foo/bar", "");

        script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap();
        assert_eq!(
            runtime.context_handle().get(&FlowContext::Mapper, "foo"),
            JsonValue::Null
        );
        assert_eq!(
            runtime.context_handle().get(&FlowContext::Mapper, "bar"),
            JsonValue::Null
        );
    }

    #[tokio::test]
    async fn setting_protocol_specific_properties() {
        let js = r#"
const utf8 = new TextDecoder();
export function onMessage(message) {
    message.mqtt = JSON.parse(utf8.decode(message.payload))
    return message
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        for (payload, qos, retain) in [
            (r#"{ "qos": 2, "retain": true }"#, ExactlyOnce, true),
            (r#"{ "retain": true }"#, AtLeastOnce, true),
            (r#"{ "qos": 0 }"#, AtMostOnce, false),
            ("{ }", AtLeastOnce, false),
        ] {
            let input = Message::new("test/topic", payload);
            let output = script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap()
                .pop()
                .unwrap();

            let mqtt_message = MqttMessage::try_from(output).unwrap();
            assert_eq!(mqtt_message.qos, qos);
            assert_eq!(mqtt_message.retain, retain);
        }
    }

    #[tokio::test]
    async fn getting_protocol_specific_properties() {
        let js = r#"
export function onMessage(message) {
    let payload
    if (message.mqtt) {
         let mqtt = message.mqtt
         let qos = mqtt.qos || 1
         let retain = mqtt.retain || false
        payload = `message received from MQTT, using QoS ${qos} with retain ${retain}`
    } else {
        payload = "message not received from MQTT"
    }
    return { "topic": "test", "payload": payload}
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let mqtt_message = MqttMessage::new(&Topic::new_unchecked("foo/bar"), "some message")
            .with_qos(tedge_mqtt_ext::QoS::ExactlyOnce)
            .with_retain_flag(true);
        let input = mqtt_message.into();
        let output = script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap()
            .pop()
            .unwrap();

        assert_eq!(
            output.payload_str(),
            Some("message received from MQTT, using QoS 2 with retain true")
        );
    }

    /// Regression test for https://github.com/thin-edge/thin-edge.io/issues/4028
    ///
    /// Repeatedly reloading a flow script used to exhaust the QuickJS 16 MB
    /// runtime memory limit because every reload left a JSModuleDef object in
    /// ctx->loaded_modules (rquickjs Module has no Drop impl that calls
    /// JS_FreeModule). The fix recreates the AsyncContext on each hot-reload so
    /// that JS_FreeContext releases all accumulated module memory.
    #[tokio::test]
    async fn repeated_hot_reload_does_not_exhaust_js_memory() {
        // Build a large script (~160 KB) that mirrors a real protobuf decoder.
        let many_logs = "    console.log(`processing message`);\n".repeat(4000);
        let large_js = format!(
            "export function onMessage(message, context) {{\n{many_logs}    return [];\n}}"
        );

        // Use a runtime with a medium size memory
        let mut js_config = JsRuntimeConfig::default();
        js_config.heap_size /= 10;
        let mut runtime = JsRuntime::with_config(js_config).await.unwrap();
        let module_name = "test_module".to_string();
        let mut script = JsScript::new(module_name, "flow.toml".into(), "main.js".into());

        // First load
        runtime
            .load_script_literal(&mut script, large_js.as_bytes().to_vec())
            .await
            .expect("initial load should succeed");

        // Reload the same large script many times — without the fix this would
        // fail around reload 50 with "JS raised exception" due to OOM.
        for i in 1..=100 {
            runtime
                .load_script_literal(&mut script, large_js.as_bytes().to_vec())
                .await
                .unwrap_or_else(|e| panic!("reload {i} failed: {e}"));
        }
    }

    #[tokio::test]
    async fn using_onstartup() {
        let js = r#"export function onStartup() { return {topic: "te/main/device///m/", payload: "hello world" } }"#;
        let (runtime, mut script) = runtime_with(js).await;

        let output = Message::new("te/main/device///m/", "hello world");
        assert_eq!(
            script
                .on_startup(&runtime, SystemTime::now())
                .await
                .unwrap(),
            vec![output]
        );
    }

    #[tokio::test]
    async fn using_crypto_random_uuid() {
        let js = r#"
export function onMessage(message) {
    let payload = crypto.randomUUID()
    return { "topic": "test", "payload": payload}
}
        "#;
        let (runtime, mut script) = runtime_with(js).await;

        let input = Message::new("test", "get random uuid");
        let messages = script
            .on_message(&runtime, SystemTime::now(), &input)
            .await
            .unwrap();
        let generated_uuid_str = messages.get(0).unwrap().payload_str().unwrap();
        let generated_uuid = uuid::Uuid::parse_str(generated_uuid_str);
        assert!(generated_uuid.is_ok());
        assert_eq!(
            uuid::Variant::RFC4122,
            generated_uuid.unwrap().get_variant()
        );
    }

    #[tokio::test]
    async fn using_crypto_get_random_numbers() {
        for typed_array in [
            "Int8Array(7)",
            "Uint8Array(7)",
            // "Uint8ClampedArray(2)", // Seems to be not supported by rquickjs
            "Int16Array(2)",
            "Uint16Array(2)",
            "Int32Array(2)",
            "Uint32Array(5)",
            // "BigInt64Array(2)", // Not working
            // "BigUint64Array(2)",  // Not working
            "Float32Array(2)", // Not required
            "Float64Array(5)", // Not required
        ] {
            let js = format!(
                r#"
    export function onMessage(message) {{
        const array = new {typed_array};
        for (const num of array) {{
          if (num != 0) {{ throw new Error("Expect {typed_array} to be 0-initialized"); }}
        }}
        const updated_array = crypto.getRandomValues(array);
        if (updated_array != array) {{
            throw new Error("Expect {typed_array} to be returned");
        }}
        let zero_count = 0
        for (const num of array) {{
          if (num == 0) {{ zero_count += 1; }}
        }}
        if (zero_count == array.length) {{
            throw new Error("Expect {typed_array} to be populated with random values");
        }}

        const payload = {{
            values: array.values().toArray(),
        }}
        return {{ "topic": "test", "payload": JSON.stringify(payload) }}
    }}
            "#
            );
            let (runtime, mut script) = runtime_with(&js).await;

            let input = Message::new("test", format!("get random {typed_array}"));
            let output = script
                .on_message(&runtime, SystemTime::now(), &input)
                .await
                .unwrap();
            let values = serde_json::from_str::<serde_json::Value>(
                output.get(0).unwrap().payload_str().unwrap(),
            )
            .unwrap();
            eprintln!("Random {typed_array}: {}", values.get("values").unwrap());
        }
    }

    async fn runtime_with(js: &str) -> (JsRuntime, FlowStep) {
        let mut runtime = JsRuntime::with_default().await.unwrap();
        let mut script = JsScript::new("toml|1|js".to_owned(), "toml".into(), "js".into());
        if let Err(err) = runtime.load_script_literal(&mut script, js).await {
            panic!("{:?}", err);
        }
        let step = FlowStep::new_script(script);
        (runtime, step)
    }
}
