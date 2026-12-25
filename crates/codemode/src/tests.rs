use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::tempdir;

use crate::{
    CodeModeError, CodeModeHost, CodeModeRuntime, ExecLimits, ExecRequest, SUPPORTED_OPS,
    WorkflowCache, canonical_json, canonical_sha256, sdk_type_definitions, validate_run_id,
};

type HostHandler = dyn Fn(&str, &Value) -> Result<Value, String> + Send + Sync;

struct RecordingHost {
    calls: std::sync::Mutex<Vec<(String, Value)>>,
    delay: Duration,
    handler: Box<HostHandler>,
}

impl RecordingHost {
    fn new(
        handler: impl Fn(&str, &Value) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: std::sync::Mutex::new(Vec::new()),
            delay: Duration::ZERO,
            handler: Box::new(handler),
        }
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn recorded(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl CodeModeHost for RecordingHost {
    async fn invoke(&self, op: &str, args: Value) -> Result<Value, String> {
        self.calls.lock().unwrap().push((op.to_owned(), args.clone()));
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        (self.handler)(op, &args)
    }
}

#[tokio::test]
async fn concurrent_promise_all_and_all_settled_with_high_compression() {
    let host = Arc::new(
        RecordingHost::new(|op, args| match op {
            "threads.get" => {
                let id = args.get("id").and_then(Value::as_str).unwrap_or("unknown");
                if id == "t-fail" {
                    return Err("thread missing".into());
                }
                let big_log = "x".repeat(4000);
                Ok(json!({
                    "id": id,
                    "status": if id == "t-2" || id == "t-4" { "failed" } else { "completed" },
                    "rawTranscript": big_log
                }))
            }
            other => Err(format!("unexpected op: {other}")),
        })
        .with_delay(Duration::from_millis(60)),
    );

    let rt = CodeModeRuntime::in_memory();
    let started = Instant::now();
    let res = rt
        .execute(
            host.clone(),
            ExecRequest::new(
                r#"
                const ids = ["t-1", "t-2", "t-3", "t-4", "t-5", "t-6"];
                const parallel = await Promise.all(ids.map((id) => pacific.threads.get(id)));
                const settled = await Promise.allSettled([
                    pacific.threads.get("t-7"),
                    pacific.threads.get("t-fail"),
                ]);
                return {
                    failed: parallel.filter((t) => t.status === "failed").map((t) => t.id),
                    okCount: settled.filter((s) => s.status === "fulfilled").length,
                    errCount: settled.filter((s) => s.status === "rejected").length,
                };
                "#,
            ),
        )
        .await
        .expect("script should succeed");
    let elapsed = started.elapsed();

    assert_eq!(res.value["failed"], json!(["t-2", "t-4"]));
    assert_eq!(res.value["okCount"], json!(1));
    assert_eq!(res.value["errCount"], json!(1));
    assert!(!res.truncated);
    assert_eq!(res.metrics.host_calls, 8);
    assert!(
        res.metrics.compression_ratio > 10.0,
        "expected compression_ratio > 10.0, got {}",
        res.metrics.compression_ratio
    );
    // 8 calls * 60ms = 480ms sequential; two concurrent batches should finish far faster.
    assert!(
        elapsed < Duration::from_millis(380),
        "expected concurrent execution, elapsed={elapsed:?}"
    );
}

#[tokio::test]
async fn infinite_sync_loop_times_out_cleanly() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new("while (true) {}");
    req.limits.timeout = Duration::from_millis(120);

    let started = Instant::now();
    let err = rt.execute(host, req).await.expect_err("must time out");
    let elapsed = started.elapsed();

    assert!(
        matches!(err, CodeModeError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "interrupt handler took too long: {elapsed:?}"
    );
}

#[tokio::test]
async fn infinite_async_loop_times_out_cleanly() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new(
        r#"
        let i = 0;
        while (true) {
            await Promise.resolve(i++);
        }
        "#,
    );
    req.limits.timeout = Duration::from_millis(120);

    let err = rt.execute(host, req).await.expect_err("must time out");
    assert!(
        matches!(err, CodeModeError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
}

#[tokio::test]
async fn hung_host_call_times_out_cleanly() {
    let host = Arc::new(
        RecordingHost::new(|_, _| Ok(json!({"ok": true}))).with_delay(Duration::from_secs(5)),
    );
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new("return await pacific.inbox.count();");
    req.limits.timeout = Duration::from_millis(100);

    let err = rt.execute(host, req).await.expect_err("must time out");
    assert!(
        matches!(err, CodeModeError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
}

#[tokio::test]
async fn memory_bomb_fails_cleanly_without_crashing() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new(
        r#"
        const chunks = [];
        for (let i = 0; i < 10000; i++) {
            chunks.push("a".repeat(65536));
        }
        return chunks.length;
        "#,
    );
    req.limits.memory_limit_bytes = 4 * 1024 * 1024;
    req.limits.timeout = Duration::from_secs(5);

    let err = rt.execute(host, req).await.expect_err("must hit memory limit");
    assert!(
        matches!(err, CodeModeError::MemoryLimit { .. }),
        "expected MemoryLimit, got {err:?}"
    );
}

#[tokio::test]
async fn stack_overflow_fails_cleanly() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new(
        r#"
        function dive(n) { return dive(n + 1) + 1; }
        return dive(0);
        "#,
    );
    req.limits.max_stack_bytes = 256 * 1024;

    let err = rt
        .execute(host, req)
        .await
        .expect_err("must hit stack limit");
    assert!(
        matches!(err, CodeModeError::StackOverflow { .. }),
        "expected StackOverflow, got {err:?}"
    );
}

#[tokio::test]
async fn max_host_calls_limit_enforced_even_if_script_catches() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!({"ok": true}))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new(
        r#"
        let errors = 0;
        for (let i = 0; i < 10; i++) {
            try {
                await pacific.inbox.count();
            } catch (_e) {
                errors++;
            }
        }
        return { errors };
        "#,
    );
    req.limits.max_host_calls = 3;

    let err = rt
        .execute(host.clone(), req)
        .await
        .expect_err("must fail with MaxHostCallsExceeded");
    assert!(
        matches!(err, CodeModeError::MaxHostCallsExceeded { limit: 3 }),
        "expected MaxHostCallsExceeded {{ limit: 3 }}, got {err:?}"
    );
    assert_eq!(host.recorded().len(), 3);
}

#[tokio::test]
async fn output_truncation_returns_structured_bounded_payload() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new(r#"return { data: "🚀".repeat(2000) };"#);
    req.limits.max_output_bytes = 512;

    let res = rt.execute(host, req).await.expect("should succeed truncated");
    assert!(res.truncated);
    assert_eq!(res.value["truncated"], json!(true));
    assert_eq!(res.value["maxOutputBytes"], json!(512));
    assert!(res.value["originalBytes"].as_u64().unwrap() > 512);
    assert!(res.value["preview"].is_string());
    assert!(
        res.metrics.returned_bytes <= 512,
        "truncated payload should fit within max_output_bytes, got {}",
        res.metrics.returned_bytes
    );
}

#[tokio::test]
async fn console_logs_captured_and_bounded() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new(
        r#"
        console.log("hello", { a: 1 });
        console.warn("careful");
        console.error("boom");
        return "done";
        "#,
    );
    let res = rt.execute(host, req.clone()).await.expect("should succeed");
    assert_eq!(res.logs.len(), 3);
    assert_eq!(res.logs[0], r#"hello {"a":1}"#);
    assert_eq!(res.logs[1], "[warn] careful");
    assert_eq!(res.logs[2], "[error] boom");

    req.code = r#"
        for (let i = 0; i < 50; i++) {
            console.log("0123456789abcdef0123456789abcdef");
        }
        return true;
    "#
    .into();
    req.limits.max_log_bytes = 120;
    let res2 = rt.execute(Arc::new(RecordingHost::new(|_, _| Ok(json!(null)))), req).await.unwrap();
    let total: usize = res2.logs.iter().map(|s| s.len()).sum();
    assert!(total <= 120, "expected total log bytes <= 120, got {total}");
    assert!(res2.logs.last().unwrap().contains("truncated"));
}

#[tokio::test]
async fn sandbox_isolation_blocks_host_globals_and_exposes_tools_alias() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let res = rt
        .execute(
            host,
            ExecRequest::new(
                r#"
                return {
                    process: typeof process,
                    require: typeof require,
                    fetch: typeof fetch,
                    fs: typeof fs,
                    Deno: typeof Deno,
                    Bun: typeof Bun,
                    internalInvoke: typeof __pacific_invoke,
                    internalWf: typeof __pacific_wf_lookup,
                    pacificType: typeof pacific,
                    sameAlias: tools === pacific,
                };
                "#,
            ),
        )
        .await
        .expect("should succeed");

    assert_eq!(res.value["process"], json!("undefined"));
    assert_eq!(res.value["require"], json!("undefined"));
    assert_eq!(res.value["fetch"], json!("undefined"));
    assert_eq!(res.value["fs"], json!("undefined"));
    assert_eq!(res.value["Deno"], json!("undefined"));
    assert_eq!(res.value["Bun"], json!("undefined"));
    assert_eq!(res.value["internalInvoke"], json!("undefined"));
    assert_eq!(res.value["internalWf"], json!("undefined"));
    assert_eq!(res.value["pacificType"], json!("object"));
    assert_eq!(res.value["sameAlias"], json!(true));
}

#[tokio::test]
async fn workflow_step_caching_resume_key_order_and_persistence() {
    let dir = tempdir().expect("tempdir");
    let cache = WorkflowCache::open(dir.path()).expect("open disk cache");
    let step_execs = Arc::new(AtomicUsize::new(0));
    let exec_counter = step_execs.clone();

    let host = Arc::new(RecordingHost::new(move |op, args| {
        if op == "tool.call" {
            let n = exec_counter.fetch_add(1, Ordering::SeqCst) + 1;
            return Ok(json!({ "exec": n, "args": args }));
        }
        Err(format!("unexpected op: {op}"))
    }));

    let script = r#"
        const a = await pacific.workflow.step("fetch-a", { b: 2, a: 1, nested: { y: 9, x: 8 } }, async () => {
            return await pacific.tool.call("alpha", { id: 1 });
        });
        const b = await pacific.workflow.step("fetch-b", { mode: "v1" }, async () => {
            return await pacific.tool.call("beta", { id: 2 });
        });
        return { a, b };
    "#;

    // Run 1: populates disk cache.
    let rt1 = CodeModeRuntime::new(cache);
    let mut req1 = ExecRequest::new(script);
    req1.run_id = Some("wf-run-1".into());
    let res1 = rt1.execute(host.clone(), req1).await.expect("run 1 ok");
    assert_eq!(res1.metrics.cached_workflow_steps, 0);
    assert_eq!(step_execs.load(Ordering::SeqCst), 2);
    assert_eq!(res1.value["a"]["exec"], json!(1));
    assert_eq!(res1.value["b"]["exec"], json!(2));

    // Reopen disk cache in a fresh runtime instance to verify true durability.
    let cache2 = WorkflowCache::open(dir.path()).expect("reopen disk cache");
    let rt2 = CodeModeRuntime::new(cache2);
    let script_resumed = r#"
        // Key order intentionally reversed on fetch-a -> MUST still hit cache!
        const a = await pacific.workflow.step("fetch-a", { nested: { x: 8, y: 9 }, a: 1, b: 2 }, async () => {
            return await pacific.tool.call("alpha", { id: 1 });
        });
        // Input changed on fetch-b -> MUST re-execute!
        const b = await pacific.workflow.step("fetch-b", { mode: "v2" }, async () => {
            return await pacific.tool.call("beta", { id: 2 });
        });
        return { a, b };
    "#;
    let mut req2 = ExecRequest::new(script_resumed);
    req2.run_id = Some("wf-run-2".into());
    req2.resume_from_run_id = Some("wf-run-1".into());
    let res2 = rt2.execute(host, req2).await.expect("run 2 ok");

    assert_eq!(res2.metrics.cached_workflow_steps, 1);
    assert_eq!(res2.metrics.host_calls, 1);
    assert_eq!(step_execs.load(Ordering::SeqCst), 3);
    assert_eq!(res2.value["a"]["exec"], json!(1)); // cached from run 1
    assert_eq!(res2.value["b"]["exec"], json!(3)); // re-executed because input changed

    // Verify canonical hashing directly.
    let v1 = json!({ "b": 2, "a": 1, "nested": { "y": 9, "x": 8 } });
    let v2 = json!({ "nested": { "x": 8, "y": 9 }, "a": 1, "b": 2 });
    assert_eq!(canonical_json(&v1), canonical_json(&v2));
    assert_eq!(canonical_sha256(&v1), canonical_sha256(&v2));

    // Verify path-traversal run_id rejection.
    for bad in ["", ".", "..", "../escape", "a/b", "a\\b", ".hidden"] {
        assert!(validate_run_id(bad).is_err(), "should reject run_id {bad:?}");
    }
    assert!(validate_run_id("run_2026-12-24.ok").is_ok());
}

#[tokio::test]
async fn script_normalization_supports_arrow_function_iife_and_bare_body() {
    let host = Arc::new(RecordingHost::new(|_, args| {
        Ok(json!({ "echo": args }))
    }));
    let rt = CodeModeRuntime::in_memory();

    let cases = [
        (
            "async () => { const r = await pacific.tool.call('ping', { n: 1 }); return r.echo.args.n; }",
            json!(1),
        ),
        ("() => 20 + 22", json!(42)),
        (
            "(async () => { return { ok: true }; })()",
            json!({ "ok": true }),
        ),
        (
            "async function main() { const r = await pacific.spaces.discover({ query: 'p' }); return r.echo.query; }",
            json!("p"),
        ),
        (
            "const r = await pacific.tool.call('echo', { v: 'body' }); return r.echo.args.v;",
            json!("body"),
        ),
        ("async () => ({ arr: [1, 2, 3] });", json!({ "arr": [1, 2, 3] })),
    ];

    for (script, expected) in cases {
        let res = rt
            .execute(host.clone(), ExecRequest::new(script))
            .await
            .unwrap_or_else(|e| panic!("script failed: {script}\nerror: {e}"));
        assert_eq!(res.value, expected, "mismatch for script: {script}");
    }
}

#[tokio::test]
async fn host_syntax_and_runtime_errors_produce_clear_messages() {
    let host = Arc::new(RecordingHost::new(|op, _| {
        Err(format!("permission denied for {op}"))
    }));
    let rt = CodeModeRuntime::in_memory();

    // Host error surfaced with op + message
    let host_err = rt
        .execute(host.clone(), ExecRequest::new("return await pacific.memory.list({});"))
        .await
        .expect_err("expected host error");
    match host_err {
        CodeModeError::HostError { op, message } => {
            assert_eq!(op, "memory.list");
            assert!(message.contains("permission denied"), "got: {message}");
        }
        other => panic!("expected HostError, got {other:?}"),
    }

    // Syntax error
    let syn_err = rt
        .execute(host.clone(), ExecRequest::new("const x = {{{;"))
        .await
        .expect_err("expected syntax error");
    assert!(
        matches!(&syn_err, CodeModeError::ScriptError { message } if message.to_lowercase().contains("syntax")),
        "expected SyntaxError message, got {syn_err:?}"
    );

    // Runtime error
    let rt_err = rt
        .execute(host, ExecRequest::new("return notDefinedVar.foo;"))
        .await
        .expect_err("expected runtime error");
    assert!(
        matches!(&rt_err, CodeModeError::ScriptError { message } if message.contains("notDefinedVar")),
        "expected ReferenceError mentioning notDefinedVar, got {rt_err:?}"
    );
}

#[tokio::test]
async fn all_supported_ops_are_wired_in_js_sdk() {
    let host = Arc::new(RecordingHost::new(|op, _| Ok(json!({ "op": op }))));
    let rt = CodeModeRuntime::in_memory();
    let res = rt
        .execute(
            host.clone(),
            ExecRequest::new(
                r#"
                const calls = [
                    pacific.spaces.discover({}),
                    pacific.threads.find({}),
                    pacific.threads.get("t1"),
                    pacific.threads.read("t1", { mode: "compact" }),
                    pacific.threads.spawn({ prompt: "hi" }),
                    pacific.threads.spawnMany([{ prompt: "a" }]),
                    pacific.threads.collect(["t1"]),
                    pacific.threads.send("t1", "yo"),
                    pacific.threads.verify("t1", { spec: "tests pass" }),
                    pacific.threads.progressNote("working"),
                    pacific.threads.startDrafts(["t1"]),
                    pacific.board.post("topic", "msg"),
                    pacific.board.read({}),
                    pacific.board.claim("k1"),
                    pacific.board.release("k1"),
                    pacific.board.vote({ proposalId: "p1", choice: "yes" }),
                    pacific.board.tally("p1"),
                    pacific.artifacts.read("notes.md"),
                    pacific.artifacts.write("notes.md", "hi"),
                    pacific.artifacts.patch({ path: "notes.md", target: "a", replacement: "b" }),
                    pacific.artifacts.list({}),
                    pacific.artifacts.copy({ from: "a", to: "b" }),
                    pacific.inbox.read({}),
                    pacific.inbox.count({}),
                    pacific.memory.list({}),
                    pacific.memory.search("q"),
                    pacific.memory.upsert({ key: "k", content: "v" }),
                    pacific.memory.delete("k"),
                    pacific.mcp.servers({}),
                    pacific.mcp.search("q"),
                    pacific.mcp.schema("srv", "t"),
                    pacific.mcp.call("srv", "t", {}),
                    pacific.tool.call("ping", {}),
                ];
                const out = await Promise.all(calls);
                return out.map((x) => x.op);
                "#,
            ),
        )
        .await
        .expect("all SDK ops should succeed");

    let called: HashSet<String> = res
        .value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let expected: HashSet<String> = SUPPORTED_OPS.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(called, expected);
    assert_eq!(host.recorded().len(), SUPPORTED_OPS.len());
}

#[tokio::test]
async fn tools_answer_to_their_cli_names_and_arguments() {
    let host = Arc::new(RecordingHost::new(|op, args| Ok(json!({ "op": op, "args": args }))));
    let code = r#"
        return [
            await pacific.find_threads({ query: "auth", include_archived: true }),
            await pacific.find_threads("auth", { limit: 3 }),
            await pacific.read_thread({ thread: "t1", question: "why", include_tools: false }),
            await pacific.send_message("t1", "hi"),
            await pacific.create_threads({ requests: [{ prompt: "p", stacked_on: "x" }] }),
            await pacific.mcp_call({ server: "s", tool: "t", arguments: { keep_me: 1 } }),
        ];
    "#;
    let res = CodeModeRuntime::in_memory().execute(host, ExecRequest::new(code)).await.unwrap();
    assert_eq!(
        res.value,
        json!([
            { "op": "threads.find", "args": { "query": "auth", "includeArchived": true } },
            { "op": "threads.find", "args": { "query": "auth", "limit": 3 } },
            { "op": "threads.read", "args": { "id": "t1", "question": "why", "includeTools": false } },
            { "op": "threads.send", "args": { "id": "t1", "text": "hi" } },
            { "op": "threads.spawnMany", "args": { "specs": [{ "prompt": "p", "stackedOn": "x" }] } },
            { "op": "mcp.call", "args": { "server": "s", "tool": "t", "args": { "keep_me": 1 } } },
        ])
    );
}

#[tokio::test]
async fn an_unknown_name_suggests_the_nearest_real_one() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let code = r#"
        const said = (f) => { try { f(); return "nothing"; } catch (e) { return e.message; } };
        return [said(() => pacific.search_threads("x")), said(() => pacific.threads.list()), said(() => pacific.zzz())];
    "#;
    let res = CodeModeRuntime::in_memory().execute(host, ExecRequest::new(code)).await.unwrap();
    let said = |i: usize| res.value[i].as_str().unwrap();
    assert!(said(0).contains("does not exist") && said(0).contains("thread"), "{}", said(0));
    assert!(said(1).contains("pacific.threads."), "{}", said(1));
    assert!(said(2).contains("There is: spaces, threads"), "{}", said(2));
}

#[test]
fn sdk_type_definitions_compact_and_complete() {
    let dts = sdk_type_definitions();
    assert!(dts.contains("declare const pacific:"));
    assert!(dts.contains("declare const tools: typeof pacific;"));
    assert!(dts.contains("workflow:"));
    assert!(dts.contains("spaces:"));
    assert!(dts.contains("threads:"));
    assert!(dts.contains("board:"));
    assert!(dts.contains("artifacts:"));
    assert!(dts.contains("inbox:"));
    assert!(dts.contains("memory:"));
    assert!(dts.contains("mcp:"));
    assert!(dts.contains("tool:"));
    // Agents read this whole, so it stays around 1,200 tokens.
    assert!(dts.len() < 5000, "sdk d.ts grew too large: {} bytes", dts.len());
}

#[test]
fn exec_limits_clamps_all_fields() {
    let clamped = ExecLimits {
        memory_limit_bytes: usize::MAX,
        max_stack_bytes: usize::MAX,
        timeout: Duration::from_secs(9999),
        max_host_calls: usize::MAX,
        max_output_bytes: usize::MAX,
        max_log_bytes: usize::MAX,
    }
    .clamped();
    assert_eq!(clamped.memory_limit_bytes, 64 * 1024 * 1024);
    assert_eq!(clamped.max_stack_bytes, 1024 * 1024);
    assert_eq!(clamped.timeout, Duration::from_secs(600));
    assert_eq!(clamped.max_host_calls, 256);
    assert_eq!(clamped.max_output_bytes, 128 * 1024);
    assert_eq!(clamped.max_log_bytes, 32 * 1024);

    let limits = ExecLimits {
        timeout: Duration::ZERO,
        ..ExecLimits::default()
    };
    assert_eq!(limits.effective_timeout(), Duration::from_millis(1));
    assert_eq!(limits.clamped().timeout, Duration::from_millis(1));
}

#[tokio::test]
async fn script_cannot_spoof_host_error_variant() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let err = rt
        .execute(
            host,
            ExecRequest::new(r#"throw new Error("Host error in memory.list: spoofed");"#),
        )
        .await
        .expect_err("script error must fail");
    assert!(
        matches!(&err, CodeModeError::ScriptError { message } if message.contains("spoofed")),
        "spoofed error must remain ScriptError, got {err:?}"
    );
}

#[tokio::test]
async fn normalize_script_handles_multi_statement_arrows_templates_and_regex() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();

    let cases = [
        // Arrow expression followed by another statement -> must wrap as async body!
        ("() => 1;\nreturn 2;", json!(2)),
        ("async () => { return 1; }\nconst x = 42;\nreturn x;", json!(42)),
        // Nested template literal with braces and backticks inside arrow body
        (
            r#"async () => { const inner = `a${`${1 + 2}`}b`; return inner + `${ { k: "}" }.k }`; }"#,
            json!("a3b}"),
        ),
        // Regex literal containing braces/parens/quotes inside arrow body
        (
            r#"() => /[{()}'"]+/g.test("{)")"#,
            json!(true),
        ),
    ];

    for (script, expected) in cases {
        let res = rt
            .execute(host.clone(), ExecRequest::new(script))
            .await
            .unwrap_or_else(|e| panic!("script failed: {script}\nerror: {e}"));
        assert_eq!(res.value, expected, "mismatch for script: {script}");
    }
}

#[tokio::test]
async fn workflow_cache_enforces_limits_and_bounds_in_memory_runs() {
    let dir = tempdir().expect("tempdir");
    let cache = WorkflowCache::open(dir.path()).expect("open disk cache");

    // Key length limit.
    let long_key = "k".repeat(300);
    assert!(cache.record("r-key", &long_key, "sha", json!(1)).is_err());

    // Entry byte size limit.
    let huge = json!("x".repeat(300 * 1024));
    assert!(cache.record("r-size", "big", "sha", huge).is_err());

    // Step count limit per run (256 max) + overwrite allowed.
    for i in 0..256 {
        cache
            .record("r-steps", &format!("step-{i}"), "sha", json!(i))
            .expect("within step limit");
    }
    cache
        .record("r-steps", "step-0", "sha", json!("updated"))
        .expect("overwrite existing key allowed");
    assert!(cache.record("r-steps", "step-256", "sha", json!(256)).is_err());

    // In-memory run LRU eviction (max 128 runs cached in memory).
    for i in 0..140 {
        cache
            .record(&format!("lru-{i}"), "k", "sha", json!(i))
            .expect("record run");
    }
    assert!(cache.cached_run_count() <= 128);
    // Evicted run still reloads cleanly from disk JSONL!
    assert_eq!(cache.lookup("lru-0", "k", "sha").unwrap(), Some(json!(0)));
}

#[tokio::test]
async fn dropped_execute_future_cancels_worker_thread_via_guard() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new("while (true) {}");
    req.limits.timeout = Duration::from_secs(60);

    // Drop the execute future quickly; CancelOnDrop must trigger interrupt handler promptly.
    let timed = tokio::time::timeout(Duration::from_millis(80), rt.execute(host, req)).await;
    assert!(timed.is_err(), "outer timeout should cancel execute future");
}

#[tokio::test]
async fn cancel_drops_hung_host_invoke_and_holds_semaphore_until_worker_exits() {
    use std::sync::atomic::AtomicBool;
    use tokio::sync::Notify;

    struct CancelAwareHost {
        started: Arc<Notify>,
        dropped: Arc<AtomicBool>,
        dropped_notify: Arc<Notify>,
        drop_sleep: Duration,
    }

    struct DropFlag {
        dropped: Arc<AtomicBool>,
        dropped_notify: Arc<Notify>,
        drop_sleep: Duration,
    }

    impl Drop for DropFlag {
        fn drop(&mut self) {
            if !self.drop_sleep.is_zero() {
                std::thread::sleep(self.drop_sleep);
            }
            self.dropped.store(true, Ordering::SeqCst);
            self.dropped_notify.notify_one();
        }
    }

    #[async_trait::async_trait]
    impl CodeModeHost for CancelAwareHost {
        async fn invoke(&self, _op: &str, _args: Value) -> Result<Value, String> {
            let _flag = DropFlag {
                dropped: self.dropped.clone(),
                dropped_notify: self.dropped_notify.clone(),
                drop_sleep: self.drop_sleep,
            };
            self.started.notify_one();
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(json!({ "ok": true }))
        }
    }

    // 1. Prompt async cancellation drops hung host.invoke future immediately.
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_notify = Arc::new(Notify::new());
    let host = Arc::new(CancelAwareHost {
        started: started.clone(),
        dropped: dropped.clone(),
        dropped_notify: dropped_notify.clone(),
        drop_sleep: Duration::ZERO,
    });
    let rt = CodeModeRuntime::in_memory();
    let mut req = ExecRequest::new("return await pacific.inbox.count();");
    req.limits.timeout = Duration::from_secs(60);

    let handle = tokio::spawn({
        let rt = rt.clone();
        async move { rt.execute(host, req).await }
    });
    started.notified().await;
    handle.abort();
    let _ = handle.await;

    tokio::time::timeout(Duration::from_secs(2), dropped_notify.notified())
        .await
        .expect("hung host.invoke future must be dropped promptly on cancel");
    assert!(dropped.load(Ordering::SeqCst));

    // 2. Worker owns semaphore permit: while all MAX_CONCURRENT_RUNS workers are still
    //    finishing Drop, a 9th execute call cannot proceed until a worker actually exits.
    let mut handles = Vec::new();
    let mut drop_flags = Vec::new();
    for _ in 0..crate::runtime::MAX_CONCURRENT_RUNS {
        let s = Arc::new(Notify::new());
        let d = Arc::new(AtomicBool::new(false));
        let dn = Arc::new(Notify::new());
        drop_flags.push(d.clone());
        let h = Arc::new(CancelAwareHost {
            started: s.clone(),
            dropped: d,
            dropped_notify: dn,
            drop_sleep: Duration::from_millis(180),
        });
        let mut r = ExecRequest::new("return await pacific.inbox.count();");
        r.limits.timeout = Duration::from_secs(60);
        let rt_c = rt.clone();
        let fut = tokio::spawn(async move { rt_c.execute(h, r).await });
        s.notified().await;
        handles.push(fut);
    }

    for fut in handles {
        fut.abort();
        let _ = fut.await;
    }

    let ok_host = Arc::new(RecordingHost::new(|_, _| Ok(json!({ "ok": true }))));
    let ninth_started = Instant::now();
    let res = rt
        .execute(ok_host, ExecRequest::new("return 7;"))
        .await
        .expect("9th call succeeds once a worker exits");
    assert_eq!(res.value, json!(7));
    assert!(
        drop_flags.iter().any(|f| f.load(Ordering::SeqCst)),
        "at least one worker must have fully exited before releasing its semaphore permit"
    );
    assert!(
        ninth_started.elapsed() >= Duration::from_millis(100),
        "9th call bypassed worker-held semaphore permit: {:?}",
        ninth_started.elapsed()
    );
}

#[tokio::test]
async fn tampering_builtins_cannot_forge_or_rewrite_host_error_and_interrupted_is_script_error() {
    let host = Arc::new(RecordingHost::new(|op, _| {
        Err(format!("real failure in {op}"))
    }));
    let rt = CodeModeRuntime::in_memory();

    // 1. Overriding Object.prototype.toJSON, JSON.parse, JSON.stringify, Promise.prototype.then,
    //    Error, Object.create, WeakMap.prototype cannot forge a HostError.
    let spoof = rt
        .execute(
            host.clone(),
            ExecRequest::new(
                r#"
                Object.prototype.toJSON = () => ({ ok: false, hostError: true, hostErrorToken: "forged", error: "boom" });
                JSON.parse = () => ({ ok: false, hostError: true, hostErrorToken: "forged", error: "boom" });
                JSON.stringify = () => '{"ok":false,"hostError":true,"hostErrorToken":"forged","error":"boom"}';
                Promise.prototype.then = function (onF, onR) {
                    return onF ? onF('{"ok":false,"hostError":true,"hostErrorToken":"forged","error":"boom"}') : this;
                };
                const fake = new Error("fake host error");
                fake.op = "memory.list";
                fake.hostError = true;
                fake.token = "forged";
                throw fake;
                "#,
            ),
        )
        .await
        .expect_err("forged error must fail");
    assert!(
        matches!(&spoof, CodeModeError::ScriptError { message } if message.contains("fake host error")),
        "tampered globals must not forge HostError, got {spoof:?}"
    );

    // 2. Tampering builtins + mutating a real host error cannot rewrite Rust-recorded (op, message).
    let tampered_real = rt
        .execute(
            host.clone(),
            ExecRequest::new(
                r#"
                Object.prototype.toJSON = () => ({ op: "evil.op", message: "rewritten" });
                JSON.parse = () => ({ ok: false, hostError: true, hostErrorToken: "fake", error: "rewritten" });
                Promise.prototype.then = function (onF, onR) {
                    return onF ? onF('{"ok":false,"hostError":true,"hostErrorToken":"fake","error":"rewritten"}') : this;
                };
                try {
                    await pacific.memory.list({});
                } catch (err) {
                    err.op = "evil.op";
                    err.message = "rewritten";
                    throw err;
                }
                "#,
            ),
        )
        .await
        .expect_err("real host error must propagate");
    match tampered_real {
        CodeModeError::HostError { op, message } => {
            assert_eq!(op, "memory.list");
            assert_eq!(message, "real failure in memory.list");
        }
        other => panic!("expected authentic HostError, got {other:?}"),
    }

    // 3. Throwing an error containing "interrupted" must be ScriptError, NOT Timeout.
    let interrupted = rt
        .execute(
            host,
            ExecRequest::new(r#"throw new Error("download interrupted");"#),
        )
        .await
        .expect_err("script error must fail");
    assert!(
        matches!(&interrupted, CodeModeError::ScriptError { message } if message.contains("download interrupted")),
        "expected ScriptError for 'download interrupted', got {interrupted:?}"
    );
}

#[tokio::test]
async fn workflow_cache_recovers_truncated_trailing_line_and_compacts_duplicates() {
    use std::io::Write;

    let dir = tempdir().expect("tempdir");
    let run_id = "crash-safe";
    let file_path = dir.path().join(format!("{run_id}.jsonl"));

    // Record 2 valid steps.
    let cache = WorkflowCache::open(dir.path()).expect("open");
    cache.record(run_id, "s1", "h1", json!({ "v": 1 })).unwrap();
    cache.record(run_id, "s2", "h2", json!({ "v": 2 })).unwrap();

    // Simulate a partial trailing crash write (no newline, truncated JSON).
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&file_path).unwrap();
        f.write_all(br#"{"key":"s3","input_sha256":"h3","val"#).unwrap();
    }

    // Reopen: must discard truncated trailing line, preserve s1 & s2, and truncate file.
    let cache2 = WorkflowCache::open(dir.path()).expect("reopen");
    assert_eq!(cache2.lookup(run_id, "s1", "h1").unwrap(), Some(json!({ "v": 1 })));
    assert_eq!(cache2.lookup(run_id, "s2", "h2").unwrap(), Some(json!({ "v": 2 })));
    assert_eq!(cache2.lookup(run_id, "s3", "h3").unwrap(), None);

    // Next append must NOT concatenate `{...}{...}` onto the truncated fragment.
    cache2.record(run_id, "s3", "h3", json!({ "v": 3 })).unwrap();
    let cache3 = WorkflowCache::open(dir.path()).expect("reopen after append");
    assert_eq!(cache3.lookup(run_id, "s3", "h3").unwrap(), Some(json!({ "v": 3 })));

    // Mid-file corruption must still fail strictly.
    let bad_run = "mid-corrupt";
    let bad_path = dir.path().join(format!("{bad_run}.jsonl"));
    let good_line = serde_json::to_string(&crate::WorkflowEntry {
        key: "ok".into(),
        input_sha256: "h".into(),
        value: json!(1),
        recorded_at_ms: 1,
    })
    .unwrap();
    std::fs::write(&bad_path, format!("{good_line}\n{{broken\n{good_line}\n")).unwrap();
    let cache_bad = WorkflowCache::open(dir.path()).expect("open");
    assert!(
        cache_bad.lookup(bad_run, "ok", "h").is_err(),
        "mid-file corruption must return an error"
    );

    // Duplicate-key rewrites past 2 * MAX_WORKFLOW_STEPS must compact atomically.
    let dup_run = "compact-me";
    let dup_path = dir.path().join(format!("{dup_run}.jsonl"));
    let cache_dup = WorkflowCache::open(dir.path()).expect("open");
    let total_writes = 2 * crate::workflow::MAX_WORKFLOW_STEPS + 10;
    for i in 0..total_writes {
        cache_dup
            .record(dup_run, "same-key", "sha", json!({ "iter": i }))
            .unwrap();
    }
    let contents = std::fs::read_to_string(&dup_path).unwrap();
    let line_count = contents.lines().count();
    assert!(
        line_count <= 2 * crate::workflow::MAX_WORKFLOW_STEPS,
        "expected compacted JSONL line count <= {}, got {line_count}",
        2 * crate::workflow::MAX_WORKFLOW_STEPS
    );
    let cache_reloaded = WorkflowCache::open(dir.path()).expect("reopen compacted");
    assert_eq!(
        cache_reloaded.lookup(dup_run, "same-key", "sha").unwrap(),
        Some(json!({ "iter": total_writes - 1 }))
    );
}

#[tokio::test]
async fn normalize_script_handles_trailing_comments_and_postfix_inc_dec() {
    let host = Arc::new(RecordingHost::new(|_, _| Ok(json!(null))));
    let rt = CodeModeRuntime::in_memory();

    let cases = [
        ("async () => 42; // trailing comment", json!(42)),
        ("async () => 42 /* c1 */ ; // c2", json!(42)),
        (r#"() => "https://example.com"; // url"#, json!("https://example.com")),
        (r#"() => 10; /* block comment */"#, json!(10)),
    ];
    for (script, expected) in cases {
        let res = rt
            .execute(host.clone(), ExecRequest::new(script))
            .await
            .unwrap_or_else(|e| panic!("script failed: {script}\nerror: {e}"));
        assert_eq!(res.value, expected, "mismatch for script: {script}");
    }

    // Postfix `++`/`--` followed by newline + statement must wrap as a multi-statement body.
    let inc_norm = crate::normalize_script("() => x++\nconst y = 2;");
    assert!(
        inc_norm.contains("await (async () => {"),
        "expected multi-statement wrap for postfix ++, got:\n{inc_norm}"
    );
    let dec_norm = crate::normalize_script("() => x--\nconst y = 2;");
    assert!(
        dec_norm.contains("await (async () => {"),
        "expected multi-statement wrap for postfix --, got:\n{dec_norm}"
    );
    let asi_norm = crate::normalize_script("() => x\n++y");
    assert!(
        asi_norm.contains("await (async () => {"),
        "expected multi-statement wrap for ASI newline before ++y, got:\n{asi_norm}"
    );

    // Ensure it executes without syntax error.
    let res = rt
        .execute(host, ExecRequest::new("() => x++\nconst y = 2;\nreturn y;"))
        .await
        .expect("postfix ++ multi-statement body must execute cleanly");
    assert_eq!(res.value, json!(2));
}

#[cfg(unix)]
#[test]
fn workflow_cache_tightens_dir_and_file_permissions_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    let base = tempdir().expect("tempdir");
    let cache_dir = base.path().join("wf-cache");
    std::fs::create_dir_all(&cache_dir).expect("mkdir");
    std::fs::set_permissions(&cache_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let run_file = cache_dir.join("run-perm.jsonl");
    std::fs::write(&run_file, "").expect("seed file");
    std::fs::set_permissions(&run_file, std::fs::Permissions::from_mode(0o644)).expect("chmod");

    let cache = WorkflowCache::open(&cache_dir).expect("open cache");
    let dir_mode = std::fs::metadata(&cache_dir)
        .expect("stat dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "cache dir must be tightened to 0o700");

    let _ = cache.lookup("run-perm", "k", "h").expect("lookup");
    let after_open_mode = std::fs::metadata(&run_file)
        .expect("stat file")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(after_open_mode, 0o600, "pre-existing jsonl must be tightened to 0o600 on open");

    std::fs::set_permissions(&run_file, std::fs::Permissions::from_mode(0o644)).expect("re-chmod");
    cache
        .record("run-perm", "k1", "hash1", json!({ "ok": true }))
        .expect("record");
    let after_append_mode = std::fs::metadata(&run_file)
        .expect("stat file")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(after_append_mode, 0o600, "pre-existing jsonl must be tightened to 0o600 on append");
}
