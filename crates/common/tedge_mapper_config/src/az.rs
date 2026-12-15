//! The schema of an Azure IoT mapper's `mapper.toml`, matching the `az` table
//! of tedge_config

use tedge_config_engine::*;

use crate::absolute_path::AbsolutePath;
use crate::cloud_type::CloudType;
use crate::connect_url::ConnectUrl;
use crate::device::CloudDeviceConfig;
use crate::mqtt_payload_limit::MqttPayloadLimit;
use crate::seconds::SecondsOrHumanTime;
use crate::templates_set::TemplatesSet;
use crate::time_format::TimeFormat;
use crate::topic_prefix::TopicPrefix;

tedge_config_engine_macro::define_config! {
    AzMapper {
        /// The built-in cloud integration this mapper uses: c8y, az or aws
        cloud_type: CloudType,

        /// Endpoint URL of Azure IoT tenant
        #[tedge_config(example = "myazure.azure-devices.net", exposable)]
        url: ConnectUrl,

        /// The path where Azure IoT root certificate(s) are stored
        ///
        /// The value can be a directory path as well as the path of the certificate file.
        #[tedge_config(
            example = "/etc/tedge/az-trusted-root-certificates.pem",
            default(value = "/etc/ssl/certs")
        )]
        root_cert_path: AbsolutePath,

        device: extern CloudDeviceConfig,

        mapper: {
            /// Whether the Azure IoT mapper should add a timestamp or not
            #[tedge_config(example = "true", default(value = "true"))]
            timestamp: bool,

            /// The format that will be used by the mapper when sending timestamps to Azure IoT
            #[tedge_config(example = "rfc-3339", example = "unix", default(value = "unix"))]
            timestamp_format: TimeFormat,

            mqtt: {
                /// The maximum message payload size that can be mapped to the cloud via MQTT
                #[tedge_config(example = "262144", default(value = "262144"), exposable)]
                max_payload_size: MqttPayloadLimit,
            },
        },

        bridge: {
            /// The topic prefix that will be used for the bridge MQTT topic. For instance,
            /// if this is set to "az", then messages published to `az/twin/GET/#` will be
            /// forwarded to Azure on the `$iothub/twin/GET/#` topic
            #[tedge_config(example = "az", default(value = "az"), exposable)]
            topic_prefix: TopicPrefix,

            /// The amount of time after which the bridge should send a ping if no other traffic has occurred
            #[tedge_config(example = "60s", default(value = "60s"))]
            keepalive_interval: SecondsOrHumanTime,
        },

        /// Set of MQTT topics the Azure IoT mapper should subscribe to
        #[tedge_config(
            example = "te/+/+/+/+/a/+,te/+/+/+/+/m/+,te/+/+/+/+/e/+",
            default(value = "te/+/+/+/+/m/+,te/+/+/+/+/e/+,te/+/+/+/+/a/+,te/+/+/+/+/status/health"),
            exposable
        )]
        topics: TemplatesSet,
    }
}
