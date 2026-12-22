use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::pycompat::{self, Dumps, python_eq};
use crate::telemetry::ExperimentAssignment;
use crate::text::hex_encode;

use super::ExperimentName;
use super::client::RemoteEvalClient;
use super::models::{EvalResponse, ExperimentAttributes, FeatureDefinition, TrackData};

pub const BUCKETING_KEY_LENGTH: usize = 32;

#[must_use]
pub fn hash_api_key(api_key: &str) -> String {
    let digest = Sha256::digest(api_key.as_bytes());
    let mut encoded = hex_encode(&digest);
    encoded.truncate(BUCKETING_KEY_LENGTH);
    encoded
}

#[derive(Debug)]
pub struct ExperimentManager {
    client: RemoteEvalClient,
    response: Option<EvalResponse>,
    attributes: Option<ExperimentAttributes>,
}

impl ExperimentManager {
    #[must_use]
    pub fn new(client: RemoteEvalClient) -> Self {
        Self {
            client,
            response: None,
            attributes: None,
        }
    }

    pub async fn initialize(&mut self, attributes: &ExperimentAttributes) {
        self.attributes = Some(attributes.clone());
        if let Some(response) = self.client.evaluate(attributes).await {
            self.response = Some(filter_to_known_experiments(response));
        }
    }

    pub fn hydrate(&mut self, response: EvalResponse) {
        self.attributes = None;
        self.response = Some(filter_to_known_experiments(response));
    }

    #[must_use]
    pub fn attributes(&self) -> Option<&ExperimentAttributes> {
        self.attributes.as_ref()
    }

    pub fn set_attributes(&mut self, attributes: ExperimentAttributes) {
        self.attributes = Some(attributes);
    }

    #[must_use]
    pub fn export_state(&self) -> Option<&EvalResponse> {
        self.response.as_ref()
    }

    #[must_use]
    pub fn variant_or_none(&self, name: ExperimentName) -> Option<Value> {
        let feature = self.response.as_ref()?.feature(name.key())?;
        let value = feature.resolved_value();
        (!value.is_null()).then(|| value.clone())
    }

    #[must_use]
    pub fn variant(&self, name: ExperimentName) -> Value {
        self.variant_or_none(name)
            .unwrap_or_else(|| name.default_variant())
    }

    #[must_use]
    pub fn config_variants(&self) -> Map<String, Value> {
        ExperimentName::ALL
            .into_iter()
            .filter_map(|name| {
                let value = self.variant_or_none(name)?;
                (!python_eq(&value, &name.default_variant()))
                    .then(|| (name.key().to_owned(), value))
            })
            .collect()
    }

    #[must_use]
    pub fn assignments(&self) -> Vec<ExperimentAssignment> {
        let mut records: Vec<ExperimentAssignment> = Vec::new();
        let Some(response) = self.response.as_ref() else {
            return records;
        };
        for (key, feature) in &response.features {
            for track in feature.rules.iter().flat_map(|rule| &rule.tracks) {
                if track.result.in_experiment != Some(true) {
                    continue;
                }
                let label = variant_label(feature, track);
                if label.is_empty() {
                    continue;
                }
                let record = ExperimentAssignment {
                    experiment_id: key.clone(),
                    experiment_name: track.experiment.key.clone(),
                    variation_name: label,
                    variation_id: track.result.variation_id,
                    in_experiment: track.result.in_experiment,
                    hash_attribute: track.result.hash_attribute.clone(),
                    hash_value: track.result.hash_value.clone(),
                    feature_id: track.result.feature_id.clone(),
                };
                match records
                    .iter_mut()
                    .find(|existing| existing.experiment_id == record.experiment_id)
                {
                    Some(existing) => *existing = record,
                    None => records.push(record),
                }
            }
        }
        records
    }

    pub async fn close(&self) {
        self.client.close().await;
    }
}

fn filter_to_known_experiments(mut response: EvalResponse) -> EvalResponse {
    response
        .features
        .retain(|(key, _)| ExperimentName::from_key(key).is_some());
    response
}

fn variant_label(feature: &FeatureDefinition, track: &TrackData) -> String {
    if let Some(label) = label_of(&track.result.value) {
        return label;
    }
    if let Some(label) = label_of(feature.resolved_value()) {
        return label;
    }
    if let Some(key) = track.result.key.as_ref() {
        return key.clone();
    }
    track
        .result
        .variation_id
        .map(|variation| variation.to_string())
        .unwrap_or_default()
}

fn label_of(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(pycompat::dumps(other, Dumps::DEFAULT)),
    }
}
