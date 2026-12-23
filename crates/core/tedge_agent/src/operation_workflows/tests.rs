use crate::entity_manager::server::EntityStoreRequest;
use crate::entity_manager::server::EntityStoreResponse;
use crate::operation_workflows::builder::DownloaderRequest;
use crate::operation_workflows::builder::DownloaderResult;
use crate::operation_workflows::builder::UploaderRequest;
use crate::operation_workflows::builder::UploaderResult;
use crate::operation_workflows::builder::WorkflowActorBuilder;
use crate::operation_workflows::config::OperationConfig;
use crate::operation_workflows::entity_store_client::EntityStoreClient;
use crate::software_manager::actor::SoftwareCommand;
use crate::Capabilities;
use serde_json::json;
use std::process::Output;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tedge_actors::test_helpers::FakeServerBox;
use tedge_actors::test_helpers::MessageReceiverExt;
use tedge_actors::test_helpers::TimedMessageBox;
use tedge_actors::Actor;
use tedge_actors::Builder;
use tedge_actors::DynError;
use tedge_actors::DynSender;
use tedge_actors::MappingSender;
use tedge_actors::MessageReceiver;
use tedge_actors::MessageSink;
use tedge_actors::MessageSource;
use tedge_actors::NoConfig;
use tedge_actors::NoMessage;
use tedge_actors::RequestEnvelope;
use tedge_actors::RuntimeError;
use tedge_actors::Sender;
use tedge_actors::SimpleMessageBox;
use tedge_actors::SimpleMessageBoxBuilder;
use tedge_api::commands::CmdMetaSyncSignal;
use tedge_api::commands::CommandStatus;
use tedge_api::commands::RestartCommandPayload;
use tedge_api::commands::SoftwareCommandMetadata;
use tedge_api::commands::SoftwareListCommand;
use tedge_api::commands::SoftwareListCommandPayload;
use tedge_api::commands::SoftwareModuleAction;
use tedge_api::commands::SoftwareModuleItem;
use tedge_api::commands::SoftwareRequestResponseSoftwareList;
use tedge_api::commands::SoftwareUpdateCommandPayload;
use tedge_api::entity::EntityMetadata;
use tedge_api::entity::EntityType;
use tedge_api::entity_store;
use tedge_api::mqtt_topics::EntityTopicId;
use tedge_api::mqtt_topics::MqttSchema;
use tedge_api::mqtt_topics::OperationType;
use tedge_api::workflow::log::log_dir::OperationLogs;
use tedge_api::workflow::GenericCommandData;
use tedge_api::workflow::GenericCommandState;
use tedge_api::workflow::OperationName;
use tedge_api::workflow::OperationStep;
use tedge_api::workflow::OperationStepHandler;
use tedge_api::workflow::OperationStepRequest;
use tedge_api::workflow::OperationStepResponse;
use tedge_api::workflow::OperationWorkflows;
use tedge_api::workflow::SyncOnCommand;
use tedge_api::RestartCommand;
use tedge_api::SoftwareUpdateCommand;
use tedge_config::SudoCommandBuilder;
use tedge_config::SudoResolution;
use tedge_downloader_ext::DownloadResponse;
use tedge_file_system_ext::FsWatchEvent;
use tedge_mqtt_ext::test_helpers::assert_received_contains_str;
use tedge_mqtt_ext::MqttMessage;
use tedge_mqtt_ext::Topic;
use tedge_script_ext::Execute;
use tedge_test_utils::fs::with_exec_permission;
use tedge_test_utils::fs::TempTedgeDir;
use tedge_uploader_ext::UploadResponse;
use tedge_utils::paths::TedgePaths;
use test_case::test_case;
use tokio::task::JoinHandle;

const TEST_TIMEOUT_MS: Duration = Duration::from_millis(3000);

#[tokio::test]
async fn convert_incoming_software_list_request() -> Result<(), DynError> {
    // Spawn incoming mqtt message converter
    let TestHandler {
        tmp_dir,
        mut software_box,
        mut mqtt_box,
        ..
    } = spawn_mqtt_operation_converter("device/main//", vec![]).await?;

    // Simulate SoftwareList MQTT message received.
    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/software_list/some-cmd-id"),
        r#"{ "status": "init" }"#,
    );
    mqtt_box.send(mqtt_message).await?;

    // Assert SoftwareListCommand
    software_box
        .assert_received([SoftwareListCommand {
            target: EntityTopicId::default_main_device(),
            cmd_id: "some-cmd-id".to_string(),
            payload: SoftwareListCommandPayload {
                status: CommandStatus::Scheduled,
                current_software_list: Vec::default(),
                log_path: Some(
                    tmp_dir
                        .path()
                        .join("workflow-software_list-some-cmd-id.log"),
                ),
            },
        }])
        .await;
    Ok(())
}

#[tokio::test]
async fn convert_incoming_software_update_request() -> Result<(), DynError> {
    // Spawn incoming mqtt message converter
    let TestHandler {
        tmp_dir,
        mut software_box,
        mut mqtt_box,
        ..
    } = spawn_mqtt_operation_converter("device/child001//", vec![]).await?;

    // Simulate SoftwareUpdate MQTT message received.
    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/child001///cmd/software_update/1234"),
        r#"{"status":"init","updateList":[{"type":"debian","modules":[{"name":"debian1","version":"0.0.1","action":"install"}]}]}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    // Create expected request
    let debian_module1 = SoftwareModuleItem {
        name: "debian1".into(),
        version: Some("0.0.1".into()),
        action: Some(SoftwareModuleAction::Install),
        url: None,
        reason: None,
    };
    let debian_list = SoftwareRequestResponseSoftwareList {
        plugin_type: "debian".into(),
        modules: vec![debian_module1],
        errors: vec![],
    };

    // The output of converter => SoftwareUpdateCommand
    software_box
        .assert_received([SoftwareUpdateCommand {
            target: EntityTopicId::default_child_device("child001").unwrap(),
            cmd_id: "1234".to_string(),
            payload: SoftwareUpdateCommandPayload {
                status: CommandStatus::Scheduled,
                update_list: vec![debian_list],
                failures: vec![],
                log_path: Some(tmp_dir.path().join("workflow-software_update-1234.log")),
            },
        }])
        .await;

    Ok(())
}

#[tokio::test]
async fn convert_incoming_restart_request() -> Result<(), DynError> {
    let target_device = "device/child-foo//";

    // Spawn incoming mqtt message converter
    let TestHandler {
        tmp_dir,
        mut restart_box,
        mut mqtt_box,
        ..
    } = spawn_mqtt_operation_converter(target_device, vec![]).await?;

    // Simulate Restart MQTT message received.
    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked(&format!("te/{target_device}/cmd/restart/random")),
        r#"{"status": "init"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    // Assert RestartOperationRequest
    restart_box
        .assert_received([RestartCommand {
            target: target_device.parse()?,
            cmd_id: "random".to_string(),
            payload: RestartCommandPayload {
                status: CommandStatus::Scheduled,
                log_path: Some(tmp_dir.path().join("workflow-restart-random.log")),
            },
        }])
        .await;

    Ok(())
}

#[tokio::test]
async fn convert_outgoing_software_list_response() -> Result<(), DynError> {
    // Spawn outgoing mqtt message converter
    let TestHandler {
        mut software_box,
        mut mqtt_box,
        ..
    } = spawn_mqtt_operation_converter("device/main//", vec![]).await?;

    // Declare supported software types from software actor
    software_box
        .send(SoftwareCommand::SoftwareCommandMetadata(
            SoftwareCommandMetadata {
                types: vec!["apt".into(), "docker".into()],
            },
        ))
        .await?;

    skip_capability_messages(&mut mqtt_box, "device/main//").await;

    // Simulate SoftwareList response message received.
    let software_list_request =
        SoftwareListCommand::new(&EntityTopicId::default_main_device(), "1234".to_string());
    let software_list_response = software_list_request
        .clone()
        .with_status(CommandStatus::Successful);
    software_box.send(software_list_response.into()).await?;

    mqtt_box
        .assert_received([MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/software_list/1234"),
            r#"{"status":"successful"}"#,
        )
        .with_retain()])
        .await;

    Ok(())
}

#[tokio::test]
async fn publish_capabilities_on_start() -> Result<(), DynError> {
    // Spawn outgoing mqtt message converter
    let TestHandler {
        mut software_box,
        mut mqtt_box,
        ..
    } = spawn_mqtt_operation_converter("device/child//", vec![]).await?;

    mqtt_box
        .assert_received([MqttMessage::new(
            &Topic::new_unchecked("te/device/child///cmd/restart"),
            "{}",
        )
        .with_retain()])
        .await;

    // Declare supported software types from software actor
    software_box
        .send(SoftwareCommand::SoftwareCommandMetadata(
            SoftwareCommandMetadata {
                types: vec!["apt".into(), "docker".into()],
            },
        ))
        .await?;

    mqtt_box
        .assert_received([MqttMessage::new(
            &Topic::new_unchecked("te/device/child///cmd/software_list"),
            json!({"types": ["apt", "docker"]}).to_string(),
        )
        .with_retain()])
        .await;

    mqtt_box
        .assert_received([MqttMessage::new(
            &Topic::new_unchecked("te/device/child///cmd/software_update"),
            json!({"types": ["apt", "docker"]}).to_string(),
        )
        .with_retain()])
        .await;

    Ok(())
}

#[ignore = "incomplete"]
#[tokio::test]
async fn convert_outgoing_software_update_response() -> Result<(), DynError> {
    // Spawn outgoing mqtt message converter
    let TestHandler {
        mut software_box,
        mut mqtt_box,
        ..
    } = spawn_mqtt_operation_converter("device/main//", vec![]).await?;

    // Declare supported software types from software actor
    software_box
        .send(SoftwareCommand::SoftwareCommandMetadata(
            SoftwareCommandMetadata {
                types: vec!["apt".into(), "docker".into()],
            },
        ))
        .await?;

    skip_capability_messages(&mut mqtt_box, "device/main//").await;

    // Simulate SoftwareUpdate response message received.
    let software_update_request =
        SoftwareUpdateCommand::new(&EntityTopicId::default_main_device(), "1234".to_string());
    let software_update_response = software_update_request.with_status(CommandStatus::Successful);
    software_box.send(software_update_response.into()).await?;

    mqtt_box
        .assert_received([MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/software_update/1234"),
            r#"{"status":"successful"}"#,
        )
        .with_retain()])
        .await;

    Ok(())
}

#[tokio::test]
async fn convert_outgoing_restart_response() -> Result<(), DynError> {
    // Spawn outgoing mqtt message converter
    let TestHandler {
        mut software_box,
        mut restart_box,
        mut mqtt_box,
        ..
    } = spawn_mqtt_operation_converter("device/main//", vec![]).await?;

    // Declare supported software types from software actor
    software_box
        .send(SoftwareCommand::SoftwareCommandMetadata(
            SoftwareCommandMetadata {
                types: vec!["apt".into(), "docker".into()],
            },
        ))
        .await?;

    skip_capability_messages(&mut mqtt_box, "device/main//").await;

    // Simulate Restart response message received.
    let executing_response = RestartCommand {
        target: EntityTopicId::default_main_device(),
        cmd_id: "abc".to_string(),
        payload: RestartCommandPayload::new(CommandStatus::Successful),
    };
    restart_box.send(executing_response).await?;

    let (topic, payload) = mqtt_box
        .recv()
        .await
        .map(|msg| (msg.topic, msg.payload))
        .expect("MqttMessage");
    assert_eq!(topic.name, "te/device/main///cmd/restart/abc");
    assert!(format!("{:?}", payload).contains(r#"status":"successful"#));

    Ok(())
}

#[tokio::test]
async fn download_action() -> Result<(), DynError> {
    let workflow = r#"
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

    let TestHandler {
        mut mqtt_box,
        mut downloader_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    // Trigger the operation
    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init","remoteUrl":"http://example.com/file"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    let RequestEnvelope {
        request: (topic, download_request),
        reply_to: _,
    } = recv_or_fail_on_actor_exit(&mut downloader_box, &mut actor_handle, "download request")
        .await
        .expect("download request expected");
    assert_eq!(topic, "te/device/main///cmd/config_update/123");
    assert_eq!(download_request.url, "http://example.com/file");

    Ok(())
}

#[tokio::test]
async fn download_action_without_input_url() -> Result<(), DynError> {
    let workflow = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "download"

[download]
action = "download"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut downloader_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    // Trigger the operation
    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init","tedgeUrl":"http://example.com/file"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    // Even without input.url mapping, the download action should fall back to tedgeUrl
    let RequestEnvelope {
        request: (topic, download_request),
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut downloader_box, &mut actor_handle, "download request")
        .await
        .expect("download request expected");
    assert_eq!(topic, "te/device/main///cmd/config_update/123");
    assert_eq!(download_request.url, "http://example.com/file");

    // Complete the download successfully
    reply_to
        .send((
            topic.clone(),
            Ok(DownloadResponse {
                url: download_request.url.clone(),
                file_path: download_request.file_path.clone(),
            }),
        ))
        .await?;

    // The workflow should complete successfully
    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/config_update/123",
        "successful",
    )
    .await;
    assert_eq!(
        payload.get("status").and_then(|v| v.as_str()),
        Some("successful")
    );

    Ok(())
}

#[tokio::test]
async fn download_action_without_input_url_or_tedge_url() -> Result<(), DynError> {
    let workflow = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "download"

[download]
action = "download"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut downloader_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    // Trigger the operation
    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init","remoteUrl":"http://example.com/file"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    // Even without input.url mapping, the download action should fall back to remoteUrl
    let RequestEnvelope {
        request: (topic, download_request),
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut downloader_box, &mut actor_handle, "download request")
        .await
        .expect("download request expected");
    assert_eq!(topic, "te/device/main///cmd/config_update/123");
    assert_eq!(download_request.url, "http://example.com/file");

    // Complete the download successfully
    reply_to
        .send((
            topic.clone(),
            Ok(DownloadResponse {
                url: download_request.url.clone(),
                file_path: download_request.file_path.clone(),
            }),
        ))
        .await?;

    // The workflow should complete successfully
    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/config_update/123",
        "successful",
    )
    .await;
    assert_eq!(
        payload.get("status").and_then(|v| v.as_str()),
        Some("successful")
    );

    Ok(())
}

#[tokio::test]
async fn download_action_no_url_available() -> Result<(), DynError> {
    let workflow = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "download"

[download]
action = "download"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut downloader_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    // Trigger the operation without any URL field
    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    // No URL available should not trigger a downloader request
    assert_no_message_or_actor_exit(
        &mut downloader_box,
        &mut actor_handle,
        "waiting for unexpected download request",
    )
    .await;

    // The workflow should fail with an explicit reason
    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/config_update/123",
        "failed",
    )
    .await;
    assert_eq!(
        payload.get("status").and_then(|v| v.as_str()),
        Some("failed")
    );
    assert_eq!(
        payload.get("reason").and_then(|v| v.as_str()),
        Some(
            "builtin 'download' action failed with: No valid URL found in input.url, tedgeUrl, or remoteUrl",
        )
    );

    Ok(())
}

#[tokio::test]
async fn upload_action() -> Result<(), DynError> {
    let workflow = r#"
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

    let TestHandler {
        mut mqtt_box,
        mut uploader_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_snapshot.toml".to_string(), workflow.to_string())],
    )
    .await?;

    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_snapshot/123"),
        r#"{"status":"init","tedgeUrl":"http://example.com/upload","path":"/tmp/snapshot.conf","type":"tedge.toml"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    let RequestEnvelope {
        request: (topic, upload_request),
        reply_to: _,
    } = recv_or_fail_on_actor_exit(&mut uploader_box, &mut actor_handle, "upload request")
        .await
        .expect("upload request expected");
    assert_eq!(topic, "te/device/main///cmd/config_snapshot/123");
    assert_eq!(upload_request.url, "http://example.com/upload");
    assert_eq!(upload_request.file_path.as_str(), "/tmp/snapshot.conf");

    Ok(())
}

#[tokio::test]
async fn upload_action_without_input_url() -> Result<(), DynError> {
    let workflow = r#"
operation = "config_snapshot"

[init]
action = "proceed"
on_success = "upload"

[upload]
action = "upload"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut uploader_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_snapshot.toml".to_string(), workflow.to_string())],
    )
    .await?;

    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_snapshot/123"),
        r#"{"status":"init","tedgeUrl":"http://example.com/upload","path":"/tmp/snapshot.conf","type":"tedge.toml"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    // Fall back to tedgeUrl and path from the payload when input is omitted
    let RequestEnvelope {
        request: (topic, upload_request),
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut uploader_box, &mut actor_handle, "upload request")
        .await
        .expect("upload request expected");
    assert_eq!(topic, "te/device/main///cmd/config_snapshot/123");
    assert_eq!(upload_request.url, "http://example.com/upload");
    assert_eq!(upload_request.file_path.as_str(), "/tmp/snapshot.conf");

    reply_to
        .send((
            topic.clone(),
            Ok(UploadResponse {
                url: upload_request.url.clone(),
                file_path: upload_request.file_path.clone(),
            }),
        ))
        .await?;

    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/config_snapshot/123",
        "successful",
    )
    .await;
    assert_eq!(
        payload.get("path").and_then(|v| v.as_str()),
        Some("/tmp/snapshot.conf")
    );

    Ok(())
}

#[tokio::test]
async fn upload_action_missing_path() -> Result<(), DynError> {
    let workflow = r#"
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

    let TestHandler {
        mut mqtt_box,
        mut uploader_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_snapshot.toml".to_string(), workflow.to_string())],
    )
    .await?;

    let mqtt_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_snapshot/123"),
        r#"{"status":"init","tedgeUrl":"http://example.com/upload","type":"tedge.toml"}"#,
    );
    mqtt_box.send(mqtt_message).await?;

    assert_no_message_or_actor_exit(
        &mut uploader_box,
        &mut actor_handle,
        "waiting for unexpected upload request",
    )
    .await;

    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/config_snapshot/123",
        "failed",
    )
    .await;
    assert_eq!(
        payload.get("reason").and_then(|v| v.as_str()),
        Some("builtin 'upload' action failed with: No valid file path found in input.path or path",)
    );

    Ok(())
}

#[tokio::test]
async fn config_snapshot_get_operation_step() -> Result<(), DynError> {
    let workflow = r#"
operation = "config_snapshot"

[init]
action = "proceed"
on_success = "get"

[get]
action = "builtin:config_snapshot:get"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut config_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_snapshot.toml".to_string(), workflow.to_string())],
    )
    .await?;

    let init_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_snapshot/123"),
        r#"{"status":"init","tedgeUrl":"http://example.com/upload","type":"tedge.toml"}"#,
    );
    mqtt_box.send(init_message).await?;

    let RequestEnvelope {
        request,
        reply_to: _,
    } = recv_or_fail_on_actor_exit(
        &mut config_box,
        &mut actor_handle,
        "builtin operation step request",
    )
    .await
    .expect("expected builtin operation step request");

    assert_eq!(request.command_step, "get");
    assert_eq!(request.command_state.status, "get");
    let command_payload = serde_json::to_value(&request.command_state.payload)?;
    assert_eq!(
        command_payload.get("type").and_then(|v| v.as_str()),
        Some("tedge.toml")
    );

    Ok(())
}

#[tokio::test]
async fn builtin_operation_step_action() -> Result<(), DynError> {
    let workflow = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "set"

[set]
action = "builtin:config_update:set"
input.setFrom = "${.payload.downloadedPath}"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut config_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    // Trigger the operation
    let init_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init", "downloadedPath":"/tmp/test-file"}"#,
    );
    mqtt_box.send(init_message).await?;

    let RequestEnvelope {
        request,
        reply_to: _,
    } = recv_or_fail_on_actor_exit(
        &mut config_box,
        &mut actor_handle,
        "builtin operation step request",
    )
    .await
    .expect("expected builtin operation step request");

    assert_eq!(request.command_step, "set");
    assert_eq!(request.command_state.status, "set");
    let command_payload = serde_json::to_value(&request.command_state.payload)?;
    assert_eq!(
        command_payload.get("setFrom").and_then(|v| v.as_str()),
        Some("/tmp/test-file")
    );

    Ok(())
}

#[tokio::test]
async fn builtin_operation_step_action_missing_input_mapping() -> Result<(), DynError> {
    let workflow = r#"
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

    let TestHandler {
        mut mqtt_box,
        mut config_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    let init_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init", "downloadedPath":"/tmp/test-file"}"#,
    );
    mqtt_box.send(init_message).await?;

    let RequestEnvelope {
        request,
        reply_to: _,
    } = recv_or_fail_on_actor_exit(
        &mut config_box,
        &mut actor_handle,
        "builtin operation step request",
    )
    .await
    .expect("expected builtin operation step request");

    assert_eq!(request.command_step, "set");
    assert_eq!(request.command_state.status, "set");
    let command_payload = serde_json::to_value(&request.command_state.payload)?;
    assert_eq!(command_payload.get("setFrom"), None);

    Ok(())
}

#[tokio::test]
async fn sync_signal_sent_to_listeners_on_successful_workflow_operation() -> Result<(), DynError> {
    // A workflow-based `config_update` operation reaching its `successful` state must notify
    // the actors listening for its completion. Unlike a monolithic builtin operation, this
    // terminal state flows through `process_command_update` (not `process_builtin_command_update`),
    // so this test guards the fix that emits the sync signal on that path.
    let workflow = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "successful"

[successful]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut sync_signal_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    // Trigger the operation
    let init_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init"}"#,
    );
    mqtt_box.send(init_message).await?;

    // The listener registered for `config_update` is notified once the workflow finishes
    let signal =
        recv_or_fail_on_actor_exit(&mut sync_signal_box, &mut actor_handle, "sync signal").await;
    assert!(
        signal.is_some(),
        "expected a sync signal on operation completion"
    );

    Ok(())
}

#[tokio::test]
async fn sync_signal_sent_to_listeners_on_failed_workflow_operation() -> Result<(), DynError> {
    // Listeners must also be notified when the operation reaches its `failed` terminal state.
    let workflow = r#"
operation = "config_update"

[init]
action = "proceed"
on_success = "failed"

[failed]
action = "cleanup"
"#;

    let TestHandler {
        mut mqtt_box,
        mut sync_signal_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![("config_update.toml".to_string(), workflow.to_string())],
    )
    .await?;

    // Trigger the operation
    let init_message = MqttMessage::new(
        &Topic::new_unchecked("te/device/main///cmd/config_update/123"),
        r#"{"status":"init"}"#,
    );
    mqtt_box.send(init_message).await?;

    // The listener registered for `config_update` is notified once the workflow finishes
    let signal =
        recv_or_fail_on_actor_exit(&mut sync_signal_box, &mut actor_handle, "sync signal").await;
    assert!(
        signal.is_some(),
        "expected a sync signal on operation completion"
    );

    Ok(())
}

#[test]
fn builtin_workflows_are_valid_operation_workflows() {
    for (name, definition) in [
        (
            "device_profile.toml",
            include_str!("../resources/device_profile.toml"),
        ),
        (
            "shell_execute.toml",
            include_str!("../resources/shell_execute.toml"),
        ),
        (
            "service_control.toml",
            include_str!("../resources/service_control.toml"),
        ),
    ] {
        toml::from_str::<OperationWorkflows>(definition)
            .unwrap_or_else(|err| panic!("{name} is not a valid workflow definition: {err}"));
    }
}

#[tokio::test]
async fn a_shell_command_failure_reason_is_kept_when_its_job_files_cannot_be_removed() {
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "shell_execute.toml".to_string(),
            include_str!("../resources/shell_execute.toml").to_string(),
        )],
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/shell_execute/1"),
            r#"{"status":"init","command":"exit 3"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope {
        request,
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "execute request")
        .await
        .expect("execute request expected");
    assert_eq!(request.args[0], "execute");
    reply_to.send(Ok(script_output(0, ""))).await.unwrap();

    let RequestEnvelope {
        request,
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "collect request")
        .await
        .expect("collect request expected");
    assert_eq!(request.args, ["collect", "--keep", "--cmd-id", "1"]);
    reply_to
        .send(Ok(script_output(
            3,
            ":::begin-tedge:::\n{\"result\":\"\",\"reason\":\"Command returned exit code 3\"}\n:::end-tedge:::\n",
        )))
        .await
        .unwrap();

    let RequestEnvelope {
        request,
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "remove request")
        .await
        .expect("remove request expected");
    assert_eq!(request.args, ["remove", "--cmd-id", "1"]);
    reply_to.send(Ok(script_output(1, ""))).await.unwrap();

    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/shell_execute/1",
        "failed",
    )
    .await;
    assert_eq!(payload["reason"], json!("Command returned exit code 3"));
}

#[tokio::test]
async fn an_elevated_script_is_launched_through_sudo() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(
        tmp_dir.clone(),
        ELEVATED_SCRIPT_WORKFLOW,
        SudoCommandBuilder::with_program("echo"),
    )
    .await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init","action":"restart","serviceName":"nginx"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope {
        request,
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
        .await
        .expect("script request expected");
    let SudoResolution::Sudo(echo) = SudoCommandBuilder::with_program("echo").resolve() else {
        panic!("echo expected in $PATH");
    };
    assert_eq!(request.command, echo.as_str());
    assert_eq!(
        request.args,
        ["-n", "--", "tedge", "service", "restart", "nginx"]
    );
    assert_eq!(
        request.timeouts.map(|(graceful, _)| graceful),
        Some(Duration::from_secs(60)),
        "the timeout of the step applies to the elevated script"
    );

    reply_to
        .send(Ok(script_output(
            0,
            ":::begin-tedge:::\n{\"elevated\": true}\n:::end-tedge:::\n",
        )))
        .await
        .unwrap();

    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "successful",
    )
    .await;
    assert_eq!(payload["elevated"], json!(true));

    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-elevated-1.log")).unwrap();
    assert!(
        log.contains("Action:   tedge service restart nginx (sudo = true)"),
        "{log}"
    );
    assert!(
        log.contains(&format!("----- $ {echo} -n -- tedge service restart nginx")),
        "{log}"
    );
}

#[tokio::test]
async fn the_exit_code_of_an_elevated_script_reaches_the_handlers() {
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(
        Arc::new(TempTedgeDir::new()),
        ELEVATED_SCRIPT_WORKFLOW,
        SudoCommandBuilder::with_program("echo"),
    )
    .await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init","action":"reload","serviceName":"nginx"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope { mut reply_to, .. } =
        recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
            .await
            .expect("script request expected");
    reply_to.send(Ok(script_output(2, ""))).await.unwrap();

    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "failed",
    )
    .await;
    assert_eq!(payload["reason"], json!("not supported"));
}

#[tokio::test]
async fn the_failure_reason_of_an_elevated_script_names_the_script_not_sudo() {
    let tmp_dir = TempTedgeDir::new();
    let sudo = tmp_dir.path().join("sudo");
    // Allows only `tedge service restart nginx`, to check which command the agent asks sudo about
    with_exec_permission(
        &sudo,
        "#!/bin/sh\n[ \"$*\" = \"-n --list -- tedge service restart nginx\" ]\n",
    );
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(
        Arc::new(tmp_dir),
        ELEVATED_SCRIPT_WORKFLOW,
        SudoCommandBuilder::with_program(sudo.as_str()),
    )
    .await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init","action":"restart","serviceName":"nginx"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope { mut reply_to, .. } =
        recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
            .await
            .expect("script request expected");
    reply_to.send(Ok(script_output(1, ""))).await.unwrap();

    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "failed",
    )
    .await;
    assert_eq!(payload["reason"], json!("tedge returned exit code 1"));
}

#[tokio::test]
async fn the_failure_reason_names_sudo_when_sudo_refuses_the_script() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    // A sudo program that fails, both to run the script and to list it as allowed
    let sudo = SudoCommandBuilder::with_program("false");
    let SudoResolution::Sudo(sudo_program) = sudo.resolve() else {
        panic!("false expected in $PATH");
    };
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(tmp_dir.clone(), ELEVATED_SCRIPT_WORKFLOW, sudo).await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init","action":"restart","serviceName":"nginx"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope { mut reply_to, .. } =
        recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
            .await
            .expect("script request expected");
    reply_to.send(Ok(script_output(1, ""))).await.unwrap();

    let payload = recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "failed",
    )
    .await;
    assert_eq!(
        payload["reason"],
        json!(format!("{sudo_program} returned exit code 1"))
    );

    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-elevated-1.log")).unwrap();
    assert!(
        log.contains("ERROR: sudo refused to run 'tedge': the command is not found, or not allowed by the sudoers rules"),
        "{log}"
    );
}

#[tokio::test]
async fn a_script_not_run_through_sudo_is_not_reported_as_refused() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(
        tmp_dir.clone(),
        ELEVATED_SCRIPT_WORKFLOW,
        SudoCommandBuilder::enabled(false),
    )
    .await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init","action":"restart","serviceName":"nginx"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope { mut reply_to, .. } =
        recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
            .await
            .expect("script request expected");
    reply_to.send(Ok(script_output(1, ""))).await.unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "failed",
    )
    .await;

    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-elevated-1.log")).unwrap();
    assert!(!log.contains("sudo refused"), "{log}");
}

#[tokio::test]
async fn an_elevated_script_is_launched_directly_when_sudo_is_disabled() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(
        tmp_dir.clone(),
        ELEVATED_SCRIPT_WORKFLOW,
        SudoCommandBuilder::enabled(false),
    )
    .await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init","action":"restart","serviceName":"nginx"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope {
        request,
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
        .await
        .expect("script request expected");
    assert_eq!(request.command, "tedge");
    assert_eq!(request.args, ["service", "restart", "nginx"]);
    reply_to.send(Ok(script_output(0, ""))).await.unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "successful",
    )
    .await;

    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-elevated-1.log")).unwrap();
    assert!(log.contains("----- $ tedge service restart nginx"), "{log}");
}

#[tokio::test]
async fn a_missing_sudo_is_reported_in_the_operation_log() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(
        tmp_dir.clone(),
        ELEVATED_SCRIPT_WORKFLOW,
        SudoCommandBuilder::with_program("no-such-sudo-program"),
    )
    .await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init","action":"restart","serviceName":"nginx"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope {
        request,
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
        .await
        .expect("script request expected");
    assert_eq!(request.command, "tedge");
    reply_to.send(Ok(script_output(0, ""))).await.unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "successful",
    )
    .await;

    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-elevated-1.log")).unwrap();
    assert!(
        log.contains("WARNING: `sudo.enable` set to `true`, but sudo not found in $PATH"),
        "{log}"
    );
}

#[tokio::test]
async fn an_elevated_background_script_moves_on_before_being_launched() {
    let tmp_dir = Arc::new(TempTedgeDir::new());
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_elevated_workflow(
        tmp_dir.clone(),
        ELEVATED_BACKGROUND_SCRIPT_WORKFLOW,
        SudoCommandBuilder::with_program("echo"),
    )
    .await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/elevated/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "restarting",
    )
    .await;

    let RequestEnvelope {
        request,
        mut reply_to,
    } = recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
        .await
        .expect("script request expected");
    assert_eq!(request.args, ["-n", "--", "reboot"]);
    reply_to.send(Ok(script_output(0, ""))).await.unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/elevated/1",
        "successful",
    )
    .await;

    let SudoResolution::Sudo(echo) = SudoCommandBuilder::with_program("echo").resolve() else {
        panic!("echo expected in $PATH");
    };
    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-elevated-1.log")).unwrap();
    assert!(
        log.contains(&format!("----- $ {echo} -n -- reboot")),
        "{log}"
    );
}

#[tokio::test]
async fn the_command_line_of_an_input_script_is_logged() {
    let workflow = r#"
operation = "outer"

[init]
action = "proceed"
on_success = "executing"

[executing]
operation = "inner"
input_script = "/some/input.sh ${.payload.x}"
on_exec = "awaiting"

[awaiting]
action = "await-operation-completion"
on_success = "successful"
on_error = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
    let tmp_dir = Arc::new(TempTedgeDir::new());
    let TestHandler {
        mut mqtt_box,
        mut script_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        tmp_dir.clone(),
        "device/main//",
        vec![("outer.toml".to_string(), workflow.to_string())],
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/outer/1"),
            r#"{"status":"init","x":"42"}"#,
        ))
        .await
        .unwrap();

    let RequestEnvelope { mut reply_to, .. } =
        recv_or_fail_on_actor_exit(&mut script_box, &mut actor_handle, "script request")
            .await
            .expect("script request expected");
    reply_to
        .send(Ok(script_output(
            0,
            ":::begin-tedge:::\n{}\n:::end-tedge:::\n",
        )))
        .await
        .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/outer/1",
        "awaiting",
    )
    .await;

    let log = std::fs::read_to_string(tmp_dir.path().join("workflow-outer-1.log")).unwrap();
    assert!(log.contains("----- $ /some/input.sh 42"), "{log}");
}

#[tokio::test]
async fn an_init_command_for_a_registered_service_of_this_device_moves_to_executing() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "service-restart.toml".to_string(),
            SERVICE_RESTART_HELD_IN_EXECUTING.to_string(),
        )],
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
            r#"{"status":"init","serviceName":"collectd","serviceType":"service"}"#,
        ))
        .await
        .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main/service/collectd/cmd/restart/1",
        "executing",
    )
    .await;
}

#[test_case(
    FakeEntityStore::Entities(vec![EntityMetadata::new(
        "device/child01/service/nginx".parse().unwrap(),
        EntityType::Service,
    )
    .with_parent("device/child01//".parse().unwrap())]),
    "te/device/child01/service/nginx/cmd/restart/1";
    "a service of another device"
)]
#[test_case(
    FakeEntityStore::Entities(vec![]),
    "te/device/main/service/collectd/cmd/restart/1";
    "an entity that is not registered"
)]
#[test_case(
    FakeEntityStore::Failing,
    "te/device/main/service/collectd/cmd/restart/1";
    "an entity store that cannot be read"
)]
#[tokio::test]
async fn a_command_is_ignored_if_its_target_is_not_registered_as_a_service_of_this_device(
    entity_store: FakeEntityStore,
    command_topic: &str,
) {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "service-restart.toml".to_string(),
            SERVICE_RESTART_HELD_IN_EXECUTING.to_string(),
        )],
        entity_store,
    )
    .await
    .unwrap();

    // Consume the builtin restart capability of the device, published on start
    assert_received_contains_str(&mut mqtt_box, [("te/device/main///cmd/restart", "{}")]).await;

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked(command_topic),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    assert_no_message_or_actor_exit(
        &mut mqtt_box,
        &mut actor_handle,
        "the command is not confirmed to be a service of this device",
    )
    .await;
}

#[tokio::test]
async fn a_command_is_executed_once_a_failed_lookup_of_its_target_succeeds_on_retry() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "service-restart.toml".to_string(),
            SERVICE_RESTART_HELD_IN_EXECUTING.to_string(),
        )],
        FakeEntityStore::FailingOnce(vec![EntityMetadata::new(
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

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main/service/collectd/cmd/restart/1",
        "executing",
    )
    .await;
}

#[tokio::test]
async fn a_command_cleared_during_the_lookup_of_its_target_is_not_executed() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "service-restart.toml".to_string(),
            SERVICE_RESTART_HELD_IN_EXECUTING.to_string(),
        )],
        FakeEntityStore::FailingOnce(vec![EntityMetadata::new(
            "device/main/service/collectd".parse().unwrap(),
            EntityType::Service,
        )
        .with_parent("device/main//".parse().unwrap())]),
    )
    .await
    .unwrap();

    // Consume the builtin restart capability of the device, published on start
    assert_received_contains_str(&mut mqtt_box, [("te/device/main///cmd/restart", "{}")]).await;

    let command_topic = Topic::new_unchecked("te/device/main/service/collectd/cmd/restart/1");
    mqtt_box
        .send(MqttMessage::new(&command_topic, r#"{"status":"init"}"#))
        .await
        .unwrap();
    mqtt_box
        .send(MqttMessage::new(&command_topic, "").with_retain())
        .await
        .unwrap();

    assert_no_message_or_actor_exit(
        &mut mqtt_box,
        &mut actor_handle,
        "the command has been cleared",
    )
    .await;
}

#[tokio::test]
async fn a_command_for_this_device_is_processed_while_the_target_of_another_command_is_looked_up() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut restart_box,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![],
        FakeEntityStore::Unresponsive,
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
    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/restart/2"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();

    restart_box
        .assert_received([RestartCommand {
            target: "device/main//".parse().unwrap(),
            cmd_id: "2".to_string(),
            payload: RestartCommandPayload {
                status: CommandStatus::Scheduled,
                log_path: Some(tmp_dir.path().join("workflow-restart-2.log")),
            },
        }])
        .await;
}

#[tokio::test]
async fn a_service_workflow_declares_no_capability_of_the_device() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "service-restart.toml".to_string(),
            SERVICE_RESTART_HELD_IN_EXECUTING.to_string(),
        )],
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();

    // The builtin restart of the device is the only capability published on start
    assert_received_contains_str(&mut mqtt_box, [("te/device/main///cmd/restart", "{}")]).await;
    assert_no_message_or_actor_exit(&mut mqtt_box, &mut actor_handle, "the agent has started")
        .await;
}

#[tokio::test]
async fn a_sub_operation_is_triggered_on_the_same_entity_as_the_calling_command() {
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "service-restart.toml".to_string(),
            SERVICE_RESTART_TRIGGERING_A_SUB_COMMAND.to_string(),
        )],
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

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main/service/collectd/cmd/software_update/sub:restart:1",
        "init",
    )
    .await;
}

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

#[test_case(
    "${.entity.@id}",
    "Failed to read the core metadata of device/child01//: no such entity is registered";
    "core metadata"
)]
#[test_case(
    "${.entity.twin.name}",
    "Failed to read the twin data of device/child01//: no such entity is registered";
    "twin data"
)]
#[tokio::test]
async fn a_workflow_using_the_entity_data_fails_when_its_entity_is_not_registered(
    path: &str,
    reason: &str,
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

#[tokio::test]
async fn restarting_the_agent_restarts_the_process_once() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        "device/main//",
        vec![(
            "agent-restart.toml".to_string(),
            AGENT_SELF_RESTART_WORKFLOW.to_string(),
        )],
        FakeEntityStore::Entities(vec![EntityMetadata::new(
            "device/main/service/tedge-agent".parse().unwrap(),
            EntityType::Service,
        )
        .with_parent("device/main//".parse().unwrap())]),
    )
    .await
    .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main/service/tedge-agent/cmd/restart/1"),
            json!({"status": "init", "serviceName": "tedge-agent", "serviceType": "service"})
                .to_string(),
        ))
        .await
        .unwrap();

    // The state awaiting the restart is persisted before the process stops
    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main/service/tedge-agent/cmd/restart/1",
        "await-agent-restart",
    )
    .await;
    assert!(
        matches!(actor_handle.await, Ok(Err(RuntimeError::RestartRequired))),
        "the agent is expected to ask for a process restart"
    );

    // On restart, the awaited restart is over: the command completes without being run again
    let TestHandler {
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        tmp_dir,
        "device/main//",
        vec![(
            "agent-restart.toml".to_string(),
            AGENT_SELF_RESTART_WORKFLOW.to_string(),
        )],
        FakeEntityStore::Entities(vec![EntityMetadata::new(
            "device/main/service/tedge-agent".parse().unwrap(),
            EntityType::Service,
        )
        .with_parent("device/main//".parse().unwrap())]),
    )
    .await
    .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main/service/tedge-agent/cmd/restart/1",
        "successful",
    )
    .await;
}

#[tokio::test]
async fn software_list_interrupted_by_an_agent_restart_is_run_again_on_resume() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut software_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter("device/main//", vec![])
        .await
        .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/software_list/1"),
            json!({"status": "init"}).to_string(),
        ))
        .await
        .unwrap();
    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/software_list/1",
        "executing",
    )
    .await;

    // The request reaches the software manager, which is stopped before responding,
    // as when the agent restarts after updating itself
    assert!(matches!(
        software_box.recv().await,
        Some(SoftwareCommand::SoftwareListCommand(_))
    ));
    actor_handle.abort();
    let _ = actor_handle.await;

    let TestHandler {
        mut mqtt_box,
        mut software_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        tmp_dir,
        "device/main//",
        vec![],
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();
    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/software_list/1",
        "executing",
    )
    .await;

    let resumed = software_box.recv().await;
    assert!(
        matches!(&resumed, Some(SoftwareCommand::SoftwareListCommand(cmd)) if cmd.cmd_id == "1"),
        "Expected the interrupted software_list request to be sent again to the software manager, got {resumed:?}"
    );
}

#[tokio::test]
async fn software_list_of_a_legacy_builtin_workflow_interrupted_by_an_agent_restart_is_run_again_on_resume(
) {
    let workflow = r#"
operation = "software_list"

[init]
action = "proceed"
on_success = "scheduled"

[scheduled]
action = "builtin"
on_success = "executing"

[executing]
action = "builtin"
on_success = "successful"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
    let workflows = vec![("software_list.toml".to_string(), workflow.to_string())];
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut software_box,
        actor_handle,
        ..
    } = spawn_mqtt_operation_converter("device/main//", workflows.clone())
        .await
        .unwrap();

    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/software_list/1"),
            json!({"status": "init"}).to_string(),
        ))
        .await
        .unwrap();

    // The software manager starts the request, then is stopped before completing it,
    // as when the agent restarts after updating itself
    let Some(SoftwareCommand::SoftwareListCommand(request)) = software_box.recv().await else {
        panic!("Expected a software_list request");
    };
    software_box
        .send(request.with_status(CommandStatus::Executing).into())
        .await
        .unwrap();
    let executing = software_box.recv().await;
    assert!(
        matches!(&executing, Some(SoftwareCommand::SoftwareListCommand(cmd)) if cmd.status() == CommandStatus::Executing),
        "Expected the executing state to be forwarded to the software manager, got {executing:?}"
    );
    actor_handle.abort();
    let _ = actor_handle.await;

    let TestHandler {
        mut mqtt_box,
        mut software_box,
        mut actor_handle,
        ..
    } = spawn_workflow_actor(
        tmp_dir,
        "device/main//",
        workflows,
        FakeEntityStore::Entities(vec![]),
    )
    .await
    .unwrap();

    recv_command_state_with_status(
        &mut mqtt_box,
        &mut actor_handle,
        "te/device/main///cmd/software_list/1",
        "scheduled",
    )
    .await;

    // Only a scheduled request is processed by the software manager
    let resumed = software_box.recv().await;
    assert!(
        matches!(&resumed, Some(SoftwareCommand::SoftwareListCommand(cmd)) if cmd.cmd_id == "1" && cmd.status() == CommandStatus::Scheduled),
        "Expected the interrupted software_list request to be scheduled again on the software manager, got {resumed:?}"
    );
}

#[tokio::test]
async fn each_operation_of_an_array_is_declared_and_cleared_when_removed_from_the_file() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut inotify_box,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![(
            "locks.toml".to_string(),
            LOCK_AND_UNLOCK_HELD_IN_EXECUTING.to_string(),
        )],
    )
    .await
    .unwrap();

    assert_received_contains_str(
        &mut mqtt_box,
        [
            ("te/device/main///cmd/lock", "{}"),
            ("te/device/main///cmd/restart", "{}"),
            ("te/device/main///cmd/unlock", "{}"),
        ],
    )
    .await;

    let workflow = tmp_dir
        .dir("operations")
        .file("locks.toml")
        .with_raw_content(
            r#"
operation = ["lock"]

[init]
action = "proceed"
on_success = "executing"
"#,
        );
    inotify_box
        .send(FsWatchEvent::Modified(workflow.path_buf().into()))
        .await
        .unwrap();
    mqtt_box
        .assert_received([
            MqttMessage::new(&Topic::new_unchecked("te/device/main///cmd/lock"), "{}")
                .with_retain(),
            MqttMessage::new(&Topic::new_unchecked("te/device/main///cmd/unlock"), "")
                .with_retain(),
        ])
        .await;

    let path = workflow.path_buf();
    workflow.delete();
    inotify_box
        .send(FsWatchEvent::FileDeleted(path.into()))
        .await
        .unwrap();
    mqtt_box
        .assert_received([
            MqttMessage::new(&Topic::new_unchecked("te/device/main///cmd/lock"), "").with_retain(),
        ])
        .await;
}

#[tokio::test]
async fn each_operation_of_an_array_keeps_its_own_copy_of_the_workflow_in_use() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut actor_handle,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![(
            "locks.toml".to_string(),
            LOCK_AND_UNLOCK_HELD_IN_EXECUTING.to_string(),
        )],
    )
    .await
    .unwrap();

    for topic in [
        "te/device/main///cmd/lock/1",
        "te/device/main///cmd/unlock/2",
    ] {
        mqtt_box
            .send(MqttMessage::new(
                &Topic::new_unchecked(topic),
                r#"{"status":"init"}"#,
            ))
            .await
            .unwrap();
        recv_command_state_with_status(&mut mqtt_box, &mut actor_handle, topic, "executing").await;
    }

    let version = sha256::digest(LOCK_AND_UNLOCK_HELD_IN_EXECUTING);
    let in_use_dir = tmp_dir
        .path()
        .join("running-operations")
        .join("workflows-in-use");
    assert!(in_use_dir.join(format!("lock-{version}.toml")).exists());
    assert!(in_use_dir.join(format!("unlock-{version}.toml")).exists());
}

#[tokio::test]
async fn an_operation_is_kept_when_a_copy_of_its_workflow_file_is_removed() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut inotify_box,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        vec![(
            "locks.toml".to_string(),
            LOCK_AND_UNLOCK_HELD_IN_EXECUTING.to_string(),
        )],
    )
    .await
    .unwrap();

    assert_received_contains_str(
        &mut mqtt_box,
        [
            ("te/device/main///cmd/lock", "{}"),
            ("te/device/main///cmd/restart", "{}"),
            ("te/device/main///cmd/unlock", "{}"),
        ],
    )
    .await;

    let copy = tmp_dir
        .dir("operations")
        .file("locks_copy.toml")
        .with_raw_content(LOCK_AND_UNLOCK_HELD_IN_EXECUTING);
    inotify_box
        .send(FsWatchEvent::Modified(copy.path_buf().into()))
        .await
        .unwrap();
    assert_received_contains_str(
        &mut mqtt_box,
        [
            ("te/device/main///cmd/lock", "{}"),
            ("te/device/main///cmd/unlock", "{}"),
        ],
    )
    .await;

    let path = copy.path_buf();
    copy.delete();
    inotify_box
        .send(FsWatchEvent::FileDeleted(path.into()))
        .await
        .unwrap();
    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/lock/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();
    assert_received_contains_str(
        &mut mqtt_box,
        [("te/device/main///cmd/lock/1", r#""status":"executing""#)],
    )
    .await;
}

#[tokio::test]
async fn the_builtin_workflow_is_not_restored_while_a_file_still_defines_the_operation() {
    let TestHandler {
        tmp_dir,
        mut mqtt_box,
        mut inotify_box,
        ..
    } = spawn_mqtt_operation_converter(
        "device/main//",
        // Not `restart.toml`: on a new command, the agent reads `<operation>.toml` when no file is known for the operation.
        vec![(
            "custom_restart.toml".to_string(),
            RESTART_HELD_IN_EXECUTING.to_string(),
        )],
    )
    .await
    .unwrap();

    assert_received_contains_str(&mut mqtt_box, [("te/device/main///cmd/restart", "{}")]).await;

    let other = tmp_dir
        .dir("operations")
        .file("other_restart.toml")
        .with_raw_content(
            r#"
operation = "restart"

[init]
action = "proceed"
on_success = "successful"
"#,
        );
    inotify_box
        .send(FsWatchEvent::Modified(other.path_buf().into()))
        .await
        .unwrap();
    assert_received_contains_str(&mut mqtt_box, [("te/device/main///cmd/restart", "{}")]).await;

    let path = other.path_buf();
    other.delete();
    inotify_box
        .send(FsWatchEvent::FileDeleted(path.into()))
        .await
        .unwrap();
    mqtt_box
        .send(MqttMessage::new(
            &Topic::new_unchecked("te/device/main///cmd/restart/1"),
            r#"{"status":"init"}"#,
        ))
        .await
        .unwrap();
    assert_received_contains_str(
        &mut mqtt_box,
        [("te/device/main///cmd/restart/1", r#""status":"executing""#)],
    )
    .await;
}

struct TestHandler {
    tmp_dir: Arc<TempTedgeDir>,
    actor_handle: JoinHandle<Result<(), RuntimeError>>,
    mqtt_box: TimedMessageBox<SimpleMessageBox<MqttMessage, MqttMessage>>,
    software_box: TimedMessageBox<SimpleMessageBox<SoftwareCommand, SoftwareCommand>>,
    restart_box: TimedMessageBox<SimpleMessageBox<RestartCommand, RestartCommand>>,
    inotify_box: TimedMessageBox<SimpleMessageBox<NoMessage, FsWatchEvent>>,
    downloader_box: TimedMessageBox<
        SimpleMessageBox<RequestEnvelope<DownloaderRequest, DownloaderResult>, NoMessage>,
    >,
    uploader_box: TimedMessageBox<
        SimpleMessageBox<RequestEnvelope<UploaderRequest, UploaderResult>, NoMessage>,
    >,
    config_box: TimedMessageBox<
        SimpleMessageBox<RequestEnvelope<OperationStepRequest, OperationStepResponse>, NoMessage>,
    >,
    sync_signal_box: TimedMessageBox<SimpleMessageBox<CmdMetaSyncSignal, NoMessage>>,
    script_box: TimedMessageBox<
        SimpleMessageBox<RequestEnvelope<Execute, std::io::Result<Output>>, NoMessage>,
    >,
    entity_store_requests: Arc<Mutex<Vec<EntityStoreRequest>>>,
}

/// A fake entity store, answering the entity lookups of the workflow actor
enum FakeEntityStore {
    /// Serve the given entities, answering `None` for any other
    Entities(Vec<EntityMetadata>),
    /// Fail every lookup, as an entity store that cannot be queried
    Failing,
    FailingOnce(Vec<EntityMetadata>),
    Unresponsive,
}

impl FakeEntityStore {
    async fn serve(
        self,
        requests: Arc<Mutex<Vec<EntityStoreRequest>>>,
        mut store: FakeServerBox<EntityStoreRequest, EntityStoreResponse>,
    ) {
        let mut failed_once = false;
        while let Some(request) = store.recv().await {
            let (EntityStoreRequest::Get(target) | EntityStoreRequest::GetTwinFragments(target)) =
                &request
            else {
                break;
            };
            let target = target.clone();
            let twin_requested = matches!(request, EntityStoreRequest::GetTwinFragments(_));
            requests.lock().unwrap().push(request);
            let response = match &self {
                FakeEntityStore::Unresponsive => continue,
                // Any response other than the requested one fails the lookup
                FakeEntityStore::Failing => EntityStoreResponse::Ok,
                FakeEntityStore::FailingOnce(_) if !failed_once => {
                    failed_once = true;
                    EntityStoreResponse::Ok
                }
                FakeEntityStore::Entities(entities) | FakeEntityStore::FailingOnce(entities) => {
                    let entity = entities.iter().find(|entity| entity.topic_id == target);
                    if twin_requested {
                        EntityStoreResponse::GetTwinFragments(
                            entity
                                .map(|entity| entity.twin_data.clone())
                                .ok_or_else(|| {
                                    entity_store::Error::UnknownEntity(target.to_string())
                                }),
                        )
                    } else {
                        EntityStoreResponse::Get(entity.cloned())
                    }
                }
            };
            if store.send(response).await.is_err() {
                break;
            }
        }
    }
}

async fn spawn_mqtt_operation_converter(
    device_topic_id: &str,
    workflows: Vec<(String, String)>,
) -> Result<TestHandler, DynError> {
    spawn_workflow_actor(
        Arc::new(TempTedgeDir::new()),
        device_topic_id,
        workflows,
        FakeEntityStore::Entities(vec![]),
    )
    .await
}

async fn spawn_workflow_actor(
    tmp_dir: Arc<TempTedgeDir>,
    device_topic_id: &str,
    workflows: Vec<(String, String)>,
    entity_store: FakeEntityStore,
) -> Result<TestHandler, DynError> {
    spawn_workflow_actor_with_sudo(
        tmp_dir,
        device_topic_id,
        workflows,
        entity_store,
        SudoCommandBuilder::enabled(false),
    )
    .await
}

async fn spawn_workflow_actor_with_sudo(
    tmp_dir: Arc<TempTedgeDir>,
    device_topic_id: &str,
    workflows: Vec<(String, String)>,
    entity_store: FakeEntityStore,
    sudo: SudoCommandBuilder,
) -> Result<TestHandler, DynError> {
    let mut software_builder = SoftwareActor(SimpleMessageBoxBuilder::new("Software", 5));
    let mut restart_builder = RestartActor(SimpleMessageBoxBuilder::new("Restart", 5));
    let mut config_builder = ConfigActorBuilder(SimpleMessageBoxBuilder::new("Config", 5));
    let sync_listener_builder =
        SyncListenerActorBuilder(SimpleMessageBoxBuilder::new("SyncListener", 5));

    let mut mqtt_builder: SimpleMessageBoxBuilder<MqttMessage, MqttMessage> =
        SimpleMessageBoxBuilder::new("MQTT", 32);
    let mut script_builder: SimpleMessageBoxBuilder<
        RequestEnvelope<Execute, std::io::Result<Output>>,
        NoMessage,
    > = SimpleMessageBoxBuilder::new("Script", 5);
    let mut inotify_builder: SimpleMessageBoxBuilder<NoMessage, FsWatchEvent> =
        SimpleMessageBoxBuilder::new("Inotify", 5);
    let mut downloade_builder: SimpleMessageBoxBuilder<
        RequestEnvelope<DownloaderRequest, DownloaderResult>,
        NoMessage,
    > = SimpleMessageBoxBuilder::new("Downloader", 5);
    let mut uploader_builder: SimpleMessageBoxBuilder<
        RequestEnvelope<UploaderRequest, UploaderResult>,
        NoMessage,
    > = SimpleMessageBoxBuilder::new("Uploader", 5);
    let mut entity_store_builder =
        FakeServerBox::<EntityStoreRequest, EntityStoreResponse>::builder();

    let tmp_path = tmp_dir.path();
    let config_root = TedgePaths::from_root_with_defaults(tmp_path, "", "");
    let operations_dir = tmp_dir.dir("operations");

    tmp_dir.dir("running-operations");
    for (file_name, content) in workflows {
        operations_dir.file(&file_name).with_raw_content(&content);
    }
    let device_topic_id = device_topic_id
        .parse::<EntityTopicId>()
        .expect("Invalid topic id");

    let service_topic_id = device_topic_id
        .default_service_for_device("tedge-agent")
        .expect("Invalid service topic id");
    let log_dir = TedgePaths::from_root_with_defaults(tmp_path, "", "").root_dir();

    let config = OperationConfig {
        mqtt_schema: MqttSchema::new(),
        device_topic_id,
        service_topic_id,
        log_dir: OperationLogs::new(log_dir),
        config_dir: config_root.clone(),
        state_dir: TedgePaths::from_root_with_defaults(tmp_path.join("running-operations"), "", ""),
        operations_dir: config_root.dir("operations").unwrap(),
        tmp_dir: TedgePaths::from_root_with_defaults(tmp_path.join(tmp_path), "", ""),
        capabilities: Capabilities::default(),
        sudo,
    };
    let entity_store_client = EntityStoreClient::local(&mut entity_store_builder);
    let mut workflow_actor_builder = WorkflowActorBuilder::new(
        config,
        &mut mqtt_builder,
        &mut script_builder,
        &mut inotify_builder,
        &mut downloade_builder,
        &mut uploader_builder,
        entity_store_client,
    );
    workflow_actor_builder.register_builtin_operation(&mut restart_builder);
    workflow_actor_builder.register_builtin_operation(&mut software_builder);
    workflow_actor_builder.register_builtin_operation_step_handler(&mut config_builder);
    workflow_actor_builder
        .register_sync_signal_sink(OperationType::ConfigUpdate, &sync_listener_builder);

    let config_box = config_builder.0.build().with_timeout(TEST_TIMEOUT_MS);
    let sync_signal_box = sync_listener_builder
        .0
        .build()
        .with_timeout(TEST_TIMEOUT_MS);
    let software_box = software_builder.0.build().with_timeout(TEST_TIMEOUT_MS);
    let restart_box = restart_builder.0.build().with_timeout(TEST_TIMEOUT_MS);
    let mqtt_box = mqtt_builder.build().with_timeout(TEST_TIMEOUT_MS);
    let downloader_box = downloade_builder.build().with_timeout(TEST_TIMEOUT_MS);
    let uploader_box = uploader_builder.build().with_timeout(TEST_TIMEOUT_MS);
    let inotify_box = inotify_builder.build().with_timeout(TEST_TIMEOUT_MS);
    let script_box = script_builder.build().with_timeout(TEST_TIMEOUT_MS);

    let entity_store_requests = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(entity_store.serve(entity_store_requests.clone(), entity_store_builder.build()));

    let workflow_actor = workflow_actor_builder.build();
    let tmp_dir_guard = Arc::clone(&tmp_dir);
    let actor_handle = tokio::spawn(async move {
        // Keep tmp_dir alive for the full actor lifetime.
        let _tmp_dir_guard = tmp_dir_guard;
        workflow_actor.run().await
    });

    Ok(TestHandler {
        tmp_dir,
        actor_handle,
        mqtt_box,
        software_box,
        restart_box,
        inotify_box,
        downloader_box,
        uploader_box,
        config_box,
        sync_signal_box,
        script_box,
        entity_store_requests,
    })
}

async fn spawn_elevated_workflow(
    tmp_dir: Arc<TempTedgeDir>,
    workflow: &str,
    sudo: SudoCommandBuilder,
) -> TestHandler {
    spawn_workflow_actor_with_sudo(
        tmp_dir,
        "device/main//",
        vec![("elevated.toml".to_string(), workflow.to_string())],
        FakeEntityStore::Entities(vec![]),
        sudo,
    )
    .await
    .unwrap()
}

async fn skip_capability_messages(mqtt: &mut impl MessageReceiver<MqttMessage>, device: &str) {
    //Skip all the init messages by still doing loose assertions
    assert_received_contains_str(
        mqtt,
        [
            (format!("te/{}/cmd/restart", device).as_ref(), "{}"),
            (
                format!("te/{}/cmd/software_list", device).as_ref(),
                &json!({"types": ["apt", "docker"]}).to_string(),
            ),
            (
                format!("te/{}/cmd/software_update", device).as_ref(),
                &json!({"types": ["apt", "docker"]}).to_string(),
            ),
        ],
    )
    .await;
}

async fn recv_command_state_with_status(
    mqtt: &mut impl MessageReceiver<MqttMessage>,
    actor_handle: &mut tokio::task::JoinHandle<Result<(), RuntimeError>>,
    topic: &str,
    status: &str,
) -> serde_json::Value {
    while let Some(msg) =
        recv_or_fail_on_actor_exit(mqtt, actor_handle, "waiting for command state message").await
    {
        if msg.topic.name != topic {
            continue;
        }
        let payload: serde_json::Value = serde_json::from_slice(msg.payload_bytes())
            .expect("command payload must be valid JSON");
        if payload.get("status").and_then(|v| v.as_str()) == Some(status) {
            return payload;
        }
    }

    panic!("expected command state with status '{status}' on topic '{topic}'");
}

async fn recv_or_fail_on_actor_exit<T>(
    message_box: &mut impl MessageReceiver<T>,
    actor_handle: &mut JoinHandle<Result<(), RuntimeError>>,
    context: &str,
) -> Option<T> {
    tokio::select! {
        msg = message_box.recv() => {
            if msg.is_some() {
                return msg;
            }

            panic!(
                "message receive timed out while waiting for {context}"
            );
        }
        actor = actor_handle => {
            match actor {
                Ok(Ok(())) => panic!("workflow actor exited unexpectedly while waiting for {context}"),
                Ok(Err(err)) => panic!("workflow actor failed while waiting for {context}: {err}"),
                Err(err) => panic!("workflow actor panicked while waiting for {context}: {err}"),
            }
        }
    }
}

async fn assert_no_message_or_actor_exit<T>(
    message_box: &mut impl MessageReceiver<T>,
    actor_handle: &mut JoinHandle<Result<(), RuntimeError>>,
    context: &str,
) {
    tokio::select! {
        msg = message_box.recv() => {
            assert!(msg.is_none(), "unexpected message received while {context}");
        }
        actor = actor_handle => {
            match actor {
                Ok(Ok(())) => panic!("workflow actor exited unexpectedly while {context}"),
                Ok(Err(err)) => panic!("workflow actor failed while {context}: {err}"),
                Err(err) => panic!("workflow actor panicked while {context}: {err}"),
            }
        }
    }
}

fn script_output(code: i32, stdout: &str) -> Output {
    use std::os::unix::process::ExitStatusExt;
    Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
        stderr: vec![],
    }
}

// FIXME: find a way to avoid repeating ourselves with fake and actual restart actors
struct RestartActor(SimpleMessageBoxBuilder<RestartCommand, RestartCommand>);

impl MessageSource<GenericCommandData, NoConfig> for RestartActor {
    fn connect_sink(&mut self, config: NoConfig, peer: &impl MessageSink<GenericCommandData>) {
        self.0.connect_sink(config, &peer.get_sender())
    }
}

impl IntoIterator for &RestartActor {
    type Item = (OperationName, DynSender<GenericCommandState>);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        let sender = MappingSender::new(self.0.get_sender(), |msg: GenericCommandState| {
            msg.try_into().ok()
        });
        vec![(OperationType::Restart.to_string(), sender.into())].into_iter()
    }
}

// FIXME: find a way to avoid repeating ourselves with fake and actual software actors
struct SoftwareActor(SimpleMessageBoxBuilder<SoftwareCommand, SoftwareCommand>);

impl MessageSource<GenericCommandData, NoConfig> for SoftwareActor {
    fn connect_sink(&mut self, config: NoConfig, peer: &impl MessageSink<GenericCommandData>) {
        self.0
            .connect_mapped_sink(config, &peer.get_sender(), |msg: SoftwareCommand| {
                msg.into_generic_commands()
            })
    }
}

impl IntoIterator for &SoftwareActor {
    type Item = (OperationName, DynSender<GenericCommandState>);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        let software_list_sender =
            MappingSender::new(self.0.get_sender(), |msg: GenericCommandState| {
                SoftwareListCommand::try_from(msg)
                    .map(SoftwareCommand::SoftwareListCommand)
                    .ok()
            });
        let software_update_sender =
            MappingSender::new(self.0.get_sender(), |msg: GenericCommandState| {
                SoftwareUpdateCommand::try_from(msg)
                    .map(SoftwareCommand::SoftwareUpdateCommand)
                    .ok()
            })
            .into();
        vec![
            (
                OperationType::SoftwareList.to_string(),
                software_list_sender.into(),
            ),
            (
                OperationType::SoftwareUpdate.to_string(),
                software_update_sender,
            ),
        ]
        .into_iter()
    }
}

struct ConfigActorBuilder(
    SimpleMessageBoxBuilder<
        RequestEnvelope<OperationStepRequest, OperationStepResponse>,
        NoMessage,
    >,
);

impl OperationStepHandler for ConfigActorBuilder {
    fn supported_operation_steps(&self) -> Vec<(OperationType, OperationStep)> {
        vec![
            (OperationType::ConfigUpdate, OperationStep::from("set")),
            (OperationType::ConfigSnapshot, OperationStep::from("get")),
        ]
    }
}

impl MessageSink<RequestEnvelope<OperationStepRequest, OperationStepResponse>>
    for ConfigActorBuilder
{
    fn get_sender(
        &self,
    ) -> DynSender<RequestEnvelope<OperationStepRequest, OperationStepResponse>> {
        self.0.get_sender()
    }
}

// A fake actor that listens for sync signals emitted on the completion of `config_update`
// operations, standing in for actors such as the log manager which re-scan their supported
// types on config/software updates.
struct SyncListenerActorBuilder(SimpleMessageBoxBuilder<CmdMetaSyncSignal, NoMessage>);

impl MessageSink<CmdMetaSyncSignal> for SyncListenerActorBuilder {
    fn get_sender(&self) -> DynSender<CmdMetaSyncSignal> {
        self.0.get_sender()
    }
}

impl SyncOnCommand for SyncListenerActorBuilder {
    fn sync_on_commands(&self) -> Vec<OperationType> {
        vec![OperationType::ConfigUpdate]
    }
}

const SERVICE_RESTART_HELD_IN_EXECUTING: &str = r#"
operation = "restart"
type = "service"

[init]
action = "proceed"
on_success = "executing"
"#;

const AGENT_SELF_RESTART_WORKFLOW: &str = r#"
operation = "restart"
type = "service"

[init]
action = "proceed"
on_success = "restart-agent"

[restart-agent]
action = "restart-agent"
on_exec = "await-agent-restart"

[await-agent-restart]
action = "await-agent-restart"
timeout_second = 90
on_success = "successful"
on_timeout = { status = "failed", reason = "tedge-agent did not restart in time" }

[successful]
action = "cleanup"
"#;

const SERVICE_RESTART_TRIGGERING_A_SUB_COMMAND: &str = r#"
operation = "restart"
type = "service"

[init]
action = "proceed"
on_success = "executing"

[executing]
operation = "software_update"
on_exec = "awaiting_sub_command"

[awaiting_sub_command]
action = "await-operation-completion"
on_success = "successful"
on_error = "failed"
"#;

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

const LOCK_AND_UNLOCK_HELD_IN_EXECUTING: &str = r#"
operation = ["lock", "unlock"]

[init]
action = "proceed"
on_success = "executing"
"#;

const RESTART_HELD_IN_EXECUTING: &str = r#"
operation = "restart"

[init]
action = "proceed"
on_success = "executing"
"#;

const ELEVATED_SCRIPT_WORKFLOW: &str = r#"
operation = "elevated"

[init]
action = "proceed"
on_success = "executing"

[executing]
script = "tedge service ${.payload.action} ${.payload.serviceName}"
sudo = true
timeout_second = 60
on_exit.0 = "successful"
on_exit.2 = { status = "failed", reason = "not supported" }
on_exit._ = "failed"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;

const ELEVATED_BACKGROUND_SCRIPT_WORKFLOW: &str = r#"
operation = "elevated"

[init]
action = "proceed"
on_success = "executing"

[executing]
background_script = "reboot"
sudo = true
on_exec = "restarting"

[restarting]
action = "proceed"
on_success = "successful"

[successful]
action = "cleanup"

[failed]
action = "cleanup"
"#;
