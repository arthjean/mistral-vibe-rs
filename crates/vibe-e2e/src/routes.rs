use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct RouteReply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
    pub(crate) delay: Duration,
}

impl RouteReply {
    pub fn json(status: u16, body: &Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: body.to_string(),
            delay: Duration::ZERO,
        }
    }

    pub fn raw(status: u16, content_type: &str, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_owned(), content_type.to_owned())],
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    #[must_use]
    pub fn delay(mut self, milliseconds: u64) -> Self {
        self.delay = Duration::from_millis(milliseconds);
        self
    }

    pub fn not_found() -> Self {
        Self::json(404, &json!({"detail": "Not Found"}))
    }
}

pub(crate) struct Route {
    pub name: &'static str,
    pub default: fn(&str, &BTreeMap<String, String>) -> RouteReply,
}

const RELEASED: &str = env!("CARGO_PKG_VERSION");

pub(crate) fn resolve(method: &str, path: &str) -> Option<Route> {
    fn route(
        name: &'static str,
        default: fn(&str, &BTreeMap<String, String>) -> RouteReply,
    ) -> Option<Route> {
        Some(Route { name, default })
    }
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, segments.as_slice()) {
        ("GET", ["api", "v1", "code", "managed-config"]) => route("managed_config", |_, _| {
            RouteReply::json(200, &json!({"state": "disabled"}))
        }),
        ("GET", ["api", "vibe", "whoami"]) => route("whoami", |_, _| RouteReply::not_found()),
        ("GET", ["v1", "users", "me"]) => route("identity", |_, _| RouteReply::not_found()),
        ("POST", ["v1", "datalake", "events"]) => {
            route("datalake", |_, _| RouteReply::json(200, &json!({})))
        }
        ("POST", ["v1", "audio", "speech"]) => route("speech", |_, _| {
            RouteReply::json(200, &crate::voice::speech_body())
        }),
        ("POST", ["v1", "traces"]) => route("traces", |_, _| {
            RouteReply::raw(200, "application/x-protobuf", "")
        }),
        ("POST", ["api", "eval", _]) => route("experiments", |_, _| {
            RouteReply::json(200, &json!({"features": {}}))
        }),
        ("GET", ["repos", _, _, "releases"]) => route("release_github", |_, _| {
            RouteReply::json(
                200,
                &json!([{"tag_name": format!("v{RELEASED}"), "published_at": "2026-01-01T00:00:00Z",
                         "prerelease": false, "draft": false}]),
            )
        }),
        ("GET", ["pypi", _, "json"]) => route("release_pypi", |_, _| {
            RouteReply::json(200, &json!({"info": {"version": RELEASED}, "releases": {}}))
        }),
        ("GET", ["v1", "models", _]) => route("model_card", |path, _| {
            let model = path.rsplit('/').next().unwrap_or_default();
            RouteReply::json(
                200,
                &json!({"id": model, "object": "model", "max_context_length": 262_144,
                        "capabilities": {"completion_chat": true, "function_calling": true,
                                         "vision": false}}),
            )
        }),
        ("GET", ["v1", "billing", "subscription" | "budget"]) => {
            route("billing", |_, _| RouteReply::not_found())
        }
        ("GET", ["v1", "connectors", "bootstrap"]) => route("connectors_bootstrap", |_, _| {
            RouteReply::json(200, &json!({"connectors": []}))
        }),
        (_, ["v1", "connectors-gateway", ..]) => {
            route("connectors_gateway", |_, _| RouteReply::not_found())
        }
        ("GET", ["pages", _]) => route("page", |path, pages| {
            let name = path.rsplit('/').next().unwrap_or_default();
            pages.get(name).map_or_else(
                || {
                    RouteReply::raw(
                        200,
                        "text/html; charset=utf-8",
                        "<html><head><title>e2e page</title></head><body><p>e2e page</p></body></html>",
                    )
                },
                |html| RouteReply::raw(200, "text/html; charset=utf-8", html.clone()),
            )
        }),
        _ => None,
    }
}

#[cfg(test)]
mod routes_tests;
