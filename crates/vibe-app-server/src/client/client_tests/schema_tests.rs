use super::*;
use vibe_core::llm::error::{
    BackendError, BackendErrorSource, CallFailure, PayloadSummary, WrappedCause,
};
use vibe_core::provider::CallError;

fn classified(failure: CallFailure) -> DriverError {
    DriverError::Provider(ProviderError::Call(Box::new(CallError {
        failure,
        appended: None,
    })))
}

fn backend_error(status: u16, body: &str) -> BackendError {
    BackendError {
        provider: "mistral".to_owned(),
        endpoint: "https://api.mistral.ai".to_owned(),
        status: Some(status),
        reason: None,
        headers: std::collections::BTreeMap::new(),
        body_text: body.to_owned(),
        parsed_error: None,
        model: "m".to_owned(),
        payload_summary: PayloadSummary {
            model: "m".to_owned(),
            message_count: 1,
            approx_chars: 1,
            temperature: 0.2,
            has_tools: false,
            tool_choice: None,
        },
        api_key_origin: None,
        source: BackendErrorSource::Status,
    }
}

#[test]
fn a_classified_failure_publishes_its_provider_and_model() {
    let error = classified(CallFailure::IncompleteStream {
        provider: "mistral".to_owned(),
        model: "m".to_owned(),
    });
    let public = public_driver_error(&error);
    assert_eq!(public.code.as_deref(), Some("incomplete_stream"));
    assert_eq!(public.details, json!({"provider": "mistral", "model": "m"}));
}

#[test]
fn driver_failures_classify_into_the_reference_error_vocabulary() {
    for (error, expected) in [
        (
            DriverError::Provider(ProviderError::ContextOverflow),
            TurnErrorCode::ContextTooLong,
        ),
        (
            DriverError::Provider(ProviderError::Refusal("no".to_owned())),
            TurnErrorCode::Refusal,
        ),
        (
            DriverError::Provider(ProviderError::HttpStatus { status: 429 }),
            TurnErrorCode::RateLimit,
        ),
        (
            DriverError::Provider(ProviderError::HttpStatus { status: 503 }),
            TurnErrorCode::BackendError,
        ),
        (
            classified(CallFailure::IncompleteStream {
                provider: "mistral".to_owned(),
                model: "m".to_owned(),
            }),
            TurnErrorCode::IncompleteStream,
        ),
        (
            classified(CallFailure::InvalidModel(Box::new(backend_error(
                400,
                "invalid_model",
            )))),
            TurnErrorCode::InvalidModel,
        ),
        (
            classified(CallFailure::Wrapped {
                provider: "mistral".to_owned(),
                model: "m".to_owned(),
                cause: WrappedCause::Backend(Box::new(backend_error(401, "{}"))),
            }),
            TurnErrorCode::InvalidApiKey,
        ),
        (
            classified(CallFailure::ResponseTooLong {
                provider: "mistral".to_owned(),
                model: "m".to_owned(),
                cause: Box::new(backend_error(422, "max_tokens_exceeded")),
            }),
            TurnErrorCode::ResponseTooLong,
        ),
        (
            DriverError::ImageAttachment("not an image".to_owned()),
            TurnErrorCode::InvalidImageAttachment,
        ),
        (
            DriverError::Compaction("no summary".to_owned()),
            TurnErrorCode::CompactionFailed,
        ),
        (
            DriverError::Engine(EngineError::Compaction("no summary".to_owned())),
            TurnErrorCode::CompactionFailed,
        ),
    ] {
        assert_eq!(
            turn_error_code(&error),
            expected,
            "`{error}` classified wrongly"
        );
    }
}

#[test]
fn the_interactive_schema_is_camel_case_while_the_file_tools_stay_snake_case() {
    let questions = interactive_question_spec().input_schema;
    let question = &questions["$defs"]["UserQuestion"]["properties"];
    for camel in ["multiSelect", "hideOther"] {
        assert!(question.get(camel).is_some(), "missing `{camel}`");
    }
    assert!(questions["properties"].get("footerNote").is_some());

    let footer = &questions["properties"]["footerNote"];
    assert_eq!(
        footer["anyOf"],
        json!([{"type": "string"}, {"type": "null"}])
    );
    assert_eq!(footer["default"], Value::Null);
    assert!(footer.get("type").is_none());

    assert!(
        !questions.to_string().contains("minLength"),
        "the reference publishes no minLength on this schema"
    );

    assert_eq!(question["header"]["default"], "");
    assert_eq!(question["multiSelect"]["default"], false);
    assert_eq!(question["hideOther"]["default"], false);
    assert_eq!(
        questions["$defs"]["QuestionChoice"]["properties"]["description"]["default"],
        ""
    );

    let directory = tempfile::tempdir().expect("workspace");
    let workspace =
        Arc::new(vibe_core::workspace::Workspace::open(directory.path()).expect("workspace"));
    let review = Arc::new(vibe_core::workspace::ReviewManager::new(workspace.clone()));
    let tools = ToolRegistry::default();
    vibe_core::workspace::WorkspaceTools::new(workspace, review)
        .register(
            &tools,
            &vibe_core::policy::ToolGuard::new(
                vibe_core::policy::PermissionStore::default(),
                Arc::new(DenyEveryApproval),
            ),
        )
        .expect("workspace tools register");
    let edit = tools
        .list()
        .into_iter()
        .find(|spec| spec.name == "edit")
        .expect("edit is published");
    for snake in ["file_path", "old_string", "new_string", "replace_all"] {
        assert!(
            edit.input_schema["properties"].get(snake).is_some(),
            "missing `{snake}`"
        );
    }
}

#[test]
fn the_plan_review_schema_is_the_bare_reference_object() {
    assert_eq!(
        interactive_plan_review_spec().input_schema,
        json!({"type": "object", "properties": {}})
    );
}

#[tokio::test]
async fn a_question_with_a_single_option_fails_naming_its_index() {
    let (sender, _receiver) = tokio::sync::mpsc::channel::<InteractiveCallbackRequest>(1);
    let tools = ToolRegistry::default();
    InteractiveSessionToolFactory {
        sender: crate::client::interactive::CallbackChannel::Shared(sender),
        plan_directory: None,
    }
    .register("session", &tools)
    .expect("question tool registers");

    let error = tools
        .invoke(
            "ask_user_question",
            ToolInvocation {
                call_id: "question-1".to_owned(),
                arguments: json!({
                    "questions": [
                        {"question": "ok?", "options": [{"label": "a"}, {"label": "b"}]},
                        {"question": "which?", "options": [{"label": "only"}]},
                    ]
                }),
            },
        )
        .await
        .expect_err("a single-option question is under-specified");

    assert!(
        error.to_string().contains("$.questions[1].options"),
        "the failure must name the offending question: {error}"
    );
}
