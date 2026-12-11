//! A client of the entity store
//!
//! The store runs on the main device only:
//! the agent running there owns it, and the agent of a child device reaches it over the network.

use crate::entity_manager::server::EntityStoreRequest;
use crate::entity_manager::server::EntityStoreResponse;
use reqwest::StatusCode;
use serde_json::json;
use serde_json::Map;
use serde_json::Value;
use std::time::Duration;
use tedge_actors::ChannelError;
use tedge_actors::ClientMessageBox;
use tedge_actors::Service;
use tedge_api::entity::EntityMetadata;
use tedge_api::http_url::EntityStoreUrls;
use tedge_api::mqtt_topics::EntityTopicId;
use tracing::warn;

// Without it, a request left unanswered would never be retried, as the HTTP client has no timeout
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

const RETRY_DELAYS: [Duration; 9] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(32),
    Duration::from_secs(64),
    Duration::from_secs(128),
    Duration::from_secs(256),
];

#[derive(Debug, thiserror::Error)]
pub enum EntityStoreClientError {
    #[error(transparent)]
    ChannelError(#[from] ChannelError),

    #[error(transparent)]
    HttpError(#[from] reqwest::Error),

    #[error(transparent)]
    EntityStoreError(#[from] tedge_api::entity_store::Error),

    #[error("Unexpected status {status} returned by the entity store for {url}")]
    UnexpectedStatus { url: String, status: StatusCode },

    #[error("Unexpected response returned by the entity store for {topic_id}")]
    UnexpectedResponse { topic_id: EntityTopicId },

    #[error("No response from the entity store for {topic_id} within {timeout:?}")]
    Timeout {
        topic_id: EntityTopicId,
        timeout: Duration,
    },

    #[error("No entity is registered as {topic_id}")]
    UnknownEntity { topic_id: EntityTopicId },
}

#[derive(Clone)]
pub enum EntityStoreClient {
    /// The store of the agent running this client
    Local(ClientMessageBox<EntityStoreRequest, EntityStoreResponse>),

    /// The store of the main device, reached over its REST API
    Remote {
        urls: EntityStoreUrls,
        http: reqwest::Client,
    },
}

impl EntityStoreClient {
    pub fn local(store: &mut impl Service<EntityStoreRequest, EntityStoreResponse>) -> Self {
        EntityStoreClient::Local(ClientMessageBox::new(store))
    }

    pub fn remote(urls: EntityStoreUrls, http: reqwest::Client) -> Self {
        EntityStoreClient::Remote { urls, http }
    }

    pub async fn get_with_retries(
        &mut self,
        topic_id: &EntityTopicId,
    ) -> Result<Option<EntityMetadata>, EntityStoreClientError> {
        let mut delays = RETRY_DELAYS.iter();
        loop {
            match self.get(topic_id).await {
                Ok(entity) => return Ok(entity),
                Err(err) => match delays.next() {
                    Some(delay) => {
                        warn!("Failed to read the registration data of {topic_id}, retrying in {delay:?}: {err}");
                        tokio::time::sleep(*delay).await;
                    }
                    None => return Err(err),
                },
            }
        }
    }

    pub async fn get(
        &mut self,
        topic_id: &EntityTopicId,
    ) -> Result<Option<EntityMetadata>, EntityStoreClientError> {
        match tokio::time::timeout(LOOKUP_TIMEOUT, self.fetch(topic_id)).await {
            Ok(entity) => entity,
            Err(_elapsed) => Err(EntityStoreClientError::Timeout {
                topic_id: topic_id.clone(),
                timeout: LOOKUP_TIMEOUT,
            }),
        }
    }

    async fn fetch(
        &mut self,
        topic_id: &EntityTopicId,
    ) -> Result<Option<EntityMetadata>, EntityStoreClientError> {
        match self {
            EntityStoreClient::Local(store) => {
                let request = EntityStoreRequest::Get(topic_id.clone());
                match store.await_response(request).await? {
                    EntityStoreResponse::Get(entity) => Ok(entity),
                    _ => Err(EntityStoreClientError::UnexpectedResponse {
                        topic_id: topic_id.clone(),
                    }),
                }
            }

            EntityStoreClient::Remote { urls, http } => {
                let response = http.get(urls.for_entity(topic_id)).send().await?;
                match response.status() {
                    StatusCode::NOT_FOUND => Ok(None),
                    status if status.is_success() => Ok(Some(response.json().await?)),
                    status => Err(EntityStoreClientError::UnexpectedStatus {
                        url: response.url().to_string(),
                        status,
                    }),
                }
            }
        }
    }

    /// Reads the registration and twin data of an entity, as a workflow reads them with `${.entity}`
    pub async fn get_entity_data_with_retries(
        &mut self,
        topic_id: &EntityTopicId,
    ) -> Result<Value, EntityStoreClientError> {
        let entity = self.get_with_retries(topic_id).await?.ok_or_else(|| {
            EntityStoreClientError::UnknownEntity {
                topic_id: topic_id.clone(),
            }
        })?;
        // Not `entity.twin_data`: it holds no default values, and it is empty when the entity is read over HTTP
        let twin = self.get_twin_with_retries(topic_id).await?;

        let mut entity_data = json!({
            "topic_id": entity.topic_id.to_string(),
            "type": entity.r#type.to_string(),
            "twin": twin,
        });
        if let Some(parent) = entity.parent {
            entity_data["parent"] = parent.to_string().into();
        }
        if let Some(external_id) = entity.external_id {
            entity_data["id"] = external_id.as_ref().into();
        }
        if let Some(health_endpoint) = entity.health_endpoint {
            entity_data["health"] = health_endpoint.to_string().into();
        }
        Ok(entity_data)
    }

    async fn get_twin_with_retries(
        &mut self,
        topic_id: &EntityTopicId,
    ) -> Result<Map<String, Value>, EntityStoreClientError> {
        let mut delays = RETRY_DELAYS.iter();
        loop {
            match self.get_twin(topic_id).await {
                Ok(twin) => return Ok(twin),
                Err(err) => match delays.next() {
                    Some(delay) => {
                        warn!("Failed to read the twin data of {topic_id}, retrying in {delay:?}: {err}");
                        tokio::time::sleep(*delay).await;
                    }
                    None => return Err(err),
                },
            }
        }
    }

    async fn get_twin(
        &mut self,
        topic_id: &EntityTopicId,
    ) -> Result<Map<String, Value>, EntityStoreClientError> {
        match tokio::time::timeout(LOOKUP_TIMEOUT, self.fetch_twin(topic_id)).await {
            Ok(twin) => twin,
            Err(_elapsed) => Err(EntityStoreClientError::Timeout {
                topic_id: topic_id.clone(),
                timeout: LOOKUP_TIMEOUT,
            }),
        }
    }

    async fn fetch_twin(
        &mut self,
        topic_id: &EntityTopicId,
    ) -> Result<Map<String, Value>, EntityStoreClientError> {
        match self {
            EntityStoreClient::Local(store) => {
                let request = EntityStoreRequest::GetTwinFragments(topic_id.clone());
                match store.await_response(request).await? {
                    EntityStoreResponse::GetTwinFragments(twin) => Ok(twin?),
                    _ => Err(EntityStoreClientError::UnexpectedResponse {
                        topic_id: topic_id.clone(),
                    }),
                }
            }

            EntityStoreClient::Remote { urls, http } => {
                let response = http.get(urls.for_twin(topic_id)).send().await?;
                match response.status() {
                    status if status.is_success() => Ok(response.json().await?),
                    status => Err(EntityStoreClientError::UnexpectedStatus {
                        url: response.url().to_string(),
                        status,
                    }),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use certificate::CloudHttpConfig;
    use tedge_actors::test_helpers::FakeServerBox;
    use tedge_actors::Builder;
    use tedge_actors::MessageReceiver;
    use tedge_actors::Sender;
    use tedge_api::entity::EntityType;
    use tedge_api::http_url::Protocol;

    #[tokio::test]
    async fn a_remote_store_returns_the_registration_data() {
        let mut server = mockito::Server::new_async().await;
        let topic_id: EntityTopicId = "device/main/service/collectd".parse().unwrap();
        let expected = EntityMetadata::new(topic_id.clone(), EntityType::Service)
            .with_parent(EntityTopicId::default_main_device());
        server
            .mock("GET", "/te/v1/entities/device/main/service/collectd")
            .with_status(200)
            .with_body(serde_json::to_string(&expected).unwrap())
            .create_async()
            .await;

        let entity = remote_client(server.host_with_port())
            .get(&topic_id)
            .await
            .unwrap();

        assert_eq!(entity, Some(expected));
    }

    #[tokio::test]
    async fn a_remote_store_returns_none_for_an_unknown_entity() {
        let mut server = mockito::Server::new_async().await;
        let topic_id: EntityTopicId = "device/main/service/unknown".parse().unwrap();
        server
            .mock("GET", "/te/v1/entities/device/main/service/unknown")
            .with_status(404)
            .create_async()
            .await;

        let entity = remote_client(server.host_with_port())
            .get(&topic_id)
            .await
            .unwrap();

        assert_eq!(entity, None);
    }

    #[tokio::test]
    async fn any_other_status_of_a_remote_store_is_an_error() {
        let mut server = mockito::Server::new_async().await;
        let topic_id: EntityTopicId = "device/main/service/collectd".parse().unwrap();
        server
            .mock("GET", "/te/v1/entities/device/main/service/collectd")
            .with_status(500)
            .create_async()
            .await;

        let entity = remote_client(server.host_with_port()).get(&topic_id).await;

        assert!(entity.is_err());
    }

    #[tokio::test]
    async fn a_failed_lookup_is_retried_until_it_succeeds() {
        let mut server = mockito::Server::new_async().await;
        let topic_id: EntityTopicId = "device/main/service/collectd".parse().unwrap();
        let expected = EntityMetadata::new(topic_id.clone(), EntityType::Service)
            .with_parent(EntityTopicId::default_main_device());
        let failure = server
            .mock("GET", "/te/v1/entities/device/main/service/collectd")
            .with_status(500)
            .create_async()
            .await;
        server
            .mock("GET", "/te/v1/entities/device/main/service/collectd")
            .with_status(200)
            .with_body(serde_json::to_string(&expected).unwrap())
            .create_async()
            .await;

        let entity = remote_client(server.host_with_port())
            .get_with_retries(&topic_id)
            .await
            .unwrap();

        failure.assert_async().await;
        assert_eq!(entity, Some(expected));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lookup_gives_up_after_the_last_retry() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let topic_id: EntityTopicId = "device/main/service/collectd".parse().unwrap();
        let start = tokio::time::Instant::now();

        let entity = remote_client(server.local_addr().unwrap().to_string())
            .get_with_retries(&topic_id)
            .await;

        assert!(matches!(
            entity,
            Err(EntityStoreClientError::Timeout { .. })
        ));
        assert!(start.elapsed() >= RETRY_DELAYS.iter().sum::<Duration>());
    }

    #[tokio::test]
    async fn a_local_store_returns_the_registration_data() {
        let (mut client, mut store) = spawn_local_client();
        let topic_id: EntityTopicId = "device/main/service/collectd".parse().unwrap();
        let expected = EntityMetadata::new(topic_id.clone(), EntityType::Service)
            .with_parent(EntityTopicId::default_main_device());

        let lookup = tokio::spawn(async move { client.get(&topic_id).await });

        store.recv().await.unwrap();
        store
            .send(EntityStoreResponse::Get(Some(expected.clone())))
            .await
            .unwrap();

        assert_eq!(lookup.await.unwrap().unwrap(), Some(expected));
    }

    #[tokio::test]
    async fn a_local_store_returns_none_for_an_unknown_entity() {
        let (mut client, mut store) = spawn_local_client();
        let topic_id: EntityTopicId = "device/main/service/unknown".parse().unwrap();

        let lookup = tokio::spawn(async move { client.get(&topic_id).await });

        store.recv().await.unwrap();
        store.send(EntityStoreResponse::Get(None)).await.unwrap();

        assert_eq!(lookup.await.unwrap().unwrap(), None);
    }

    #[tokio::test]
    async fn a_local_store_returns_the_twin_data() {
        let (mut client, mut store) = spawn_local_client();
        let topic_id: EntityTopicId = "device/main/service/nodered".parse().unwrap();
        let mut expected = EntityMetadata::new(topic_id.clone(), EntityType::Service)
            .with_parent(EntityTopicId::default_main_device());
        expected
            .twin_data
            .insert("type".to_string(), json!("systemd"));

        let lookup = tokio::spawn(async move { client.get(&topic_id).await });

        store.recv().await.unwrap();
        store
            .send(EntityStoreResponse::Get(Some(expected)))
            .await
            .unwrap();

        let entity = lookup.await.unwrap().unwrap().unwrap();
        assert_eq!(entity.twin_data.get("type").unwrap(), "systemd");
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_that_never_answers_times_out() {
        // accept() is never called: the client still connects, but nothing reads or answers its request
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let topic_id: EntityTopicId = "device/main/service/collectd".parse().unwrap();

        let entity = remote_client(server.local_addr().unwrap().to_string())
            .get(&topic_id)
            .await;

        assert!(matches!(
            entity,
            Err(EntityStoreClientError::Timeout { .. })
        ));
    }

    #[tokio::test]
    async fn a_remote_store_returns_the_twin_data() {
        let mut server = mockito::Server::new_async().await;
        let topic_id: EntityTopicId = "device/main/service/nodered".parse().unwrap();
        let twin = json!({"name": "Node-RED"});
        server
            .mock("GET", "/te/v1/entities/device/main/service/nodered/twin")
            .with_status(200)
            .with_body(twin.to_string())
            .create_async()
            .await;

        let fetched = remote_client(server.host_with_port())
            .get_twin(&topic_id)
            .await
            .unwrap();

        assert_eq!(Value::Object(fetched), twin);
    }

    #[tokio::test]
    async fn a_failed_twin_read_is_retried_until_it_succeeds() {
        let mut server = mockito::Server::new_async().await;
        let topic_id: EntityTopicId = "device/main/service/nodered".parse().unwrap();
        let twin = json!({"name": "Node-RED"});
        let failure = server
            .mock("GET", "/te/v1/entities/device/main/service/nodered/twin")
            .with_status(500)
            .create_async()
            .await;
        server
            .mock("GET", "/te/v1/entities/device/main/service/nodered/twin")
            .with_status(200)
            .with_body(twin.to_string())
            .create_async()
            .await;

        let fetched = remote_client(server.host_with_port())
            .get_twin_with_retries(&topic_id)
            .await
            .unwrap();

        failure.assert_async().await;
        assert_eq!(Value::Object(fetched), twin);
    }

    #[tokio::test]
    async fn the_entity_data_holds_the_registration_and_twin_data_of_the_entity() {
        let (mut client, mut store) = spawn_local_client();
        let topic_id: EntityTopicId = "device/child01//".parse().unwrap();
        let entity = EntityMetadata::child_device("child01".to_string())
            .unwrap()
            .with_health_endpoint("device/child01/service/tedge-agent".parse().unwrap());
        let twin = Map::from_iter([("name".to_string(), json!("Child 01"))]);

        let lookup =
            tokio::spawn(async move { client.get_entity_data_with_retries(&topic_id).await });

        store.recv().await.unwrap();
        store
            .send(EntityStoreResponse::Get(Some(entity)))
            .await
            .unwrap();
        store.recv().await.unwrap();
        store
            .send(EntityStoreResponse::GetTwinFragments(Ok(twin)))
            .await
            .unwrap();

        assert_eq!(
            lookup.await.unwrap().unwrap(),
            json!({
                "topic_id": "device/child01//",
                "type": "child-device",
                "parent": "device/main//",
                "id": "child01",
                "health": "device/child01/service/tedge-agent",
                "twin": { "name": "Child 01" },
            })
        );
    }

    #[tokio::test]
    async fn an_entity_that_is_not_registered_has_no_entity_data() {
        let (mut client, mut store) = spawn_local_client();
        let topic_id: EntityTopicId = "device/child01//".parse().unwrap();

        let lookup =
            tokio::spawn(async move { client.get_entity_data_with_retries(&topic_id).await });

        store.recv().await.unwrap();
        store.send(EntityStoreResponse::Get(None)).await.unwrap();

        assert!(matches!(
            lookup.await.unwrap(),
            Err(EntityStoreClientError::UnknownEntity { .. })
        ));
    }

    fn remote_client(authority: String) -> EntityStoreClient {
        EntityStoreClient::remote(
            EntityStoreUrls::new(authority.into(), Protocol::Http),
            CloudHttpConfig::test_value()
                .client_builder()
                .build()
                .unwrap(),
        )
    }

    fn spawn_local_client() -> (
        EntityStoreClient,
        FakeServerBox<EntityStoreRequest, EntityStoreResponse>,
    ) {
        let mut store = FakeServerBox::builder();
        let client = EntityStoreClient::local(&mut store);
        (client, store.build())
    }
}
