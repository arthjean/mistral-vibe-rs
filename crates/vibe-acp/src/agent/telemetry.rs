use serde_json::{Value, json};
use vibe_app_server::client::TurnDriver;
use vibe_core::observability::{LogLevel, log};

use crate::agent::AcpAgent;
use crate::protocol::{AcpError, AcpTelemetryNotification};
use crate::session::AcpHarness;

const AT_MENTION_INSERTED_EVENT: &str = "vibe.at_mention_inserted";
const USER_RATING_FEEDBACK_EVENT: &str = "vibe.user_rating_feedback";

impl<D> AcpAgent<D>
where
    D: TurnDriver + 'static,
{
    pub async fn telemetry_notification(&self, params: &Value) -> Result<(), AcpError> {
        let notification = serde_json::from_value::<AcpTelemetryNotification>(params.clone())
            .map_err(|error| {
                AcpError::InvalidParams(format!("invalid ACP telemetry notification: {error}"))
            })?;
        let Some(harness) = self.find_live_session(&notification.session_id) else {
            return Ok(());
        };
        let (properties, correlate) = match notification.event.as_str() {
            AT_MENTION_INSERTED_EVENT => (notification.properties, false),
            USER_RATING_FEEDBACK_EVENT => {
                let rating = notification
                    .properties
                    .get("rating")
                    .cloned()
                    .unwrap_or_else(|| json!(0));
                let model = self.active_model_alias(&harness).await;
                (
                    [
                        ("rating".to_owned(), rating),
                        ("model".to_owned(), json!(model)),
                    ]
                    .into_iter()
                    .collect(),
                    true,
                )
            }
            event => {
                log(
                    LogLevel::Warning,
                    &format!("Ignoring unsupported ACP telemetry event: {event}"),
                );
                return Ok(());
            }
        };
        harness.service.lock().await.public_call(
            "telemetry/record",
            json!({
                "sessionId": harness.session_id,
                "name": notification.event,
                "properties": properties,
                "correlateLastRequest": correlate,
            }),
        )?;
        Ok(())
    }

    async fn active_model_alias(&self, harness: &AcpHarness<D>) -> String {
        harness
            .service
            .lock()
            .await
            .public_call("config/read", json!({"sessionId": harness.session_id}))
            .ok()
            .and_then(|result| {
                result
                    .get("config")?
                    .get("activeModel")?
                    .get("alias")?
                    .as_str()
                    .map(ToOwned::to_owned)
            })
            .filter(|alias| !alias.is_empty())
            .unwrap_or_else(|| "unknown".to_owned())
    }
}

impl<D> AcpAgent<D>
where
    D: TurnDriver + 'static,
{
    pub(crate) async fn record(&self, harness: &AcpHarness<D>, name: &str, properties: Value) {
        let _ = harness.service.lock().await.public_call(
            "telemetry/record",
            json!({
                "sessionId": harness.session_id,
                "name": name,
                "properties": properties,
            }),
        );
    }
}
