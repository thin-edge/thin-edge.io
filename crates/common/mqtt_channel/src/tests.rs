use crate::*;
use assert_matches::assert_matches;
use futures::SinkExt;
use std::convert::TryInto;
use std::time::Duration;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_millis(1000);

/// Prefixes a topic/session name with a module path and line number
///
/// This allows multiple tests to share an MQTT broker, allowing them to
/// run concurrently within a single test process.
macro_rules! uniquify {
    ($name:literal) => {
        ::std::concat!(::std::module_path!(), ::std::line!(), "-", $name)
    };
}

#[tokio::test]
async fn subscribing_to_messages() {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);

    // A client subscribes to a topic on connect
    let topic = uniquify!("a/test/topic");
    let mqtt_config = mqtt_config
        .with_session_name(uniquify!("test_client"))
        .with_subscriptions(topic.try_into().unwrap());
    let mut con = Connection::new(&mqtt_config).await.unwrap();

    // Any messages published on that topic ...
    broker.publish(topic, "msg 1").await.unwrap();
    broker.publish(topic, "msg 2").await.unwrap();
    broker.publish(topic, "msg 3").await.unwrap();

    // ... must be received by the client
    assert_eq!(
        MaybeMessage::Next(message(topic, "msg 1")),
        next_message(&mut con.received).await
    );
    assert_eq!(
        MaybeMessage::Next(message(topic, "msg 2")),
        next_message(&mut con.received).await
    );
    assert_eq!(
        MaybeMessage::Next(message(topic, "msg 3")),
        next_message(&mut con.received).await
    );
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum MaybeMessage {
    Next(MqttMessage),
    Eos,
    Timeout,
}

fn message(t: &str, p: &str) -> MqttMessage {
    let topic = Topic::new(t).expect("a valid topic");
    let payload = p.as_bytes();
    MqttMessage::new(&topic, payload)
}

async fn next_message(received: &mut SubChannelReceiver) -> MaybeMessage {
    match tokio::time::timeout(TIMEOUT, received.next()).await {
        Ok(Some(msg)) => MaybeMessage::Next(msg),
        Ok(None) => MaybeMessage::Eos,
        Err(_elapsed) => MaybeMessage::Timeout,
    }
}

#[tokio::test]
async fn subscribing_to_many_topics() {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);

    // A client can subscribe to many topics
    let topics = vec![
        "many_topics/a/first/topic",
        "many_topics/a/second/topic",
        "many_topics/a/+/pattern", // one can use + pattern
        "many_topics/any/#",       // one can use # pattern
    ]
    .try_into()
    .expect("a list of topic filters");

    let mqtt_config = mqtt_config
        .with_session_name(uniquify!("client_subscribing_to_many_topics"))
        .with_subscriptions(topics);
    let con = Connection::new(&mqtt_config).await.unwrap();

    // The messages for these topics will all be received on the same message stream
    let mut messages = con.received;

    // A message published on any of the subscribed topics must be received
    for (topic, payload) in vec![
        ("many_topics/a/first/topic", "a first message"),
        ("many_topics/a/second/topic", "a second message"),
        ("many_topics/a/plus/pattern", "a third message"),
        ("many_topics/any/sub/topic", "a fourth message"),
    ]
    .into_iter()
    {
        broker.publish(topic, payload).await.unwrap();
        assert_eq!(
            MaybeMessage::Next(message(topic, payload)),
            next_message(&mut messages).await
        );
    }

    // No message should be received from un-subscribed topics
    for (topic, payload) in vec![
        ("many_topics/a/third/topic", "unrelated message"),
        ("many_topics/unrelated/topic", "unrelated message"),
    ]
    .into_iter()
    {
        broker.publish(topic, payload).await.unwrap();
        assert_eq!(MaybeMessage::Timeout, next_message(&mut messages).await);
    }
}

#[tokio::test]
async fn publishing_messages() -> Result<(), anyhow::Error> {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);

    let topic = uniquify!("foo/topic");
    let mut all_messages = broker.messages_published_on(topic).await;

    // A client that wish only publish messages doesn't have to subscribe to any topics
    let mqtt_config = mqtt_config.with_session_name(uniquify!("publishing_messages"));
    let mut con = Connection::new(&mqtt_config).await?;

    // Then all messages produced on the `con.published` channel
    con.published.send(message(topic, "foo payload")).await?;
    con.published
        .send(message(topic, "again a foo payload"))
        .await?;
    con.published.send(message(topic, "bar payload")).await?;

    // ... must be actually published
    mqtt_tests::assert_received(
        &mut all_messages,
        TIMEOUT,
        vec!["foo payload", "again a foo payload", "bar payload"],
    )
    .await;

    Ok(())
}

#[tokio::test]
async fn implementing_a_message_mapper() -> Result<(), anyhow::Error> {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);

    // and an MQTT connection with input and output topics
    let in_topic = uniquify!("mapper/input");
    let out_topic = uniquify!("mapper/output");
    let mut out_messages = broker.messages_published_on(out_topic).await;

    let mqtt_config = mqtt_config
        .with_session_name(uniquify!("mapper"))
        .with_subscriptions(in_topic.try_into().expect("a valid topic filter"));
    let con = Connection::new(&mqtt_config).await?;

    // A message mapper can be implemented as
    // * a consumer of input messages
    // * and a producer of output messages
    // * unaware of the underlying MQTT connection.
    let mut input = con.received;
    let mut output = con.published;
    tokio::spawn(async move {
        while let MaybeMessage::Next(msg) = next_message(&mut input).await {
            let req = msg.payload_str().expect("utf8 payload");
            let res = req.to_uppercase();
            let msg = message(out_topic, &res);
            if output.send(msg).await.is_err() {
                // the connection has been closed
                break;
            }
        }
    });

    // Any messages published on the input topic ...
    broker.publish(in_topic, "msg 1").await?;
    broker.publish(in_topic, "msg 2").await?;
    broker.publish(in_topic, "msg 3").await?;

    // ... is then transformed and published on the output topic.
    mqtt_tests::assert_received(&mut out_messages, TIMEOUT, vec!["MSG 1", "MSG 2", "MSG 3"]).await;

    Ok(())
}

#[tokio::test]
async fn receiving_messages_while_not_connected() -> Result<(), anyhow::Error> {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);

    // A client that connects with a well-known session name, subscribing to some topic.
    let session_name = "remember_me";
    let topic = uniquify!("my/nice/topic");
    let mqtt_config = mqtt_config
        .with_session_name(session_name)
        .with_subscriptions(topic.try_into()?);
    {
        let con = Connection::new(&mqtt_config).await?;
        con.close().await;
    }

    // Any messages published on that topic while down ...
    broker.publish(topic, "1st msg sent when down").await?;
    broker.publish(topic, "2nd msg sent when down").await?;
    broker.publish(topic, "3rd msg sent when down").await?;

    // ... will be received by the client once back with the same session name
    let mut con = Connection::new(&mqtt_config).await?;

    assert_eq!(
        MaybeMessage::Next(message(topic, "1st msg sent when down")),
        next_message(&mut con.received).await
    );
    assert_eq!(
        MaybeMessage::Next(message(topic, "2nd msg sent when down")),
        next_message(&mut con.received).await
    );
    assert_eq!(
        MaybeMessage::Next(message(topic, "3rd msg sent when down")),
        next_message(&mut con.received).await
    );

    Ok(())
}

#[tokio::test]
async fn testing_an_mqtt_client_without_mqtt() -> Result<(), anyhow::Error> {
    static OUT_TOPIC: &str = uniquify!("out/topic");
    static IN_TOPIC: &str = uniquify!("in/topic");
    // Given an mqtt client
    async fn run(mut input: impl SubChannel, mut output: impl PubChannel) {
        while let Some(msg) = input.next().await {
            let req = msg.payload_str().expect("utf8 payload");
            let res = req.to_uppercase();
            let msg = message(OUT_TOPIC, &res);
            if output.send(msg).await.is_err() {
                break;
            }
        }
        let _ = output.close().await;
    }

    // This client can be tested without any MQTT broker.
    let input = vec![
        message(IN_TOPIC, "a message"),
        message(IN_TOPIC, "another message"),
        message(IN_TOPIC, "yet another message"),
    ];
    let expected = vec![
        message(OUT_TOPIC, "A MESSAGE"),
        message(OUT_TOPIC, "ANOTHER MESSAGE"),
        message(OUT_TOPIC, "YET ANOTHER MESSAGE"),
    ];

    let input_stream = mqtt_tests::input_stream(input).await;
    let (output, output_sink) = mqtt_tests::output_stream();
    tokio::spawn(async move { run(input_stream, output_sink).await });
    assert_eq!(expected, output.collect().await);

    // This very same client can be tested with an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);
    let mut out_messages = broker.messages_published_on(OUT_TOPIC).await;

    let in_topic = IN_TOPIC.try_into().expect("a valid topic filter");
    let mqtt_config = mqtt_config
        .with_session_name("mapper under test")
        .with_subscriptions(in_topic);
    let con = Connection::new(&mqtt_config).await?;
    tokio::spawn(async move { run(con.received, con.published).await });

    broker.publish(IN_TOPIC, "msg 1, over MQTT").await?;
    broker.publish(IN_TOPIC, "msg 2, over MQTT").await?;
    broker.publish(IN_TOPIC, "msg 3, over MQTT").await?;

    mqtt_tests::assert_received(
        &mut out_messages,
        TIMEOUT,
        vec!["MSG 1, OVER MQTT", "MSG 2, OVER MQTT", "MSG 3, OVER MQTT"],
    )
    .await;

    Ok(())
}

#[tokio::test]
async fn ensure_that_all_messages_are_sent_before_disconnect() -> Result<(), anyhow::Error> {
    let broker = mqtt_tests::test_mqtt_broker();
    let topic = uniquify!("data/topic");
    let mut messages = broker.messages_published_on(topic).await;

    // An mqtt process publishing messages
    // must ensure the messages have been sent before process exit.
    let mqtt_config = Config::default().with_port(broker.port);

    let topic = Topic::new_unchecked(topic);
    let mut con = Connection::new(&mqtt_config).await.expect("a connection");

    con.published
        .send(MqttMessage::new(&topic, "datum 1"))
        .await
        .expect("message sent");
    con.published
        .send(MqttMessage::new(&topic, "datum 2"))
        .await
        .expect("message sent");
    con.published
        .send(MqttMessage::new(&topic, "datum 3"))
        .await
        .expect("message sent");

    // Wait for all the messages to be actually sent
    // before the runtime is shutdown dropping the mqtt sender loop.
    tokio::time::timeout(Duration::from_secs(5), con.close())
        .await
        .expect("MQTT channel should close");

    mqtt_tests::assert_received(
        &mut messages,
        TIMEOUT,
        vec!["datum 1", "datum 2", "datum 3"],
    )
    .await;

    Ok(())
}

#[tokio::test]
async fn ensure_that_qos0_messages_do_not_block_disconnect() -> Result<(), anyhow::Error> {
    let broker = mqtt_tests::test_mqtt_broker();
    let topic = uniquify!("data/topic");
    let mut messages = broker.messages_published_on(topic).await;

    let mqtt_config = Config::default().with_port(broker.port);

    let topic = Topic::new_unchecked(topic);
    let mut con = Connection::new(&mqtt_config).await.expect("a connection");

    // QoS 0 messages all share the packet id 0 and are never acknowledged
    for payload in ["datum 1", "datum 2", "datum 3"] {
        con.published
            .send(MqttMessage::new(&topic, payload).with_qos(QoS::AtMostOnce))
            .await
            .expect("message sent");
    }

    tokio::time::timeout(Duration::from_secs(5), con.close())
        .await
        .expect("MQTT channel should close");

    mqtt_tests::assert_received(
        &mut messages,
        TIMEOUT,
        vec!["datum 1", "datum 2", "datum 3"],
    )
    .await;

    Ok(())
}

#[tokio::test]
async fn ensure_that_last_will_message_is_delivered() -> Result<(), anyhow::Error> {
    let topic = uniquify!("test/lwp");
    let broker = mqtt_tests::test_mqtt_broker();
    // start a subscriber to capture all the messages
    let mut messages = broker.messages_published_on(topic).await;

    // An mqtt client with last will message, publishing messages
    // must ensure the messages have been sent before process exit.
    tokio::spawn(async move {
        let topic = Topic::new_unchecked(topic);
        let mqtt_config = Config::default()
            .with_port(broker.port)
            .with_last_will_message(MqttMessage {
                topic: topic.clone(),
                payload: "good bye".to_string().into(),
                qos: QoS::AtLeastOnce,
                retain: false,
            });
        let mut con = Connection::new(&mqtt_config).await.expect("a connection");

        con.published
            .send(MqttMessage::new(&topic, "hello 1"))
            .await
            .expect("message sent");

        con.published
            .send(MqttMessage::new(&topic, "hello 2"))
            .await
            .expect("message sent");

        con.published
            .send(MqttMessage::new(&topic, "hello 3"))
            .await
            .expect("message sent");

        con.close().await;
    });

    mqtt_tests::assert_received(
        &mut messages,
        Duration::from_secs(3),
        vec!["hello 1", "hello 2", "hello 3", "good bye"],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn test_retain_message_delivery() -> Result<(), anyhow::Error> {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);

    let topic = uniquify!("retained/topic");
    let mqtt_config = mqtt_config.with_subscriptions(topic.try_into()?);

    // A client that subscribes to a topic.
    let mut first_subscriber = Connection::new(&mqtt_config).await?;

    //Raise retained alarm message
    broker
        .publish_with_opts(topic, "a retained message", QoS::AtLeastOnce, true)
        .await
        .unwrap();

    //Expect the non-empty retained message to be delivered to first_subscriber
    assert_eq!(
        MaybeMessage::Next(message(topic, "a retained message")),
        next_message(&mut first_subscriber.received).await
    );

    //Clear the last raised retained message
    broker
        .publish_with_opts(
            topic,
            "", //Empty message indicates clear
            QoS::AtLeastOnce,
            true,
        )
        .await
        .unwrap();

    // Connect to the broker with the same session id
    let mut second_subscriber = Connection::new(&mqtt_config).await?;

    //Expect no messages to be delivered to this second_subscriber as the retained message is already cleared
    assert_eq!(
        MaybeMessage::Timeout,
        next_message(&mut second_subscriber.received).await
    );

    //Expect the empty retained message to be delivered to first_subscriber
    assert_eq!(
        MaybeMessage::Next(message(topic, "")),
        next_message(&mut first_subscriber.received).await
    );

    Ok(())
}

#[tokio::test]
async fn test_max_packet_size_validation() -> Result<(), anyhow::Error> {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default()
        .with_port(broker.port)
        .with_max_packet_size(4);

    // A client subscribes to a topic on connect
    let topic = uniquify!("a/test/topic");
    let mqtt_config = mqtt_config
        .with_session_name(uniquify!("test_client"))
        .with_subscriptions(topic.try_into()?);
    let mut con = Connection::new(&mqtt_config).await?;

    // Any messages published on that topic ...
    broker.publish(topic, "aa").await?;
    broker.publish(topic, "aaaaa").await?; // 5 bytes, exceeding max packet size of 4
    broker.publish(topic, "aaa").await?;

    // ... must be received by the client
    assert_eq!(
        MaybeMessage::Next(message(topic, "aa")),
        next_message(&mut con.received).await
    );
    assert_eq!(
        MaybeMessage::Next(message(topic, "aaa")),
        next_message(&mut con.received).await
    );

    Ok(())
}

#[tokio::test]
async fn dynamic_subscriptions() {
    // Given an MQTT broker
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);

    // A client subscribes to a topic on connect
    let topic = uniquify!("a/test/topic");
    let topic2 = uniquify!("a/test/topic/2");

    // Publish a retain message before any client connects
    broker
        .publish_with_opts(topic2, "msg 0", QoS::AtLeastOnce, true)
        .await
        .unwrap();

    let mqtt_config = mqtt_config.with_session_name(uniquify!("test_client"));
    let mut con = Connection::new(&mqtt_config).await.unwrap();

    assert_eq!(
        *con.subscriptions.subscriptions.lock().unwrap(),
        TopicFilter::empty()
    );
    con.subscriptions
        .subscribe_many([topic.to_owned()])
        .await
        .unwrap();

    // Assert we have added the newly subscribed topic to the list we need to
    // resubscribe to if the connection drops
    assert_eq!(
        *con.subscriptions.subscriptions.lock().unwrap(),
        TopicFilter::new_unchecked(topic)
    );

    broker
        .publish_with_opts(topic, "msg 1", QoS::AtLeastOnce, true)
        .await
        .unwrap();

    // Assert just against the payload since the retain flag may be true or
    // false depending on the ordering of the publish/subscribe messages (retain
    // flag is only set on an incoming message if the message was published
    // before we subscribe)
    assert_payload_received(&mut con, "msg 1").await;

    // Unsubscribe from one topic and subscribe to another
    con.subscriptions
        .unsubscribe_many([topic.to_owned()])
        .await
        .unwrap();
    con.subscriptions
        .subscribe_many([topic2.to_owned()])
        .await
        .unwrap();

    // Check we've updated the subscription list with both those changes
    assert_eq!(
        *con.subscriptions.subscriptions.lock().unwrap(),
        TopicFilter::new_unchecked(topic2)
    );

    // We expect now to receive the retained message that has been published before the connection created
    // on the topic2 which the connection only subscribed to now.
    assert_payload_received(&mut con, "msg 0").await;

    // Wait for the new subscription to be enacted
    broker
        .publish_with_opts(topic2, "msg 2", QoS::AtLeastOnce, true)
        .await
        .unwrap();

    assert_payload_received(&mut con, "msg 2").await;

    // At this point, we are unsubscribed from topic, and therefore we shouldn't receive the messages
    broker
        .publish_with_opts(topic, "msg 3", QoS::AtLeastOnce, true)
        .await
        .unwrap();
    broker
        .publish_with_opts(topic2, "msg 4", QoS::AtLeastOnce, true)
        .await
        .unwrap();

    assert_payload_received(&mut con, "msg 4").await;
}

async fn assert_payload_received(con: &mut Connection, payload: &'static str) {
    match next_message(&mut con.received).await {
        MaybeMessage::Next(msg) => assert_eq!(msg.payload.as_str().unwrap(), payload),
        not_msg => panic!("Expected message to be received, got {not_msg:?}"),
    }
}

#[tokio::test]
async fn connections_from_cloned_configs_are_independent() -> Result<(), anyhow::Error> {
    // This test arose from an issue with dynamic subscriptions where
    // subscriptions were shared between different MQTT channel instances
    let broker = mqtt_tests::test_mqtt_broker();
    let mqtt_config = Config::default().with_port(broker.port);
    let mqtt_config_cloned = mqtt_config.clone();

    let topic = uniquify!("a/test/topic");
    let other_topic = uniquify!("different/test/topic");
    let mqtt_config = mqtt_config.with_subscriptions(TopicFilter::new_unchecked(topic));
    let mqtt_config_cloned =
        mqtt_config_cloned.with_subscriptions(TopicFilter::new_unchecked(other_topic));

    let mut con = Connection::new(&mqtt_config).await?;
    let mut other_con = Connection::new(&mqtt_config_cloned).await?;

    // Any messages published on that topic ...
    broker.publish(topic, "original topic message").await?;
    broker.publish(other_topic, "other topic message").await?;

    // ... must be received by the client
    assert_eq!(
        MaybeMessage::Next(message(topic, "original topic message")),
        next_message(&mut con.received).await
    );
    assert_eq!(
        MaybeMessage::Next(message(other_topic, "other topic message")),
        next_message(&mut other_con.received).await
    );

    assert!(
        timeout(Duration::from_millis(200), next_message(&mut con.received))
            .await
            .is_err()
    );
    assert!(timeout(
        Duration::from_millis(200),
        next_message(&mut other_con.received)
    )
    .await
    .is_err());

    Ok(())
}

#[tokio::test]
async fn connection_can_be_closed_after_last_will_published() -> Result<(), anyhow::Error> {
    // This test arose from an issue with dynamic subscriptions where
    // subscriptions were shared between different MQTT channel instances
    let broker = mqtt_tests::test_mqtt_broker();
    let last_will_topic = uniquify!("last/will");

    let mqtt_config = Config::default()
        .with_port(broker.port)
        .with_last_will_message(MqttMessage {
            topic: Topic::new_unchecked(last_will_topic),
            payload: "test".to_owned().into(),
            qos: QoS::AtLeastOnce,
            retain: true,
        });

    let con = Connection::new(&mqtt_config).await?;

    timeout(Duration::from_secs(1), con.close())
        .await
        .expect("Connection did not close");

    Ok(())
}

#[tokio::test]
async fn connection_times_out_when_broker_is_unavailable() {
    // Unresolvable host: retries would hang forever without a connection timeout.
    let mqtt_config = Config::default()
        .with_host("invalid.invalid")
        .with_port(1883)
        .with_session_name(uniquify!("timeout_client"))
        .with_connection_timeout(Duration::from_millis(500));

    let started = std::time::Instant::now();
    let result = Connection::new(&mqtt_config).await;
    let elapsed = started.elapsed();

    match result {
        Err(MqttError::ConnectionTimeout { .. }) => {}
        Ok(_) => panic!("expected ConnectionTimeout, but connection succeeded"),
        Err(err) => panic!("expected ConnectionTimeout, got error: {err}"),
    }
    // Should fail fast well under the historical infinite-retry behaviour.
    assert!(
        elapsed < Duration::from_secs(5),
        "connection timeout took too long: {elapsed:?}"
    );
}

#[test]
fn zero_connection_timeout_disables_timeout() {
    let config = Config::default().with_connection_timeout(Duration::ZERO);
    assert_eq!(config.connection_timeout, None);

    let config = Config::default().with_connection_timeout(None);
    assert_eq!(config.connection_timeout, None);

    let config = Config::default().with_connection_timeout(Duration::from_secs(10));
    assert_eq!(config.connection_timeout, Some(Duration::from_secs(10)));
}

#[rstest::rstest]
#[case::qos0_qos1(QoS::AtMostOnce, QoS::AtLeastOnce)]
#[case::qos1_qos1(QoS::AtLeastOnce, QoS::AtLeastOnce)]
#[case::qos2_qos1(QoS::ExactlyOnce, QoS::AtLeastOnce)]
#[case::qos0_qos2(QoS::AtMostOnce, QoS::ExactlyOnce)]
#[case::qos1_qos2(QoS::AtLeastOnce, QoS::ExactlyOnce)]
#[case::qos2_qos2(QoS::ExactlyOnce, QoS::ExactlyOnce)]
#[tokio::test]
async fn pub_sub_with_specific_qos(#[case] pub_qos: QoS, #[case] sub_qos: QoS) {
    let broker = mqtt_tests::test_mqtt_broker();
    let topic = format!("{pub_qos:?}_{sub_qos:?}_{}", uniquify!("a/test/topic"));
    let mqtt_config = Config::default()
        .with_port(broker.port)
        .with_subscriptions(TopicFilter::with_qos(&topic, sub_qos).unwrap());

    let mut con = Connection::new(&mqtt_config).await.unwrap();

    // Whatever the QoS used to publish a message
    let pub_topic = topic.clone();
    tokio::spawn(async move {
        broker
            .publish_with_opts(&pub_topic, "msg", pub_qos, false)
            .await
            .unwrap()
    });

    // That message is expected to be received with a QoS not higher than the QoS of the subscription
    // With mosquitto:
    let _expected_qos = if pub_qos <= sub_qos { pub_qos } else { sub_qos };
    // With rumqttd:
    let expected_qos = sub_qos;

    assert_eq!(
        MaybeMessage::Next(message(&topic, "msg").with_qos(expected_qos)),
        next_message(&mut con.received).await
    );
}

#[rstest::rstest]
#[case::qos_1(QoS::AtLeastOnce)]
#[case::qos_2(QoS::ExactlyOnce)]
#[tokio::test]
async fn messages_not_consumed_are_received_again_by_the_next_connection(#[case] qos: QoS) {
    let broker = mqtt_tests::test_mqtt_broker();
    let topic = format!("{qos:?}_{}", uniquify!("a/test/topic"));
    let session_name = format!("{qos:?}_{}", uniquify!("test_client"));
    let mqtt_config = Config::default()
        .with_port(broker.port)
        .with_session_name(session_name)
        .with_subscriptions(TopicFilter::with_qos(&topic, qos).unwrap());

    // Two messages are received, but only the first one is consumed
    let mut con = Connection::new(&mqtt_config).await.unwrap();
    broker.publish(&topic, "msg 1").await.unwrap();
    broker.publish(&topic, "msg 2").await.unwrap();
    assert_eq!(
        MaybeMessage::Next(message(&topic, "msg 1").with_qos(qos)),
        next_message(&mut con.received).await
    );

    // Disconnect and reconnect, meantime a 3rd message has been published
    con.close().await;
    broker.publish(&topic, "msg 3").await.unwrap();
    let mut con = Connection::new(&mqtt_config).await.unwrap();

    // The second message has not been acknowledged, so the broker sends it again
    assert_eq!(
        MaybeMessage::Next(message(&topic, "msg 2").with_qos(qos)),
        next_message(&mut con.received).await
    );

    // The 3rd message can be consumed then
    assert_eq!(
        MaybeMessage::Next(message(&topic, "msg 3").with_qos(qos)),
        next_message(&mut con.received).await
    );
}

#[tokio::test]
async fn a_full_queue_still_lets_the_connection_publish_and_close() {
    let broker = mqtt_tests::test_mqtt_broker();
    let input_topic = uniquify!("an/input/topic");
    let output_topic = uniquify!("an/output/topic");
    let session_name = uniquify!("test_client");
    let queue_capacity = 10;
    let mqtt_config = Config::default()
        .with_port(broker.port)
        .with_session_name(session_name)
        .with_queue_capacity(queue_capacity)
        .with_subscriptions(TopicFilter::with_qos(input_topic, QoS::AtLeastOnce).unwrap());
    let mut con = Connection::new(&mqtt_config).await.unwrap();
    let peer_config = Config::default()
        .with_port(broker.port)
        .with_subscriptions(TopicFilter::with_qos(output_topic, QoS::AtLeastOnce).unwrap());
    let mut peer = Connection::new(&peer_config).await.unwrap();

    // Many messages are received but not consumed, filling the input queue
    for i in 0..(queue_capacity * 2) {
        broker
            .publish(input_topic, &format!("msg {i}"))
            .await
            .unwrap();
    }

    // The connection can publish messages, despite not consuming messages
    con.published
        .send(message(output_topic, "hello peer"))
        .await
        .unwrap();
    assert_eq!(
        MaybeMessage::Next(message(output_topic, "hello peer")),
        next_message(&mut peer.received).await
    );

    // The connection can disconnect, despite not consuming messages
    con.close().await;

    // When the connection is re-established
    // all the messages are re-received ready to be consumed
    let mut con = Connection::new(&mqtt_config).await.unwrap();
    for i in 0..(queue_capacity * 2) {
        let expected_payload = format!("msg {i}");
        assert_eq!(
            MaybeMessage::Next(message(input_topic, &expected_payload)),
            next_message(&mut con.received).await
        );
    }
}

#[tokio::test]
async fn oversized_messages_are_discarded() {
    let broker = mqtt_tests::test_mqtt_broker();
    let topic = uniquify!("a/test/topic");
    let payload = "0123456789";
    let oversize_payload = "01234567890123456789";
    let max_packet_size = payload.len();
    let mqtt_config = Config::default()
        .with_port(broker.port)
        .with_max_packet_size(max_packet_size)
        .with_subscriptions(TopicFilter::with_qos(topic, QoS::AtLeastOnce).unwrap());
    let mut con = Connection::new(&mqtt_config).await.unwrap();

    // Oversized messages are discarded
    broker.publish(topic, oversize_payload).await.unwrap();
    assert_eq!(MaybeMessage::Timeout, next_message(&mut con.received).await);

    // Without blocking regular messages
    broker.publish(topic, payload).await.unwrap();
    assert_eq!(
        MaybeMessage::Next(message(topic, payload)),
        next_message(&mut con.received).await
    );
}

#[tokio::test]
async fn oversized_messages_are_acknowledged() {
    let broker = mqtt_tests::test_mqtt_broker();
    let topic = uniquify!("a/test/topic");
    let session_name = uniquify!("test-client");
    let payload = "0123456789";
    let oversized_payload = "01234567890123456789";
    let max_packet_size = payload.len();
    let mqtt_config = Config::default()
        .with_port(broker.port)
        .with_session_name(session_name)
        .with_max_packet_size(max_packet_size)
        .with_subscriptions(TopicFilter::with_qos(topic, QoS::AtLeastOnce).unwrap());
    let mut con = Connection::new(&mqtt_config).await.unwrap();

    // Oversized messages are discarded
    broker.publish(topic, oversized_payload).await.unwrap();
    assert_eq!(MaybeMessage::Timeout, next_message(&mut con.received).await);
    con.close().await;

    // To check that the oversized message has been properly acknowledged.
    // - we publish a witness message
    // - and reconnect with the same session name
    // - using a max packet size large enough to accept the previously oversized payload.
    broker.publish(topic, payload).await.unwrap();
    let mqtt_config = mqtt_config.with_max_packet_size(oversized_payload.len() * 2);
    let mut con = Connection::new(&mqtt_config).await.unwrap();

    // Only the witness message should be received then
    assert_eq!(
        MaybeMessage::Next(message(topic, payload)),
        next_message(&mut con.received).await
    );
    assert_eq!(MaybeMessage::Timeout, next_message(&mut con.received).await);
}

#[tokio::test]
async fn resubscribes_after_reconnect_when_a_subscription_was_not_acknowledged() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (mut broker, con) = connect_with_session(&listener).await;

    // The broker goes down after receiving the SUBSCRIBE, but before sending a SubAck
    let topic = "a/new/topic";
    timeout(
        FAKE_BROKER_TIMEOUT,
        con.subscriptions.subscribe_many([topic.to_owned()]),
    )
    .await
    .expect("subscription request to be queued")
    .unwrap();
    let subscribe = broker.next_subscribe().await.unwrap();
    assert_eq!(topics_of(&subscribe), [topic]);
    drop(broker);

    // On restart, the broker has kept the session, but not the lost subscription
    let mut broker = FakeBroker::accept(&listener).await;
    broker.connack(true).await;
    let subscribe = broker.next_subscribe().await.unwrap();
    assert_eq!(topics_of(&subscribe), [topic]);
}

#[tokio::test]
async fn resubscribes_after_reconnect_when_the_broker_kept_the_session() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (mut broker, con) = connect_with_session(&listener).await;

    let topic = "a/new/topic";
    timeout(
        FAKE_BROKER_TIMEOUT,
        con.subscriptions.subscribe_many([topic.to_owned()]),
    )
    .await
    .expect("subscription request to be queued")
    .unwrap();
    let subscribe = broker.next_subscribe().await.unwrap();
    broker.suback(&subscribe).await;
    drop(broker);

    // A broker that crashed restores its session from its last save, which can
    // be older than the SubAck
    let mut broker = FakeBroker::accept(&listener).await;
    broker.connack(true).await;
    let subscribe = broker.next_subscribe().await.unwrap();
    assert_eq!(topics_of(&subscribe), [topic]);
}

#[tokio::test]
async fn resubscribes_and_sends_initial_message_after_reconnect_with_a_full_queue() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let topic = "a/topic";
    let mqtt_config = Config::default()
        .with_port(port)
        .with_session_name(uniquify!("test-client"))
        .with_queue_capacity(2)
        .with_subscriptions(topic.try_into().unwrap())
        .with_initial_message(|| MqttMessage::new(&Topic::new_unchecked("init"), "up"));

    let connection = tokio::spawn(async move { Connection::new(&mqtt_config).await });
    let mut broker = FakeBroker::accept(&listener).await;
    broker.connack(false).await;
    let subscribe = broker.next_subscribe().await.unwrap();
    broker.suback(&subscribe).await;
    let mut con = timeout(FAKE_BROKER_TIMEOUT, connection)
        .await
        .expect("connection to be established")
        .unwrap()
        .unwrap();
    drop(broker);

    // While the broker is down, these publishes fill the client's request queue
    let out = Topic::new_unchecked("out");
    for i in 0..50 {
        timeout(
            FAKE_BROKER_TIMEOUT,
            con.published.send(MqttMessage::new(&out, format!("{i}"))),
        )
        .await
        .expect("message to be queued")
        .unwrap();
    }

    let mut broker = FakeBroker::accept(&listener).await;
    broker.connack(true).await;
    let subscribe = broker.next_subscribe().await.unwrap();
    assert_eq!(topics_of(&subscribe), [topic]);
    let initial_message = broker
        .next_matching(|packet| match packet {
            rumqttc::Packet::Publish(publish) if publish.topic == "init" => Some(publish),
            _ => None,
        })
        .await;
    assert!(initial_message.is_some(), "Initial message was not sent");
}

#[tokio::test]
async fn connection_without_session_or_subscriptions_survives_reconnects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mqtt_config = Config::default().with_port(port).with_no_session();

    let connection = tokio::spawn(async move { Connection::new(&mqtt_config).await });
    let mut broker = FakeBroker::accept(&listener).await;
    broker.connack(false).await;
    let mut con = timeout(FAKE_BROKER_TIMEOUT, connection)
        .await
        .expect("connection to be established")
        .unwrap()
        .unwrap();

    for _ in 0..2 {
        drop(broker);
        broker = FakeBroker::accept(&listener).await;
        broker.connack(false).await;
    }
    let topic = Topic::new_unchecked("a/topic");
    timeout(
        FAKE_BROKER_TIMEOUT,
        con.published
            .send(MqttMessage::new(&topic, "after reconnect")),
    )
    .await
    .expect("message to be queued")
    .unwrap();
    let publish = broker.next_publish().await.unwrap();
    assert_eq!(publish.topic, topic.name);
}

async fn connect_with_session(listener: &tokio::net::TcpListener) -> (FakeBroker, Connection) {
    let port = listener.local_addr().unwrap().port();
    let mqtt_config = Config::default()
        .with_port(port)
        .with_session_name(uniquify!("test-client"));
    let connection = tokio::spawn(async move { Connection::new(&mqtt_config).await });
    let mut broker = FakeBroker::accept(listener).await;
    broker.connack(false).await;
    let con = timeout(FAKE_BROKER_TIMEOUT, connection)
        .await
        .expect("connection to be established")
        .unwrap()
        .unwrap();
    (broker, con)
}

fn topics_of(subscribe: &rumqttc::Subscribe) -> Vec<&str> {
    subscribe.filters.iter().map(|f| f.path.as_str()).collect()
}

const FAKE_BROKER_TIMEOUT: Duration = Duration::from_secs(5);

struct FakeBroker {
    stream: tokio::net::TcpStream,
    buffer: bytes::BytesMut,
}

impl FakeBroker {
    async fn accept(listener: &tokio::net::TcpListener) -> Self {
        let (stream, _) = timeout(FAKE_BROKER_TIMEOUT, listener.accept())
            .await
            .expect("client to connect")
            .unwrap();
        let mut broker = FakeBroker {
            stream,
            buffer: bytes::BytesMut::new(),
        };
        let connect = timeout(FAKE_BROKER_TIMEOUT, broker.next_packet()).await;
        assert_matches!(connect, Ok(Some(rumqttc::Packet::Connect(..))));
        broker
    }

    async fn connack(&mut self, session_present: bool) {
        let mut out = bytes::BytesMut::new();
        rumqttc::ConnAck::new(rumqttc::ConnectReturnCode::Success, session_present)
            .write(&mut out)
            .unwrap();
        self.send(out).await;
    }

    async fn suback(&mut self, subscribe: &rumqttc::Subscribe) {
        let granted = subscribe
            .filters
            .iter()
            .map(|f| rumqttc::SubscribeReasonCode::Success(f.qos))
            .collect();
        let mut out = bytes::BytesMut::new();
        rumqttc::SubAck::new(subscribe.pkid, granted)
            .write(&mut out)
            .unwrap();
        self.send(out).await;
    }

    async fn send(&mut self, packet: bytes::BytesMut) {
        use tokio::io::AsyncWriteExt;
        timeout(FAKE_BROKER_TIMEOUT, self.stream.write_all(&packet))
            .await
            .expect("client to read the packet")
            .unwrap();
    }

    async fn next_subscribe(&mut self) -> Option<rumqttc::Subscribe> {
        self.next_matching(|packet| match packet {
            rumqttc::Packet::Subscribe(subscribe) => Some(subscribe),
            _ => None,
        })
        .await
    }

    async fn next_publish(&mut self) -> Option<rumqttc::Publish> {
        self.next_matching(|packet| match packet {
            rumqttc::Packet::Publish(publish) => Some(publish),
            _ => None,
        })
        .await
    }

    // Skips packets until `f` returns `Some`, giving up after FAKE_BROKER_TIMEOUT
    async fn next_matching<T>(
        &mut self,
        mut f: impl FnMut(rumqttc::Packet) -> Option<T>,
    ) -> Option<T> {
        let receive = async {
            loop {
                if let Some(matched) = f(self.next_packet().await?) {
                    return Some(matched);
                }
            }
        };
        timeout(FAKE_BROKER_TIMEOUT, receive).await.ok().flatten()
    }

    async fn next_packet(&mut self) -> Option<rumqttc::Packet> {
        use tokio::io::AsyncReadExt;
        loop {
            match rumqttc::Packet::read(&mut self.buffer, 1024 * 1024) {
                Ok(packet) => return Some(packet),
                Err(rumqttc::Error::InsufficientBytes(_)) => {
                    if self.stream.read_buf(&mut self.buffer).await.ok()? == 0 {
                        return None;
                    }
                }
                Err(err) => panic!("Invalid MQTT packet: {err}"),
            }
        }
    }
}
