use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentAttributes {
    #[serde(rename = "userId", default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub entrypoint: String,
    pub harness: String,
    pub agent_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    pub os: String,
    pub arch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_emulator: Option<String>,
    pub custom_system_prompt: bool,
    #[serde(
        rename = "organizationId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub organization_id: Option<String>,
    #[serde(
        rename = "organizationKind",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub organization_kind: Option<String>,
    #[serde(
        rename = "workspaceId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_id: Option<String>,
    #[serde(
        rename = "customerId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub customer_id: Option<String>,
    #[serde(rename = "planType", default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    #[serde(rename = "planName", default, skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedExperiment {
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackedExperimentResult {
    #[serde(default)]
    pub key: Option<String>,
    #[serde(rename = "variationId", default)]
    pub variation_id: Option<i64>,
    #[serde(default)]
    pub value: Value,
    #[serde(rename = "inExperiment", default)]
    pub in_experiment: Option<bool>,
    #[serde(rename = "hashAttribute", default)]
    pub hash_attribute: Option<String>,
    #[serde(rename = "hashValue", default)]
    pub hash_value: Option<String>,
    #[serde(rename = "featureId", default)]
    pub feature_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackData {
    pub experiment: TrackedExperiment,
    pub result: TrackedExperimentResult,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FeatureRule {
    #[serde(default)]
    pub force: Value,
    #[serde(default)]
    pub tracks: Vec<TrackData>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FeatureDefinition {
    #[serde(rename = "defaultValue", default)]
    pub default_value: Value,
    #[serde(default)]
    pub rules: Vec<FeatureRule>,
}

impl FeatureDefinition {
    #[must_use]
    pub fn resolved_value(&self) -> &Value {
        self.rules
            .iter()
            .map(|rule| &rule.force)
            .find(|force| !force.is_null())
            .unwrap_or(&self.default_value)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalResponse {
    #[serde(default, with = "ordered_features")]
    pub features: Vec<(String, FeatureDefinition)>,
}

impl EvalResponse {
    #[must_use]
    pub fn feature(&self, key: &str) -> Option<&FeatureDefinition> {
        self.features
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, feature)| feature)
    }
}

mod ordered_features {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_json::{Map, Value};

    use super::FeatureDefinition;

    pub(super) fn serialize<S: Serializer>(
        features: &[(String, FeatureDefinition)],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_map(features.iter().map(|(key, feature)| (key, feature)))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<(String, FeatureDefinition)>, D::Error> {
        Map::<String, Value>::deserialize(deserializer)?
            .into_iter()
            .map(|(key, value)| {
                FeatureDefinition::deserialize(value)
                    .map(|feature| (key, feature))
                    .map_err(D::Error::custom)
            })
            .collect()
    }
}
