use std::future::Future;

use serde_json::json;
use toml::Table;

use super::sign_in::{SignInErrorCode, SignInGateway};
use super::sign_in_http::{
    DEFAULT_BROWSER_AUTH_API_BASE_URL, DEFAULT_BROWSER_AUTH_BASE_URL, HttpSignInGateway,
    browser_sign_in_bases,
};
use super::testing::ScriptedHttpClient;

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a current-thread runtime builds")
        .block_on(future)
}

fn provider(entries: &[(&str, &str)]) -> Table {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), toml::Value::String((*value).to_owned())))
        .collect()
}

#[test]
fn the_mistral_provider_falls_back_to_the_shipped_defaults() {
    let bases = browser_sign_in_bases(&provider(&[("name", "mistral"), ("backend", "mistral")]));
    assert_eq!(
        bases,
        Some((
            DEFAULT_BROWSER_AUTH_BASE_URL.to_owned(),
            DEFAULT_BROWSER_AUTH_API_BASE_URL.to_owned(),
        ))
    );
    let legacy_without_backend = browser_sign_in_bases(&provider(&[("name", "mistral")]));
    assert_eq!(bases, legacy_without_backend);
}

#[test]
fn explicit_urls_win_over_the_defaults() {
    let bases = browser_sign_in_bases(&provider(&[
        ("name", "mistral"),
        ("backend", "mistral"),
        ("browser_auth_base_url", "https://console.internal.example"),
        (
            "browser_auth_api_base_url",
            "https://console.internal.example/api",
        ),
    ]));
    assert_eq!(
        bases,
        Some((
            "https://console.internal.example".to_owned(),
            "https://console.internal.example/api".to_owned(),
        ))
    );
}

#[test]
fn an_explicitly_empty_url_disables_sign_in_rather_than_defaulting() {
    let bases = browser_sign_in_bases(&provider(&[
        ("name", "mistral"),
        ("backend", "mistral"),
        ("browser_auth_base_url", ""),
    ]));
    assert_eq!(bases, None);
}

#[test]
fn a_provider_without_the_keys_resolves_no_bases() {
    assert_eq!(
        browser_sign_in_bases(&provider(&[("name", "llamacpp"), ("backend", "generic")])),
        None
    );
    assert_eq!(
        browser_sign_in_bases(&provider(&[("name", "mistral"), ("backend", "generic")])),
        None
    );
}

#[test]
fn a_non_mistral_entry_carrying_both_keys_still_resolves_no_bases() {
    assert_eq!(
        browser_sign_in_bases(&provider(&[
            ("name", "acme"),
            ("backend", "generic"),
            ("browser_auth_base_url", "https://console.acme.example"),
            (
                "browser_auth_api_base_url",
                "https://console.acme.example/api",
            ),
        ])),
        None
    );
    assert!(
        browser_sign_in_bases(&provider(&[
            ("name", "mistral-eu"),
            ("backend", "mistral"),
            ("browser_auth_base_url", "https://console.acme.example"),
            (
                "browser_auth_api_base_url",
                "https://console.acme.example/api",
            ),
        ]))
        .is_some()
    );
}

#[test]
fn a_changed_api_base_key_changes_the_request_host() {
    let entry = provider(&[
        ("name", "mistral"),
        ("backend", "mistral"),
        ("browser_auth_base_url", "https://console.internal.example"),
        (
            "browser_auth_api_base_url",
            "https://console.internal.example/api",
        ),
    ]);
    let (browser_base, api_base) =
        browser_sign_in_bases(&entry).expect("the entry resolves its bases");
    let client = ScriptedHttpClient::new(vec![json!({
        "body": {
            "process_id": "p",
            "sign_in_url": "https://console.internal.example/sign-in",
            "poll_url": "https://console.internal.example/api/poll",
            "expires_at": "2026-01-01T00:10:00Z",
        }
    })]);
    let mut gateway = HttpSignInGateway::new(&browser_base, &api_base, client);
    block_on(gateway.create_process("challenge")).expect("the scripted creation succeeds");
    assert_eq!(
        gateway.into_client().requests[0]
            .get("url")
            .and_then(serde_json::Value::as_str),
        Some("https://console.internal.example/api/vibe/sign-in"),
        "the request did not follow the configured key"
    );
}

#[test]
fn gateway_failures_carry_no_secret_and_no_url() {
    let secrets = [
        "https://console.mistral.ai",
        "oracle-token",
        "oracle-verifier",
        "oracle-key",
        "oracle-process",
    ];
    let failures = [
        ("create", vec![json!({"transportError": true})]),
        (
            "create",
            vec![json!({"body": {
                "process_id": "oracle-process",
                "sign_in_url": "https://evil.example/sign-in",
                "poll_url": "https://console.mistral.ai/api/poll",
                "expires_at": "2026-01-01T00:10:00Z",
            }})],
        ),
        ("poll-evil", vec![]),
        (
            "exchange",
            vec![json!({"status": 403, "body": {"detail": "denied"}})],
        ),
    ];
    for (operation, responses) in failures {
        let client = ScriptedHttpClient::new(responses);
        let mut gateway = HttpSignInGateway::new(
            "https://console.mistral.ai",
            "https://console.mistral.ai/api",
            client,
        );
        let error = block_on(async {
            match operation {
                "create" => gateway.create_process("oracle-challenge").await.map(|_| ()),
                "poll-evil" => gateway
                    .poll("https://evil.example/api/poll")
                    .await
                    .map(|_| ()),
                _ => gateway
                    .exchange("oracle-process", "oracle-token", "oracle-verifier")
                    .await
                    .map(|_| ()),
            }
        })
        .expect_err("the scripted failure fails the operation");
        let printed = error.to_string();
        for secret in secrets {
            assert!(
                !printed.contains(secret),
                "{operation}: {printed:?} leaks {secret:?}"
            );
        }
    }
}

#[test]
fn for_provider_builds_only_when_the_entry_resolves_bases() {
    assert!(
        HttpSignInGateway::for_provider(&provider(&[("name", "mistral"), ("backend", "mistral")]))
            .is_some()
    );
    assert!(
        HttpSignInGateway::for_provider(&provider(&[("name", "llamacpp"), ("backend", "generic")]))
            .is_none()
    );
}

#[test]
fn poll_rejects_an_off_base_url_with_the_poll_code() {
    let client = ScriptedHttpClient::new(vec![]);
    let mut gateway = HttpSignInGateway::new(
        "https://console.mistral.ai",
        "https://console.mistral.ai/api",
        client,
    );
    let error = block_on(gateway.poll("https://console.mistral.ai/elsewhere"))
        .expect_err("an off-base poll URL is refused");
    assert_eq!(error.code, SignInErrorCode::PollFailed);
}

#[test]
fn an_origin_rewrite_rehomes_a_foreign_url_and_still_checks_its_path() {
    use super::sign_in_http::rehome_url_against_base;

    let base = "https://connector.internal:8443/api";
    assert_eq!(
        rehome_url_against_base(
            "https://console.example/api/vibe/sign-in/1?state=x",
            base,
            true
        ),
        Ok("https://connector.internal:8443/api/vibe/sign-in/1?state=x".to_owned())
    );
    assert!(
        rehome_url_against_base("https://console.example/api/vibe/sign-in/1", base, false).is_err(),
        "without the flag a foreign origin is refused"
    );
    assert!(
        rehome_url_against_base("https://console.example/elsewhere", base, true).is_err(),
        "a rewritten URL still has to sit under the base path"
    );
    assert_eq!(
        rehome_url_against_base("https://connector.internal:8443/api/poll", base, true),
        Ok("https://connector.internal:8443/api/poll".to_owned()),
        "a URL already on the base origin is kept as sent"
    );
}

#[test]
fn a_url_the_client_would_send_elsewhere_is_refused() {
    let base = "https://console.mistral.ai/api";
    let value = "https://evil.example\\@console.mistral.ai/api/oracle/poll";
    for allow_origin_rewrite in [false, true] {
        assert_eq!(
            super::rehome_url_against_base(value, base, allow_origin_rewrite),
            Err(super::UrlRejection),
            "rewrite {allow_origin_rewrite}"
        );
    }
}
