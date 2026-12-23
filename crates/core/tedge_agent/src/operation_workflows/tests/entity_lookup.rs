use super::*;
use rstest::rstest;

#[tokio::test]
async fn a_service_command_does_not_read_its_core_metadata_again() {
    let workflow = r#"
operation = "restart"
type = "service"

[init]
action = "proceed"
on_success = "executing"

[executing]
operation = "software_update"
input.parent = "${.entity.@parent}"
on_exec = "awaiting_sub_command"

[awaiting_sub_command]
action = "await-operation-completion"
on_success = "successful"
on_error = "failed"
"#;

    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        entity_store_requests,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![("service-restart.toml".to_string(), workflow.to_string())],
        FakeEntityStore::Entities(vec![EntityMetadata::new(
            "device/main/service/collectd".parse().unwrap(),
            EntityType::Service,
        )
        .with_parent("device/main//".parse().unwrap())]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main/service/collectd/cmd/restart/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    let sub_command = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main/service/collectd/cmd/software_update/sub:restart:1",
        "init",
    )
    .await;

    assert_eq!(sub_command["parent"], json!("device/main//"));
    let requests = entity_store_requests.lock().unwrap();
    assert!(
        matches!(requests.as_slice(), [EntityStoreRequest::Get(_)]),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_service_workflow_reads_the_data_of_the_service_its_command_targets() {
    let workflow = r#"
operation = "restart"
type = "service"

[init]
action = "proceed"
on_success = "executing"

[executing]
operation = "software_update"
input.name = "${.entity.twin.name}"
input.parent = "${.entity.@parent}"
on_exec = "awaiting_sub_command"

[awaiting_sub_command]
action = "await-operation-completion"
on_success = "successful"
on_error = "failed"
"#;

    let mut nodered = EntityMetadata::new(
        "device/main/service/nodered".parse().unwrap(),
        EntityType::Service,
    )
    .with_parent("device/main//".parse().unwrap());
    nodered
        .twin_data
        .insert("name".to_string(), "Node-RED".into());

    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![("service-restart.toml".to_string(), workflow.to_string())],
        FakeEntityStore::Entities(vec![nodered]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main/service/nodered/cmd/restart/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    let sub_command = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main/service/nodered/cmd/software_update/sub:restart:1",
        "init",
    )
    .await;

    assert_eq!(sub_command["name"], json!("Node-RED"));
    assert_eq!(sub_command["parent"], json!("device/main//"));
}

#[tokio::test]
async fn a_device_workflow_reads_the_data_of_the_device_its_command_targets() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "device-restart.toml".to_string(),
            DEVICE_RESTART_PASSING_ENTITY_DATA.to_string(),
        )],
        FakeEntityStore::Entities(vec![EntityMetadata::main_device(Some(
            "test-device".into(),
        ))]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/restart/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    let sub_command = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/software_update/sub:restart:1",
        "init",
    )
    .await;

    assert_eq!(sub_command["id"], json!("test-device"));
}

#[tokio::test]
async fn a_workflow_not_using_the_entity_data_runs_while_its_entity_is_not_registered() {
    let workflow = r#"
operation = "check"

[init]
action = "proceed"
on_success = "successful"
"#;
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![("check.toml".to_string(), workflow.to_string())],
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/check/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/check/1",
        "successful",
    )
    .await;
}

#[tokio::test]
async fn the_core_metadata_used_by_two_steps_is_read_once() {
    let workflow = r#"
operation = "inspect"

[init]
script = "/some/first.sh ${.entity.@id}"
on_success = "next"

[next]
script = "/some/second.sh ${.entity.@type}"
on_success = "successful"
"#;
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        entity_store_requests,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![("inspect.toml".to_string(), workflow.to_string())],
        FakeEntityStore::Entities(vec![EntityMetadata::main_device(Some(
            "test-device".into(),
        ))]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/inspect/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    for step in ["first script", "second script"] {
        let RequestEnvelope { mut reply_to, .. } =
            recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, step)
                .await
                .expect("script request expected");
        reply_to.send(Ok(script_output(0, ""))).await.unwrap();
    }

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/inspect/1",
        "successful",
    )
    .await;

    let requests = entity_store_requests.lock().unwrap();
    let core_metadata_lookups = requests
        .iter()
        .filter(|request| matches!(request, EntityStoreRequest::Get(_)))
        .count();
    assert_eq!(core_metadata_lookups, 1, "{requests:?}");
}

#[tokio::test]
async fn a_step_using_only_the_core_metadata_does_not_read_the_twin() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        entity_store_requests,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "device-restart.toml".to_string(),
            DEVICE_RESTART_PASSING_ENTITY_DATA.to_string(),
        )],
        FakeEntityStore::Entities(vec![EntityMetadata::main_device(Some(
            "test-device".into(),
        ))]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/restart/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/software_update/sub:restart:1",
        "init",
    )
    .await;

    let requests = entity_store_requests.lock().unwrap();
    assert!(
        !requests
            .iter()
            .any(|request| matches!(request, EntityStoreRequest::GetTwinFragments(_))),
        "{requests:?}"
    );
}

#[tokio::test]
async fn the_command_log_tells_which_entity_data_a_step_waits_for() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        tmp_dir.clone(),
        "device/main//",
        vec![(
            "device-restart.toml".to_string(),
            DEVICE_RESTART_PASSING_ENTITY_DATA.to_string(),
        )],
        FakeEntityStore::Entities(vec![EntityMetadata::main_device(Some(
            "test-device".into(),
        ))]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/restart/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/software_update/sub:restart:1",
        "init",
    )
    .await;

    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-restart-1.log")).unwrap();
    assert!(
        log.contains("Reading the core metadata of device/main//, then running this step again"),
        "{log}"
    );
}

#[tokio::test]
async fn a_command_waiting_for_its_entity_data_reads_it_after_an_agent_restart() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "device-restart.toml".to_string(),
            DEVICE_RESTART_PASSING_ENTITY_DATA.to_string(),
        )],
        FakeEntityStore::Unresponsive,
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/restart/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    // The step that uses the entity data is saved on disk before it is published
    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/restart/1",
        "executing",
    )
    .await;
    actor_handle.abort();
    let _ = actor_handle.await;

    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        tmp_dir,
        "device/main//",
        vec![(
            "device-restart.toml".to_string(),
            DEVICE_RESTART_PASSING_ENTITY_DATA.to_string(),
        )],
        FakeEntityStore::Entities(vec![EntityMetadata::main_device(Some(
            "test-device".into(),
        ))]),
    )
    .await
    .unwrap();

    let sub_command = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/software_update/sub:restart:1",
        "init",
    )
    .await;

    assert_eq!(sub_command["id"], json!("test-device"));
}

#[rstest]
#[case::core_metadata(
    "${.entity.@id}",
    "Failed to read the core metadata of device/child01//: no such entity is registered"
)]
#[case::twin_data(
    "${.entity.twin.name}",
    "Failed to read the twin data of device/child01//: no such entity is registered"
)]
#[tokio::test]
async fn a_workflow_using_the_entity_data_fails_when_its_entity_is_not_registered(
    #[case] path: &str,
    #[case] reason: &str,
) {
    let workflow = format!(
        r#"
operation = "inspect"

[init]
script = "/some/inspect.sh {path}"
on_success = "successful"
"#
    );
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/child01//",
        vec![("inspect.toml".to_string(), workflow)],
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/child01///cmd/inspect/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    let failed = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/child01///cmd/inspect/1",
        "failed",
    )
    .await;

    assert_eq!(failed["reason"], json!(reason));
}

#[tokio::test]
async fn the_output_of_a_sub_operation_reads_the_entity_data() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![
            (
                "deploy.toml".to_string(),
                DEPLOY_WRITING_ENTITY_DATA_IN_SUB_OPERATION_OUTPUT.to_string(),
            ),
            ("check.toml".to_string(), CHECK.to_string()),
        ],
        FakeEntityStore::Entities(vec![EntityMetadata::main_device(Some(
            "test-device".into(),
        ))]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/deploy/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    // The MQTT broker sends the sub-command back to the agent
    let sub_topic = "te/device/main///cmd/check/sub:deploy:1";
    let sub_command =
        recv_command_state_with_status(&mut mqtt_box, &mut actor_handle, sub_topic, "init").await;
    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked(sub_topic),
            sub_command.to_string(),
        ))
        .await
        .unwrap();

    let command = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/deploy/1",
        "successful",
    )
    .await;

    assert_eq!(command["id"], json!("test-device"));
}

#[tokio::test]
async fn a_finished_sub_command_is_cleared_when_the_output_fails_to_read_the_entity_data() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/child01//",
        vec![
            (
                "deploy.toml".to_string(),
                DEPLOY_WRITING_ENTITY_DATA_IN_SUB_OPERATION_OUTPUT.to_string(),
            ),
            ("check.toml".to_string(), CHECK.to_string()),
        ],
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/child01///cmd/deploy/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    // The MQTT broker sends the sub-command back to the agent
    let sub_topic = "te/device/child01///cmd/check/sub:deploy:1";
    let sub_command =
        recv_command_state_with_status(&mut mqtt_box, &mut actor_handle, sub_topic, "init").await;
    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked(sub_topic),
            sub_command.to_string(),
        ))
        .await
        .unwrap();
    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/child01///cmd/deploy/1",
        "failed",
    )
    .await;

    let message = mqtt_box.recv().await.unwrap();
    assert_eq!(message.topic.name, sub_topic);
    assert!(message.payload_bytes().is_empty(), "{message:?}");
}

#[tokio::test]
async fn a_finished_sub_command_is_cleared_when_the_agent_restarts_before_clearing_it() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    tmp_dir
        .dir("running-operations")
        .file("workflows")
        .with_raw_content(
            r#"{
                "version": "V1",
                "commands": {
                    "te/device/main///cmd/deploy/1": {
                        "unix_timestamp": 1700000000,
                        "status": "failed",
                        "payload": { "status": "failed", "reason": "The entity is not registered" }
                    },
                    "te/device/main///cmd/check/sub:deploy:1": {
                        "unix_timestamp": 1700000000,
                        "status": "successful",
                        "payload": { "status": "successful" }
                    }
                }
            }"#,
        );

    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        tmp_dir,
        "device/main//",
        vec![
            (
                "deploy.toml".to_string(),
                DEPLOY_WRITING_ENTITY_DATA_IN_SUB_OPERATION_OUTPUT.to_string(),
            ),
            ("check.toml".to_string(), CHECK.to_string()),
        ],
        FakeEntityStore::Entities(vec![EntityMetadata::main_device(Some(
            "test-device".into(),
        ))]),
    )
    .await
    .unwrap();

    let sub_topic = "te/device/main///cmd/check/sub:deploy:1";
    while let Some(message) =
        recv_or_fail_on_actor_exit(&mut mqtt_box, &mut actor_handle, "the sub-command clear").await
    {
        if message.topic.name == sub_topic && message.payload_bytes().is_empty() {
            break;
        }
    }
}

#[tokio::test]
async fn a_workflow_iterates_over_an_array_of_the_twin_data() {
    let workflow = r#"
operation = "restart_services"

[init]
action = "proceed"
on_success = "next_service"

[next_service]
iterate = "${.entity.twin.services}"
on_next = "restart"
on_success = "successful"
on_error = "failed"

[restart]
action = "proceed"
on_success = "next_service"
"#;
    let mut device = EntityMetadata::main_device(Some("test-device".into()));
    device
        .twin_data
        .insert("services".to_string(), json!(["nginx", "mosquitto"]));

    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![("restart_services.toml".to_string(), workflow.to_string())],
        FakeEntityStore::Entities(vec![device]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/restart_services/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    let command = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/restart_services/1",
        "restart",
    )
    .await;

    assert_eq!(command["@next"]["item"], json!("nginx"));
}

const DEVICE_RESTART_PASSING_ENTITY_DATA: &str = r#"
operation = "restart"

[init]
action = "proceed"
on_success = "executing"

[executing]
operation = "software_update"
input.id = "${.entity.@id}"
on_exec = "awaiting_sub_command"

[awaiting_sub_command]
action = "await-operation-completion"
on_success = "successful"
on_error = "failed"
"#;

const DEPLOY_WRITING_ENTITY_DATA_IN_SUB_OPERATION_OUTPUT: &str = r#"
operation = "deploy"

[init]
action = "proceed"
on_success = "executing"

[executing]
operation = "check"
on_exec = "awaiting_sub_command"

[awaiting_sub_command]
action = "await-operation-completion"
output.id = "${.entity.@id}"
on_success = "successful"
on_error = "failed"
"#;

const CHECK: &str = r#"
operation = "check"

[init]
action = "proceed"
on_success = "successful"
"#;
