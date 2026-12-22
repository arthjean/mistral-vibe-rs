use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

mod entities;
mod html;
mod markdown;

use super::{MAX_FETCH_REDIRECTS, declared_document};
use crate::schema::{ObjectSchema, Property};
use crate::tools::config::{ToolConfigResolver, WebFetchConfig};
use crate::tools::document::Document;
use crate::tools::{
    OwnedToolHandlerFuture, ToolAvailability, ToolError, ToolExecutionOutput, ToolHandler,
    ToolInvocation, ToolOutputSink, ToolPresentationKind, ToolSource, ToolSpec,
};

pub(super) fn web_fetch_spec() -> ToolSpec {
    ToolSpec {
        name: "web_fetch".to_owned(),
        description: "Retrieve one web page over http or https. HTML arrives as Markdown, \
                      and a long page is truncated rather than flooding the \
                      conversation."
            .to_owned(),
        input_schema: ObjectSchema::new()
            .required(
                "url",
                Property::string().described("The URL whose content is retrieved"),
            )
            .optional(
                "timeout",
                Property::integer()
                    .described("How long to wait, in seconds, at most 120")
                    .with_default(Value::Null)
                    .nullable(),
            )
            .build(),
        output_schema: None,
        config: declared_document("web_fetch"),
        state: Value::Null,
        availability: ToolAvailability::Available,
        presentation: ToolPresentationKind::Generic,
        source: ToolSource::BuiltIn,
        selection_priority: 100,
    }
}

pub(super) fn fetch_url(arguments: &Value) -> Result<Url, ToolError> {
    let raw = arguments["url"].as_str().unwrap_or_default().trim();
    if raw.is_empty() {
        return Err(ToolError::Execution("the URL must not be empty".to_owned()));
    }
    if let Ok(url) = Url::parse(raw) {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(ToolError::Execution(format!(
                "`{}` is not an http or https scheme",
                url.scheme()
            )));
        }
        return Ok(url);
    }
    Url::parse(&format!("https://{}", raw.trim_start_matches('/')))
        .map_err(|error| ToolError::Execution(format!("`{raw}` is not a URL: {error}")))
}

pub(super) fn fetch_timeout(
    arguments: &Value,
    settings: &WebFetchConfig,
) -> Result<Duration, ToolError> {
    let Some(requested) = arguments["timeout"].as_i64() else {
        return Ok(Duration::from_secs(settings.default_timeout));
    };
    if requested <= 0 {
        return Err(ToolError::Execution(
            "the timeout must be a positive number of seconds".to_owned(),
        ));
    }
    let seconds = u64::try_from(requested).unwrap_or(u64::MAX);
    if seconds > settings.max_timeout {
        return Err(ToolError::Execution(format!(
            "the timeout cannot exceed {} seconds",
            settings.max_timeout
        )));
    }
    Ok(Duration::from_secs(seconds))
}

pub(super) fn web_fetch_handler(config: ToolConfigResolver) -> Arc<dyn ToolHandler> {
    Arc::new(
        move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
            let arguments = invocation.arguments.clone();
            let settings: WebFetchConfig = config.view("web_fetch");
            Box::pin(async move { run_web_fetch(&arguments, &settings).await })
        },
    )
}

pub(super) const FETCH_ACCEPT: &str = concat!(
    "text/html,application/xhtml+xml,application/xml;q=0.9,",
    "image/avif,image/webp,image/apng,*/*;q=0.8"
);
pub(super) const FETCH_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

pub(super) const HONEST_USER_AGENT: &str = "vibe-cli";

const CHALLENGE_STATUS: u16 = 403;
const CHALLENGE_HEADER: &str = "cf-mitigated";
const CHALLENGE_VALUE: &str = "challenge";

pub(super) async fn run_web_fetch(
    arguments: &Value,
    settings: &WebFetchConfig,
) -> Result<ToolExecutionOutput, ToolError> {
    let url = fetch_url(arguments)?;
    let timeout = fetch_timeout(arguments, settings)?;
    let host = url.host_str().unwrap_or("the requested host").to_owned();
    let approved = url_origin(&url)
        .ok_or_else(|| ToolError::Execution(format!("`{host}` names no host a fetch can reach")))?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .http1_title_case_headers()
        .timeout(timeout)
        .build()
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    let send = |target: Url, agent: String| {
        let headers = request_headers(&target, &agent);
        let request = client.get(target);
        let host = host.clone();
        async move {
            request.headers(headers?).send().await.map_err(|error| {
                if error.is_timeout() {
                    ToolError::Execution(format!(
                        "fetching from {host} timed out after {} seconds",
                        timeout.as_secs()
                    ))
                } else {
                    ToolError::Execution(format!("fetching from {host} failed"))
                }
            })
        }
    };
    let raw = arguments["url"].as_str().unwrap_or_default().trim();
    let written = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{}", raw.trim_start_matches('/'))
    };
    let mut current = url.clone();
    let mut shown = httpx_rendering(&current, &written);
    let mut agent = settings.user_agent.clone();
    let mut hop = 0_usize;
    let response = loop {
        let mut response = send(current.clone(), agent.clone()).await?;
        if is_challenge(&response) {
            agent = HONEST_USER_AGENT.to_owned();
            response = send(current.clone(), agent.clone()).await?;
        }
        let Some(location) = redirect_location(&response) else {
            break response;
        };
        if hop == MAX_FETCH_REDIRECTS {
            return Err(ToolError::Execution(format!(
                "fetching from {host} exceeded {MAX_FETCH_REDIRECTS} redirects"
            )));
        }
        let next = current.join(&location).map_err(|_| {
            ToolError::Execution(format!("fetching from {host} was redirected to no URL"))
        })?;
        match url_origin(&next) {
            Some(origin) if origin == approved => {}
            Some(origin) => {
                return Err(ToolError::Execution(format!(
                    "fetching from {approved} was redirected to {origin}, which needs its own \
                     web_fetch approval"
                )));
            }
            None => {
                return Err(ToolError::Execution(format!(
                    "fetching from {host} was redirected to no http or https URL"
                )));
            }
        }
        shown = httpx_rendering(&next, &location);
        current = next;
        hop += 1;
    };
    let status = response.status();
    if status.is_client_error() || status.is_server_error() {
        return Err(ToolError::Execution(format!(
            "fetching from {host} returned HTTP {}",
            status.as_u16()
        )));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("text/plain")
        .to_owned();
    let encodings = response
        .headers()
        .get_all(reqwest::header::CONTENT_ENCODING)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .collect::<Vec<_>>();
    let raw = response
        .bytes()
        .await
        .map_err(|_| ToolError::Execution(format!("fetching from {host} failed")))?;
    let decoded = decode_content(&raw, &encodings).map_err(|_| {
        ToolError::Execution(format!(
            "the body from {host} does not decode as its Content-Encoding says"
        ))
    })?;
    let body = String::from_utf8_lossy(&decoded).into_owned();
    let text = if content_type.contains("text/html") {
        markdown::html_to_markdown(&body).map_err(|error| ToolError::Execution(error.0))?
    } else {
        body
    };
    let limit = settings.max_content_bytes;
    let truncated = text.len() > limit;
    let content = if truncated {
        let mut boundary = limit;
        while boundary > 0 && !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        format!(
            "{}\n\n[content truncated at {boundary} bytes]",
            &text[..boundary]
        )
    } else {
        text
    };
    Ok(Document::new()
        .field("url", shown.clone())
        .field("content", content)
        .field("content_type", content_type)
        .field("was_truncated", truncated)
        .into_output(json!({"kind": "webFetch", "url": shown})))
}

pub(super) const FETCH_ACCEPT_ENCODING: &str = "gzip, deflate, zstd";

fn request_headers(target: &Url, agent: &str) -> Result<reqwest::header::HeaderMap, ToolError> {
    use reqwest::header::{
        ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE, CONNECTION, HOST, HeaderMap, HeaderValue,
        USER_AGENT,
    };
    let invalid = |field: &str| ToolError::Execution(format!("the {field} header is not valid"));
    let authority = match (target.host_str(), target.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_owned(),
        (None, _) => String::new(),
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        HOST,
        HeaderValue::from_str(&authority).map_err(|_| invalid("Host"))?,
    );
    headers.insert(
        ACCEPT_ENCODING,
        HeaderValue::from_static(FETCH_ACCEPT_ENCODING),
    );
    headers.insert(CONNECTION, HeaderValue::from_static("keep-alive"));
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(agent).map_err(|_| invalid("User-Agent"))?,
    );
    headers.insert(ACCEPT, HeaderValue::from_static(FETCH_ACCEPT));
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static(FETCH_ACCEPT_LANGUAGE),
    );
    Ok(headers)
}

pub(super) fn decode_content(body: &[u8], encodings: &[String]) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;

    let applied = encodings
        .iter()
        .flat_map(|value| value.split(','))
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| matches!(value.as_str(), "gzip" | "deflate" | "zstd"))
        .collect::<Vec<_>>();
    let mut data = body.to_vec();
    for encoding in applied.iter().rev() {
        if data.is_empty() {
            break;
        }
        let mut decoded = Vec::new();
        match encoding.as_str() {
            "gzip" => {
                flate2::read::GzDecoder::new(data.as_slice()).read_to_end(&mut decoded)?;
            }
            "deflate" => {
                if flate2::read::ZlibDecoder::new(data.as_slice())
                    .read_to_end(&mut decoded)
                    .is_err()
                {
                    decoded.clear();
                    flate2::read::DeflateDecoder::new(data.as_slice()).read_to_end(&mut decoded)?;
                }
            }
            _ => decoded = zstd::stream::decode_all(data.as_slice())?,
        }
        data = decoded;
    }
    Ok(data)
}

pub(super) fn url_origin(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str().filter(|host| !host.is_empty())?;
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

fn redirect_location(response: &reqwest::Response) -> Option<String> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    response
        .headers()
        .get(reqwest::header::LOCATION)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

pub(super) fn httpx_rendering(url: &Url, written: &str) -> String {
    let after_scheme = match written.find("://") {
        Some(index) => &written[index + 3..],
        None => match written.strip_prefix("//") {
            Some(rest) => rest,
            None => return url.as_str().to_owned(),
        },
    };
    let path_is_empty = !after_scheme
        .find(['/', '?', '#'])
        .is_some_and(|index| after_scheme[index..].starts_with('/'));
    if path_is_empty && url.path() == "/" {
        format!(
            "{}{}",
            &url[..url::Position::BeforePath],
            &url[url::Position::AfterPath..]
        )
    } else {
        url.as_str().to_owned()
    }
}

fn is_challenge(response: &reqwest::Response) -> bool {
    response.status().as_u16() == CHALLENGE_STATUS
        && response
            .headers()
            .get(CHALLENGE_HEADER)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value == CHALLENGE_VALUE)
}
