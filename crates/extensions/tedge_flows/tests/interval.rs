use camino::Utf8Path;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tedge_actors::Actor;
use tedge_actors::Builder;
use tedge_actors::ChannelError;
use tedge_actors::CloneSender;
use tedge_actors::DynSender;
use tedge_actors::MessageReceiver;
use tedge_actors::MessageSink;
use tedge_actors::MessageSource;
use tedge_actors::NoConfig;
use tedge_actors::Sender;
use tedge_actors::SimpleMessageBoxBuilder;
use tedge_flows::ConnectedFlowRegistry;
use tedge_flows::FlowsMapperBuilder;
use tedge_flows::FlowsMapperConfig;
use tedge_mqtt_ext::DynSubscriptions;
use tedge_mqtt_ext::MqttMessage;
use tedge_mqtt_ext::MqttRequest;
use tedge_mqtt_ext::TopicFilter;
use tedge_utils::paths::TedgePaths;
use tempfile::TempDir;

#[tokio::test(start_paused = true)]
async fn interval_executes_at_configured_frequency() {
    let config_dir = create_test_flow_dir();

    write_file(
        &config_dir,
        "counter.js",
        r#"
        let count = 0;
        export function onInterval(timestamp, config) {
            count++;
            return [{
                topic: "test/interval/count",
                payload: JSON.stringify({count: count})
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "counter_flow.toml",
        r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "counter.js"
        interval = "1s"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = || {
        captured_messages
            .retain(|msg| !msg.topic.as_ref().contains("status"))
            .count()
    };

    tick(Duration::from_millis(500)).await;
    assert_eq!(count(), 0, "Should not execute before 1s");

    tick(Duration::from_millis(600)).await;
    assert_eq!(count(), 1, "Should execute once at 1s");

    tick(Duration::from_secs(1)).await;
    assert_eq!(count(), 2, "Should execute twice at 2s");

    tick(Duration::from_secs(1)).await;
    assert_eq!(count(), 3, "Should execute three times at 3s");

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test]
async fn process_polling_flows_do_not_starve_on_message_flows() {
    let config_dir = create_test_flow_dir();
    let collector = config_dir.path().join("collect_mongo_disk.sh");

    write_file(
        &config_dir,
        "params.toml",
        r#"
        interval = "1ns"
    "#,
    );

    write_file(
        &config_dir,
        "collect_mongo_disk.sh",
        r#"
        sleep 0.5
        echo '{"disk":"almost-full"}'
    "#,
    );

    write_file(
        &config_dir,
        "main.js",
        r#"
        export function onMessage(message, _config) {
            return {
                topic: message.topic,
                payload: message.payload
            };
        }
    "#,
    );

    write_file(
        &config_dir,
        "process_flow.toml",
        &format!(
            r#"
        [input.process]
        topic = "mongo_disk"
        command = "/bin/sh {}"
        interval = "${{params.interval}}"

        [[steps]]
        script = "main.js"
    "#,
            collector.display()
        ),
    );

    write_file(
        &config_dir,
        "consume_mongo_disk.js",
        r#"
        const utf8 = new TextDecoder();

        export function onMessage(message, _config) {
            return [{
                topic: "test/message",
                payload: utf8.decode(message.payload)
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "message_flow.toml",
        r#"
        input.mqtt.topics = ["mongo_disk"]

        [[steps]]
        script = "consume_mongo_disk.js"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    let processed_message = tokio::time::timeout(Duration::from_millis(5000), async {
        loop {
            if captured_messages.count_topic("test/message") > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok();

    let process_outputs = captured_messages.count_topic("mongo_disk");
    let message_outputs = captured_messages.count_topic("test/message");

    actor_handle.abort();
    let _ = actor_handle.await;

    assert!(
        processed_message,
        "Message flow should process MQTT input published by the process-polling flow; \
         got {process_outputs} mongo_disk outputs but {message_outputs} processed messages"
    );
}

#[tokio::test(start_paused = true)]
async fn sources_poll_at_configured_frequency() {
    let config_dir = create_test_flow_dir();

    write_file(
        &config_dir,
        "count_ticks.js",
        r#"
        let count = 0;
        export function onMessage() {
            count++;
            return [{
                topic: "test/message/count",
                payload: JSON.stringify({count: count})
            }];
        }
    "#,
    );

    let input_file = config_dir.path().join("tick.txt").display().to_string();

    write_file(
        &config_dir,
        "ticks.toml",
        &format!(
            r#"
        [input.file]
        path = "{input_file}"
        topic = "test/tick"
        interval = "1s"

        [[steps]]
        script = "count_ticks.js"
    "#
        ),
    );

    write_file(&config_dir, "tick.txt", "tick");

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = || {
        captured_messages
            .retain(|msg| !msg.topic.as_ref().contains("status"))
            .count()
    };

    tick(Duration::from_secs(1)).await;
    assert_eq!(count(), 0, "Should not execute before 2s");

    tick(Duration::from_secs(2)).await;
    assert_eq!(count(), 1, "Should start executing at 2s");

    tick(Duration::from_secs(3)).await;
    assert_eq!(count(), 2, "Should execute twice at 3s");

    tick(Duration::from_secs(4)).await;
    assert_eq!(count(), 3, "Should execute three times at 4s");

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test(start_paused = true)]
async fn multiple_scripts_execute_at_independent_frequencies() {
    let config_dir = create_test_flow_dir();

    write_file(
        &config_dir,
        "fast.js",
        r#"
        let count = 0;
        export function onInterval(timestamp, config) {
            count++;
            return [{
                topic: "test/fast",
                payload: JSON.stringify({count: count})
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "slow.js",
        r#"
        let count = 0;
        export function onInterval(timestamp, config) {
            count++;
            return [{
                topic: "test/slow",
                payload: JSON.stringify({count: count})
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "multi_interval.toml",
        r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "fast.js"
        interval = "500ms"

        [[steps]]
        script = "slow.js"
        interval = "2s"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = |topic: &str| {
        captured_messages
            .retain(|msg| !msg.topic.as_ref().contains("status"))
            .count_topic(topic)
    };

    tick(Duration::from_millis(500)).await;
    assert_eq!(count("test/fast"), 1, "Fast should execute once at 500ms");
    assert_eq!(count("test/slow"), 0, "Slow should not execute yet");

    tick(Duration::from_millis(500)).await;
    assert_eq!(count("test/fast"), 2, "Fast should execute twice by 1s");
    assert_eq!(count("test/slow"), 0, "Slow still shouldn't fire");

    // 1.5s -> fast should execute again, slow still not
    tick(Duration::from_millis(500)).await;

    // 2s -> both should execute
    tick(Duration::from_millis(500)).await;

    assert_eq!(count("test/fast"), 4, "Fast should execute 4 times by 2s");
    assert_eq!(count("test/slow"), 1, "Slow should execute once at 2s");

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test(start_paused = true)]
async fn script_with_oninterval_but_no_config_gets_default_1s_interval() {
    let config_dir = create_test_flow_dir();

    write_file(
        &config_dir,
        "no_interval.js",
        r#"
        export function onInterval(timestamp, config) {
            return [{
                topic: "test/default/interval",
                payload: "tick"
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "no_interval.toml",
        r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "no_interval.js"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = || {
        captured_messages
            .retain(|msg| !msg.topic.as_ref().contains("status"))
            .count()
    };

    tick(Duration::from_millis(500)).await;
    assert_eq!(count(), 0, "Shouldn't execute before default 1s interval");

    tick(Duration::from_millis(500)).await;
    assert_eq!(count(), 1, "Should execute once with default 1s interval");

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test(start_paused = true)]
async fn interval_executes_independently_from_message_processing() {
    let config_dir = create_test_flow_dir();

    write_file(
        &config_dir,
        "dual.js",
        r#"
        export function onMessage(msg, config) {
            return [{
                topic: "onMessage",
                payload: msg.payload
            }];
        }

        export function onInterval(timestamp, config) {
            return [{
                topic: "onInterval",
                payload: "tick"
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "dual.toml",
        r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "dual.js"
        interval = "1s"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = |topic: &str| {
        captured_messages
            .retain(|msg| !msg.topic.as_ref().contains("status"))
            .count_topic(topic)
    };

    tick(Duration::from_millis(1000)).await;
    assert_eq!(
        count("onInterval"),
        1,
        "Should get 1 interval message after 1s"
    );

    tick(Duration::from_millis(1000)).await;
    assert_eq!(
        count("onInterval"),
        2,
        "Should get 2 interval messages after 2s"
    );

    assert_eq!(
        count("onMessage"),
        0,
        "No input messages sent, should get 0 output messages"
    );

    // Now publish a message and verify onMessage is called but onInterval is not
    mqtt.publish("test/input", "hello").await;
    tick(Duration::from_millis(100)).await;

    assert_eq!(
        count("onMessage"),
        1,
        "Should get 1 message output after publishing input"
    );
    assert_eq!(
        count("onInterval"),
        2,
        "Interval should not have fired again"
    );

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test(start_paused = true)]
async fn very_short_intervals_execute_correctly() {
    let config_dir = create_test_flow_dir();

    write_file(
        &config_dir,
        "rapid.js",
        r#"
        let count = 0;
        export function onInterval(timestamp, config) {
            count++;
            return [{
                topic: "test/rapid",
                payload: String(count)
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "rapid.toml",
        r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "rapid.js"
        interval = "100ms"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = || {
        captured_messages
            .retain(|msg| !msg.topic.as_ref().contains("status"))
            .count()
    };

    tick(Duration::from_millis(100)).await;
    assert_eq!(count(), 1, "Should execute once by 100ms");

    tick(Duration::from_millis(100)).await;
    assert_eq!(count(), 2, "Should execute twice by 200ms");

    tick(Duration::from_millis(100)).await;
    assert_eq!(count(), 3, "Should execute 3 times by 300ms");

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test(start_paused = true)]
async fn interval_executes_when_time_exceeds_interval() {
    let config_dir = create_test_flow_dir();

    write_file(
        &config_dir,
        "skip.js",
        r#"
        export function onInterval(timestamp, config) {
            return [{
                topic: "test/skip",
                payload: "executed"
            }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "skip.toml",
        r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "skip.js"
        interval = "120s"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = || {
        captured_messages
            .retain(|msg| !msg.topic.as_ref().contains("status"))
            .count()
    };

    tick(Duration::from_secs(60)).await;
    assert_eq!(count(), 0, "Should not execute before 2 minutes");

    // Jump over the 2 minutes mark by waiting 2 minutes more (total 3 minutes)
    tick(Duration::from_secs(120)).await;
    assert_eq!(
        count(),
        1,
        "Should execute once even though we skipped over the 2 minute mark"
    );

    // Allow another 2 minutes to pass (total 5 minutes)
    tick(Duration::from_secs(120)).await;
    assert_eq!(count(), 2, "Should execute again after a further 2 minutes");

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test(start_paused = true)]
async fn file_polling_interval_is_respected_on_errors() {
    let config_dir = create_test_flow_dir();

    // the flow should publish errors because the file doesn't exist
    write_file(
        &config_dir,
        "read-file-periodically.toml",
        r#"
[input.file]
path = "file.input"
interval = "10s"

[output.mqtt]
topic = "test/file/input"

[errors.mqtt]
topic = "test/file/input"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;
    let count = || {
        captured_messages
            .retain(|msg| msg.topic.name == "test/file/input")
            .count()
    };

    // we want to wait until startup delay expired and messages start being published
    tick(Duration::from_secs(5)).await;
    let messages_after_startup = count();
    assert!(
        messages_after_startup > 0,
        "There should be messages published after startup delay"
    );

    // if input box is filled, clear it so new messages can come
    // AFAIK no way to just discard all messages other than try to await
    // (try_recv doesn't immediately return)
    captured_messages.retain(|_| false);
    for _ in 0..MQTT_BOX_CHANNEL_CAPACITY {
        let _ = tokio::time::timeout(
            tokio::time::Duration::from_millis(5),
            mqtt.message_box.as_mut().unwrap().try_recv(),
        )
        .await;
    }

    // after flow started and messages are being published, after waiting time
    // interval, there should be 1 more message than before
    for _ in 0..10 {
        // run multiple ticks instead of 1 big tick so if any actions are
        // scheduled for wrong tick have a chance to be executed
        tick(Duration::from_secs(1)).await;
    }

    let num_messages_after_interval = count();
    assert_eq!(
        num_messages_after_interval,
        1,
        "Messages published before polling interval expired: after waiting interval there should be only 1 message but {num_messages_after_interval} were published:\n{:?}",
        captured_messages.messages.lock().unwrap()
    );

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test(start_paused = true)]
async fn onstartup_before_onmessage_in_two_step_flow() {
    let config_dir = create_test_flow_dir();

    // Step 1: Script with onStartup that outputs first
    write_file(
        &config_dir,
        "step1_startup.js",
        r#"
        const utf8 = new TextDecoder();

        export function onStartup(timestamp, config) {
            return [{
                topic: "test/flow/execution",
                payload: "step1_startup"
            }];
        }

        export function onMessage(message, config) {
            let message_text = utf8.decode(message.payload)
            return {topic: "test/onstartup", payload: `on_message 1: ${message_text}`}
        }
    "#,
    );

    // Step 2: Script that processes the message from step 1
    write_file(
        &config_dir,
        "step2_startup.js",
        r#"
        const utf8 = new TextDecoder();

        export function onStartup(timestamp, config) {
            return [{
                topic: "test/flow/execution",
                payload: "step2_startup"
            }];
        }

        export function onMessage(message, config) {
            let message_text = utf8.decode(message.payload)
            return {topic: "test/onstartup", payload: `on_message 2: ${message_text}`}
        }
    "#,
    );

    // Create flow with two steps
    write_file(
        &config_dir,
        "two_step.toml",
        r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "step1_startup.js"

        [[steps]]
        script = "step2_startup.js"
    "#,
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    let get_messages = || {
        let messages = captured_messages.messages.lock().unwrap();
        messages
            .iter()
            .filter(|m| !m.topic.name.contains("status"))
            .map(|m| m.payload_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    };

    // Give startup functions time to execute
    tick(Duration::from_millis(50)).await;

    let messages = get_messages();

    // Verify onStartup runs for both steps and output from 1st is passed to on_message of 2nd
    assert_eq!(messages.len(), 2, "Should have 2 startup messages");
    assert_eq!(messages[0], "step2_startup");
    assert_eq!(messages[1], "on_message 2: step1_startup");

    // Clear captured messages
    captured_messages.retain(|_| false);

    // Now send an input message to trigger onMessage
    mqtt.publish("test/input", "hello").await;
    tick(Duration::from_millis(50)).await;

    let messages = get_messages();

    // Verify only 1 onMessage after onStartup messages
    assert_eq!(messages, vec!["on_message 2: on_message 1: hello"]);

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test]
async fn bytes_file_output_writes_the_binary_payload_of_the_last_message() {
    let config_dir = create_test_flow_dir();
    let output_file = utf8_dir(&config_dir).join("output.bin");
    std::fs::write(&output_file, "previous content\n").expect("Failed to write file");

    write_file(
        &config_dir,
        "binary.js",
        r#"
        export function onMessage(message, config) {
            return [
                { topic: "test/output", payload: new Uint8Array([0x01, 0x02]) },
                { topic: "test/output", payload: new Uint8Array([0x00, 0xff, 0x0a, 0xc3]) },
            ];
        }
    "#,
    );

    write_file(
        &config_dir,
        "binary.toml",
        &format!(
            r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "binary.js"

        [output.file]
        path = "{output_file}"
        format = "bytes"
    "#
        ),
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    mqtt.publish("test/input", "hello").await;

    let expected = vec![0x00, 0xff, 0x0a, 0xc3];
    let content = wait_for_file_content(&output_file, &expected).await;

    assert_eq!(
        content, expected,
        "The file content should be replaced by the payload bytes of the last message"
    );

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test]
async fn bytes_file_output_write_failure_does_not_stop_other_flows() {
    let config_dir = create_test_flow_dir();
    let missing_dir_file = utf8_dir(&config_dir).join("missing-dir").join("output.bin");
    let output_file = utf8_dir(&config_dir).join("output.bin");

    write_file(
        &config_dir,
        "broken.toml",
        &format!(
            r#"
        input.mqtt.topics = ["test/broken"]

        [output.file]
        path = "{missing_dir_file}"
        format = "bytes"
    "#
        ),
    );

    write_file(
        &config_dir,
        "working.toml",
        &format!(
            r#"
        input.mqtt.topics = ["test/working"]

        [output.file]
        path = "{output_file}"
        format = "bytes"
    "#
        ),
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    assert!(
        wait_for_flow_status(&captured_messages, "broken.toml", "enabled").await,
        "The flow writing to a missing directory should be loaded"
    );

    mqtt.publish("test/broken", "first").await;
    mqtt.publish("test/working", "second").await;

    let content = wait_for_file_content(&output_file, b"second").await;

    assert_eq!(
        content, b"second",
        "A flow should still write its output after another flow failed to write its own"
    );
    assert!(
        !tokio::fs::try_exists(&missing_dir_file).await.unwrap(),
        "The output file cannot be created in a missing directory"
    );
    assert!(
        !actor_handle.is_finished(),
        "The flows actor should keep running after a write failure"
    );

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test]
async fn bytes_file_output_is_untouched_when_a_step_returns_no_messages() {
    let config_dir = create_test_flow_dir();
    let export_file = utf8_dir(&config_dir).join("export.bin");
    let barrier_file = utf8_dir(&config_dir).join("barrier.bin");
    std::fs::write(&export_file, "previous export").expect("Failed to write file");

    write_file(
        &config_dir,
        "aggregate.js",
        r#"
        export function onMessage(message, config) {
            return [];
        }
    "#,
    );

    write_file(
        &config_dir,
        "export.toml",
        &format!(
            r#"
        input.mqtt.topics = ["test/export"]

        [[steps]]
        script = "aggregate.js"

        [output.file]
        path = "{export_file}"
        format = "bytes"
    "#
        ),
    );

    write_file(
        &config_dir,
        "barrier.toml",
        &format!(
            r#"
        input.mqtt.topics = ["test/barrier"]

        [output.file]
        path = "{barrier_file}"
        format = "bytes"
    "#
        ),
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    mqtt.publish("test/export", "measurement").await;
    // Messages are processed in order, so once the barrier file is written,
    // the message sent to the export flow has been processed too
    mqtt.publish("test/barrier", "done").await;
    let barrier = wait_for_file_content(&barrier_file, b"done").await;
    assert_eq!(barrier, b"done", "The barrier flow should write its output");

    let content = tokio::fs::read(&export_file).await.unwrap();
    assert_eq!(
        content, b"previous export",
        "The file should be left untouched when a step returns no messages"
    );

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[cfg(unix)]
#[tokio::test]
async fn bytes_file_output_does_not_follow_a_symbolic_link() {
    let config_dir = create_test_flow_dir();
    let target_file = utf8_dir(&config_dir).join("target.bin");
    let link_file = utf8_dir(&config_dir).join("link.bin");
    let barrier_file = utf8_dir(&config_dir).join("barrier.bin");
    std::fs::write(&target_file, "previous content").expect("Failed to write file");
    std::os::unix::fs::symlink(&target_file, &link_file).expect("Failed to create link");

    for (name, topic, path) in [
        ("export.toml", "test/export", &link_file),
        ("barrier.toml", "test/barrier", &barrier_file),
    ] {
        write_file(
            &config_dir,
            name,
            &format!(
                r#"
        input.mqtt.topics = ["{topic}"]

        [output.file]
        path = "{path}"
        format = "bytes"
    "#
            ),
        );
    }

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    mqtt.publish("test/export", "new content").await;
    // Messages are processed in order, so once the barrier file is written,
    // the message sent to the export flow has been processed too
    mqtt.publish("test/barrier", "done").await;
    let barrier = wait_for_file_content(&barrier_file, b"done").await;
    assert_eq!(barrier, b"done", "The barrier flow should write its output");

    assert_eq!(
        tokio::fs::read(&target_file).await.unwrap(),
        b"previous content",
        "The target of a symbolic link should not be written"
    );
    assert!(
        tokio::fs::symlink_metadata(&link_file)
            .await
            .unwrap()
            .is_symlink(),
        "The symbolic link should not be replaced"
    );

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test]
async fn directory_output_writes_messages_to_the_files_they_name() {
    let config_dir = create_test_flow_dir();
    let output_dir = utf8_dir(&config_dir).join("output");
    std::fs::create_dir(&output_dir).expect("Failed to create directory");

    // Invalid messages come first, so they have been processed once the last file is written
    write_file(
        &config_dir,
        "partition.js",
        r#"
        export function onMessage(message, config) {
            return [
                { topic: "test/output", payload: "unnamed" },
                { topic: "test/output", payload: "escaped", file: { name: "../escaped.txt" } },
                { topic: "test/output", payload: "first", file: { name: "date=2026-09-14/first.txt" } },
                { topic: "test/output", payload: new Uint8Array([0x00, 0xff]), file: { name: "second.bin" } },
            ];
        }
    "#,
    );

    write_file(
        &config_dir,
        "partition.toml",
        &format!(
            r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "partition.js"

        [output.file]
        dir = "{output_dir}"
        format = "bytes"
    "#
        ),
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    mqtt.publish("test/input", "hello").await;

    let second = wait_for_file_content(&output_dir.join("second.bin"), &[0x00, 0xff]).await;
    assert_eq!(second, vec![0x00, 0xff]);
    assert_eq!(
        std::fs::read(output_dir.join("date=2026-09-14/first.txt")).unwrap(),
        b"first"
    );
    assert!(
        !utf8_dir(&config_dir).join("escaped.txt").exists(),
        "No file should be written outside of the output directory"
    );
    let mut entries: Vec<String> = std::fs::read_dir(&output_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["date=2026-09-14", "second.bin"]);

    actor_handle.abort();
    let _ = actor_handle.await;
}

#[tokio::test]
async fn directory_output_appends_lines_to_the_files_they_name() {
    let config_dir = create_test_flow_dir();
    let output_dir = utf8_dir(&config_dir).join("output");
    std::fs::create_dir(&output_dir).expect("Failed to create directory");

    write_file(
        &config_dir,
        "lines.js",
        r#"
        export function onMessage(message, config) {
            return [{ topic: "test/output", payload: message.payload, file: { name: "logs/events.log" } }];
        }
    "#,
    );

    write_file(
        &config_dir,
        "lines.toml",
        &format!(
            r#"
        input.mqtt.topics = ["test/input"]

        [[steps]]
        script = "lines.js"

        [output.file]
        dir = "{output_dir}"
    "#
        ),
    );

    let captured_messages = CapturedMessages::default();
    let mut mqtt = MockMqtt::new(captured_messages.clone());
    let actor_handle = spawn_flows_actor(&config_dir, &mut mqtt).await;

    mqtt.publish("test/input", "one").await;
    mqtt.publish("test/input", "two").await;

    let expected = b"[test/output] one\n[test/output] two\n";
    let content = wait_for_file_content(&output_dir.join("logs/events.log"), expected).await;

    assert_eq!(
        String::from_utf8_lossy(&content),
        String::from_utf8_lossy(expected)
    );

    actor_handle.abort();
    let _ = actor_handle.await;
}

/// Waits until the flows actor publishes the given status for a flow, or the timeout expires
///
/// Returns true if the status was published
async fn wait_for_flow_status(
    captured_messages: &CapturedMessages,
    flow_file_name: &str,
    status: &str,
) -> bool {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !captured_messages.has_flow_status(flow_file_name, status) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

/// Waits until the file holds the expected content, or the timeout expires
///
/// Returns the last content read from the file.
/// The file is polled, as the flows actor gives no signal when it has written a file.
async fn wait_for_file_content(path: &Utf8Path, expected: &[u8]) -> Vec<u8> {
    let mut content = vec![];
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            content = tokio::fs::read(path).await.unwrap_or_default();
            if content == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    content
}

fn utf8_dir(dir: &TempDir) -> &Utf8Path {
    Utf8Path::from_path(dir.path()).expect("Temporary paths are valid UTF-8")
}

fn create_test_flow_dir() -> TempDir {
    tempfile::tempdir().unwrap()
}

fn write_file(dir: &TempDir, name: &str, content: &str) {
    std::fs::write(dir.path().join(name), content).expect("Failed to write file");
}

async fn tick(duration: Duration) {
    tokio::time::advance(duration).await;

    // Give actor time to process any actions triggered by the passage of time
    tokio::time::sleep(Duration::from_millis(10)).await;
}

type ActorHandle = tokio::task::JoinHandle<Result<(), tedge_actors::RuntimeError>>;

async fn spawn_flows_actor(config_dir: &TempDir, mqtt: &mut MockMqtt) -> ActorHandle {
    let mapper_config = HashMap::new();
    let flows_path = config_dir.path().to_str().unwrap();
    let flows_dir = TedgePaths::from_root_with_defaults(flows_path, "", "").root_dir();
    let flows = ConnectedFlowRegistry::new(mapper_config, flows_dir).unwrap();
    let mut flows_builder = FlowsMapperBuilder::try_new(flows, FlowsMapperConfig::default())
        .await
        .expect("Failed to create FlowsMapper");

    flows_builder.connect(mqtt);
    let flows_actor = flows_builder.build();

    mqtt.build();

    let handle = tokio::spawn(flows_actor.run());

    // Give actor time to initialize
    tokio::time::sleep(Duration::from_millis(10)).await;

    handle
}

type MqttReceiver = (TopicFilter, DynSender<MqttMessage>);

struct MockMqtt {
    inbox: Option<SimpleMessageBoxBuilder<MqttRequest, MqttMessage>>,
    captured: CapturedMessages,
    sender: Mutex<Option<tedge_actors::DynSender<MqttRequest>>>,
    subscribers: Arc<Mutex<Vec<MqttReceiver>>>,
    message_box: Option<tedge_actors::SimpleMessageBox<MqttRequest, MqttMessage>>,
}

const MQTT_BOX_CHANNEL_CAPACITY: usize = 16;

impl MockMqtt {
    fn new(captured: CapturedMessages) -> Self {
        Self {
            inbox: Some(SimpleMessageBoxBuilder::new(
                "MockMqtt",
                MQTT_BOX_CHANNEL_CAPACITY,
            )),
            captured,
            sender: Mutex::new(None),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            message_box: None,
        }
    }

    fn build(&mut self) {
        // Build the message box after it's been connected
        let builder = self.inbox.take().unwrap();
        let message_box = builder.build();
        self.message_box = Some(message_box);
    }

    async fn publish(&mut self, topic: &str, payload: &str) {
        use tedge_actors::Sender;

        let msg = MqttMessage::new(
            &tedge_mqtt_ext::Topic::new_unchecked(topic),
            payload.as_bytes(),
        );

        if let Some(message_box) = self.message_box.as_mut() {
            message_box.send(msg).await.expect("Failed to send message");
        }
    }
}

impl MessageSource<MqttMessage, &mut DynSubscriptions> for MockMqtt {
    fn connect_sink(
        &mut self,
        config: &mut DynSubscriptions,
        peer: &impl MessageSink<MqttMessage>,
    ) {
        let mut subscribers = self.subscribers.lock().unwrap();
        config.set_client_id_usize(subscribers.len());
        subscribers.push((TopicFilter::new_unchecked("#"), peer.get_sender()));

        let inbox = self
            .inbox
            .as_mut()
            .expect("Must connect sinks before building");
        inbox.connect_sink(NoConfig, peer);
    }
}

impl MessageSink<MqttRequest> for MockMqtt {
    fn get_sender(&self) -> tedge_actors::DynSender<MqttRequest> {
        let mut cached_sender = self.sender.lock().unwrap();
        if let Some(sender) = &*cached_sender {
            return sender.sender_clone();
        }

        let captured = self.captured.messages.clone();
        let sender = Box::new(BrokerSender {
            captured,
            subscribers: self.subscribers.clone(),
        });

        *cached_sender = Some(sender.sender_clone());
        sender
    }
}

#[derive(Clone)]
struct BrokerSender {
    captured: Arc<Mutex<Vec<MqttMessage>>>,
    subscribers: Arc<Mutex<Vec<MqttReceiver>>>,
}

#[async_trait::async_trait]
impl Sender<MqttRequest> for BrokerSender {
    async fn send(&mut self, request: MqttRequest) -> Result<(), ChannelError> {
        match request {
            MqttRequest::Publish(message) => {
                self.captured.lock().unwrap().push(message.clone());
                let mut recipients: Vec<DynSender<MqttMessage>> = self
                    .subscribers
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(filter, _)| filter.accept(&message))
                    .map(|(_, sender)| sender.sender_clone())
                    .collect::<Vec<_>>();

                for sender in recipients.iter_mut() {
                    sender.send(message.clone()).await?;
                }
            }
            MqttRequest::Subscribe(_) => {}
            MqttRequest::RetrieveRetain(sender, _) => sender.close_channel(),
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
struct CapturedMessages {
    messages: Arc<Mutex<Vec<MqttMessage>>>,
}

impl CapturedMessages {
    pub fn count(&self) -> usize {
        self.messages.lock().unwrap().len()
    }

    pub fn count_topic(&self, topic: &str) -> usize {
        let msgs = self.messages.lock().unwrap();
        msgs.iter().filter(|m| m.topic.name == topic).count()
    }

    /// Returns true if a status message reports the given status for a flow file
    pub fn has_flow_status(&self, flow_file_name: &str, status: &str) -> bool {
        let msgs = self.messages.lock().unwrap();
        msgs.iter()
            .filter(|m| m.topic.name.contains("status"))
            .filter_map(|m| serde_json::from_slice::<serde_json::Value>(m.payload_bytes()).ok())
            .any(|payload| {
                payload["flow"]
                    .as_str()
                    .is_some_and(|flow| flow.ends_with(flow_file_name))
                    && payload["status"] == status
            })
    }

    pub fn retain(&self, predicate: impl Fn(&MqttMessage) -> bool) -> &Self {
        let mut messages = self.messages.lock().unwrap();
        messages.retain(predicate);
        self
    }
}
