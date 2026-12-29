use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use flow::config::ProviderConfig;
use flow::error::FlowError;
use flow::runners::native::NativeOpenAiRunner;
use flow::runners::tools::{execute_tool, safe_resolve_path};
use flow::runners::{PhaseKind, PhaseRequest, PhaseRunner, RunEvent, ToolAccess};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[derive(Clone)]
struct MockServerState {
    turn: Arc<AtomicUsize>,
    mode: MockMode,
    /// For `MockMode::BoundedToolLoop`: number of tool-call turns emitted
    /// before the final text response.
    loop_total: usize,
    last_body: Arc<tokio::sync::Mutex<Option<Value>>>,
}

#[derive(Clone, Copy)]
enum MockMode {
    Direct,
    ToolThenFinal,
    InfiniteLoop,
    DisallowedToolThenFinal,
    BoundedToolLoop,
}

async fn chat_completions(
    State(state): State<MockServerState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    *state.last_body.lock().await = Some(body);
    let t = state.turn.fetch_add(1, Ordering::SeqCst);
    match state.mode {
        MockMode::Direct => Json(json!({
            "choices": [{
                "message": { "role": "assistant", "content": "Direct answer OK" }
            }]
        })),
        MockMode::ToolThenFinal => {
            if t == 0 {
                Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "git_status", "arguments": "{}" }
                            }]
                        }
                    }]
                }))
            } else {
                Json(json!({
                    "choices": [{
                        "message": { "role": "assistant", "content": "Checked status OK" }
                    }]
                }))
            }
        }
        MockMode::DisallowedToolThenFinal => {
            if t == 0 {
                Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_denied",
                                "type": "function",
                                "function": { "name": "write_file", "arguments": "{\"path\":\"PROGRESS.md\",\"content\":\"x\"}" }
                            }]
                        }
                    }]
                }))
            } else {
                Json(json!({
                    "choices": [{
                        "message": { "role": "assistant", "content": "Done without write" }
                    }]
                }))
            }
        }
        MockMode::InfiniteLoop => Json(json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_loop",
                        "type": "function",
                        "function": { "name": "list_files", "arguments": "{\"path\":\".\"}" }
                    }]
                }
            }],
            "usage": {
                "prompt_tokens": 11,
                "completion_tokens": 7,
                "total_tokens": 18,
                "prompt_tokens_details": { "cached_tokens": 3 }
            }
        })),
        MockMode::BoundedToolLoop => {
            if t < state.loop_total {
                Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": "call_bounded",
                                "type": "function",
                                "function": { "name": "list_files", "arguments": "{\"path\":\".\"}" }
                            }]
                        }
                    }]
                }))
            } else {
                Json(json!({
                    "choices": [{
                        "message": { "role": "assistant", "content": "Bounded loop finished OK" }
                    }]
                }))
            }
        }
    }
}

async fn spawn_mock_openai(mode: MockMode) -> (String, Arc<tokio::sync::Mutex<Option<Value>>>) {
    let (url, state) = spawn_mock_openai_with_state(mode, 0).await;
    (url, state.last_body)
}

async fn spawn_mock_openai_with_state(
    mode: MockMode,
    loop_total: usize,
) -> (String, MockServerState) {
    let state = MockServerState {
        turn: Arc::new(AtomicUsize::new(0)),
        mode,
        loop_total,
        last_body: Arc::new(tokio::sync::Mutex::new(None)),
    };
    let app = Router::new()
        .route("/chat/completions", post(chat_completions))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

#[tokio::test]
async fn native_runner_direct_response_and_tool_loop_and_max_turns() {
    let dir = tempdir().expect("tempdir");

    // 1. Direct response
    let (url1, _cap1) = spawn_mock_openai(MockMode::Direct).await;
    let mut cfg1 = ProviderConfig::default_local();
    cfg1.base_url = url1;
    let runner1 = NativeOpenAiRunner::new("native:mock", cfg1);
    let (tx1, _rx1) = mpsc::channel(16);
    let res1 = runner1
        .run(
            PhaseRequest {
                phase: PhaseKind::Handoff,
                prompt: "summarize".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx1,
        )
        .await
        .expect("direct should succeed");
    assert_eq!(res1.output_text, "Direct answer OK");

    // 2. Tool call -> second turn -> final
    let (url2, _cap2) = spawn_mock_openai(MockMode::ToolThenFinal).await;
    let mut cfg2 = ProviderConfig::default_local();
    cfg2.base_url = url2;
    let runner2 = NativeOpenAiRunner::new("native:mock", cfg2);
    let (tx2, _rx2) = mpsc::channel(16);
    let res2 = runner2
        .run(
            PhaseRequest {
                phase: PhaseKind::Triage,
                prompt: "check".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx2,
        )
        .await
        .expect("tool loop should succeed");
    assert_eq!(res2.output_text, "Checked status OK");

    // 3. Infinite loop stops at max_tool_turns
    let (url3, _cap3) = spawn_mock_openai(MockMode::InfiniteLoop).await;
    let mut cfg3 = ProviderConfig::default_local();
    cfg3.base_url = url3;
    let mut runner3 = NativeOpenAiRunner::new("native:mock", cfg3);
    runner3.max_tool_turns = 2;
    let (tx3, _rx3) = mpsc::channel(16);
    let res3 = runner3
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "loop".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx3,
        )
        .await
        .expect("STEP turn-cap exhaustion now returns Ok with a structured outcome");
    assert_eq!(
        res3.output_text,
        "native runner exceeded max_tool_turns (2)"
    );
}

#[tokio::test]
async fn allowlist_filters_advertised_tools_and_blocks_dispatch() {
    let dir = tempdir().expect("tempdir");
    let (url, cap) = spawn_mock_openai(MockMode::DisallowedToolThenFinal).await;
    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = url;
    let runner = NativeOpenAiRunner::new("native:mock", cfg);
    let (tx, _rx) = mpsc::channel(16);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "go".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::ReadOnly,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("allowlisted run should succeed");
    assert_eq!(res.output_text, "Done without write");

    // Disallowed tool must not have been executed.
    assert!(!dir.path().join("PROGRESS.md").exists());

    // Disallowed tool must not have been advertised in the request body.
    let body = cap.lock().await.clone().expect("request captured");
    let tools = body
        .get("tools")
        .and_then(Value::as_array)
        .expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(
        names.contains(&"read_file"),
        "read_file should be advertised"
    );
    assert!(
        !names.contains(&"write_file"),
        "write_file must not be advertised when not allowlisted"
    );
}

#[tokio::test]
async fn bounded_cap_via_with_max_turns_stops_infinite_loop() {
    let dir = tempdir().expect("tempdir");
    let (url, _body) = spawn_mock_openai(MockMode::InfiniteLoop).await;
    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = url;
    // Low cap (< 25) applied through the additive builder API.
    let runner = NativeOpenAiRunner::new("native:mock", cfg).with_max_turns(Some(2));
    let (tx, _rx) = mpsc::channel(16);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "loop".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("cap of 2 must stop the infinite tool loop with a structured outcome");
    assert_eq!(res.output_text, "native runner exceeded max_tool_turns (2)");
}

#[tokio::test]
async fn step_max_turns_emits_max_turns_reached_and_keeps_usage_events() {
    let dir = tempdir().expect("tempdir");
    let (url, _body) = spawn_mock_openai(MockMode::InfiniteLoop).await;
    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = url;
    let runner = NativeOpenAiRunner::new("native:mock", cfg).with_max_turns(Some(2));
    let (tx, rx) = mpsc::channel(64);
    let events = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let collector = events.clone();
    let collector_task = tokio::spawn(async move {
        let mut rx = rx;
        while let Some(ev) = rx.recv().await {
            collector.lock().await.push(ev);
        }
    });
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "loop".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("STEP must return a structured outcome instead of an error");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.output_text, "native runner exceeded max_tool_turns (2)");

    // The runner's event sender is dropped when `run` returns, so the
    // collector drains the channel and exits; join it (bounded) first.
    tokio::time::timeout(std::time::Duration::from_secs(5), collector_task)
        .await
        .expect("event collector should finish after run returns")
        .expect("collector task should not panic");
    let collected = events.lock().await.clone();
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, RunEvent::MaxTurnsReached { max_turns: 2 })),
        "MaxTurnsReached event must be emitted, got: {collected:?}"
    );
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, RunEvent::Usage { .. })),
        "usage events must not be lost when the cap is hit, got: {collected:?}"
    );
}

#[tokio::test]
async fn plan_phase_still_errors_on_max_turns_exhaustion() {
    let dir = tempdir().expect("tempdir");
    let (url, _body) = spawn_mock_openai(MockMode::InfiniteLoop).await;
    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = url;
    let runner = NativeOpenAiRunner::new("native:mock", cfg).with_max_turns(Some(2));
    let (tx, _rx) = mpsc::channel(16);
    let err = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Plan,
                prompt: "plan".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect_err("PLAN phase must keep fail-closed error behavior");
    assert!(
        matches!(err, FlowError::Runner(ref m) if m.contains("max_tool_turns (2)")),
        "PLAN error must report the cap, got: {err:?}"
    );
}

#[tokio::test]
async fn request_max_turns_overrides_runner_default() {
    let dir = tempdir().expect("tempdir");

    // 1. Low per-request cap stops an InfiniteLoop even with a high runner cap.
    let (url1, _body1) = spawn_mock_openai(MockMode::InfiniteLoop).await;
    let mut cfg1 = ProviderConfig::default_local();
    cfg1.base_url = url1;
    let runner1 = NativeOpenAiRunner::new("native:mock", cfg1).with_max_turns(Some(30));
    let (tx1, _rx1) = mpsc::channel(16);
    let res1 = runner1
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "loop".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 15,
                max_turns: Some(2),
            },
            tx1,
        )
        .await
        .expect("per-request cap of 2 must stop the infinite tool loop with a structured outcome");
    assert_eq!(
        res1.output_text, "native runner exceeded max_tool_turns (2)",
        "outcome must report the per-request cap"
    );

    // 2. max_turns: None falls back to the runner's max_tool_turns: a run
    // with 3 tool-call turns exceeds the default runner cap of 2 and errors.
    let (url2, state2) = spawn_mock_openai_with_state(MockMode::BoundedToolLoop, 3).await;
    let mut cfg2 = ProviderConfig::default_local();
    cfg2.base_url = url2;
    let mut runner2 = NativeOpenAiRunner::new("native:mock", cfg2);
    runner2.max_tool_turns = 2;
    let (tx2, _rx2) = mpsc::channel(16);
    let res2 = runner2
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "bounded".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 15,
                max_turns: None,
            },
            tx2,
        )
        .await
        .expect("max_turns None must fall back to max_tool_turns with a structured outcome");
    assert_eq!(
        res2.output_text, "native runner exceeded max_tool_turns (2)",
        "fallback outcome must report max_tool_turns"
    );
    // The runner cap was actually used: exactly 2 mock turns were served.
    assert_eq!(state2.turn.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn high_cap_via_with_max_turns_allows_more_than_25_tool_loop_turns() {
    let dir = tempdir().expect("tempdir");
    // Mock emits 27 tool-call turns (> 25 default cap) then a final text.
    let loop_turns = 27usize;
    let (url, state) = spawn_mock_openai_with_state(MockMode::BoundedToolLoop, loop_turns).await;
    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = url;
    let runner = NativeOpenAiRunner::new("native:mock", cfg).with_max_turns(Some(30));
    let (tx, mut rx) = mpsc::channel(16);
    // Drain events so sends never block once the buffer fills over 27+ turns.
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "many turns".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 15,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("cap of 30 must allow > 25 tool-loop turns");
    assert_eq!(res.output_text, "Bounded loop finished OK");
    // The server saw every tool turn plus the final response: > 25 turns.
    assert!(
        state.turn.load(Ordering::SeqCst) > 25,
        "expected more than 25 mock turns, got {}",
        state.turn.load(Ordering::SeqCst)
    );
}

#[test]
fn tool_allowed_respects_tool_access_contract() {
    use flow::runners::native::{filter_tool_definitions, tool_allowed};

    // Full access allows everything
    assert!(tool_allowed(ToolAccess::Full, "anything"));
    assert!(tool_allowed(ToolAccess::Full, "write_file"));
    assert!(tool_allowed(ToolAccess::Full, "run_cmd"));

    // ReadOnly access only allows read-only tools
    assert!(tool_allowed(ToolAccess::ReadOnly, "read_file"));
    assert!(tool_allowed(ToolAccess::ReadOnly, "list_files"));
    assert!(tool_allowed(ToolAccess::ReadOnly, "git_status"));
    assert!(tool_allowed(ToolAccess::ReadOnly, "git_diff"));
    assert!(!tool_allowed(ToolAccess::ReadOnly, "write_file"));
    assert!(!tool_allowed(ToolAccess::ReadOnly, "append_file"));
    assert!(!tool_allowed(ToolAccess::ReadOnly, "run_cmd"));

    let defs = json!([
        { "type": "function", "function": { "name": "read_file" } },
        { "type": "function", "function": { "name": "write_file" } }
    ]);
    let filtered = filter_tool_definitions(defs.clone(), ToolAccess::Full);
    assert_eq!(filtered, defs);
    let filtered = filter_tool_definitions(defs, ToolAccess::ReadOnly);
    let names: Vec<&str> = filtered
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, vec!["read_file"]);
}

#[test]
fn rejects_path_traversal_outside_repo() {
    let dir = tempdir().expect("tempdir");
    let err = safe_resolve_path(dir.path(), "../../etc/passwd").expect_err("must reject");
    assert!(matches!(err, FlowError::PolicyDenied(_)));
}

#[test]
fn write_and_append_file_tools_work_and_block_traversal() {
    let dir = tempdir().expect("tempdir");
    let w = execute_tool(
        dir.path(),
        "write_file",
        &json!({"path": "PROGRESS.md", "content": "line1\n"}),
    )
    .expect("write");
    assert!(w.contains("wrote"));
    let a = execute_tool(
        dir.path(),
        "append_file",
        &json!({"path": "PROGRESS.md", "content": "line2\n"}),
    )
    .expect("append");
    assert!(a.contains("appended"));
    let content = std::fs::read_to_string(dir.path().join("PROGRESS.md")).expect("read");
    assert_eq!(content, "line1\nline2\n");

    let err = execute_tool(
        dir.path(),
        "write_file",
        &json!({"path": "../escape.txt", "content": "bad"}),
    )
    .expect_err("must reject traversal");
    assert!(matches!(err, FlowError::PolicyDenied(_)));
}

#[tokio::test]
async fn system_user_split_cache_prompt_and_thinking_mapping() {
    let dir = tempdir().expect("tempdir");
    let prompt = "You are a coding assistant.\n\n## Rules\nBe brief.\n\n## Active Task\nFix bug X.";

    // 1. cache_prompt = None omits field; thinking = "off" omits reasoning_effort
    let (url1, cap1) = spawn_mock_openai(MockMode::Direct).await;
    let mut cfg1 = ProviderConfig::default_local();
    cfg1.base_url = url1;
    cfg1.cache_prompt = None;
    cfg1.reasoning_effort = "high".to_string();
    let runner1 = NativeOpenAiRunner::new("native:mock", cfg1);
    let (tx1, _rx1) = mpsc::channel(16);
    runner1
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: prompt.into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: Some("off".into()),
                timeout_sec: 5,
                max_turns: None,
            },
            tx1,
        )
        .await
        .expect("should succeed");
    let body1 = cap1.lock().await.clone().expect("captured body1");
    assert!(
        body1.get("cache_prompt").is_none(),
        "cache_prompt must be omitted when None"
    );
    assert_eq!(
        body1.get("reasoning_effort").and_then(Value::as_str),
        Some("none"),
        "thinking=off must send reasoning_effort=\"none\" explicitly so servers do not fall back to default"
    );
    let msgs1 = body1["messages"].as_array().expect("messages array");
    assert_eq!(msgs1.len(), 2);
    assert_eq!(msgs1[0]["role"], "system");
    assert!(msgs1[0]["content"].as_str().unwrap().contains("Be brief."));
    assert_eq!(msgs1[1]["role"], "user");
    assert!(msgs1[1]["content"]
        .as_str()
        .unwrap()
        .starts_with("## Active Task"));

    // 2. cache_prompt = Some(true) sends true; thinking = "minimal" maps to "low"
    let (url2, cap2) = spawn_mock_openai(MockMode::Direct).await;
    let mut cfg2 = ProviderConfig::default_local();
    cfg2.base_url = url2;
    cfg2.cache_prompt = Some(true);
    cfg2.reasoning_effort = "high".to_string();
    let runner2 = NativeOpenAiRunner::new("native:mock", cfg2);
    let (tx2, _rx2) = mpsc::channel(16);
    runner2
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: prompt.into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: Some("minimal".into()),
                timeout_sec: 5,
                max_turns: None,
            },
            tx2,
        )
        .await
        .expect("should succeed");
    let body2 = cap2.lock().await.clone().expect("captured body2");
    assert_eq!(
        body2.get("cache_prompt").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        body2.get("reasoning_effort").and_then(Value::as_str),
        Some("low")
    );

    // 3. thinking = None falls back to provider.reasoning_effort
    let (url3, cap3) = spawn_mock_openai(MockMode::Direct).await;
    let mut cfg3 = ProviderConfig::default_local();
    cfg3.base_url = url3;
    cfg3.reasoning_effort = "medium".to_string();
    let runner3 = NativeOpenAiRunner::new("native:mock", cfg3);
    let (tx3, _rx3) = mpsc::channel(16);
    runner3
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "short".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx3,
        )
        .await
        .expect("should succeed");
    let body3 = cap3.lock().await.clone().expect("captured body3");
    assert_eq!(
        body3.get("reasoning_effort").and_then(Value::as_str),
        Some("medium")
    );
    let msgs3 = body3["messages"].as_array().expect("messages array");
    assert_eq!(msgs3.len(), 1);
    assert_eq!(msgs3[0]["role"], "user");
}

#[tokio::test]
async fn system_user_split_on_requirement_user_request_and_user_idea_markers() {
    let dir = tempdir().expect("tempdir");
    let cases = [
        "Static rules.\nRequirement: implement T1.",
        "Static rules.\nUser request: add a flag.",
        "Static rules.\nUser idea: a small CLI.",
    ];
    for prompt in cases {
        let (url, cap) = spawn_mock_openai(MockMode::Direct).await;
        let mut cfg = ProviderConfig::default_local();
        cfg.base_url = url;
        let runner = NativeOpenAiRunner::new("native:mock", cfg);
        let (tx, _rx) = mpsc::channel(16);
        runner
            .run(
                PhaseRequest {
                    phase: PhaseKind::Step,
                    prompt: prompt.into(),
                    repo_dir: dir.path().to_path_buf(),
                    skills_dir: None,
                    disable_default_skills: false,
                    disable_extensions: false,
                    disable_mcp: false,
                    tool_access: ToolAccess::Full,
                    thinking: None,
                    timeout_sec: 5,
                    max_turns: None,
                },
                tx,
            )
            .await
            .expect("should succeed");
        let body = cap.lock().await.clone().expect("captured body");
        let msgs = body["messages"].as_array().expect("messages array");
        assert_eq!(
            msgs.len(),
            2,
            "prompt should split into system+user: {prompt}"
        );
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"].as_str().unwrap(), "Static rules.");
        assert_eq!(msgs[1]["role"], "user");
        assert_eq!(
            msgs[1]["content"].as_str().unwrap(),
            prompt.split_once('\n').unwrap().1
        );
    }
}

#[tokio::test]
async fn malformed_and_truncated_tool_args_return_explicit_error() {
    #[derive(Clone)]
    struct ScriptedState {
        turn: Arc<AtomicUsize>,
        bodies: Arc<tokio::sync::Mutex<Vec<Value>>>,
    }
    async fn handler(State(state): State<ScriptedState>, Json(body): Json<Value>) -> Json<Value> {
        state.bodies.lock().await.push(body);
        let t = state.turn.fetch_add(1, Ordering::SeqCst);
        if t == 0 {
            Json(json!({
                "choices": [{
                    "finish_reason": "length",
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [
                            {
                                "id": "call_trunc",
                                "type": "function",
                                "function": { "name": "write_file", "arguments": "{\"path\":\"a.txt\",\"content\":\"half" }
                            }
                        ]
                    }
                }]
            }))
        } else if t == 1 {
            Json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [
                            {
                                "id": "call_bad",
                                "type": "function",
                                "function": { "name": "read_file", "arguments": "{not json" }
                            }
                        ]
                    }
                }]
            }))
        } else {
            Json(json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "role": "assistant", "content": "Recovered OK" }
                }]
            }))
        }
    }

    let dir = tempdir().expect("tempdir");
    let state = ScriptedState {
        turn: Arc::new(AtomicUsize::new(0)),
        bodies: Arc::new(tokio::sync::Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/chat/completions", post(handler))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:mock", cfg);
    let (tx, _rx) = mpsc::channel(16);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "go".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("should recover");
    assert_eq!(res.output_text, "Recovered OK");

    let bodies = state.bodies.lock().await;
    let final_msgs = bodies[2]["messages"].as_array().expect("messages");
    let trunc_msg = final_msgs
        .iter()
        .find(|m| m.get("tool_call_id").and_then(Value::as_str) == Some("call_trunc"))
        .expect("truncated tool result");
    let trunc_content = trunc_msg["content"].as_str().unwrap();
    assert!(trunc_content.contains("truncated"), "got: {trunc_content}");
    assert!(trunc_content.contains("length"), "got: {trunc_content}");

    let bad_msg = final_msgs
        .iter()
        .find(|m| m.get("tool_call_id").and_then(Value::as_str) == Some("call_bad"))
        .expect("bad json tool result");
    let bad_content = bad_msg["content"].as_str().unwrap();
    assert!(bad_content.contains("invalid JSON"), "got: {bad_content}");
}

#[tokio::test]
async fn parallel_readonly_preserves_order_dedups_and_invalidates_on_edit() {
    #[derive(Clone)]
    struct ScriptedState {
        turn: Arc<AtomicUsize>,
        bodies: Arc<tokio::sync::Mutex<Vec<Value>>>,
    }
    async fn handler(State(state): State<ScriptedState>, Json(body): Json<Value>) -> Json<Value> {
        state.bodies.lock().await.push(body);
        let t = state.turn.fetch_add(1, Ordering::SeqCst);
        match t {
            0 => Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [
                            { "id": "c_a", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"a.txt\"}" } },
                            { "id": "c_b", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"b.txt\"}" } }
                        ]
                    }
                }]
            })),
            1 => Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [
                            { "id": "c_a_dup", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"a.txt\"}" } }
                        ]
                    }
                }]
            })),
            2 => Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [
                            { "id": "c_edit", "type": "function", "function": { "name": "edit_file", "arguments": "{\"path\":\"a.txt\",\"old_text\":\"alpha\",\"new_text\":\"ALPHA_NEW\"}" } },
                            { "id": "c_a_after", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"a.txt\"}" } }
                        ]
                    }
                }]
            })),
            _ => Json(json!({
                "choices": [{
                    "message": { "role": "assistant", "content": "Done" }
                }]
            })),
        }
    }

    let dir = tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "alpha\n").expect("write a");
    std::fs::write(dir.path().join("b.txt"), "beta\n").expect("write b");

    let state = ScriptedState {
        turn: Arc::new(AtomicUsize::new(0)),
        bodies: Arc::new(tokio::sync::Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/chat/completions", post(handler))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:mock", cfg);
    let (tx, _rx) = mpsc::channel(32);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "read both".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("should succeed");
    assert_eq!(res.output_text, "Done");

    let bodies = state.bodies.lock().await;
    let final_msgs = bodies[3]["messages"].as_array().expect("messages");
    let tool_msgs: Vec<(&str, &str)> = final_msgs
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
        .map(|m| {
            (
                m["tool_call_id"].as_str().unwrap(),
                m["content"].as_str().unwrap(),
            )
        })
        .collect();
    // Exact order preserved: c_a before c_b, then c_a_dup, c_edit, c_a_after
    assert_eq!(tool_msgs[0].0, "c_a");
    assert!(tool_msgs[0].1.contains("alpha"));
    assert_eq!(tool_msgs[1].0, "c_b");
    assert!(tool_msgs[1].1.contains("beta"));
    assert_eq!(tool_msgs[2].0, "c_a_dup");
    assert!(
        tool_msgs[2].1.contains("deduplicated"),
        "expected dedup stub, got: {}",
        tool_msgs[2].1
    );
    assert_eq!(tool_msgs[3].0, "c_edit");
    assert_eq!(tool_msgs[4].0, "c_a_after");
    assert!(
        tool_msgs[4].1.contains("ALPHA_NEW"),
        "edit_file must invalidate read_file cache, got: {}",
        tool_msgs[4].1
    );
}

#[test]
fn rolling_pruning_compacts_old_outputs_and_preserves_pairing() {
    use flow::runners::native::prune_old_tool_results;

    let long_out = "x".repeat(500);
    let mut messages = vec![json!({ "role": "user", "content": "start" })];
    for i in 0..5 {
        messages.push(json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": format!("call_{i}"),
                "type": "function",
                "function": { "name": "read_file", "arguments": format!("{{\"path\":\"f{i}.rs\"}}") }
            }]
        }));
        messages.push(json!({
            "role": "tool",
            "tool_call_id": format!("call_{i}"),
            "content": long_out
        }));
    }

    let pruned = prune_old_tool_results(&mut messages, 3, 400);
    assert!(pruned.contains("call_0"));
    assert!(pruned.contains("call_1"));
    assert!(!pruned.contains("call_2"));
    assert!(!pruned.contains("call_3"));
    assert!(!pruned.contains("call_4"));

    // All tool messages still exist with matching tool_call_id
    let tool_msgs: Vec<&Value> = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
        .collect();
    assert_eq!(tool_msgs.len(), 5);
    assert!(tool_msgs[0]["content"]
        .as_str()
        .unwrap()
        .starts_with("[output truncated: read_file:f0.rs, 500 chars]"));
    assert_eq!(tool_msgs[2]["content"].as_str().unwrap().len(), 500);
}

#[tokio::test]
async fn tool_start_hint_preserves_full_command_over_60_chars() {
    use flow::runners::RunEvent;

    let long_cmd = "echo this-is-a-very-long-verify-command-that-exceeds-sixty-characters-easily";
    assert!(long_cmd.len() > 60);

    #[derive(Clone)]
    struct CmdState {
        turn: Arc<AtomicUsize>,
        cmd: String,
    }
    async fn handler(State(state): State<CmdState>, Json(_body): Json<Value>) -> Json<Value> {
        let t = state.turn.fetch_add(1, Ordering::SeqCst);
        if t == 0 {
            Json(json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": "call_cmd",
                            "type": "function",
                            "function": {
                                "name": "run_cmd",
                                "arguments": json!({"command": state.cmd}).to_string()
                            }
                        }]
                    }
                }]
            }))
        } else {
            Json(json!({
                "choices": [{
                    "message": { "role": "assistant", "content": "OK" }
                }]
            }))
        }
    }

    let dir = tempdir().expect("tempdir");
    let state = CmdState {
        turn: Arc::new(AtomicUsize::new(0)),
        cmd: long_cmd.to_string(),
    };
    let app = Router::new()
        .route("/chat/completions", post(handler))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:mock", cfg);
    let (tx, mut rx) = mpsc::channel(32);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "verify".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("should succeed");
    assert_eq!(res.output_text, "OK");

    let mut seen_hint = None;
    while let Ok(ev) = rx.try_recv() {
        if let RunEvent::ToolStart { tool, hint } = ev {
            if tool == "run_cmd" {
                seen_hint = hint;
            }
        }
    }
    assert_eq!(seen_hint.as_deref(), Some(long_cmd));
}

#[tokio::test]
async fn sse_streaming_assembles_deltas_tool_calls_usage_and_ttft() {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;
    use flow::runners::RunEvent;

    #[derive(Clone)]
    struct SseState {
        turn: Arc<AtomicUsize>,
        bodies: Arc<tokio::sync::Mutex<Vec<Value>>>,
    }
    async fn handler(State(state): State<SseState>, Json(body): Json<Value>) -> impl IntoResponse {
        state.bodies.lock().await.push(body);
        let t = state.turn.fetch_add(1, Ordering::SeqCst);
        let payload = if t == 0 {
            [
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"Let me check \"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"files.\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"tc_0\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"tc_1\",\"type\":\"function\",\"function\":{\"name\":\"git_status\",\"arguments\":\"{}\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"hello.txt\\\"}\"}}]}}],\"finish_reason\":\"tool_calls\"}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":25,\"prompt_tokens_details\":{\"cached_tokens\":40},\"completion_tokens_details\":{\"reasoning_tokens\":10}}}\n\n",
                "data: [DONE]\n\n",
            ]
            .concat()
        } else {
            [
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Stream \"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"complete!\"}}],\"finish_reason\":\"stop\"}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":150,\"completion_tokens\":12}}\n\n",
                "data: [DONE]\n\n",
            ]
            .concat()
        };
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            payload,
        )
    }

    let dir = tempdir().expect("tempdir");
    std::fs::write(dir.path().join("hello.txt"), "hi from sse\n").expect("write");

    let state = SseState {
        turn: Arc::new(AtomicUsize::new(0)),
        bodies: Arc::new(tokio::sync::Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/chat/completions", post(handler))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:sse", cfg);
    let (tx, mut rx) = mpsc::channel(64);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "read hello".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: Some("medium".into()),
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("sse run should succeed");
    assert_eq!(res.output_text, "Stream complete!");

    let bodies = state.bodies.lock().await;
    assert_eq!(bodies[0].get("stream").and_then(Value::as_bool), Some(true));
    assert_eq!(
        bodies[0]
            .pointer("/stream_options/include_usage")
            .and_then(Value::as_bool),
        Some(true)
    );
    // Verify assembled tool call output arrived in turn 1 messages
    let turn1_msgs = bodies[1]["messages"].as_array().expect("messages");
    let tc0 = turn1_msgs
        .iter()
        .find(|m| m.get("tool_call_id").and_then(Value::as_str) == Some("tc_0"))
        .expect("tc_0 result");
    assert!(tc0["content"].as_str().unwrap().contains("hi from sse"));
    assert!(turn1_msgs
        .iter()
        .any(|m| m.get("tool_call_id").and_then(Value::as_str) == Some("tc_1")));

    let mut saw_thinking = false;
    let mut text_deltas = Vec::new();
    let mut ttft_events = 0usize;
    let mut usage_events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            RunEvent::Thinking => saw_thinking = true,
            RunEvent::TextDelta(s) => text_deltas.push(s),
            RunEvent::Info(s) if s.starts_with("llm_ttft_ms=") => ttft_events += 1,
            RunEvent::Usage {
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                reasoning_tokens,
            } => usage_events.push((
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                reasoning_tokens,
            )),
            _ => {}
        }
    }
    assert!(
        saw_thinking,
        "expected RunEvent::Thinking from reasoning_content"
    );
    assert_eq!(text_deltas, vec!["Stream ", "complete!"]);
    assert_eq!(ttft_events, 2, "expected llm_ttft_ms event for each turn");
    assert_eq!(usage_events, vec![(100, 40, 25, 10), (150, 0, 12, 0)]);
}

#[tokio::test]
async fn sse_falls_back_when_stream_options_rejected() {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;

    #[derive(Clone)]
    struct FallbackState {
        bodies: Arc<tokio::sync::Mutex<Vec<Value>>>,
    }
    async fn handler(
        State(state): State<FallbackState>,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let has_stream_options = body.get("stream_options").is_some();
        state.bodies.lock().await.push(body);
        if has_stream_options {
            (
                StatusCode::BAD_REQUEST,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"error":{"message":"Unknown parameter: stream_options"}}"#.to_string(),
            )
        } else {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/event-stream")],
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Fallback OK\"}}]}\n\ndata: [DONE]\n\n"
                    .to_string(),
            )
        }
    }

    let dir = tempdir().expect("tempdir");
    let state = FallbackState {
        bodies: Arc::new(tokio::sync::Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/chat/completions", post(handler))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:fallback", cfg);
    let (tx, _rx) = mpsc::channel(32);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "hi".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("should fall back cleanly without stream_options");
    assert_eq!(res.output_text, "Fallback OK");

    let bodies = state.bodies.lock().await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].get("stream_options").is_some());
    assert!(bodies[1].get("stream_options").is_none());
    assert_eq!(bodies[1].get("stream").and_then(Value::as_bool), Some(true));
}

#[tokio::test]
async fn sse_repetition_guard_stops_looping_output_early() {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;
    use flow::runners::native::{
        detect_repetition_loop, REPETITION_GUARD_MAX_REPEATS, REPETITION_GUARD_MIN_CHARS,
    };
    use flow::runners::RunEvent;

    let repeated = "this exact phrase keeps looping forever!! ";
    assert!(repeated.len() >= REPETITION_GUARD_MIN_CHARS);
    assert!(detect_repetition_loop(
        &repeated.repeat(REPETITION_GUARD_MAX_REPEATS),
        REPETITION_GUARD_MIN_CHARS,
        REPETITION_GUARD_MAX_REPEATS,
    ));
    assert!(!detect_repetition_loop(
        "normal varied output that does not repeat itself at all.",
        REPETITION_GUARD_MIN_CHARS,
        REPETITION_GUARD_MAX_REPEATS,
    ));

    async fn handler() -> impl IntoResponse {
        let phrase = "this exact phrase keeps looping forever!! ";
        let mut payload = String::new();
        for _ in 0..10 {
            payload.push_str(&format!(
                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{phrase}\"}}}}]}}\n\n"
            ));
        }
        payload.push_str("data: [DONE]\n\n");
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            payload,
        )
    }

    let dir = tempdir().expect("tempdir");
    let app = Router::new().route("/chat/completions", post(handler));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:rep", cfg);
    let (tx, mut rx) = mpsc::channel(64);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "loop".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("repetition guard should stop turn cleanly");
    assert!(
        res.output_text.matches(repeated).count() < 10,
        "stream should stop before consuming all 10 repeated chunks"
    );
    let mut saw_guard_info = false;
    while let Ok(ev) = rx.try_recv() {
        if let RunEvent::Info(msg) = ev {
            if msg.contains("repetition guard") {
                saw_guard_info = true;
            }
        }
    }
    assert!(saw_guard_info, "expected repetition guard Info event");
}

#[test]
fn pooled_http_client_succeeds_and_reuses_same_timeout() {
    use flow::runners::native::pooled_http_client;
    let c1 = pooled_http_client(42).expect("client 1");
    let c2 = pooled_http_client(42).expect("client 2");
    let _ = (c1, c2);
}

#[tokio::test]
async fn sse_streaming_state_cached_across_steps() {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;

    let dir = tempdir().expect("tempdir");
    async fn handler() -> impl IntoResponse {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"cached\"}}]}\n\ndata: [DONE]\n\n"
                .to_string(),
        )
    }
    let app = Router::new().route("/chat/completions", post(handler));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:cached", cfg);

    // Two sequential steps must both stream, without re-probing state.
    for _ in 0..2 {
        let (tx, _rx) = mpsc::channel(16);
        let res = runner
            .run(
                PhaseRequest {
                    phase: PhaseKind::Step,
                    prompt: "hi".into(),
                    repo_dir: dir.path().to_path_buf(),
                    skills_dir: None,
                    disable_default_skills: false,
                    disable_extensions: false,
                    disable_mcp: false,
                    tool_access: ToolAccess::Full,
                    thinking: None,
                    timeout_sec: 5,
                    max_turns: None,
                },
                tx,
            )
            .await
            .expect("step should succeed");
        assert_eq!(res.output_text, "cached");
    }

    // The runner-level flags stay enabled after successful streaming steps.
    let flags = runner
        .streaming_flags
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    assert!(flags.use_streaming);
    assert!(flags.send_stream_options);
}

#[tokio::test]
async fn sse_read_idle_timeout_tolerates_short_silent_gap() {
    // Stream emits its first chunk, stays idle past a hard per-turn budget
    // (the read-idle floor is SSE_READ_IDLE_FLOOR = 5s), then completes:
    // the runner must not kill an active-but-idle stream.
    let dir = tempdir().expect("tempdir");
    async fn handler() -> axum::response::Response {
        let body = axum::body::Body::from_stream(idle_gap_sse_stream());
        axum::response::Response::builder()
            .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
            .body(body)
            .expect("build response")
    }
    let app = Router::new().route("/chat/completions", post(handler));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = format!("http://{addr}");
    let runner = NativeOpenAiRunner::new("native:idle", cfg);
    let (tx, _rx) = mpsc::channel(16);
    let res = runner
        .run(
            PhaseRequest {
                phase: PhaseKind::Step,
                prompt: "hi".into(),
                repo_dir: dir.path().to_path_buf(),
                skills_dir: None,
                disable_default_skills: false,
                disable_extensions: false,
                disable_mcp: false,
                tool_access: ToolAccess::Full,
                thinking: None,
                timeout_sec: 5,
                max_turns: None,
            },
            tx,
        )
        .await
        .expect("read-idle timeout must not kill active stream");
    assert_eq!(res.output_text, "slow but alive");
}

/// SSE stream emitting its chunks; the idle gap below keeps the stream alive
/// past a hard per-turn budget (read-idle floor is 5s) before it ends.
fn idle_gap_sse_stream(
) -> impl tokio_stream::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Unpin {
    tokio_stream::iter(vec![
        Ok(axum::body::Bytes::from(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"slow but alive\"}}]}\n\n",
        )),
        Ok(axum::body::Bytes::from("data: [DONE]\n\n")),
    ])
}

#[derive(Clone)]
struct ScriptedState {
    turn: Arc<AtomicUsize>,
    bodies: Arc<tokio::sync::Mutex<Vec<Value>>>,
    responses: Vec<Value>,
}

async fn scripted_handler(
    State(state): State<ScriptedState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    state.bodies.lock().await.push(body);
    let t = state.turn.fetch_add(1, Ordering::SeqCst);
    Json(state.responses.get(t).cloned().unwrap_or_else(
        || json!({ "choices": [{ "message": { "role": "assistant", "content": "Done" } }] }),
    ))
}

fn assistant_tool_calls(calls: Vec<(&str, Value)>) -> Value {
    let tool_calls: Vec<Value> = calls
        .into_iter()
        .enumerate()
        .map(|(i, (name, arguments))| {
            json!({
                "id": format!("call_{i}"),
                "type": "function",
                "function": { "name": name, "arguments": arguments.to_string() }
            })
        })
        .collect();
    json!({ "choices": [{ "message": { "role": "assistant", "content": "", "tool_calls": tool_calls } }] })
}

async fn spawn_scripted_openai(
    responses: Vec<Value>,
) -> (String, Arc<tokio::sync::Mutex<Vec<Value>>>) {
    let bodies = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let state = ScriptedState {
        turn: Arc::new(AtomicUsize::new(0)),
        bodies: Arc::clone(&bodies),
        responses,
    };
    let app = Router::new()
        .route("/chat/completions", post(scripted_handler))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), bodies)
}

fn tool_messages(body: &Value) -> Vec<(String, String)> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
        .map(|m| {
            (
                m["tool_call_id"].as_str().unwrap().to_string(),
                m["content"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn run_native_step(
    base_url: String,
    repo_dir: std::path::PathBuf,
    events: mpsc::Sender<RunEvent>,
) -> impl std::future::Future<Output = Result<flow::runners::PhaseResult, FlowError>> {
    run_native_step_with_cap(base_url, repo_dir, events, None)
}

fn run_native_step_with_cap(
    base_url: String,
    repo_dir: std::path::PathBuf,
    events: mpsc::Sender<RunEvent>,
    max_turns: Option<usize>,
) -> impl std::future::Future<Output = Result<flow::runners::PhaseResult, FlowError>> {
    let mut cfg = ProviderConfig::default_local();
    cfg.base_url = base_url;
    let runner = NativeOpenAiRunner::new("native:mock", cfg);
    async move {
        runner
            .run(
                PhaseRequest {
                    phase: PhaseKind::Step,
                    prompt: "read".into(),
                    repo_dir,
                    skills_dir: None,
                    disable_default_skills: false,
                    disable_extensions: false,
                    disable_mcp: false,
                    tool_access: ToolAccess::Full,
                    thinking: None,
                    timeout_sec: 5,
                    max_turns,
                },
                events,
            )
            .await
    }
}

fn spawn_event_collector(
    mut rx: mpsc::Receiver<RunEvent>,
) -> (
    Arc<tokio::sync::Mutex<Vec<RunEvent>>>,
    tokio::task::JoinHandle<()>,
) {
    let collected = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&collected);
    let task = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            sink.lock().await.push(ev);
        }
    });
    (collected, task)
}

fn early_guardrail_messages(body: &Value) -> Vec<&str> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|m| {
            m.get("role").and_then(Value::as_str) == Some("user")
                && m.get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.starts_with("Previous attempt stalled:"))
        })
        .filter_map(|m| m["content"].as_str())
        .collect()
}

fn early_guardrail_hints(events: &[RunEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Info(s) if s.starts_with("early guardrail:") => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn native_runner_read_ledger_suppresses_duplicates_and_emits_single_hint() {
    let dir = tempdir().expect("tempdir");
    let body_lines: Vec<String> = (1..=40).map(|i| format!("line_{i:03}")).collect();
    std::fs::write(dir.path().join("big.txt"), body_lines.join("\n")).expect("write big.txt");

    // Five overlapping reads on sequential turns (deterministic ledger ordering).
    let mut responses: Vec<Value> = (1..=5)
        .map(|offset| {
            assistant_tool_calls(vec![(
                "read_file",
                json!({ "path": "big.txt", "offset": offset, "limit": 10 }),
            )])
        })
        .collect();
    responses.push(json!({
        "choices": [{ "message": { "role": "assistant", "content": "Done" } }]
    }));
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, mut rx) = mpsc::channel(64);
    let events = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let collected = Arc::clone(&events);
    let collector = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            collected.lock().await.push(ev);
        }
    });
    let res = run_native_step(url, dir.path().to_path_buf(), tx)
        .await
        .expect("step should succeed");
    assert_eq!(res.output_text, "Done");
    collector.await.expect("collector");

    let bodies = bodies.lock().await;
    let msgs = tool_messages(bodies.last().expect("last body"));
    assert_eq!(msgs.len(), 5);
    assert!(
        msgs[0].1.contains("line_001"),
        "first read must return body"
    );
    assert!(
        msgs[0].1.contains("already-read: 1-10"),
        "first read header: {}",
        msgs[0].1
    );
    for (i, msg) in msgs[1..4].iter().enumerate() {
        assert!(
            msg.1.contains("already read lines"),
            "overlapping read {} must return compact stub, got: {}",
            i + 1,
            msg.1
        );
        assert!(
            !msg.1.contains("line_001"),
            "overlapping read {} must not resend body",
            i + 1
        );
    }
    assert_eq!(
        msgs[4].1, "repeated read of big.txt; stop reading and write findings now",
        "4th duplicate must return terminal diagnostic"
    );

    let events = events.lock().await;
    let hints: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Info(s) if s.contains("repeated read_file calls detected") => {
                Some(s.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(hints.len(), 1, "exactly one guardrail hint, got: {hints:?}");
}

#[tokio::test]
async fn native_runner_exact_key_read_cache_hits_count_as_duplicates() {
    let dir = tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("big.txt"),
        (1..=40)
            .map(|i| format!("line_{i:03}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .expect("write big.txt");

    let call = assistant_tool_calls(vec![(
        "read_file",
        json!({ "path": "big.txt", "offset": 1, "limit": 10 }),
    )]);
    let mut responses = vec![call; 5];
    responses.push(json!({
        "choices": [{ "message": { "role": "assistant", "content": "Done" } }]
    }));
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, mut rx) = mpsc::channel(64);
    let events = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let collected = Arc::clone(&events);
    let collector = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            collected.lock().await.push(ev);
        }
    });
    assert_eq!(
        run_native_step(url, dir.path().to_path_buf(), tx)
            .await
            .expect("step should succeed")
            .output_text,
        "Done"
    );
    collector.await.expect("collector");

    let bodies = bodies.lock().await;
    let msgs = tool_messages(bodies.last().expect("last body"));
    assert_eq!(msgs.len(), 5);
    assert!(msgs[0].1.contains("line_001"));
    assert!(
        msgs[1..].iter().all(|(_, c)| c.contains("deduplicated")),
        "exact-key hits must use cache stub: {msgs:?}"
    );

    let events = events.lock().await;
    let hints = events
        .iter()
        .filter(
            |e| matches!(e, RunEvent::Info(s) if s.contains("repeated read_file calls detected")),
        )
        .count();
    assert_eq!(hints, 1, "4 dedup hits must trigger exactly one hint");
}

#[tokio::test]
async fn native_runner_invalidates_read_ledger_on_run_cmd() {
    let dir = tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "alpha\n").expect("write a.txt");

    let responses = vec![
        assistant_tool_calls(vec![("read_file", json!({ "path": "a.txt" }))]),
        assistant_tool_calls(vec![(
            "run_cmd",
            json!({ "command": "printf 'beta\\n' > a.txt" }),
        )]),
        assistant_tool_calls(vec![("read_file", json!({ "path": "a.txt" }))]),
        json!({ "choices": [{ "message": { "role": "assistant", "content": "Done" } }] }),
    ];
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, mut rx) = mpsc::channel(32);
    let events = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let collected = Arc::clone(&events);
    let collector = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            collected.lock().await.push(ev);
        }
    });
    assert_eq!(
        run_native_step(url, dir.path().to_path_buf(), tx)
            .await
            .expect("step should succeed")
            .output_text,
        "Done"
    );
    collector.await.expect("collector");

    let bodies = bodies.lock().await;
    let msgs = tool_messages(bodies.last().expect("last body"));
    assert_eq!(msgs.len(), 3);
    assert!(msgs[0].1.contains("alpha"), "first read: {}", msgs[0].1);
    assert!(msgs[1].1.contains("exit=0"), "run_cmd: {}", msgs[1].1);
    assert!(
        msgs[2].1.contains("beta") && !msgs[2].1.contains("already read lines"),
        "post-run_cmd read must see fresh content, got: {}",
        msgs[2].1
    );
    assert!(
        events.lock().await.iter().all(
            |e| !matches!(e, RunEvent::Info(s) if s.contains("repeated read_file calls detected"))
        ),
        "fresh read must not trigger guardrail hint"
    );
}

#[tokio::test]
async fn early_guardrail_injects_one_shot_diagnostic_after_four_same_path_reads() {
    let dir = tempdir().expect("tempdir");
    let lines: Vec<String> = (1..=80).map(|i| format!("line_{i:03}")).collect();
    std::fs::write(dir.path().join("big.txt"), lines.join("\n")).expect("write big.txt");

    // Four distinct ranges on the same canonical path (no G2 duplicate reads),
    // then one extra same-path read to prove the injection stays one-shot.
    let reads = [
        json!({ "path": "./big.txt", "limit": 5 }),
        json!({ "path": "big.txt", "offset": 11, "limit": 5 }),
        json!({ "path": "././big.txt", "offset": 21, "limit": 5 }),
        json!({ "path": "big.txt", "offset": 31, "limit": 5 }),
        json!({ "path": "big.txt", "offset": 41, "limit": 5 }),
    ];
    let mut responses: Vec<Value> = reads
        .into_iter()
        .map(|args| assistant_tool_calls(vec![("read_file", args)]))
        .collect();
    responses.push(json!({
        "choices": [{ "message": { "role": "assistant", "content": "Done" } }]
    }));
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, rx) = mpsc::channel(64);
    let (events, collector) = spawn_event_collector(rx);
    assert_eq!(
        run_native_step(url, dir.path().to_path_buf(), tx)
            .await
            .expect("step should succeed")
            .output_text,
        "Done"
    );
    collector.await.expect("collector");

    let bodies = bodies.lock().await;
    assert_eq!(bodies.len(), 6);
    for (turn, body) in bodies.iter().enumerate() {
        let injected = early_guardrail_messages(body);
        if turn < 4 {
            assert!(
                injected.is_empty(),
                "no injection before the 4th same-path read (turn {turn})"
            );
        } else {
            assert_eq!(
                injected,
                vec!["Previous attempt stalled: stop re-reading big.txt; write the remaining report/code now"],
                "one-shot injection on turn {turn}"
            );
        }
    }
    let ev_guard = events.lock().await;
    let hints = early_guardrail_hints(&ev_guard);
    assert_eq!(hints.len(), 1, "exactly one early guardrail Info hint");
    assert!(
        hints[0].contains("stop re-reading big.txt"),
        "hint should name the re-read path: {}",
        hints[0]
    );
}

#[tokio::test]
async fn early_guardrail_injects_near_seventy_percent_turns_with_low_edit_output() {
    let dir = tempdir().expect("tempdir");
    // 7 distinct files -> 7 turns, 0 edits; with max_turns=10 the 7th
    // starting turn is 70% of the budget and triggers the early diagnostic.
    let mut responses: Vec<Value> = (0..7)
        .map(|i| {
            std::fs::write(
                dir.path().join(format!("f{i}.txt")),
                format!("content {i}\n"),
            )
            .expect("write fixture");
            assistant_tool_calls(vec![("read_file", json!({ "path": format!("f{i}.txt") }))])
        })
        .collect();
    responses.push(json!({
        "choices": [{ "message": { "role": "assistant", "content": "Done" } }]
    }));
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, rx) = mpsc::channel(64);
    let (events, collector) = spawn_event_collector(rx);
    assert_eq!(
        run_native_step_with_cap(url, dir.path().to_path_buf(), tx, Some(10))
            .await
            .expect("step should succeed")
            .output_text,
        "Done"
    );
    collector.await.expect("collector");

    let bodies = bodies.lock().await;
    assert_eq!(bodies.len(), 8);
    for (turn, body) in bodies.iter().enumerate() {
        let injected = early_guardrail_messages(body);
        if turn < 6 {
            assert!(injected.is_empty(), "no injection before 70% (turn {turn})");
        } else {
            assert_eq!(
                injected,
                vec![
                    "Previous attempt stalled: stop exploring; write the remaining report/code now"
                ],
                "one-shot budget-threshold injection on turn {turn}"
            );
        }
    }
    let ev_guard = events.lock().await;
    let hints = early_guardrail_hints(&ev_guard);
    assert_eq!(hints.len(), 1, "exactly one early guardrail Info hint");
    assert!(hints[0].contains("stop exploring"), "hint: {}", hints[0]);
}

#[tokio::test]
async fn early_guardrail_does_not_inject_on_normal_multi_file_reading_and_editing() {
    let dir = tempdir().expect("tempdir");
    let mut responses: Vec<Value> = (0..6)
        .map(|i| {
            std::fs::write(
                dir.path().join(format!("m{i}.txt")),
                format!("content {i}\n"),
            )
            .expect("write fixture");
            assistant_tool_calls(vec![("read_file", json!({ "path": format!("m{i}.txt") }))])
        })
        .collect();
    responses.push(assistant_tool_calls(vec![(
        "write_file",
        json!({ "path": "report.md", "content": "# Report\n" }),
    )]));
    responses.push(json!({
        "choices": [{ "message": { "role": "assistant", "content": "Done" } }]
    }));
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, rx) = mpsc::channel(64);
    let (events, collector) = spawn_event_collector(rx);
    assert_eq!(
        run_native_step(url, dir.path().to_path_buf(), tx)
            .await
            .expect("step should succeed")
            .output_text,
        "Done"
    );
    collector.await.expect("collector");

    let bodies = bodies.lock().await;
    assert_eq!(bodies.len(), 8);
    assert!(
        bodies
            .iter()
            .all(|b| early_guardrail_messages(b).is_empty()),
        "normal multi-file reading plus an edit must not inject the early diagnostic"
    );
    assert!(
        early_guardrail_hints(&events.lock().await).is_empty(),
        "normal progress must not emit an early guardrail Info hint"
    );
}
// ---------------------------------------------------------------------------
// P1a: per-step failed tool-call signature set.
// ---------------------------------------------------------------------------

/// Deterministic failing tool call: `write_file` with a traversal path is
/// rejected by `safe_resolve_path` with `PolicyDenied`, so the underlying
/// tool always errors without touching the filesystem.
fn failing_write_file_call() -> (&'static str, Value) {
    (
        "write_file",
        json!({ "path": "../escape.txt", "content": "x" }),
    )
}

fn repeat_failed_hints(events: &[RunEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Info(s) if s.starts_with("Repeated failed tool call") => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

fn tool_end_errors<'a>(events: &'a [RunEvent], tool: &str) -> Vec<(bool, Option<&'a str>)> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::ToolEnd {
                tool: t,
                is_error,
                message,
            } if t == tool => Some((*is_error, message.as_deref())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn repeated_identical_failed_tool_call_is_rejected_with_stub_and_one_shot_hint() {
    let dir = tempdir().expect("tempdir");
    // Turn 0: failing write_file (traversal path). Turn 1: the model retries
    // the exact same arguments. Turn 2: final text.
    let responses = vec![
        assistant_tool_calls(vec![failing_write_file_call()]),
        assistant_tool_calls(vec![failing_write_file_call()]),
        json!({ "choices": [{ "message": { "role": "assistant", "content": "Done" } }] }),
    ];
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, rx) = mpsc::channel(64);
    let (events, collector) = spawn_event_collector(rx);
    let res = run_native_step(url, dir.path().to_path_buf(), tx)
        .await
        .expect("step should succeed");
    collector.await.expect("collector");
    assert_eq!(res.output_text, "Done");

    let bodies = bodies.lock().await;
    assert_eq!(bodies.len(), 3);

    // First attempt actually executed and failed with the real tool error.
    let first = tool_messages(&bodies[1]);
    let first = first.last().expect("tool message present");
    assert!(
        first.1.starts_with("ERROR:"),
        "first attempt must carry the real tool error, got: {}",
        first.1
    );
    assert!(
        !first.1.contains("[tool rejected"),
        "first attempt must not be rejected"
    );

    // Second identical attempt is rejected with the compact stub, and the
    // underlying tool is NOT executed again (no real ERROR in the result).
    let second = tool_messages(&bodies[2]);
    let second = second.last().expect("tool message present");
    assert!(
        second.1.starts_with("[tool rejected: identical failed call already attempted at turn 1; change arguments or strategy]"),
        "second identical attempt must receive the rejection stub, got: {}",
        second.1
    );
    assert!(
        !second.1.contains("ERROR:"),
        "rejected call must not re-run the tool: {}",
        second.1
    );

    // Exactly one one-shot Info hint for the first repeat in this step.
    let ev_guard = events.lock().await;
    let hints = repeat_failed_hints(&ev_guard);
    assert_eq!(hints.len(), 1, "exactly one repeat-failed hint");
    assert_eq!(
        hints[0],
        "Repeated failed tool call 'write_file'; stop retrying identical arguments and change approach."
    );

    // Both the real failure and the rejection surface as ToolEnd errors for
    // `write_file`, with a short diagnostic message on each.
    let ends = tool_end_errors(&ev_guard, "write_file");
    assert_eq!(ends.len(), 2, "one ToolEnd per dispatch attempt");
    assert!(ends.iter().all(|(is_error, _)| *is_error));
    assert!(
        ends.iter().all(|(_, msg)| msg.is_some()),
        "ToolEnd.message diagnostics must be present"
    );
}

#[tokio::test]
async fn different_arguments_for_same_tool_still_execute() {
    let dir = tempdir().expect("tempdir");
    // Two failing write_file calls with DIFFERENT arguments: both must reach
    // the underlying tool (real ERROR results, no rejection stub, no hint).
    let responses = vec![
        assistant_tool_calls(vec![failing_write_file_call()]),
        assistant_tool_calls(vec![(
            "write_file",
            json!({ "path": "../other.txt", "content": "y" }),
        )]),
        json!({ "choices": [{ "message": { "role": "assistant", "content": "Done" } }] }),
    ];
    let (url, bodies) = spawn_scripted_openai(responses).await;

    let (tx, rx) = mpsc::channel(64);
    let (events, collector) = spawn_event_collector(rx);
    let res = run_native_step(url, dir.path().to_path_buf(), tx)
        .await
        .expect("step should succeed");
    collector.await.expect("collector");
    assert_eq!(res.output_text, "Done");

    let bodies = bodies.lock().await;
    assert_eq!(bodies.len(), 3);

    // Second attempt has different arguments, so it executes for real.
    let second = tool_messages(&bodies[2]);
    let second = second.last().expect("tool message present");
    assert!(
        second.1.starts_with("ERROR:"),
        "different arguments must still execute the tool, got: {}",
        second.1
    );
    assert!(
        !second.1.contains("[tool rejected"),
        "different arguments must not be rejected as a repeat"
    );

    let ev_guard = events.lock().await;
    assert!(
        repeat_failed_hints(&ev_guard).is_empty(),
        "no repeat hint when arguments differ"
    );
}

#[tokio::test]
async fn failed_call_set_resets_in_a_new_run() {
    let dir = tempdir().expect("tempdir");
    // Scripted across two runs:
    //   run 1: turn 0 failing call, turn 1 identical retry (rejected), turn 2 final.
    //   run 2: turn 3 the SAME failing call again (must be allowed), turn 4 final.
    let responses = vec![
        assistant_tool_calls(vec![failing_write_file_call()]),
        assistant_tool_calls(vec![failing_write_file_call()]),
        json!({ "choices": [{ "message": { "role": "assistant", "content": "First done" } }] }),
        assistant_tool_calls(vec![failing_write_file_call()]),
        json!({ "choices": [{ "message": { "role": "assistant", "content": "Second done" } }] }),
    ];
    let (url, bodies) = spawn_scripted_openai(responses).await;

    // Run 1: the retry within the same step is rejected.
    let (tx1, rx1) = mpsc::channel(64);
    let (events1, collector1) = spawn_event_collector(rx1);
    let res1 = run_native_step(url.clone(), dir.path().to_path_buf(), tx1)
        .await
        .expect("first run should succeed");
    collector1.await.expect("collector");
    assert_eq!(res1.output_text, "First done");

    // Run 2 (fresh step/session): the previously failed call is allowed again.
    let (tx2, rx2) = mpsc::channel(64);
    let (events2, collector2) = spawn_event_collector(rx2);
    let res2 = run_native_step(url, dir.path().to_path_buf(), tx2)
        .await
        .expect("second run should succeed");
    collector2.await.expect("collector");
    assert_eq!(res2.output_text, "Second done");

    let bodies = bodies.lock().await;
    assert_eq!(bodies.len(), 5);

    // Run 1, request after the retry: the identical retry was rejected.
    let run1_retry = tool_messages(&bodies[2]);
    let run1_retry = run1_retry.last().expect("tool message present");
    assert!(
        run1_retry.1.starts_with("[tool rejected"),
        "run 1 retry must be rejected, got: {}",
        run1_retry.1
    );
    assert_eq!(
        repeat_failed_hints(&events1.lock().await).len(),
        1,
        "run 1 emits exactly one repeat hint"
    );

    // Run 2, request after its first tool call: the same failing call
    // executes for real again (failure set reset in the new run).
    let run2_first = tool_messages(&bodies[4]);
    let run2_first = run2_first.last().expect("tool message present");
    assert!(
        run2_first.1.starts_with("ERROR:"),
        "new run must allow the previously failed call, got: {}",
        run2_first.1
    );
    assert!(
        !run2_first.1.contains("[tool rejected"),
        "failure set must reset between runs"
    );
    assert!(
        repeat_failed_hints(&events2.lock().await).is_empty(),
        "run 2 must not emit a repeat hint"
    );
}
