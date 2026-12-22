use super::*;

fn port_only_methods() -> Vec<&'static str> {
    routed_methods()
        .into_iter()
        .filter(|method| !is_server_method(method))
        .collect()
}

#[test]
fn a_stdio_client_cannot_reach_a_port_only_method() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::Stdio);
    initialize(&mut connection);
    assert!(!port_only_methods().is_empty());
    for method in port_only_methods() {
        let batch = connection.dispatch(&request(9, method, json!({})));
        let frame = decode_frame(&batch.outbound[0]).expect("an answer");
        let code = match frame {
            Envelope::Error(ErrorResponse { error, .. }) => Some(error.code),
            _ => None,
        };
        assert_eq!(
            code,
            Some(ProtocolErrorCode::MethodNotFound),
            "{method} answered a stdio client"
        );
    }
}

#[test]
fn the_handshake_accepts_the_reference_capability_set() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    let response = initialize_with(
        &mut connection,
        json!({
            "callbackKinds": ["approval"],
            "clientTools": ["filesystem/read"],
            "disabledNotifications": ["runtime/updated"]
        }),
    );
    assert_eq!(connection.state(), ConnectionState::Ready);
    assert_eq!(
        response,
        json!({"serverInfo": {"name": "vibe-app-server", "version": env!("CARGO_PKG_VERSION")}}),
        "the handshake answers the server's identity and nothing else"
    );

    let mut fresh = server.connect(TransportKind::InProcess);
    let accepted = fresh.dispatch(&request(
        1,
        "initialize",
        json!({
            "clientInfo": {"name": "test", "version": "1"},
            "capabilities": {"invented": true}
        }),
    ));
    assert!(
        !matches!(
            decode_frame(&accepted.outbound[0]).expect("an answer"),
            Envelope::Error(_)
        ),
        "an undeclared capability is ignored, not refused"
    );
    assert_eq!(
        fresh.state(),
        ConnectionState::AwaitingInitialized,
        "the accepted `initialize` waits for the client's `initialized`"
    );
}

#[test]
fn a_muted_notification_is_dropped_and_a_sequenced_event_is_not() {
    let workspaces = [
        tempfile::tempdir().expect("workspace"),
        tempfile::tempdir().expect("workspace"),
    ];
    for workspace in &workspaces {
        std::fs::write(workspace.path().join("AGENTS.md"), "guidance\n").expect("fixture");
    }
    let open_session = |connection: &mut ServerConnection, workspace: &std::path::Path| {
        let started = connection.dispatch(&request(
            2,
            "session/start",
            json!({"sessionId": "session-1", "workingDirectory": workspace}),
        ));
        assert_eq!(started.outbound.len(), 2);
    };
    let trust = |connection: &mut ServerConnection, workspace: &std::path::Path| {
        connection.dispatch(&request(
            3,
            "workspace/trust/decision",
            json!({
                "sessionId": "session-1",
                "cwd": workspace,
                "decision": "trust_cwd"
            }),
        ))
    };

    let server = AppServer::default();
    let mut listening = server.connect(TransportKind::InProcess);
    initialize_with(&mut listening, json!({"callbackKinds": ["approval"]}));
    open_session(&mut listening, workspaces[0].path());
    assert_eq!(
        trust(&mut listening, workspaces[0].path()).outbound.len(),
        2,
        "an unmuted client receives the response and the notification"
    );

    let server = AppServer::default();
    let mut muted = server.connect(TransportKind::InProcess);
    initialize_with(
        &mut muted,
        json!({
            "callbackKinds": ["approval"],
            "disabledNotifications": ["runtime/updated"]
        }),
    );
    open_session(&mut muted, workspaces[1].path());
    let batch = trust(&mut muted, workspaces[1].path());
    assert_eq!(
        batch.outbound.len(),
        1,
        "a muted client receives the response alone"
    );
    assert!(matches!(
        decode_frame(&batch.outbound[0]).expect("trust answer"),
        Envelope::Success(_)
    ));

    muted.dispatch(&request(
        4,
        "turn/start",
        json!({"sessionId": "session-1", "message": [{"type": "text", "text": "hello"}]}),
    ));
    let started = server
        .turn_started("session-1", "turn-1")
        .expect("the turn starts");
    assert!(matches!(
        decode_frame(&started[0]).expect("started notification"),
        Envelope::Notification(Notification { ref params, .. })
            if params["eventId"] == json!(2)
    ));
    assert!(
        muted.delivers(&started[0]),
        "a sequenced event is delivered even when its name is muted"
    );
}

#[test]
fn session_updated_names_the_turn_the_callback_and_the_failure() {
    let patch_status = |frame: &[u8]| -> Value {
        match decode_frame(frame).expect("status notification") {
            Envelope::Notification(Notification { method, params, .. }) => {
                assert_eq!(method, "session/updated");
                assert_eq!(params["sessionId"], json!("session-1"));
                assert!(params["emittedAt"].is_u64(), "the status is timestamped");
                assert_eq!(params["patch"][1]["path"], json!("/updatedAt"));
                assert_eq!(params["patch"][0]["path"], json!("/status"));
                params["patch"][0]["value"].clone()
            }
            other => unreachable!("expected a status notification: {other:?}"),
        }
    };

    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    connection.dispatch(&request(
        3,
        "turn/start",
        json!({"sessionId": "session-1", "message": [{"type": "text", "text": "hello"}]}),
    ));
    let started = server
        .turn_started("session-1", "turn-1")
        .expect("the turn starts");
    assert_eq!(
        patch_status(&started[1]),
        json!({"type": "running", "activeTurnId": "turn-1"})
    );

    let (callback_id, delivery) = connection
        .request_callback(
            "session-1",
            "turn-1",
            EngineCallbackKind::Approval,
            "May I run this?",
        )
        .expect("the callback is delivered");
    assert_eq!(
        patch_status(&delivery[delivery.len() - 2]),
        json!({
            "type": "blocked",
            "activeTurnId": "turn-1",
            "callbackId": callback_id,
            "reason": "approval",
        })
    );

    let mut arriving = server.connect(TransportKind::InProcess);
    initialize_with(&mut arriving, json!({"callbackKinds": ["approval"]}));
    let attachment = arriving.attachment_frames("session-1");
    assert!(matches!(
        decode_frame(&attachment[0]).expect("snapshot"),
        Envelope::Notification(Notification { ref method, ref params, .. })
            if method == "session/snapshot"
                && params["state"]["eventId"] == params["eventId"]
    ));
    assert!(matches!(
        decode_frame(&attachment[1]).expect("redelivered callback"),
        Envelope::Request(ServerRequest { ref method, ref params, .. })
            if method == "callback/call"
                && params["callback"]["callbackId"] == json!(callback_id)
    ));

    let failed = server
        .fail_turn(
            "session-1",
            "turn-1",
            "the provider refused",
            TurnErrorCode::Refusal,
        )
        .expect("the turn fails");
    let status = failed
        .iter()
        .find(|frame| {
            matches!(
                decode_frame(frame),
                Ok(Envelope::Notification(Notification { ref method, .. }))
                    if method == "session/updated"
            )
        })
        .expect("the failure publishes a status");
    assert_eq!(patch_status(status), json!({"type": "idle"}));
}

#[test]
fn stats_updated_carries_the_whole_snapshot_and_the_session_token_usage() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    connection.dispatch(&request(
        3,
        "turn/start",
        json!({"sessionId": "session-1", "message": [{"type": "text", "text": "hello"}]}),
    ));
    server
        .turn_started("session-1", "turn-1")
        .expect("the turn starts");
    server
        .record_turn_stats("session-1", "turn-1", 900, 300, 0)
        .expect("the usage is recorded");
    let frame = server
        .check_turn_stats("session-1", "turn-1")
        .expect("the usage is checked")
        .expect("a new context size publishes");
    let Envelope::Notification(Notification { method, params, .. }) =
        decode_frame(&frame).expect("stats notification")
    else {
        unreachable!("the usage is published as a notification");
    };
    assert_eq!(method, "session/statsUpdated");
    assert_eq!(params["sessionId"], json!("session-1"));
    assert!(params["eventId"].as_u64().is_some_and(|id| id > 0));
    assert!(params["emittedAt"].is_u64());
    assert!(params["contextWindow"].is_u64(), "a threshold is published");
    assert_eq!(
        sorted(
            params["stats"]
                .as_object()
                .expect("the snapshot is an object")
                .keys()
        ),
        [
            "cachedInputPricePerMillion",
            "contextTokens",
            "inputPricePerMillion",
            "lastTurnCachedTokens",
            "lastTurnCompletionTokens",
            "lastTurnDuration",
            "lastTurnPromptTokens",
            "outputPricePerMillion",
            "sessionCachedTokens",
            "sessionCompletionTokens",
            "sessionPromptTokens",
            "steps",
            "tokensPerSecond",
            "toolCallsAgreed",
            "toolCallsFailed",
            "toolCallsRejected",
            "toolCallsSucceeded",
        ],
        "the reference declares seventeen fields"
    );
    assert_eq!(params["stats"]["contextTokens"], json!(1_200));
    assert_eq!(params["stats"]["sessionPromptTokens"], json!(900));
    assert!(
        params["stats"]["lastTurnDuration"]
            .as_f64()
            .is_some_and(|seconds| seconds > 0.0),
        "{}",
        params["stats"]
    );

    let read = connection.dispatch(&request(
        4,
        "session/read",
        json!({"sessionId": "session-1"}),
    ));
    let Envelope::Success(SuccessResponse { result, .. }) =
        decode_frame(&read.outbound[0]).expect("session state")
    else {
        unreachable!("session/read answers");
    };
    assert_eq!(
        result["state"]["session"]["tokenUsage"],
        json!({"inputTokens": 900, "outputTokens": 300, "totalTokens": 1_200})
    );
}

#[test]
fn an_unloadable_skill_is_reported_on_diagnostics_list() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let workspace = temporary.path().join("workspace");
    let broken = workspace.join(".vibe/skills/broken");
    std::fs::create_dir_all(&broken).expect("skill directory");
    std::fs::write(broken.join("SKILL.md"), "no frontmatter here\n").expect("skill fixture");
    let workspace_service = WorkspaceService::new(
        crate::workspace::WorkspacePaths {
            vibe_home: temporary.path().join("home"),
            working_directory: workspace.clone(),
            session_root: temporary.path().join("sessions"),
        },
        true,
    )
    .expect("service");
    let server = AppServer::with_workspace_service(workspace_service);
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);

    for (id, session) in [(2, "session-1"), (3, "session-2")] {
        connection.dispatch(&request(
            id,
            "session/start",
            json!({"sessionId": session, "workingDirectory": workspace}),
        ));
    }
    let listed = connection.dispatch(&request(
        4,
        "diagnostics/list",
        json!({"sessionId": "session-1"}),
    ));
    let Envelope::Success(SuccessResponse { result, .. }) =
        decode_frame(&listed.outbound[0]).expect("diagnostics answer")
    else {
        unreachable!("diagnostics/list answers");
    };

    let issues = result["issues"].as_array().expect("an issues array");
    let skill_issues = issues
        .iter()
        .filter(|issue| {
            issue["file"]
                .as_str()
                .is_some_and(|file| std::path::Path::new(file).ends_with("broken/SKILL.md"))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        skill_issues.len(),
        1,
        "one issue names the file, once across both sessions: {issues:?}"
    );
    assert!(
        skill_issues[0]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("Failed to load:")),
        "{skill_issues:?}"
    );
}

#[test]
fn runtime_read_reports_the_live_catalogs_configuration_and_accounting() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    let runtime = call(&mut connection, 10, "runtime/read")["runtime"].clone();

    let agents = call(&mut connection, 11, "agents/list");
    let skills = call(&mut connection, 12, "skills/list");
    assert_eq!(runtime["agents"], agents["agents"]);
    assert_eq!(runtime["skills"], skills["skills"]);
    assert_eq!(runtime["activeAgent"], agents["active"]);
    assert!(
        runtime["agents"]
            .as_array()
            .is_some_and(|agents| !agents.is_empty()),
        "the shipped profiles are published: {runtime}"
    );
    assert_eq!(
        runtime["tools"],
        call(&mut connection, 13, "tools/list")["tools"]
    );

    let stats = call(&mut connection, 14, "stats/read");
    assert_eq!(runtime["stats"], stats["stats"]);
    assert_eq!(runtime["contextWindow"], stats["contextWindow"]);
    assert_eq!(
        runtime["stats"]
            .as_object()
            .expect("the snapshot is an object")
            .len(),
        17,
        "the live snapshot is the one the notification carries"
    );

    assert!(runtime.get("baseConfig").is_none());
    assert!(
        runtime["config"]["activeModel"]["name"]
            .as_str()
            .is_some_and(|name| !name.is_empty()),
        "the active model is named: {}",
        runtime["config"]
    );
    assert!(runtime["config"]["transcribeModels"].is_array());
    assert!(runtime["hooksCount"].is_u64());
    assert!(runtime["issues"].is_array());
}

#[test]
fn the_published_session_names_its_model_and_agent() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    let batch = connection.dispatch(&request(
        2,
        "session/start",
        json!({
            "sessionId": "session-1",
            "workingDirectory": "/workspace",
            "model": "devstral-small",
            "agent": "plan"
        }),
    ));
    assert_eq!(batch.outbound.len(), 2);
    let session = call(&mut connection, 10, "session/read")["state"]["session"].clone();
    assert_eq!(session["model"], json!("devstral-small"));
    assert_eq!(
        session["agent"],
        json!({
            "name": "plan",
            "displayName": "Plan",
            "description": "Read-only agent for exploration and planning",
            "safety": "safe",
            "agentType": "agent",
        })
    );
    assert_eq!(
        call(&mut connection, 11, "agents/list")["active"],
        session["agent"]
    );
}

#[test]
fn a_session_carries_the_compaction_policy_its_configuration_declares() {
    let temporary = tempfile::tempdir().expect("temporary home");
    let home = temporary.path().join("home");
    std::fs::create_dir_all(&home).expect("home directory");
    std::fs::write(
        home.join("config.toml"),
        concat!(
            "auto_compact_threshold = 30000\n",
            "compaction_prompt_id = \"terse\"\n",
            "context_warnings = true\n",
            "raise_on_compaction_failure = true\n",
            "active_model = \"tuned\"\n",
            "[[models]]\n",
            "name = \"tuned-model\"\n",
            "provider = \"mistral\"\n",
            "alias = \"tuned\"\n",
        ),
    )
    .expect("configuration fixture");
    std::fs::create_dir_all(home.join("prompts")).expect("prompt directory");
    std::fs::write(home.join("prompts/terse.md"), "Summarize tersely.\n").expect("prompt fixture");
    let workspace_service = WorkspaceService::new(
        crate::workspace::WorkspacePaths {
            vibe_home: home,
            working_directory: temporary.path().join("workspace"),
            session_root: temporary.path().join("sessions"),
        },
        false,
    )
    .expect("workspace service");
    let server = AppServer::with_workspace_service(workspace_service);
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);

    let session = server.session("session-1").expect("the session is open");
    assert_eq!(session.compaction.auto_compact_threshold, 30_000);
    assert_eq!(
        server.workspace.context_window(),
        30_000,
        "the published threshold and the policy read the same key"
    );
    assert_eq!(
        session.compaction.compaction_model.as_deref(),
        Some("tuned-model")
    );
    assert_eq!(session.compaction.compaction_prompt_id, "terse");
    assert!(session.compaction.context_warnings);
    assert!(session.compaction.raise_on_compaction_failure);
}

#[test]
fn config_read_reports_the_harness_a_launch_resolved() {
    let temporary = crate::test_root::tempdir().expect("temporary home");
    let workspace_service = WorkspaceService::new(
        crate::workspace::WorkspacePaths {
            vibe_home: temporary.path().join("home"),
            working_directory: temporary.path().join("workspace"),
            session_root: temporary.path().join("sessions"),
        },
        false,
    )
    .expect("workspace service");
    let server = AppServer::with_workspace_service(workspace_service)
        .using_harness_selection(crate::harness::HarnessSelection::resolve(true, false));
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    connection.dispatch(&request(
        2,
        "session/start",
        json!({"sessionId": "session-1", "workingDirectory": "/workspace"}),
    ));

    let read = host_call(&mut connection, 10, "config/read");
    assert_eq!(read["harnessSelectionSource"], json!("flag"));
    assert_eq!(read["startupIssue"], Value::Null);
}

#[test]
fn the_configuration_envelopes_are_the_reference_shapes() {
    let temporary = tempfile::tempdir().expect("temporary home");
    let workspace_service = WorkspaceService::new(
        crate::workspace::WorkspacePaths {
            vibe_home: temporary.path().join("home"),
            working_directory: temporary.path().join("workspace"),
            session_root: temporary.path().join("sessions"),
        },
        false,
    )
    .expect("workspace service");
    let server = AppServer::with_workspace_service(workspace_service);
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);

    let read = call(&mut connection, 10, "config/read");
    assert_eq!(
        read.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "config",
            "harnessSelectionSource",
            "hooksCount",
            "mcpServersEnabled",
            "mcpServersTotal",
            "skillsCount",
            "startupIssue",
            "strippedHistoryImages"
        ]
    );
    assert!(read["harnessSelectionSource"].is_null());
    let host = host_call(&mut connection, 13, "config/read");
    assert_eq!(host["harnessSelectionSource"], json!("default"));
    assert!(host["startupIssue"].is_null());
    assert_eq!(
        read["config"]
            .as_object()
            .expect("the view is an object")
            .len(),
        30,
        "the view is the whole `ConfigView`"
    );
    assert!(read["strippedHistoryImages"].is_u64());

    let reload = call(&mut connection, 11, "config/reload");
    assert_eq!(
        reload.keys().map(String::as_str).collect::<Vec<_>>(),
        ["runtime", "status", "strippedHistoryImages"]
    );
    assert!(reload["runtime"]["config"]["activeModel"].is_object());

    let patched = connection.dispatch(&request(
        12,
        "config/patch",
        json!({
            "sessionId": "session-1",
            "ops": [{"op": "set", "path": "/theme", "value": "nord"}],
        }),
    ));
    let Envelope::Success(SuccessResponse { result, .. }) =
        decode_frame(&patched.outbound[0]).expect("patch answer")
    else {
        unreachable!("config/patch answers");
    };
    assert_eq!(
        result.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "failures",
            "rejected",
            "runtime",
            "status",
            "strippedHistoryImages"
        ]
    );
    assert_eq!(result["rejected"], json!(false));
    assert_eq!(result["failures"], json!([]));
    assert_eq!(result["runtime"]["config"]["theme"], json!("nord"));
}

#[test]
fn runtime_read_reports_the_session_log_summary() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    let answer = call(&mut connection, 10, "runtime/read");
    let log = &answer["sessionLog"];
    assert_eq!(
        sorted(log.as_object().expect("the summary is an object").keys()),
        [
            "enabled",
            "needsInitialAutoTitle",
            "path",
            "persisted",
            "sessionId",
            "title",
        ]
    );
    assert_eq!(log["enabled"], json!(true));
    assert_eq!(log["persisted"], json!(false));
    assert_eq!(log["sessionId"], json!("session-1"));
    assert_eq!(log["path"], Value::Null);
    assert_eq!(answer["ready"], json!(true));
}

#[test]
fn account_read_classifies_the_configured_credential() {
    let temporary = tempfile::tempdir().expect("temporary");
    let vibe_home = temporary.path().join("vibe-home");
    std::fs::create_dir_all(&vibe_home).expect("vibe home");
    std::fs::write(
        vibe_home.join("config.toml"),
        "[[providers]]\nname = \"mistral\"\napi_base = \"https://api.mistral.ai/v1\"\n\
         api_key_env_var = \"VIBE_ACCOUNT_READ_TEST_UNSET_KEY\"\nbackend = \"mistral\"\n",
    )
    .expect("config");
    let working_directory = temporary.path().join("workspace");
    std::fs::create_dir_all(&working_directory).expect("workspace");
    let workspace = WorkspaceService::new(
        crate::workspace::WorkspacePaths {
            vibe_home,
            working_directory,
            session_root: temporary.path().join("sessions"),
        },
        false,
    )
    .expect("workspace service");
    let server = AppServer::with_workspace_service(workspace);
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    let batch = connection.dispatch(&request(
        10,
        "account/read",
        json!({"sessionId": "session-1"}),
    ));
    assert!(batch.outbound.is_empty());
    let Some(DeferredWork::CloudRequest {
        request_id,
        method,
        params,
    }) = batch.deferred.into_iter().next()
    else {
        unreachable!("account/read defers to the cloud");
    };
    let answered = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(server.execute_cloud_request(request_id, method, params));
    let Envelope::Success(SuccessResponse { result, .. }) =
        decode_frame(&answered.outbound[0]).expect("an answer")
    else {
        unreachable!("account/read answers");
    };
    let account = &result["account"];
    assert_eq!(account["status"], json!("missing_key"));
    assert_eq!(account["teleportAction"]["kind"], json!("upgrade_to_pro"));
}

#[test]
fn a_local_extension_stays_routable() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    for method in port_only_methods() {
        let batch = connection.dispatch(&request(9, method, json!({"sessionId": "session-1"})));
        let frame = decode_frame(&batch.outbound[0]).expect("extension answer");
        if let Envelope::Error(ErrorResponse { error, .. }) = frame {
            assert_ne!(
                error.code,
                ProtocolErrorCode::MethodNotFound,
                "{method} is routed nowhere: {}",
                error.message
            );
        }
    }
}

#[test]
fn invalid_params_names_the_offending_value() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    let batch = connection.dispatch(&request(
        3,
        "turn/start",
        json!({"sessionId": "session-1", "message": [{"type": "text", "text": 7}]}),
    ));
    let Envelope::Error(ErrorResponse { error, .. }) =
        decode_frame(&batch.outbound[0]).expect("rejection")
    else {
        unreachable!("a malformed turn input was accepted");
    };
    assert_eq!(error.code, ProtocolErrorCode::InvalidParams);
    assert_eq!(error.data["errorCount"], json!(1));
    let issue = &error.data["issues"][0];
    assert_eq!(
        issue["path"],
        json!(["message", 0]),
        "the path names the field and index that failed: {}",
        error.data
    );
    assert!(
        issue["message"].as_str().is_some_and(|m| !m.is_empty()),
        "the issue carries a message"
    );

    let batch = connection.dispatch(&request(
        4,
        "turn/start",
        json!({"sessionId": "absent", "message": [{"type": "text", "text": "hello"}]}),
    ));
    let Envelope::Error(ErrorResponse { error, .. }) =
        decode_frame(&batch.outbound[0]).expect("rejection")
    else {
        unreachable!("an unknown session was accepted");
    };
    assert_ne!(error.code, ProtocolErrorCode::InvalidParams);
    let encoded = serde_json::to_value(&error).expect("error encodes");
    assert_eq!(
        encoded.get("data"),
        Some(&Value::Null),
        "a non-deserialization rejection carries a null data key: {encoded}"
    );
}

#[test]
fn a_dispatcher_rejection_carries_the_same_structured_detail() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    initialize(&mut connection);
    start_session(&mut connection);
    for (method, params) in [
        ("tools/list", json!({})),
        ("session/rename", json!({"sessionId": "session-1"})),
        ("loops/delete", json!({"sessionId": "session-1"})),
    ] {
        let batch = connection.dispatch(&request(5, method, params));
        let Envelope::Error(ErrorResponse { error, .. }) =
            decode_frame(&batch.outbound[0]).expect("rejection")
        else {
            unreachable!("{method} accepted parameters it should have rejected");
        };
        assert_eq!(
            error.code,
            ProtocolErrorCode::InvalidParams,
            "{method}: {}",
            error.message
        );
        assert_eq!(error.data["errorCount"], json!(1), "{method}");
        let issue = &error.data["issues"][0];
        assert!(
            issue["path"].is_array(),
            "{method} carries no path: {}",
            error.data
        );
        assert!(
            issue["message"].as_str().is_some_and(|m| !m.is_empty()),
            "{method} carries no message: {}",
            error.data
        );
    }
}

#[test]
fn callback_kinds_share_one_wire_form() {
    for (engine, wire) in [
        (EngineCallbackKind::Approval, CallbackKind::Approval),
        (EngineCallbackKind::UserInput, CallbackKind::UserInput),
        (
            EngineCallbackKind::ConnectorAuth,
            CallbackKind::ConnectorAuth,
        ),
    ] {
        assert_eq!(
            serde_json::to_value(engine).expect("engine kind"),
            serde_json::to_value(wire).expect("wire kind"),
            "{engine:?} and {wire:?} must serialize identically"
        );
    }
}

#[test]
fn an_internal_method_is_answered_in_process_only() {
    let server = AppServer::default();
    let mut stdio = server.connect(TransportKind::Stdio);
    initialize(&mut stdio);
    let batch = stdio.dispatch(&request(2, "internal/session/list", json!({})));
    let Envelope::Error(ErrorResponse { error, .. }) =
        decode_frame(&batch.outbound[0]).expect("an answer")
    else {
        unreachable!("a stdio client reached an internal method");
    };
    assert_eq!(error.code, ProtocolErrorCode::MethodNotFound);

    let mut local = server.connect(TransportKind::InProcess);
    initialize(&mut local);
    let batch = local.dispatch(&request(2, "internal/session/list", json!({})));
    let Envelope::Success(success) = decode_frame(&batch.outbound[0]).expect("an answer") else {
        unreachable!("an in-process client was refused an internal method");
    };
    assert!(success.result["sessions"].is_array());
}

fn sorted<'a>(keys: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
    let mut names = keys.map(String::as_str).collect::<Vec<_>>();
    names.sort_unstable();
    names
}
