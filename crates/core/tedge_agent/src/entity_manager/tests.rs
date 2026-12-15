use crate::entity_manager::server::EntityStoreRequest;
use crate::entity_manager::server::EntityStoreResponse;
use crate::entity_manager::tests::model::Action;
use crate::entity_manager::tests::model::Action::AddDevice;
use crate::entity_manager::tests::model::Action::AddService;
use crate::entity_manager::tests::model::Command;
use crate::entity_manager::tests::model::Commands;
use crate::entity_manager::tests::model::Protocol::HTTP;
use crate::entity_manager::tests::model::Protocol::MQTT;
use proptest::proptest;
use rstest::rstest;
use serde_json::json;
use serde_json::Value;
use std::collections::HashSet;
use std::str::FromStr;
use tedge_actors::test_helpers::MessageReceiverExt;
use tedge_actors::Sender;
use tedge_actors::Server;
use tedge_api::entity::EntityMetadata;
use tedge_api::entity::EntityType;
use tedge_api::entity_store::EntityRegistrationMessage;
use tedge_api::entity_store::EntityTwinMessage;
use tedge_api::mqtt_topics::Channel;
use tedge_api::mqtt_topics::EntityTopicId;
use tedge_mqtt_ext::test_helpers::assert_received_contains_str;
use tedge_mqtt_ext::MqttMessage;

#[tokio::test]
async fn new_entity_store() {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;

    assert_eq!(
        entity::get(&mut entity_store, "device/main//").await,
        Some(EntityMetadata::main_device(None))
    )
}

#[tokio::test]
async fn removing_an_unknown_child_using_mqtt() {
    let registrations = vec![
        // tedge mqtt pub -r te/device/a// ''
        Command {
            protocol: MQTT,
            action: Action::RemDevice {
                topic: "a".to_string(),
            },
        },
    ];
    check_registrations(Commands(registrations)).await
}

#[tokio::test]
async fn removing_a_child_using_mqtt() {
    let registrations = vec![
        // tedge http post /te/v1/entities '{"@parent":"device/main//","@topic-id":"device/a//","@type":"child-device"}'
        Command {
            protocol: HTTP,
            action: Action::AddDevice {
                topic: "a".to_string(),
                props: vec![],
            },
        },
        // tedge mqtt pub -r te/device/a// ''
        Command {
            protocol: MQTT,
            action: Action::RemDevice {
                topic: "a".to_string(),
            },
        },
    ];
    check_registrations(Commands(registrations)).await
}

#[tokio::test]
async fn twin_fragment_updates_published_to_mqtt() {
    let handle = entity::server("device-under-test");
    let (mut entity_store, mut mqtt_box) = (handle.entity_store, handle.mqtt_output);

    entity::set_twin_fragments(
        &mut entity_store,
        "device/main//",
        json!({"x": 9, "y": true, "z": "foo"})
            .as_object()
            .unwrap()
            .clone(),
    )
    .await
    .unwrap();
    assert_received_contains_str(&mut mqtt_box, [("te/device/main///twin/x", "9")]).await;
    assert_received_contains_str(&mut mqtt_box, [("te/device/main///twin/y", "true")]).await;
    assert_received_contains_str(&mut mqtt_box, [("te/device/main///twin/z", "foo")]).await;
}

#[rstest]
#[case::service(
    "device/main/service/collectd",
    json!({"@type": "service"}),
    json!({"name": "collectd", "type": "systemd"})
)]
#[case::service_with_name_and_type(
    "device/main/service/collectd",
    json!({"@type": "service", "name": "collectd-daemon", "type": "container"}),
    json!({"name": "collectd-daemon", "type": "container"})
)]
#[case::service_with_a_custom_topic_id(
    "custom/collectd//",
    json!({"@type": "service", "@parent": "device/main//"}),
    json!({"type": "systemd"})
)]
#[case::child_device("device/child1//", json!({"@type": "child-device"}), json!({}))]
#[tokio::test]
async fn default_twin_values_apply_only_to_services_and_only_to_missing_keys(
    #[case] topic_id: &str,
    #[case] registration: Value,
    #[case] expected_twin: Value,
) {
    let mut entity_store = entity::server("device-under-test").entity_store;
    let topic_id = EntityTopicId::from_str(topic_id).unwrap();
    let registration =
        EntityRegistrationMessage::try_from(topic_id.clone(), registration.to_string().as_bytes())
            .unwrap();
    entity_store
        .handle(EntityStoreRequest::Create(registration))
        .await;

    let EntityStoreResponse::GetTwinFragments(Ok(twin)) = entity_store
        .handle(EntityStoreRequest::GetTwinFragments(topic_id.clone()))
        .await
    else {
        panic!("expected the twin data");
    };
    assert_eq!(Value::Object(twin), expected_twin);

    for key in ["name", "type"] {
        let EntityStoreResponse::GetTwinFragment(value) = entity_store
            .handle(EntityStoreRequest::GetTwinFragment(
                topic_id.clone(),
                key.to_string(),
            ))
            .await
        else {
            panic!("expected a twin fragment");
        };
        assert_eq!(value.as_ref(), expected_twin.get(key));
    }
}

#[tokio::test]
async fn a_service_of_a_child_device_registered_without_type_has_the_type_service() {
    let mut entity_store = entity::server("device-under-test").entity_store;
    for (topic_id, registration) in [
        ("device/child1//", json!({"@type": "child-device"})),
        (
            "device/child1/service/collectd",
            json!({"@type": "service"}),
        ),
    ] {
        let registration = EntityRegistrationMessage::try_from(
            EntityTopicId::from_str(topic_id).unwrap(),
            registration.to_string().as_bytes(),
        )
        .unwrap();
        entity_store
            .handle(EntityStoreRequest::Create(registration))
            .await;
    }

    let EntityStoreResponse::GetTwinFragments(Ok(twin)) = entity_store
        .handle(EntityStoreRequest::GetTwinFragments(
            EntityTopicId::from_str("device/child1/service/collectd").unwrap(),
        ))
        .await
    else {
        panic!("expected the twin data");
    };
    assert_eq!(
        Value::Object(twin),
        json!({"name": "collectd", "type": "service"})
    );
}

#[rstest]
#[case::service_name("name", json!("collectd"))]
#[case::service_type("type", json!("systemd"))]
#[tokio::test]
async fn a_cleared_twin_value_of_a_service_falls_back_to_its_default_value(
    #[case] key: &str,
    #[case] default_value: Value,
) {
    let mut entity_store = entity::server("device-under-test").entity_store;
    let topic_id = EntityTopicId::from_str("device/main/service/collectd").unwrap();
    let registration = EntityRegistrationMessage::try_from(
        topic_id.clone(),
        json!({"@type": "service", "name": "collectd-daemon", "type": "container"})
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    entity_store
        .handle(EntityStoreRequest::Create(registration))
        .await;

    entity_store
        .handle(EntityStoreRequest::SetTwinFragment(EntityTwinMessage::new(
            topic_id.clone(),
            key.to_string(),
            Value::Null,
        )))
        .await;

    let EntityStoreResponse::GetTwinFragment(value) = entity_store
        .handle(EntityStoreRequest::GetTwinFragment(
            topic_id,
            key.to_string(),
        ))
        .await
    else {
        panic!("expected a twin fragment");
    };
    assert_eq!(value, Some(default_value));
}

#[tokio::test]
async fn delete_entity_clears_retained_data() {
    let handle = entity::server("device-under-test");
    let (mut entity_store, mut mqtt_input, mut mqtt_output) =
        (handle.entity_store, handle.mqtt_input, handle.mqtt_output);

    entity::create_entity(
        &mut entity_store,
        "device/child0//",
        EntityType::ChildDevice,
        None,
    )
    .await
    .unwrap();
    mqtt_output.skip(1).await; // Skip the registration message

    // Simulate retained twin messages of child0 with the broker
    for (topic, payload, retain) in [
        ("te/device/child0///twin/x", json!(9), true),
        ("te/device/child0///twin/y", json!(true), true),
        ("te/device/child0///m/temp", json!({"temp": 102}), false),
        (
            "te/device/child0///a/high_temp",
            json!({"severity": "critical"}),
            true,
        ),
        (
            "te/device/child0///e/temp_change",
            json!({"text": "Temperature changed"}),
            false,
        ),
        ("te/device/child0///cmd/restart", json!({}), true),
        (
            "te/device/child0///cmd/restart/123",
            json!({"status": "init"}),
            true,
        ),
        (
            "te/device/child0///status/health",
            json!({"status": "up"}),
            true,
        ),
    ] {
        mqtt_input
            .send(MqttMessage::from((topic, &payload.to_string())).with_retain_flag(retain))
            .await
            .unwrap();
        // Don't assert on the message since the test sent it
        mqtt_output.skip(1).await;
    }

    entity::delete_entity(&mut entity_store, "device/child0//")
        .await
        .unwrap();

    // Assert that all retained messages for the entity are cleared,
    // excluding the non-retained `temp` measurement and `temp_change` event
    mqtt_output
        .assert_received([
            MqttMessage::from(("te/device/child0///twin/x", "")).with_retain(),
            MqttMessage::from(("te/device/child0///twin/y", "")).with_retain(),
            MqttMessage::from(("te/device/child0///a/high_temp", "")).with_retain(),
            MqttMessage::from(("te/device/child0///cmd/restart", "")).with_retain(),
            MqttMessage::from(("te/device/child0///cmd/restart/123", "")).with_retain(),
            MqttMessage::from(("te/device/child0///status/health", "")).with_retain(),
            MqttMessage::from(("te/device/child0//", "")).with_retain(),
        ])
        .await;
}

#[tokio::test]
async fn delete_entity_tree_clears_entities_bottom_up() {
    let handle = entity::server("device-under-test");
    let (mut entity_store, mut mqtt_box) = (handle.entity_store, handle.mqtt_output);

    for entity in [
        ("device/child0//", EntityType::ChildDevice, None),
        ("device/child1//", EntityType::ChildDevice, None),
        (
            "device/child00//",
            EntityType::ChildDevice,
            Some("device/child0//"),
        ),
        (
            "device/child000//",
            EntityType::ChildDevice,
            Some("device/child00//"),
        ),
        (
            "device/child000/service/service0",
            EntityType::Service,
            Some("device/child000//"),
        ),
    ]
    .into_iter()
    {
        entity::create_entity(&mut entity_store, entity.0, entity.1, entity.2)
            .await
            .unwrap();
        mqtt_box.skip(1).await; // Skip the registration message
    }

    entity::delete_entity(&mut entity_store, "device/child0//")
        .await
        .unwrap();
    mqtt_box
        .assert_received([
            MqttMessage::from(("te/device/child000/service/service0", "")).with_retain(),
            MqttMessage::from(("te/device/child000//", "")).with_retain(),
            MqttMessage::from(("te/device/child00//", "")).with_retain(),
            MqttMessage::from(("te/device/child0//", "")).with_retain(),
        ])
        .await;
}

#[tokio::test]
async fn clear_entity_twin_data() {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;

    entity_store
        .process_mqtt_message(MqttMessage::from(("te/device/main///twin/x", "9")).with_retain())
        .await;
    let entity = entity_store
        .get(&"device/main//".parse::<EntityTopicId>().unwrap())
        .unwrap();
    assert_eq!(entity.twin_data.get("x"), Some(&9.into()));

    entity_store
        .process_mqtt_message(MqttMessage::from(("te/device/main///twin/x", "")).with_retain())
        .await;
    let entity = entity_store
        .get(&"device/main//".parse::<EntityTopicId>().unwrap())
        .unwrap();
    assert_eq!(entity.twin_data.get("x"), None);
}

#[tokio::test]
async fn config_message_payload_is_stored_as_entity_config() {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;

    entity_store
        .process_mqtt_message(MqttMessage::from((
            "te/device/main///config",
            r#"{"device.id":"my-device"}"#,
        )))
        .await;

    let topic_id = "device/main//".parse::<EntityTopicId>().unwrap();
    assert_eq!(
        entity_store.get(&topic_id).unwrap().config.get("device.id"),
        Some(&json!("my-device"))
    );
}

#[tokio::test]
async fn empty_payload_clears_the_config_document() {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;

    entity_store
        .process_mqtt_message(MqttMessage::from((
            "te/device/main///config",
            r#"{"device.id":"my-device"}"#,
        )))
        .await;
    let topic_id = "device/main//".parse::<EntityTopicId>().unwrap();
    assert_eq!(
        entity_store.get(&topic_id).unwrap().config.get("device.id"),
        Some(&json!("my-device"))
    );

    entity_store
        .process_mqtt_message(MqttMessage::from(("te/device/main///config", "")))
        .await;
    assert_eq!(
        entity_store.get(&topic_id).unwrap().config.get("device.id"),
        None
    );
}

#[tokio::test]
async fn malformed_config_payload_does_not_change_the_stored_document() {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;

    entity_store
        .process_mqtt_message(MqttMessage::from((
            "te/device/main///config",
            r#"{"device.id":"my-device"}"#,
        )))
        .await;

    // None of these are a JSON object, so all must be ignored rather than panicking or
    // clearing the previously ingested document.
    for payload in [
        "not json",
        r#"["a", "b"]"#,
        r#""not an object""#,
        "true",
        "2",
    ] {
        entity_store
            .process_mqtt_message(MqttMessage::from(("te/device/main///config", payload)))
            .await;
    }

    let topic_id = "device/main//".parse::<EntityTopicId>().unwrap();
    assert_eq!(
        entity_store.get(&topic_id).unwrap().config.get("device.id"),
        Some(&json!("my-device"))
    );
}

#[tokio::test]
async fn deregistering_entity_clears_the_retained_config_topic() {
    let handle = entity::server("device-under-test");
    let (mut entity_store, mut mqtt_input, mut mqtt_output) =
        (handle.entity_store, handle.mqtt_input, handle.mqtt_output);

    entity::create_entity(
        &mut entity_store,
        "device/child0//",
        EntityType::ChildDevice,
        None,
    )
    .await
    .unwrap();

    mqtt_input
        .send(
            MqttMessage::from(("te/device/child0///config", r#"{"device.id":"child-0"}"#))
                .with_retain(),
        )
        .await
        .unwrap();

    entity::delete_entity(&mut entity_store, "device/child0//")
        .await
        .unwrap();

    mqtt_output
        .assert_received_unordered([
            MqttMessage::from(("te/device/child0///config", "")).with_retain()
        ])
        .await;
}

#[tokio::test]
async fn clearing_data_of_a_deregistered_entity_is_a_no_op() {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;

    entity::create_entity(
        &mut entity_store,
        "device/child0//",
        EntityType::ChildDevice,
        None,
    )
    .await
    .unwrap();
    entity::delete_entity(&mut entity_store, "device/child0//")
        .await
        .unwrap();

    // The clear messages published on deregistration are received back by the agent
    let topic_id: EntityTopicId = "device/child0//".parse().unwrap();
    for (topic, channel) in [
        (
            "te/device/child0///twin/name",
            Channel::EntityTwinData {
                fragment_key: "name".to_string(),
            },
        ),
        ("te/device/child0///config", Channel::Config),
    ] {
        let clear_msg = MqttMessage::from((topic, "")).with_retain();
        entity_store
            .process_entity_data(topic_id.clone(), channel, clear_msg)
            .await
            .unwrap_or_else(|err| panic!("Clearing {topic} failed with: {err}"));
    }

    assert!(entity_store.get(&topic_id).is_none());
}

proptest! {
    //#![proptest_config(proptest::prelude::ProptestConfig::with_cases(1000))]
    #[test]
    fn it_works_for_any_registration_order(registrations in model::walk(10)) {
        tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(check_registrations(registrations))
    }
}

async fn check_registrations(registrations: Commands) {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;
    let mut state = model::State::new();

    for Command { protocol, action } in registrations.0 {
        let expected_updates = state.apply(protocol, action.clone());
        let actual_updates = match entity_store.handle((protocol, action).into()).await {
            EntityStoreResponse::Create(Ok(registered_entities)) => registered_entities
                .iter()
                .map(|registered_entity| registered_entity.reg_message.topic_id.clone())
                .collect(),
            EntityStoreResponse::Delete(actual_updates) => actual_updates
                .into_iter()
                .map(|meta| meta.topic_id)
                .collect(),
            _ => HashSet::new(),
        };
        assert_eq!(actual_updates, expected_updates);
    }

    let mut registered_topics: Vec<_> = entity_store.entity_topic_ids().collect();
    registered_topics.sort_by(|a, b| a.as_ref().cmp(b.as_ref()));

    let mut expected_topics: Vec<_> = state.entity_topic_ids().collect();
    expected_topics.sort_by(|a, b| a.as_ref().cmp(b.as_ref()));

    assert_eq!(registered_topics, expected_topics);

    for topic in registered_topics {
        let registered = entity_store.get(topic).unwrap();
        let (entity_type, parent, _) = state.get(topic).unwrap();
        assert_eq!(&registered.r#type, entity_type);
        assert_eq!(registered.parent.as_ref(), parent.as_ref());
    }
}

proptest! {
    #[test]
    fn it_works_from_user_pov(registrations in model::walk(10)) {
        tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(check_registrations_from_user_pov(registrations))
    }
}

async fn check_registrations_from_user_pov(registrations: Commands) {
    let handle = entity::server("device-under-test");
    let mut entity_store = handle.entity_store;

    // Trigger all operations over HTTP to avoid pending entities (which are not visible to the user)
    for action in registrations.0.into_iter().map(|c| c.action) {
        let parent_id = action.parent_topic_id();
        let topic_id = action.topic_id();
        let entity_type = action.target_type();

        match &action {
            AddDevice { .. } | AddService { .. } => {
                let previous = entity_store.get(&topic_id).cloned();
                if previous.is_none()
                    && (parent_id.is_none()
                        || entity_store.get(parent_id.as_ref().unwrap()).is_some())
                {
                    // If not registered and with a parent that is registered
                    // then the new entity should be registered
                    assert!(matches!(
                        entity_store.handle((HTTP, action).into()).await,
                        EntityStoreResponse::Create(Ok(_))
                    ));
                    let registered = entity_store.get(&topic_id).unwrap();
                    assert_eq!(registered.parent, parent_id);
                    assert_eq!(registered.r#type, entity_type);
                } else {
                    // If already registered and with a parent that is not registered
                    // then the registration should be rejected
                    // and the previous entity be unchanged, if any
                    assert!(matches!(
                        entity_store.handle((HTTP, action).into()).await,
                        EntityStoreResponse::Create(Err(_))
                    ));
                    assert_eq!(previous.as_ref(), entity_store.get(&topic_id));
                }
            }

            Action::RemDevice { .. } | Action::RemService { .. } => {
                entity_store.handle((HTTP, action).into()).await;
                assert!(entity_store.get(&topic_id).is_none());
            }
        }
    }
}

mod entity {
    use crate::entity_manager::server::EntityStoreRequest;
    use crate::entity_manager::server::EntityStoreResponse;
    use crate::entity_manager::server::EntityStoreServer;
    use crate::entity_manager::server::EntityStoreServerConfig;
    use futures::SinkExt;
    use serde_json::Map;
    use serde_json::Value;
    use std::str::FromStr;
    use std::sync::Mutex;
    use tedge_actors::Builder;
    use tedge_actors::DynSender;
    use tedge_actors::MappingSender;
    use tedge_actors::MessageSink;
    use tedge_actors::MessageSource;
    use tedge_actors::NoConfig;
    use tedge_actors::Server;
    use tedge_actors::SimpleMessageBox;
    use tedge_actors::SimpleMessageBoxBuilder;
    use tedge_api::entity::EntityMetadata;
    use tedge_api::entity::EntityType;
    use tedge_api::entity::TwinDefaultsConfig;
    use tedge_api::entity_store::EntityRegistrationMessage;
    use tedge_api::mqtt_topics::EntityTopicId;
    use tedge_api::mqtt_topics::MqttSchema;
    use tedge_api::EntityStore;
    use tedge_mqtt_ext::DynSubscriptions;
    use tedge_mqtt_ext::MqttMessage;
    use tedge_mqtt_ext::MqttRequest;
    use tedge_test_utils::fs::TempTedgeDir;

    pub async fn get(
        entity_store: &mut EntityStoreServer,
        topic_id: &str,
    ) -> Option<EntityMetadata> {
        let topic_id = EntityTopicId::from_str(topic_id).unwrap();
        if let EntityStoreResponse::Get(entity) =
            entity_store.handle(EntityStoreRequest::Get(topic_id)).await
        {
            return entity;
        };
        None
    }

    pub async fn set_twin_fragments(
        entity_store: &mut EntityStoreServer,
        topic_id: &str,
        fragments: Map<String, Value>,
    ) -> Result<(), anyhow::Error> {
        let topic_id = EntityTopicId::from_str(topic_id).unwrap();
        if let EntityStoreResponse::SetTwinFragments(result) = entity_store
            .handle(EntityStoreRequest::SetTwinFragments(topic_id, fragments))
            .await
        {
            return result.map_err(Into::into);
        };
        anyhow::bail!("Unexpected response");
    }

    pub async fn create_entity(
        entity_store: &mut EntityStoreServer,
        topic_id: &str,
        entity_type: EntityType,
        parent: Option<&str>,
    ) -> Result<(), anyhow::Error> {
        let topic_id = EntityTopicId::from_str(topic_id).unwrap();
        let parent = parent
            .map(|v| EntityTopicId::from_str(v).unwrap())
            .unwrap_or_else(EntityTopicId::default_main_device);
        let reg_message =
            EntityRegistrationMessage::new_custom(topic_id, entity_type).with_parent(parent);
        if let EntityStoreResponse::Create(_) = entity_store
            .handle(EntityStoreRequest::Create(reg_message))
            .await
        {
            return Ok(());
        };
        anyhow::bail!("Unexpected response");
    }

    pub async fn delete_entity(
        entity_store: &mut EntityStoreServer,
        topic_id: &str,
    ) -> Result<(), anyhow::Error> {
        if let EntityStoreResponse::Delete(_) = entity_store
            .handle(EntityStoreRequest::Delete(
                EntityTopicId::from_str(topic_id).unwrap(),
            ))
            .await
        {
            return Ok(());
        };
        anyhow::bail!("Unexpected response");
    }

    pub fn server(device_id: &str) -> TestHandle {
        let mqtt_schema = MqttSchema::default();
        let main_device = EntityRegistrationMessage::main_device(Some(device_id.to_string()));
        let telemetry_cache_size = 0;
        let tmp_dir = TempTedgeDir::default();
        let log_dir = tmp_dir.path();
        let clean_start = true;
        let entity_auto_register = true;
        let entity_store = EntityStore::with_main_device(
            mqtt_schema.clone(),
            main_device,
            telemetry_cache_size,
            log_dir,
            clean_start,
        )
        .unwrap();

        let twin_defaults = TwinDefaultsConfig::new("systemd");
        let config =
            EntityStoreServerConfig::new(mqtt_schema.clone(), entity_auto_register, twin_defaults);

        let mqtt_actor = SimpleMessageBoxBuilder::new("MQTT", 64);
        let mut actor_builder = TestMqttActorBuilder {
            messages: mqtt_actor,
            sender: <_>::default(),
        };
        let server = EntityStoreServer::new(config, entity_store, &mut actor_builder);

        let mqtt_input = actor_builder.get_sender();
        let mqtt_output = actor_builder.messages.build();

        TestHandle {
            entity_store: server,
            mqtt_input,
            mqtt_output,
        }
    }

    pub(crate) struct TestHandle {
        pub entity_store: EntityStoreServer,
        pub mqtt_input: DynSender<MqttRequest>,
        pub mqtt_output: SimpleMessageBox<MqttRequest, MqttMessage>,
    }

    struct TestMqttActorBuilder {
        messages: SimpleMessageBoxBuilder<MqttRequest, MqttMessage>,
        sender: Mutex<Option<tedge_actors::DynSender<MqttRequest>>>,
    }

    impl MessageSource<MqttMessage, &mut DynSubscriptions> for TestMqttActorBuilder {
        fn connect_sink(
            &mut self,
            config: &mut DynSubscriptions,
            peer: &impl MessageSink<MqttMessage>,
        ) {
            config.set_client_id_usize(0);
            self.messages.connect_sink(NoConfig, peer);
        }
    }

    impl MessageSink<MqttRequest> for TestMqttActorBuilder {
        fn get_sender(&self) -> tedge_actors::DynSender<MqttRequest> {
            let mut cached_sender = self.sender.lock().unwrap();
            if let Some(sender) = &*cached_sender {
                return sender.sender_clone();
            }
            let retain_messages: Mutex<Vec<MqttMessage>> = <_>::default();
            let sender =
                Box::new(MappingSender::new(
                    self.messages.get_sender(),
                    move |req| match req {
                        MqttRequest::Publish(msg) if msg.retain => {
                            let mut retain_messages = retain_messages.lock().unwrap();
                            retain_messages.retain(|m| msg.topic != m.topic);
                            if !msg.payload().is_empty() {
                                retain_messages.push(msg.clone());
                            }
                            Some(MqttRequest::Publish(msg))
                        }
                        MqttRequest::RetrieveRetain(mut tx, topics) => {
                            let outgoing_messages = retain_messages
                                .lock()
                                .unwrap()
                                .iter()
                                .filter(|msg| topics.accept(msg))
                                .cloned()
                                .collect::<Vec<_>>();

                            tokio::spawn(async move {
                                for msg in outgoing_messages {
                                    SinkExt::send(&mut tx, msg).await.unwrap()
                                }
                            });
                            None
                        }
                        req => Some(req),
                    },
                ));
            *cached_sender = Some(sender.clone());
            sender
        }
    }
}

mod model {
    use crate::entity_manager::server::EntityStoreRequest;
    use proptest::prelude::*;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::fmt::Debug;
    use std::fmt::Display;
    use std::fmt::Formatter;
    use tedge_api::entity::EntityType;
    use tedge_api::entity_store::EntityRegistrationMessage;
    use tedge_api::mqtt_topics::Channel;
    use tedge_api::mqtt_topics::EntityTopicId;
    use tedge_api::mqtt_topics::MqttSchema;
    use tedge_mqtt_ext::MqttMessage;

    #[derive(Clone)]
    pub struct Commands(pub Vec<Command>);

    impl Debug for Commands {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            // mimicking a sequence of cli commands, with no extra quotes
            // e.g:
            //     tedge mqtt pub -r device/main/service/a '{"@parent":"device/main//","@type":"service","x":"9"}' \
            //  && tedge http post /te/v1/entities '{"@parent":"device/main//","@topic-id":"device/c//","@type":"child-device","z":"5"}'
            let mut sep = if f.alternate() {
                "\n    " // On test unit output, print each command on a new line
            } else {
                "" // On proptest log, print all the commands on a single line
            };

            for command in &self.0 {
                f.write_str(sep)?;
                if f.alternate() {
                    // On test unit output, print each command on a new line (using Rust notation)
                    sep = "\n    ";
                    f.write_str(format!("// {command}{sep}").as_str())?;
                    f.write_str(&ron::to_string(&command).unwrap())?;
                } else {
                    // On proptest log, print all the commands on a single line (using shell commands)
                    sep = " && ";
                    f.write_str(format!("{command}").as_str())?;
                }
            }
            f.write_str("\n")?;
            Ok(())
        }
    }

    #[derive(Clone, serde::Serialize)]
    pub struct Command {
        pub protocol: Protocol,
        pub action: Action,
    }

    impl Debug for Command {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            // Print the command line with no extra quotes
            f.write_str(format!("{self}").as_str())
        }
    }

    impl Display for Command {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            let topic = self.action.topic_id().to_string();

            let cmd = match self.action {
                Action::AddDevice { .. } | Action::AddService { .. } => {
                    let payload = self.action.payload();
                    match self.protocol {
                        Protocol::HTTP => {
                            let mut payload = payload;
                            payload.insert("@topic-id".to_string(), topic.into());
                            let payload = serde_json::Value::Object(payload).to_string();
                            format!("tedge http post /te/v1/entities '{payload}'")
                        }
                        Protocol::MQTT => {
                            let payload = serde_json::Value::Object(payload).to_string();
                            format!("tedge mqtt pub -r te/{topic} '{payload}'")
                        }
                    }
                }
                Action::RemDevice { .. } | Action::RemService { .. } => match self.protocol {
                    Protocol::HTTP => {
                        format!("tedge http delete /te/v1/entities/{topic}")
                    }
                    Protocol::MQTT => {
                        format!("tedge mqtt pub -r te/{topic} ''")
                    }
                },
            };

            // Print the command line with no extra quotes
            f.write_str(cmd.as_str())
        }
    }

    #[derive(Debug, Copy, Clone, Eq, PartialEq, serde::Serialize)]
    #[allow(clippy::upper_case_acronyms)]
    pub enum Protocol {
        HTTP,
        MQTT,
    }

    #[derive(Debug, Clone, serde::Serialize)]
    pub enum Action {
        AddDevice {
            topic: String,
            props: Vec<(String, String)>,
        },
        AddService {
            topic: String,
            props: Vec<(String, String)>,
        },
        RemDevice {
            topic: String,
        },
        RemService {
            topic: String,
        },
    }

    impl Action {
        pub fn target(&self) -> &str {
            match self {
                Action::AddDevice { topic, .. }
                | Action::AddService { topic, .. }
                | Action::RemDevice { topic }
                | Action::RemService { topic } => topic.as_ref(),
            }
        }

        fn parent(&self) -> Option<(&str, &str)> {
            match self {
                Action::AddDevice { topic, .. }
                | Action::AddService { topic, .. }
                | Action::RemDevice { topic }
                | Action::RemService { topic } => {
                    let len = topic.len();
                    let topic = topic.as_str();
                    match len {
                        0 => None,
                        1 => Some(("main", &topic[0..1])),
                        _ => Some((&topic[0..(len - 1)], &topic[(len - 1)..len])),
                    }
                }
            }
        }

        pub fn topic_id(&self) -> EntityTopicId {
            match (self.parent(), &self) {
                (None, _) => EntityTopicId::default_main_device(),
                (Some(_), Action::AddDevice { topic, .. })
                | (Some(_), Action::RemDevice { topic }) => {
                    format!("device/{topic}//").parse().unwrap()
                }
                (Some((parent, id)), Action::AddService { .. })
                | (Some((parent, id)), Action::RemService { .. }) => {
                    format!("device/{parent}/service/{id}").parse().unwrap()
                }
            }
        }

        pub fn parent_topic_id(&self) -> Option<EntityTopicId> {
            self.parent()
                .map(|(parent, _)| format!("device/{parent}//").parse().unwrap())
        }

        pub fn target_type(&self) -> EntityType {
            match (self.parent(), &self) {
                (None, _) => EntityType::MainDevice,

                (Some(_), Action::AddDevice { .. }) | (Some(_), Action::RemDevice { .. }) => {
                    EntityType::ChildDevice
                }

                (Some(_), Action::AddService { .. }) | (Some(_), Action::RemService { .. }) => {
                    EntityType::Service
                }
            }
        }

        pub fn properties(&self) -> serde_json::Map<String, serde_json::Value> {
            match self {
                Action::AddDevice { props, .. } | Action::AddService { props, .. } => props
                    .iter()
                    .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                    .collect(),

                Action::RemDevice { .. } | Action::RemService { .. } => serde_json::Map::new(),
            }
        }

        pub fn payload(&self) -> serde_json::Map<String, serde_json::Value> {
            let mut props = self.properties();
            if let Some(parent) = self.parent_topic_id() {
                props.insert("@parent".to_string(), parent.to_string().into());
            }
            props.insert("@type".to_string(), self.target_type().to_string().into());
            props
        }
    }

    impl From<Action> for EntityRegistrationMessage {
        fn from(action: Action) -> Self {
            EntityRegistrationMessage {
                topic_id: action.topic_id(),
                external_id: None,
                r#type: action.target_type(),
                parent: action.parent_topic_id(),
                health_endpoint: None,
                twin_data: action.properties(),
            }
        }
    }

    impl From<Action> for EntityStoreRequest {
        fn from(action: Action) -> Self {
            match &action {
                Action::AddDevice { .. } | Action::AddService { .. } => {
                    let registration = EntityRegistrationMessage::from(action);
                    EntityStoreRequest::Create(registration)
                }

                Action::RemDevice { .. } | Action::RemService { .. } => {
                    EntityStoreRequest::Delete(action.topic_id())
                }
            }
        }
    }

    impl From<Action> for MqttMessage {
        fn from(action: Action) -> Self {
            let schema = MqttSchema::default();
            match &action {
                Action::AddDevice { .. } | Action::AddService { .. } => {
                    EntityRegistrationMessage::from(action).to_mqtt_message(&schema)
                }

                Action::RemDevice { .. } | Action::RemService { .. } => {
                    let topic = schema.topic_for(&action.topic_id(), &Channel::EntityMetadata);
                    MqttMessage::new(&topic, "")
                }
            }
        }
    }

    impl From<(Protocol, Action)> for EntityStoreRequest {
        fn from((protocol, action): (Protocol, Action)) -> Self {
            match protocol {
                Protocol::HTTP => EntityStoreRequest::from(action),
                Protocol::MQTT => EntityStoreRequest::MqttMessage(MqttMessage::from(action)),
            }
        }
    }

    type PropMap = serde_json::Map<String, serde_json::Value>;

    pub struct State {
        entities: HashMap<EntityTopicId, (EntityType, Option<EntityTopicId>, PropMap)>,
        registered: HashSet<EntityTopicId>,
    }

    impl State {
        pub fn new() -> Self {
            let mut state = State {
                entities: HashMap::default(),
                registered: HashSet::default(),
            };
            state.apply(
                Protocol::HTTP,
                Action::AddDevice {
                    topic: "".to_string(),
                    props: vec![],
                },
            );
            state
        }

        pub fn entity_topic_ids(&self) -> impl Iterator<Item = &EntityTopicId> {
            self.entities
                .keys()
                .filter(|topic| self.is_registered(topic))
        }

        pub fn get(
            &self,
            topic: &EntityTopicId,
        ) -> Option<&(EntityType, Option<EntityTopicId>, PropMap)> {
            self.entities.get(topic)
        }

        pub fn is_registered(&self, topic: &EntityTopicId) -> bool {
            self.registered.contains(topic)
        }

        pub fn apply(&mut self, protocol: Protocol, action: Action) -> HashSet<EntityTopicId> {
            let topic = action.topic_id();

            match action {
                Action::AddDevice { .. } | Action::AddService { .. } => {
                    let parent = action.parent_topic_id();

                    if let Some(parent) = parent.as_ref() {
                        if protocol == Protocol::HTTP && !self.registered.contains(parent) {
                            // Under HTTP, registering a child before its parent is an error
                            return HashSet::new();
                        }
                    }

                    if self.entities.contains_key(&topic) {
                        HashSet::new()
                    } else {
                        let entity_type = action.target_type();
                        self.entities.insert(
                            topic.clone(),
                            (entity_type, parent.clone(), action.properties()),
                        );

                        let new_entities = self.register(topic, parent);
                        if protocol == Protocol::HTTP {
                            new_entities
                        } else {
                            // Under MQTT, no response is sent back
                            HashSet::new()
                        }
                    }
                }

                Action::RemDevice { .. } | Action::RemService { .. } => {
                    if self.registered.contains(&topic) {
                        self.entities.remove(&topic);
                        self.registered.remove(&topic);

                        let old_entities = self.cascade_deregistration(HashSet::from([topic]));
                        if protocol == Protocol::HTTP {
                            old_entities
                        } else {
                            // Under MQTT, no response is sent back
                            HashSet::new()
                        }
                    } else {
                        HashSet::new()
                    }
                }
            }
        }

        fn register(
            &mut self,
            new_entity: EntityTopicId,
            parent: Option<EntityTopicId>,
        ) -> HashSet<EntityTopicId> {
            if parent.as_ref().is_none_or(|p| self.registered.contains(p)) {
                self.registered.insert(new_entity.clone());
                let new_entities = HashSet::from([new_entity]);
                self.cascade_registration(new_entities)
            } else {
                HashSet::new()
            }
        }

        fn cascade_registration(
            &mut self,
            mut new_entities: HashSet<EntityTopicId>,
        ) -> HashSet<EntityTopicId> {
            let mut new_connected = HashSet::new();
            for (entity_id, (_, parent, _)) in self.entities.iter() {
                if let Some(parent_id) = parent {
                    if !self.registered.contains(entity_id) && new_entities.contains(parent_id) {
                        new_connected.insert(entity_id.clone());
                    }
                }
            }

            if !new_connected.is_empty() {
                for entity_id in &new_connected {
                    self.registered.insert(entity_id.clone());
                }

                for entity_id in self.cascade_registration(new_connected) {
                    new_entities.insert(entity_id);
                }
            }

            new_entities
        }

        fn cascade_deregistration(
            &mut self,
            mut old_entities: HashSet<EntityTopicId>,
        ) -> HashSet<EntityTopicId> {
            let mut new_disconnected = HashSet::new();
            for (entity_id, (_, parent, _)) in self.entities.iter() {
                if let Some(parent_id) = parent {
                    if old_entities.contains(parent_id) {
                        new_disconnected.insert(entity_id.clone());
                    }
                }
            }

            if !new_disconnected.is_empty() {
                for entity_id in &new_disconnected {
                    self.entities.remove(entity_id);
                    self.registered.remove(entity_id);
                }

                for entity_id in self.cascade_deregistration(new_disconnected) {
                    old_entities.insert(entity_id);
                }
            }

            old_entities
        }
    }

    prop_compose! {
        pub fn random_protocol()(protocol in "[hm]") -> Protocol {
            if protocol == "h" {
                Protocol::HTTP
            } else {
                Protocol::MQTT
            }
        }
    }

    prop_compose! {
        pub fn random_name()(id in "[abc]{1,3}") -> String {
            id.to_string()
        }
    }

    prop_compose! {
        pub fn random_key()(id in "[xyz]") -> String {
            id.to_string()
        }
    }

    prop_compose! {
        pub fn random_value()(id in "[0-9]") -> String {
            id.to_string()
        }
    }

    prop_compose! {
        pub fn random_prop()(
            key in random_key(),
            value in random_value()
        ) -> (String,String) {
            (key, value)
        }
    }

    prop_compose! {
        pub fn random_props(max_length: usize)(
            vec in prop::collection::vec(random_prop(),
            0..max_length)
        ) -> Vec<(String,String)>
        {
            vec
        }
    }

    prop_compose! {
        pub fn pick_random_or_new(names: Vec<String>)(
            id in 0..(names.len()+1),
            name in random_name()
        ) -> String {
            names.get(id).map(|n| n.to_owned()).unwrap_or(name)
        }
    }

    prop_compose! {
        pub fn random_command_on(topic: String)(
            protocol in random_protocol(),
            action in 1..5,
            props in random_props(2)
        ) -> Command {
            let topic = topic.to_owned();
            let action = match action {
                1 => Action::AddDevice{ topic, props },
                2 => Action::AddService{ topic, props },
                3 => Action::RemService{ topic },
                _ => Action::RemDevice{ topic },
            };
            Command { protocol, action }
        }
    }

    pub fn random_command() -> impl Strategy<Value = Command> {
        random_name().prop_flat_map(random_command_on)
    }

    fn step(actions: Commands) -> impl Strategy<Value = Commands> {
        let nodes = actions
            .0
            .iter()
            .map(|c| c.action.target().to_owned())
            .collect();
        pick_random_or_new(nodes)
            .prop_flat_map(random_command_on)
            .prop_flat_map(move |action| {
                let mut actions = actions.clone();
                actions.0.push(action);
                Just(actions)
            })
    }

    pub fn walk(max_length: u32) -> impl Strategy<Value = Commands> {
        if max_length == 0 {
            Just(Commands(vec![])).boxed()
        } else if max_length == 1 {
            prop::collection::vec(random_command(), 0..=1)
                .prop_flat_map(|cmds| Just(Commands(cmds)))
                .boxed()
        } else {
            walk(max_length - 1).prop_flat_map(step).boxed()
        }
    }
}
