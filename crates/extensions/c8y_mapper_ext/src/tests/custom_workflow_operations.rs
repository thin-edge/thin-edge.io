//! Custom Cumulocity operations converted by the mapper to thin-edge commands run by the agent, as configured by operation templates

use super::*;
use rstest::rstest;

#[rstest]
#[case::main_device(
    "main",
    r#"[exec]
    topic = "c8y/devicecontrol/notifications"
    on_fragment = "c8y_Command"

    [exec.workflow]
    operation = "command"
    input = "${.payload.c8y_Command}"
    output = "${.payload.result}"
    "#,
    json!({ "c8y_Command": { "text": "do something" } }),
    json!({
        "status": "init",
        "text": "do something",
        "c8y-mapper": {
            "on_fragment": "c8y_Command",
            "output": "${.payload.result}"
        }
    })
)]
#[case::child_device(
    "child1",
    r#"[exec]
    topic = "c8y/devicecontrol/notifications"
    on_fragment = "c8y_Command"

    [exec.workflow]
    operation = "command"
    input = "${.payload.c8y_Command}"
    "#,
    json!({ "c8y_Command": { "text": "do something" } }),
    json!({
        "status": "init",
        "text": "do something",
        "c8y-mapper": { "on_fragment": "c8y_Command" }
    })
)]
#[case::combined_input(
    "main",
    r#"[exec]
    topic = "c8y/devicecontrol/notifications"
    on_fragment = "c8y_CombinedInput"

    [exec.workflow]
    operation = "command"
    input.x = "${.payload.c8y_CombinedInput.inner.x}"
    input.y = "${.payload.c8y_CombinedInput.inner.y}"
    input.z = { foo = "bar" }
    "#,
    json!({ "c8y_CombinedInput": {
        "text": "do something",
        "inner": { "x": "x value", "y": 42, "z": "z unused value" },
    } }),
    json!({
        "status": "init",
        "x": "x value",
        "y": 42,
        "z": { "foo": "bar" },
        "c8y-mapper": { "on_fragment": "c8y_CombinedInput" }
    })
)]
#[case::without_workflow_input(
    "main",
    r#"[exec]
    topic = "c8y/devicecontrol/notifications"
    on_fragment = "c8y_Command"

    [exec.workflow]
    operation = "command"
    "#,
    json!({ "c8y_Command": { "text": "do something" } }),
    json!({
        "status": "init",
        "c8y-mapper": { "on_fragment": "c8y_Command" }
    })
)]
#[tokio::test]
async fn mapper_converts_custom_operation_to_command(
    #[case] device: &str,
    #[case] template: &str,
    #[case] operation: serde_json::Value,
    #[case] expected_command: serde_json::Value,
) {
    let (_mapper, mut mqtt) = send_workflow_operation(device, template, operation).await;

    assert_received_includes_json(
        &mut mqtt,
        [(
            format!("te/device/{device}///cmd/command/c8y-mapper-1234"),
            expected_command,
        )],
    )
    .await;
}

#[tokio::test]
async fn mapper_converts_custom_operation_for_main_device_with_invalid_workflow_input() {
    let (_mapper, mut mqtt) = send_workflow_operation(
        "main",
        r#"[exec]
        topic = "c8y/devicecontrol/notifications"
        on_fragment = "c8y_Command"

        [exec.workflow]
        operation = "command"
        input = "invalid input"
        "#,
        json!({ "c8y_Command": { "text": "do something" } }),
    )
    .await;

    // message should not be sent due to incorrect payload
    assert!(mqtt.recv().await.is_none());
}

/// Sends the given Cumulocity operation, with the ID 1234, to a device supporting the `command` command,
/// mapping the operation to this command with the given operation template.
/// The name of the operation is the key of its single fragment.
async fn send_workflow_operation(
    device: &str,
    template: &str,
    mut operation: serde_json::Value,
) -> (
    TestMapper,
    TestMqttBox<TimedMessageBox<MockMqttBoxUnbuffered>>,
) {
    let c8y_operation = operation
        .as_object()
        .and_then(|fragments| fragments.keys().next())
        .expect("an operation with a single fragment")
        .clone();
    let c8y_operation = c8y_operation.as_str();
    let dir = TempTedgeDir::new();
    dir.dir("operations")
        .dir("c8y")
        .file(&format!("{c8y_operation}.template"))
        .with_raw_content(template);

    let config = test_mapper_config(&dir);
    let (mapper, mut mqtt) = spawn_mapper_with_config(dir, config).await;

    let external_id = declare_command_capability(&mapper, &mut mqtt, device, c8y_operation).await;

    operation["status"] = "PENDING".into();
    operation["id"] = "1234".into();
    operation["externalSource"] = json!({
        "externalId": external_id,
        "type": "c8y_Serial"
    });
    publish(
        &mut mqtt,
        "c8y/devicecontrol/notifications",
        operation.to_string(),
    )
    .await;

    (mapper, mqtt)
}

/// Declares the support of the `command` command by the given device,
/// checking that the given Cumulocity operation is then supported by the device,
/// and returns the external id of the device
async fn declare_command_capability(
    mapper: &TestMapper,
    mqtt: &mut TestMqttBox<TimedMessageBox<MockMqttBoxUnbuffered>>,
    device: &str,
    c8y_operation: &str,
) -> String {
    let (external_id, smartrest_topic, operation_link) = if device == "main" {
        (
            "test-device",
            "c8y/s/us".to_string(),
            c8y_operation.to_string(),
        )
    } else {
        let registration = json!({
            "@type":"child-device",
            "@parent":"device/main//",
            "@id": device
        });
        publish(
            mqtt,
            &format!("te/device/{device}//"),
            registration.to_string(),
        )
        .await;
        (
            device,
            format!("c8y/s/us/{device}"),
            format!("{device}/{c8y_operation}"),
        )
    };

    publish(mqtt, &format!("te/device/{device}///cmd/command"), "{}").await;
    let supported_operation = format!("114,{c8y_operation}");
    assert_received_contains_str(
        mqtt,
        [(smartrest_topic.as_str(), supported_operation.as_str())],
    )
    .await;
    assert!(mapper
        .path()
        .join(format!("operations/c8y/{operation_link}"))
        .is_symlink());

    external_id.to_string()
}
