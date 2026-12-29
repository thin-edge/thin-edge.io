use crate::Config;
use crate::MqttError;
use crate::MqttMessage;
use crate::SubChannelReceiver;
use crate::SubChannelSender;
use crate::TopicFilter;
use futures::channel::mpsc;
use futures::channel::oneshot;
use futures::SinkExt;
use futures::StreamExt;
use rumqttc::AsyncClient;
use rumqttc::Event;
use rumqttc::EventLoop;
use rumqttc::Outgoing;
use rumqttc::Packet;
use rumqttc::Request;
use rumqttc::SubscribeFilter;
use std::collections::HashSet;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::Semaphore;
use tokio::time::sleep;
use tracing::error;
use tracing::info;
use tracing::warn;
use tracing::Instrument;

/// A connection to some MQTT server
pub struct Connection {
    /// The channel of the input messages received by this connection.
    pub received: SubChannelReceiver,

    /// The channel of the output messages to be published on this connection.
    pub published: mpsc::UnboundedSender<MqttMessage>,

    /// The channel of the error messages received by this connection.
    pub errors: mpsc::UnboundedReceiver<MqttError>,

    /// A channel to notify that all the published messages have been actually published.
    pub pub_done: oneshot::Receiver<()>,

    pub subscriptions: SubscriberHandle,
}

#[derive(Clone)]
/// A client for changing the subscribed topics
pub struct SubscriberHandle {
    client: AsyncClient,
    pub(crate) subscriptions: Arc<Mutex<TopicFilter>>,
}

impl SubscriberHandle {
    pub fn new(client: AsyncClient, subscriptions: Arc<Mutex<TopicFilter>>) -> Self {
        Self {
            client,
            subscriptions,
        }
    }
}

#[async_trait::async_trait]
pub trait SubscriberOps {
    async fn subscribe_many(
        &self,
        topics: impl IntoIterator<Item = String> + Send,
    ) -> Result<(), MqttError>;
    async fn unsubscribe_many(
        &self,
        topics: impl IntoIterator<Item = String> + Send,
    ) -> Result<(), MqttError>;
}

#[async_trait::async_trait]
impl SubscriberOps for SubscriberHandle {
    async fn subscribe_many(
        &self,
        topics: impl IntoIterator<Item = String> + Send,
    ) -> Result<(), MqttError> {
        let topics = topics.into_iter().collect::<Vec<_>>();
        {
            let mut subs = self.subscriptions.lock().unwrap();
            for topic in &topics {
                subs.try_add(topic)?;
            }
        }
        self.client
            .subscribe_many(topics.into_iter().map(|path| SubscribeFilter {
                path,
                qos: rumqttc::QoS::AtLeastOnce,
            }))
            .await?;
        Ok(())
    }

    async fn unsubscribe_many(
        &self,
        topics: impl IntoIterator<Item = String> + Send,
    ) -> Result<(), MqttError> {
        let topics = topics.into_iter().collect::<Vec<_>>();
        {
            let mut subs = self.subscriptions.lock().unwrap();
            for topic in &topics {
                subs.remove(topic);
            }
        }
        for topic in topics {
            self.client.unsubscribe(topic).await?;
        }
        Ok(())
    }
}

impl Connection {
    /// Establish a connection to the MQTT broker defined by the given `config`.
    ///
    /// This connection is associated to an MQTT session with the given `name` and `subscription`.
    ///
    /// Reusing the same session name on each connection allows a client
    /// to have its subscription persisted by the broker
    /// so messages sent while the client is disconnected are received on re-connection.
    ///
    /// The connection will only receive messages published on the subscription topics.
    ///
    /// ```no_run
    /// # use mqtt_channel::{Config, Connection, Topic, MqttError};
    /// # use std::convert::TryInto;
    ///
    /// # #[tokio::main]
    /// # async fn connect() -> Result<Connection, MqttError> {
    ///     // A client can subscribe to many topics
    ///     let topics = vec![
    ///         "/a/first/topic",
    ///         "/a/second/topic",
    ///         "/a/+/pattern", // one can use + pattern
    ///         "/any/#",       // one can use # pattern
    ///     ]
    ///     .try_into()
    ///     .expect("a list of topic filters");
    ///
    ///     let config = Config::default().with_session_name("test").with_subscriptions(topics);
    ///
    ///     Connection::new(&config).await
    /// # }
    pub async fn new(config: &Config) -> Result<Connection, MqttError> {
        let (published_sender, published_receiver) = mpsc::unbounded();
        let (error_sender, error_receiver) = mpsc::unbounded();
        let (pub_done_sender, pub_done_receiver) = oneshot::channel();
        let subscriptions = Arc::new(Mutex::new(config.subscriptions.clone()));
        let (received_receiver, mqtt_client, event_loop) =
            Connection::open(config, error_sender.clone(), subscriptions.clone()).await?;
        let received_sender = received_receiver.sender();
        let permits = Arc::new(Semaphore::new(1));
        let permit = permits.clone().acquire_owned().await.unwrap();
        let pub_count = Arc::new(AtomicUsize::new(0));
        tokio::spawn(
            Connection::receiver_loop(
                mqtt_client.clone(),
                config.clone(),
                event_loop,
                received_sender,
                error_sender.clone(),
                pub_done_sender,
                permits,
                pub_count.clone(),
                subscriptions.clone(),
            )
            .instrument(tracing::Span::current()),
        );
        tokio::spawn(
            Connection::sender_loop(
                mqtt_client.clone(),
                published_receiver,
                error_sender,
                config.last_will_message.clone(),
                permit,
                pub_count,
            )
            .instrument(tracing::Span::current()),
        );

        Ok(Connection {
            received: received_receiver,
            published: published_sender,
            errors: error_receiver,
            pub_done: pub_done_receiver,
            subscriptions: SubscriberHandle::new(mqtt_client, subscriptions),
        })
    }

    pub async fn close(self) {
        self.published.close_channel();
        let _ = self.pub_done.await;
    }

    async fn open(
        config: &Config,
        mut error_sender: mpsc::UnboundedSender<MqttError>,
        subscriptions: Arc<Mutex<TopicFilter>>,
    ) -> Result<(SubChannelReceiver, AsyncClient, EventLoop), MqttError> {
        const INSECURE_MQTT_PORT: u16 = 1883;
        const SECURE_MQTT_PORT: u16 = 8883;

        if config.broker.port == INSECURE_MQTT_PORT && config.broker.is_using_tls() {
            warn!(target: "MQTT", "Connecting on port 1883 for insecure MQTT using a TLS connection");
        }
        if config.broker.port == SECURE_MQTT_PORT && !config.broker.is_using_tls() {
            warn!(target: "MQTT", "Connecting on port 8883 for secure MQTT without a CA file");
        }

        let mut mqtt_options = config.rumqttc_options()?;
        mqtt_options.set_manual_acks(true);

        let (mqtt_client, mut event_loop) = AsyncClient::new(mqtt_options, config.queue_capacity);
        let message_receiver = SubChannelReceiver::new(mqtt_client.clone())
            .with_max_inflight(config.queue_capacity)
            .with_max_packet_size(config.max_packet_size);
        let message_sender = message_receiver.sender();

        info!(target: "MQTT",
            "Connecting to broker: host={}:{}, session_name={:?}",
            config.broker.host, config.broker.port, config.session_name
        );

        // None / zero means retry forever (historical behaviour).
        let connection_timeout = config.connection_timeout.filter(|d| !d.is_zero());
        let started_at = tokio::time::Instant::now();

        loop {
            if let Some(timeout) = connection_timeout {
                if started_at.elapsed() >= timeout {
                    return Err(MqttError::ConnectionTimeout { timeout });
                }
            }

            let poll_result = if let Some(timeout) = connection_timeout {
                let remaining = timeout.saturating_sub(started_at.elapsed());
                match tokio::time::timeout(remaining, event_loop.poll()).await {
                    Ok(result) => result,
                    Err(_) => return Err(MqttError::ConnectionTimeout { timeout }),
                }
            } else {
                event_loop.poll().await
            };

            match poll_result {
                Ok(Event::Incoming(Packet::ConnAck(ack))) => {
                    if let Some(err) = MqttError::maybe_connection_error(&ack) {
                        return Err(err);
                    };
                    info!(target: "MQTT", "Connection established");

                    let subscriptions = subscriptions.lock().unwrap().filters();

                    // Need check here otherwise it will hang waiting for a SubAck, and none will come when there is no subscription.
                    if subscriptions.is_empty() {
                        break;
                    }

                    Connection::subscribe_to_topics(&mqtt_client, subscriptions).await?
                }

                Ok(Event::Incoming(Packet::SubAck(ack))) => {
                    if let Some(err) = MqttError::maybe_subscription_error(&ack) {
                        return Err(err);
                    };
                    break;
                }

                Ok(Event::Incoming(Packet::Publish(msg))) => {
                    // Messages can be received before a sub ack
                    message_sender.send(msg).await;
                }

                Err(err) => {
                    error!(target: "MQTT",
                        "Failed to connect to broker at '{host}:{port}': {err}",
                        host = config.broker.host,
                        port = config.broker.port
                    );

                    // Errors on send are ignored: it just means the client has closed the receiving channel.
                    let _ = error_sender.send(err.into()).await;

                    if let Some(timeout) = connection_timeout {
                        let remaining = timeout.saturating_sub(started_at.elapsed());
                        if remaining.is_zero() {
                            return Err(MqttError::ConnectionTimeout { timeout });
                        }
                        // Do not sleep past the connection deadline.
                        sleep(remaining.min(Duration::from_secs(1))).await;
                    } else {
                        Connection::do_pause().await;
                    }
                }
                _ => (),
            }
        }

        Ok((message_receiver, mqtt_client, event_loop))
    }

    #[allow(clippy::too_many_arguments)]
    async fn receiver_loop(
        mqtt_client: AsyncClient,
        config: Config,
        mut event_loop: EventLoop,
        message_sender: SubChannelSender,
        mut error_sender: mpsc::UnboundedSender<MqttError>,
        done: oneshot::Sender<()>,
        permits: Arc<Semaphore>,
        pub_count: Arc<AtomicUsize>,
        subscriptions: Arc<Mutex<TopicFilter>>,
    ) -> Result<(), MqttError> {
        let mut triggered_disconnect = false;
        let mut disconnect_permit = None;
        let mut awaiting_ack = HashSet::new();
        let mut awaiting_rel = HashSet::new();

        loop {
            // Check if we are ready to disconnect. Due to ownership of the
            // event loop, this needs to be done before we call
            // `event_loop.poll()`
            let remaining_events_empty =
                // Are there any queued publishes?
                pub_count.load(Ordering::SeqCst) == 0 &&
                // And are any published messages awaiting acknowledgement?
                event_loop.state.inflight() == 0 &&
                // And are any received QoS2 messages awaiting PubRel
                awaiting_rel.is_empty();
            if disconnect_permit.is_some() && !triggered_disconnect && remaining_events_empty {
                // `sender_loop` is not running and we have no remaining
                // publishes to process
                let client = mqtt_client.clone();
                tokio::spawn(
                    async move { client.disconnect().await }.instrument(tracing::Span::current()),
                );
                triggered_disconnect = true;
            }

            let event = tokio::select! {
                // If there is an event, we need to process that first
                // Otherwise we risk shutting down early
                // e.g. a `Publish` request from the sender is not "inflight"
                // but will immediately be returned by `event_loop.poll()`
                biased;

                event = event_loop.poll() => event,
                permit = permits.clone().acquire_owned() => {
                    // The `sender_loop` has now concluded
                    disconnect_permit = Some(permit.unwrap());
                    continue;
                }
            };

            match event {
                Ok(Event::Incoming(Packet::Publish(msg))) => {
                    message_sender.send(msg).await;
                }

                Ok(Event::Incoming(Packet::ConnAck(ack))) => {
                    if let Some(err) = MqttError::maybe_connection_error(&ack) {
                        error!(target: "MQTT", "Connection Error {err}");
                    } else {
                        info!(target: "MQTT", "Connection re-established");
                        // Queue these requests on `event_loop.pending` rather than through
                        // `mqtt_client`. The client's request queue is bounded, and only
                        // `event_loop.poll()` in this loop takes requests out of it, so waiting
                        // here for space in a queue that filled while the broker was down would
                        // block forever. `poll()` sends `pending` before reading the queue.
                        if let Some(ref imsg_fn) = config.initial_message {
                            let message = imsg_fn.new_init_message();
                            let mut publish = rumqttc::Publish::new(
                                message.topic.name.clone(),
                                message.qos,
                                message.payload_bytes(),
                            );
                            publish.retain = message.retain;
                            event_loop.pending.push_back(Request::Publish(publish));
                        }

                        // Re-subscribe even when the broker kept our session. The session
                        // can lack a subscription: rumqttc drops a SUBSCRIBE that was not
                        // acknowledged before the connection dropped, and a broker that
                        // crashed restores the session from its last save. Re-subscribing
                        // makes the broker resend the matching retained messages, as it does
                        // on the first connection.
                        let subscriptions = subscriptions.lock().unwrap().filters();
                        // rumqttc rejects a SUBSCRIBE with no topics
                        if !subscriptions.is_empty() {
                            // Subscribe before sending the queued publishes, so that fewer
                            // messages are missed
                            event_loop.pending.push_front(Request::Subscribe(
                                rumqttc::Subscribe::new_many(subscriptions),
                            ));
                        }
                    }
                }

                Ok(Event::Incoming(Packet::Disconnect))
                | Ok(Event::Outgoing(Outgoing::Disconnect)) => {
                    message_sender.clear().await;
                    break;
                }

                Ok(Event::Outgoing(Outgoing::Publish(p))) => {
                    // QoS 0 messages all share the packet id 0 and are never
                    // acknowledged, so they must not be tracked as awaiting one.
                    if p == 0 || !awaiting_ack.contains(&p) {
                        pub_count.fetch_sub(1, Ordering::SeqCst);
                    }
                    if p != 0 {
                        awaiting_ack.insert(p);
                    }
                }

                Ok(Event::Incoming(Packet::PubAck(p))) => {
                    awaiting_ack.remove(&p.pkid);
                }

                Ok(Event::Incoming(Packet::PubComp(p))) => {
                    awaiting_ack.remove(&p.pkid);
                }

                Ok(Event::Outgoing(Outgoing::PubRec(pkid))) => {
                    awaiting_rel.insert(pkid);
                }

                Ok(Event::Incoming(Packet::PubRel(p))) => {
                    awaiting_rel.remove(&p.pkid);
                }

                Err(err) => {
                    error!(target: "MQTT", "Connection error: {err}");

                    // Errors on send are ignored: it just means the client has closed the receiving channel.
                    let _ = error_sender.send(err.into()).await;

                    Connection::do_pause().await;
                }
                _ => (),
            }
        }

        // Wait for Err(MqttState(ConnectionAborted))
        // to make sure the disconnect is effective
        loop {
            if (event_loop.poll().await).is_err() {
                info!(target: "MQTT", "Connection closed");
                break;
            }
        }

        // No more messages will be forwarded to the client
        let _ = message_sender.close().await;
        let _ = error_sender.close().await;
        let _ = done.send(());
        Ok(())
    }

    async fn sender_loop(
        mqtt_client: AsyncClient,
        mut messages_receiver: mpsc::UnboundedReceiver<MqttMessage>,
        mut error_sender: mpsc::UnboundedSender<MqttError>,
        last_will: Option<MqttMessage>,
        _disconnect_permit: OwnedSemaphorePermit,
        pub_count: Arc<AtomicUsize>,
    ) {
        while let Some(message) = messages_receiver.next().await {
            let payload = Vec::from(message.payload_bytes());
            if let Err(err) = mqtt_client
                .publish(message.topic, message.qos, message.retain, payload)
                .await
            {
                let _ = error_sender.send(err.into()).await;
            } else {
                pub_count.fetch_add(1, Ordering::SeqCst);
            }
        }

        // As the broker doesn't send the last will when the client disconnects gracefully
        // one has first to explicitly send the last will message.
        if let Some(last_will) = last_will {
            let payload = Vec::from(last_will.payload_bytes());
            if mqtt_client
                .publish(last_will.topic, last_will.qos, last_will.retain, payload)
                .await
                .is_ok()
            {
                pub_count.fetch_add(1, Ordering::SeqCst);
            }
        }

        // At this point, `_disconnect_permit` is dropped
        // This allows `receiver_loop` acquire a permit and commence the shutdown process
    }

    pub(crate) async fn do_pause() {
        sleep(Duration::from_secs(1)).await;
    }

    pub(crate) async fn subscribe_to_topics(
        mqtt_client: &AsyncClient,
        subscriptions: Vec<rumqttc::SubscribeFilter>,
    ) -> Result<(), MqttError> {
        mqtt_client
            .subscribe_many(subscriptions)
            .await
            .map_err(MqttError::ClientError)
    }
}
