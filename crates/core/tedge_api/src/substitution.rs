use crate::workflow::GenericCommandState;
use serde_json::json;
use serde_json::Value;
use std::ops::ControlFlow;

pub trait Record {
    /// Extract from this record the JSON value pointed by the given path
    fn extract_value(&self, path: &str) -> Option<Value>;

    /// Inject values extracted from the record into a template string
    ///
    /// - Search the template string for path patterns `${...}`
    /// - Replace all these paths by the value extracted from self using the paths
    ///
    /// `"prefix-${.payload.x}-separator-${.payload.y}-suffix"` is replaced by
    /// `"prefix-X-separator-Y-suffix"` in a context where the payload is `{"x":"X", "y":"Y"}`
    fn inject_values_into_template(&self, target: &str) -> String {
        template_segments(target)
            .map(|s| self.replace_path_with_value(s))
            .collect()
    }

    /// Inject values extracted from the record into a vector of target strings.
    fn inject_values_into_templates(&self, targets: &[String]) -> Vec<String> {
        targets
            .iter()
            .map(|arg| self.inject_values_into_template(arg))
            .collect()
    }

    /// Replace a path pattern with the value extracted from the message payload using that path
    ///
    /// `${.payload}` -> the whole message payload
    /// `${.payload.x}` -> the value of x if there is any in the payload
    /// `${.payload.unknown}` -> `${.payload.unknown}` unchanged
    /// `Not a path expression` -> `Not a path expression` unchanged
    fn replace_path_with_value(&self, template: &str) -> String {
        Self::extract_path(template)
            .and_then(|path| self.extract_value(path))
            .map(|v| json_as_string(&v))
            .unwrap_or_else(|| template.to_string())
    }

    /// Extract a path  from a `${ ... }` expression
    ///
    /// Return None if the input is not a path expression
    fn extract_path(input: &str) -> Option<&str> {
        input.strip_prefix("${").and_then(|s| s.strip_suffix('}'))
    }
}

impl Record for GenericCommandState {
    /// Extract the JSON value pointed by a path from this command state
    ///
    /// Return None if the path contains unknown fields,
    /// with the exception that the empty string is returned for an unknown path below the `.payload` or the `.entity`,
    /// the rational being that these objects represent free-form values.
    fn extract_value(&self, path: &str) -> Option<Value> {
        match path {
            "." => Some(json!({
                "topic": self.topic.name,
                "payload": self.payload
            })),
            ".topic" => Some(self.topic.name.clone().into()),
            ".topic.root_prefix" => self.root_prefix().map(|s| s.into()),
            ".topic.target" => self.target().map(|s| s.into()),
            ".topic.operation" => self.operation().map(|s| s.into()),
            ".topic.cmd_id" => self.cmd_id().map(|s| s.into()),
            ".payload" => Some(self.payload.clone()),
            path if path.starts_with(".payload.") => {
                let value_path = path.strip_prefix(".payload.")?;
                let value = json_excerpt(&self.payload, value_path)
                    .cloned()
                    .unwrap_or_else(|| String::new().into());
                Some(value)
            }
            ".entity" => Some(self.entity_data.to_value()),
            path if path.starts_with(".entity.") => {
                let value_path = path.strip_prefix(".entity.")?;
                let value = json_excerpt(&self.entity_data.to_value(), value_path)
                    .cloned()
                    .unwrap_or_else(|| String::new().into());
                Some(value)
            }
            _ => None,
        }
    }
}

/// A record from which some values may not be available yet.
///
/// The agent reads the entity data of a workflow command only when a step first uses `${.entity.*}`.
/// The template expansion is synchronous and cannot wait for the asynchronous read of the entity store.
/// So the expansion stops at the first value that needs entity data not read yet,
/// and returns one part of the entity data that this value needs,
/// even when the step needs both the core metadata and the twin data.
/// The agent reads the returned part and runs the step again,
/// and the next run returns the other part if the step still needs it.
pub trait TryRecord {
    /// Extracts from this record the JSON value pointed by the given path,
    /// or returns one part of the entity data that the path needs and that this record does not hold yet.
    ///
    /// - `.entity.@type` -> [`EntityDataPart::CoreMetadata`], if the record does not hold the core metadata yet
    /// - `.entity.twin.name` -> [`EntityDataPart::Twin`], if the record does not hold the twin data yet
    fn try_extract_value(&self, path: &str) -> ControlFlow<EntityDataPart, Option<Value>>;

    /// Same as [`Record::inject_values_into_template`],
    /// but returns the first missing part of the entity data.
    ///
    /// With `"prefix-${.entity.@type}-separator-${.entity.twin.name}-suffix"`,
    /// this function first returns [`EntityDataPart::CoreMetadata`] if the core metadata is not read yet.
    /// Then, once the core metadata is read and the twin data is not read yet,
    /// it returns [`EntityDataPart::Twin`].
    fn try_inject_values_into_template(&self, target: &str) -> ControlFlow<EntityDataPart, String> {
        let mut result = String::new();
        for s in template_segments(target) {
            result.push_str(&self.try_replace_path_with_value(s)?);
        }
        ControlFlow::Continue(result)
    }

    /// Same as [`Self::try_inject_values_into_template`], applied to each target in order
    fn try_inject_values_into_templates(
        &self,
        targets: &[String],
    ) -> ControlFlow<EntityDataPart, Vec<String>> {
        let mut results = Vec::new();
        for target in targets {
            results.push(self.try_inject_values_into_template(target)?);
        }
        ControlFlow::Continue(results)
    }

    /// Same as [`Record::replace_path_with_value`], but extracts the value with [`Self::try_extract_value`]
    fn try_replace_path_with_value(&self, template: &str) -> ControlFlow<EntityDataPart, String> {
        let value = match GenericCommandState::extract_path(template) {
            None => None,
            Some(path) => self.try_extract_value(path)?,
        };
        ControlFlow::Continue(
            value
                .map(|v| json_as_string(&v))
                .unwrap_or_else(|| template.to_string()),
        )
    }
}

impl TryRecord for GenericCommandState {
    fn try_extract_value(&self, path: &str) -> ControlFlow<EntityDataPart, Option<Value>> {
        let (needs_core_metadata, needs_twin) = match path {
            ".entity" => (true, true),
            ".entity.twin" => (false, true),
            path if path.starts_with(".entity.twin.") => (false, true),
            path if path.starts_with(".entity.") => (true, false),
            _ => (false, false),
        };
        if needs_core_metadata && self.entity_data.core_metadata.is_none() {
            return ControlFlow::Break(EntityDataPart::CoreMetadata);
        }
        if needs_twin && self.entity_data.twin.is_none() {
            return ControlFlow::Break(EntityDataPart::Twin);
        }
        ControlFlow::Continue(self.extract_value(path))
    }
}

/// The part of the entity data that a template needs and that the command has not read yet
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntityDataPart {
    CoreMetadata,
    Twin,
}

/// Splits a template into plain text and `${...}` expressions
fn template_segments(target: &str) -> impl Iterator<Item = &str> {
    target
        .split_inclusive('}')
        .flat_map(|s| match s.find("${") {
            None => vec![s],
            Some(i) => {
                let (prefix, template) = s.split_at(i);
                vec![prefix, template]
            }
        })
}

fn json_as_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => value.to_string(),
    }
}

fn json_excerpt<'a>(value: &'a Value, path: &'a str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(value);
    }

    match path.split_once('.') {
        None => json_array_excerpt(value, path),
        Some((key, path)) => {
            json_array_excerpt(value, key).and_then(|value| json_excerpt(value, path))
        }
    }
}

fn json_array_excerpt<'a>(value: &'a Value, path: &'a str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(value);
    }

    match path.find('[') {
        None => value.get(path),
        Some(0) => {
            let (key, path) = path[1..].split_once(']')?;
            let index = key.parse::<i64>().ok()?;
            let items = value.as_array()?;
            let abs_index = if index >= 0 {
                index
            } else {
                (items.len() as i64) + index
            };
            items
                .get(abs_index as usize)
                .and_then(|value| json_array_excerpt(value, path))
        }
        Some(pos) => {
            let (key, path) = path.split_at(pos);
            value
                .get(key)
                .and_then(|value| json_array_excerpt(value, path))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::EntityMetadata;
    use crate::entity::EntityType;
    use crate::workflow::EntityData;
    use crate::workflow::GenericCommandState;
    use mqtt_channel::Topic;
    use rstest::rstest;
    use serde_json::json;
    use serde_json::Map;

    #[test]
    fn inject_json_into_parameters() {
        let topic = Topic::new_unchecked("te/device/main///cmd/make_it/123");
        let payload = json!({
            "status":"init",
            "foo":42,
            "bar": { "extra": [1,2,3] },
            "nested": [ { "matrix": [[4,5,6], [7,8,9]]} ]
        });
        let command = mqtt_channel::MqttMessage::new(&topic, payload.to_string());
        let cmd = GenericCommandState::from_command_message(&command).expect("parsing error");
        assert!(cmd.is_init());

        // Valid paths
        assert_eq!(
            cmd.inject_values_into_template("${.}").to_json(),
            json!({
                    "topic": "te/device/main///cmd/make_it/123",
                    "payload": payload,
            })
        );
        assert_eq!(
            cmd.inject_values_into_template("${.topic}"),
            "te/device/main///cmd/make_it/123"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.topic.target}"),
            "device/main//"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.topic.operation}"),
            "make_it"
        );
        assert_eq!(cmd.inject_values_into_template("${.topic.cmd_id}"), "123");
        assert_eq!(
            cmd.inject_values_into_template("${.payload}").to_json(),
            cmd.payload
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.status}"),
            "init"
        );
        assert_eq!(cmd.inject_values_into_template("${.payload.foo}"), "42");
        assert_eq!(
            cmd.inject_values_into_template("prefix-${.payload.foo}"),
            "prefix-42"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.foo}-suffix"),
            "42-suffix"
        );
        assert_eq!(
            cmd.inject_values_into_template("prefix-${.payload.foo}-suffix"),
            "prefix-42-suffix"
        );
        assert_eq!(
            cmd.inject_values_into_template(
                "prefix-${.payload.foo}-separator-${.topic.cmd_id}-suffix"
            ),
            "prefix-42-separator-123-suffix"
        );
        assert_eq!(
            cmd.inject_values_into_template("prefix-${.payload.foo}-separator-${invalid-path}"),
            "prefix-42-separator-${invalid-path}"
        );
        assert_eq!(
            cmd.inject_values_into_template("not-a-valid-pattern}"),
            "not-a-valid-pattern}"
        );
        assert_eq!(
            cmd.inject_values_into_template("${not-a-valid-pattern"),
            "${not-a-valid-pattern"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar}").to_json(),
            json!({
                "extra": [1,2,3]
            })
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar.extra}")
                .to_json(),
            json!([1, 2, 3])
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar.extra[1]}")
                .to_json(),
            json!(2)
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar.extra[3]}"),
            ""
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar.extra[-1]}")
                .to_json(),
            json!(3)
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar.extra[-3]}")
                .to_json(),
            json!(1)
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar.extra[-4]}"),
            ""
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.nested[0].matrix[1]}")
                .to_json(),
            json!([7, 8, 9])
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.nested[0].matrix[1][2]}")
                .to_json(),
            json!(9)
        );

        // Ill formed
        assert_eq!(
            cmd.inject_values_into_template("not a pattern"),
            "not a pattern"
        );
        assert_eq!(
            cmd.inject_values_into_template("${ill-formed}"),
            "${ill-formed}"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.unknown_root}"),
            "${.unknown_root}"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar.unknown}"),
            ""
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar[extra]}"), // only integer can be used as indexes
            ""
        );
        assert_eq!(
            cmd.inject_values_into_template("${.payload.bar[0]}"), // not an array
            ""
        );
        assert_eq!(cmd.inject_values_into_template("${.payload.bar[}"), "");
        assert_eq!(cmd.inject_values_into_template("${.payload.bar]}"), "");
    }

    #[test]
    fn inject_entity_data_into_parameters() {
        let topic = Topic::new_unchecked("te/device/main/service/nodered/cmd/restart/123");
        let command = mqtt_channel::MqttMessage::new(&topic, r#"{"status":"init"}"#);
        let mut cmd = GenericCommandState::from_command_message(&command).expect("parsing error");
        cmd.entity_data = EntityData {
            core_metadata: Some(Box::new(
                EntityMetadata::new(
                    "device/main/service/nodered".parse().unwrap(),
                    EntityType::Service,
                )
                .with_parent("device/main//".parse().unwrap()),
            )),
            twin: Some(Map::from_iter([("name".to_string(), "Node-RED".into())])),
        };

        // Valid paths
        assert_eq!(
            cmd.inject_values_into_template("${.entity}").to_json(),
            json!({
                "@topic-id": "device/main/service/nodered",
                "@type": "service",
                "@parent": "device/main//",
                "twin": { "name": "Node-RED" }
            })
        );
        assert_eq!(
            cmd.inject_values_into_template("${.entity.@type}"),
            "service"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.entity.@parent}"),
            "device/main//"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.entity.twin.name}"),
            "Node-RED"
        );
        assert_eq!(
            cmd.inject_values_into_template("${.entity.twin}").to_json(),
            json!({ "name": "Node-RED" })
        );

        // Paths with no value
        assert_eq!(cmd.inject_values_into_template("${.entity.@id}"), "");
        assert_eq!(
            cmd.inject_values_into_template("${.entity.twin.unknown}"),
            ""
        );
    }

    #[test]
    fn the_whole_command_does_not_include_the_entity_data() {
        let topic = Topic::new_unchecked("te/device/main///cmd/restart/123");
        let command = mqtt_channel::MqttMessage::new(&topic, r#"{"status":"init"}"#);
        let mut cmd = GenericCommandState::from_command_message(&command).expect("parsing error");
        cmd.entity_data = EntityData {
            core_metadata: Some(Box::new(EntityMetadata::main_device(None))),
            twin: None,
        };

        assert_eq!(
            cmd.inject_values_into_template("${.}").to_json(),
            json!({
                "topic": "te/device/main///cmd/restart/123",
                "payload": { "status": "init" },
            })
        );
    }

    #[rstest]
    #[case::core_metadata_path("${.entity.@type}", false, false, EntityDataPart::CoreMetadata)]
    #[case::core_metadata_path_with_twin_read(
        "${.entity.@type}",
        false,
        true,
        EntityDataPart::CoreMetadata
    )]
    #[case::twin("${.entity.twin}", false, false, EntityDataPart::Twin)]
    #[case::twin_path("${.entity.twin.name}", false, false, EntityDataPart::Twin)]
    #[case::twin_path_with_core_metadata_read(
        "${.entity.twin.name}",
        true,
        false,
        EntityDataPart::Twin
    )]
    #[case::whole_entity("${.entity}", false, false, EntityDataPart::CoreMetadata)]
    #[case::whole_entity_with_core_metadata_read("${.entity}", true, false, EntityDataPart::Twin)]
    #[case::two_paths(
        "${.entity.@type}-${.entity.twin.name}",
        false,
        false,
        EntityDataPart::CoreMetadata
    )]
    #[case::two_paths_with_core_metadata_read(
        "${.entity.@type}-${.entity.twin.name}",
        true,
        false,
        EntityDataPart::Twin
    )]
    fn entity_paths_return_the_part_not_read_yet(
        #[case] template: &str,
        #[case] core_metadata_is_read: bool,
        #[case] twin_is_read: bool,
        #[case] missing_part: EntityDataPart,
    ) {
        let topic = Topic::new_unchecked("te/device/main/service/nodered/cmd/restart/123");
        let command = mqtt_channel::MqttMessage::new(&topic, r#"{"status":"init"}"#);
        let mut cmd = GenericCommandState::from_command_message(&command).expect("parsing error");
        cmd.entity_data = EntityData {
            core_metadata: core_metadata_is_read.then(|| {
                Box::new(EntityMetadata::new(
                    "device/main/service/nodered".parse().unwrap(),
                    EntityType::Service,
                ))
            }),
            twin: twin_is_read.then(|| Map::from_iter([("name".to_string(), "Node-RED".into())])),
        };

        assert_eq!(
            cmd.try_inject_values_into_template(template),
            ControlFlow::Break(missing_part)
        );
    }

    #[rstest]
    #[case::core_metadata_path("${.entity.@type}", true, false, "service")]
    #[case::twin_path("${.entity.twin.name}", false, true, "Node-RED")]
    fn entity_paths_expand_once_their_part_is_read(
        #[case] template: &str,
        #[case] core_metadata_is_read: bool,
        #[case] twin_is_read: bool,
        #[case] expected: &str,
    ) {
        let topic = Topic::new_unchecked("te/device/main/service/nodered/cmd/restart/123");
        let command = mqtt_channel::MqttMessage::new(&topic, r#"{"status":"init"}"#);
        let mut cmd = GenericCommandState::from_command_message(&command).expect("parsing error");
        cmd.entity_data = EntityData {
            core_metadata: core_metadata_is_read.then(|| {
                Box::new(EntityMetadata::new(
                    "device/main/service/nodered".parse().unwrap(),
                    EntityType::Service,
                ))
            }),
            twin: twin_is_read.then(|| Map::from_iter([("name".to_string(), "Node-RED".into())])),
        };

        assert_eq!(
            cmd.try_inject_values_into_template(template),
            ControlFlow::Continue(expected.to_string())
        );
    }

    #[test]
    fn templates_without_entity_paths_expand_with_no_entity_data() {
        let topic = Topic::new_unchecked("te/device/main///cmd/restart/123");
        let command = mqtt_channel::MqttMessage::new(&topic, r#"{"status":"init"}"#);
        let cmd = GenericCommandState::from_command_message(&command).expect("parsing error");

        assert_eq!(
            cmd.try_inject_values_into_template("${.topic.cmd_id}-${.payload.status}"),
            ControlFlow::Continue("123-init".to_string())
        );
    }

    trait JsonContent {
        fn to_json(self) -> Value;
    }

    impl JsonContent for String {
        fn to_json(self) -> Value {
            match serde_json::from_str(&self) {
                Ok(json) => json,
                Err(_) => Value::Null,
            }
        }
    }
}
