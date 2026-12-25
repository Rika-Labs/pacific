use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as HandshakeRequest, Response as HandshakeResponse,
};
use tokio_tungstenite::tungstenite::http::StatusCode;

use crate::ipc_auth::IpcTokens;
use crate::{ClientFrame, RpcError, RpcReply, RpcService, ServerFrame};

fn ordered(method: &str, params: &serde_json::Value) -> Option<String> {
    matches!(
        method,
        crate::methods::WRITE_TERMINAL | crate::methods::RESIZE_TERMINAL
    )
    .then(|| params["terminalId"].as_str().unwrap_or_default().to_owned())
}

type Lane = mpsc::UnboundedSender<(u64, String, serde_json::Value)>;

fn lane(service: Arc<dyn RpcService>, out: mpsc::Sender<String>) -> Lane {
    let (lane, mut queued) = mpsc::unbounded_channel::<(u64, String, serde_json::Value)>();
    tokio::spawn(async move {
        while let Some((id, method, params)) = queued.recv().await {
            let result = service.handle(&method, params).await;
            tokio::spawn(respond(out.clone(), id, method, result));
        }
    });
    lane
}

pub async fn serve_connection(
    service: Arc<dyn RpcService>,
    out: mpsc::Sender<String>,
    mut inbound: mpsc::Receiver<String>,
) {
    let mut running: HashMap<u64, tokio::task::AbortHandle> = HashMap::new();
    let mut lanes: HashMap<String, Lane> = HashMap::new();
    while let Some(payload) = inbound.recv().await {
        for line in payload.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let frame: ClientFrame = match serde_json::from_str(line) {
                Ok(frame) => frame,
                Err(err) => {
                    tracing::warn!(error = %err, "rpc: dropping malformed client frame");
                    continue;
                }
            };
            running.retain(|_, task| !task.is_finished());
            if frame.cancel {
                if let Some(task) = running.remove(&frame.id) {
                    task.abort();
                }
                continue;
            }
            let Some(method) = frame.method else {
                tracing::warn!(id = frame.id, "rpc: frame has neither method nor cancel");
                continue;
            };
            if let Some(terminal) = ordered(&method, &frame.params) {
                let queue = lanes
                    .entry(terminal)
                    .or_insert_with(|| lane(service.clone(), out.clone()));
                let _ = queue.send((frame.id, method, frame.params));
                continue;
            }
            let task = tokio::spawn(handle_request(
                service.clone(),
                out.clone(),
                frame.id,
                method,
                frame.params,
            ));
            running.insert(frame.id, task.abort_handle());
        }
    }
    for (_, task) in running {
        task.abort();
    }
    drop(lanes);
}

async fn handle_request(
    service: Arc<dyn RpcService>,
    out: mpsc::Sender<String>,
    id: u64,
    method: String,
    params: serde_json::Value,
) {
    let result = service.handle(&method, params).await;
    respond(out, id, method, result).await;
}

async fn respond(
    out: mpsc::Sender<String>,
    id: u64,
    method: String,
    result: Result<RpcReply, RpcError>,
) {
    let send = |frame: ServerFrame| {
        let out = out.clone();
        async move {
            match serde_json::to_string(&frame) {
                Ok(json) => out.send(json).await.map_err(|_| RpcError::Closed),
                Err(err) => {
                    tracing::error!(error = %err, "rpc: failed to serialize server frame");
                    Err(RpcError::Closed)
                }
            }
        }
    };
    match result {
        Ok(RpcReply::Value(value)) => {
            let _ = send(ServerFrame {
                id,
                ok: Some(value),
                ..Default::default()
            })
            .await;
        }
        Ok(RpcReply::Stream(mut stream)) => {
            if method == crate::methods::WATCH_CHECKOUT_CHANGE_REQUEST
                && send(ServerFrame {
                    id,
                    ok: Some(serde_json::json!({ "stream": true })),
                    ..Default::default()
                })
                .await
                .is_err()
            {
                return;
            }
            while let Some(item) = stream.next().await {
                if send(ServerFrame {
                    id,
                    item: Some(item),
                    ..Default::default()
                })
                .await
                .is_err()
                {
                    return;
                }
            }
            let _ = send(ServerFrame {
                id,
                done: true,
                ..Default::default()
            })
            .await;
        }
        Err(err) => {
            let _ = send(ServerFrame {
                id,
                err: Some(err.to_string()),
                ..Default::default()
            })
            .await;
        }
    }
}

pub async fn serve_ws_listener(listener: TcpListener, service: Arc<dyn RpcService>, token: String) {
    let tokens = match crate::ipc_auth::generate_token() {
        Ok(agent) => IpcTokens { full: token, agent },
        Err(err) => {
            tracing::error!(error = %err, "rpc: no randomness for the agent token; not serving");
            return;
        }
    };
    serve_ws_listener_scoped(listener, service, tokens).await
}

pub async fn serve_ws_listener_scoped(listener: TcpListener, service: Arc<dyn RpcService>, tokens: IpcTokens) {
    let tokens = Arc::new(tokens);
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                tracing::debug!(%peer, "rpc: connection accepted");
                tokio::spawn(serve_ws_socket(stream, service.clone(), tokens.clone()));
            }
            Err(err) => {
                tracing::warn!(error = %err, "rpc: accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
}

pub(crate) struct AgentGuard {
    pub(crate) inner: Arc<dyn RpcService>,
    pub(crate) thread: Option<String>,
}

/// Methods whose `chatId` parameter must match the calling agent's bound thread.
pub const CALLING_THREAD_METHODS: &[&str] = &[
    crate::methods::PUBLISH_VISUAL,
    crate::methods::PUBLISH_IMAGE,
    crate::methods::REPLY,
    crate::methods::REACT,
    crate::methods::STAY_SILENT,
    crate::methods::AWAIT_BACKGROUND,
    crate::methods::REGISTER_DELEGATED_TASK,
    crate::methods::UPDATE_DELEGATED_TASK,
    crate::methods::NOTE_HANDED,
    crate::methods::LIST_DELEGATED_TASKS,
    crate::methods::SAVE_ARTIFACT,
    crate::methods::RECORD_PROGRESS_NOTE,
    crate::methods::INBOX_READ,
    crate::methods::INBOX_COUNT,
    crate::methods::START_DRAFT_THREADS,
    crate::methods::STOP_TREE_CASCADE,
    crate::methods::ARTIFACT_READ,
    crate::methods::ARTIFACT_WRITE,
    crate::methods::ARTIFACT_PATCH,
    crate::methods::ARTIFACT_LIST,
    crate::methods::ARTIFACT_COPY,
    crate::methods::ARTIFACT_EXPORT,
    crate::methods::BOARD_POST,
    crate::methods::BOARD_READ,
    crate::methods::BOARD_CLAIM,
    crate::methods::BOARD_RELEASE,
    crate::methods::BOARD_VOTE,
    crate::methods::BOARD_TALLY,
    crate::methods::VERIFY_THREAD,
    crate::methods::REFINE_RECORD,
    crate::methods::COORDINATOR_GOAL,
    crate::methods::EVENT_WAKE_POLICY,
    crate::methods::CODEMODE_EXEC,
];

pub fn agent_service(inner: Arc<dyn RpcService>, thread: String) -> Arc<dyn RpcService> {
    Arc::new(AgentGuard {
        inner,
        thread: Some(thread),
    })
}

#[async_trait::async_trait]
impl RpcService for AgentGuard {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<crate::RpcReply, RpcError> {
        if !crate::agent_allowed(method) {
            tracing::warn!(method, thread = ?self.thread, "rpc: refused an agent's call outside its scope");
            return Err(RpcError::Failed(format!(
                "{method} isn't open to agents: only the person can do that, in Pacific"
            )));
        }
        if CALLING_THREAD_METHODS.contains(&method) {
            let bound = self.thread.as_deref();
            if bound.is_none() {
                tracing::warn!(
                    method,
                    "rpc: refused an unbound agent call to a calling-thread method"
                );
                return Err(RpcError::Failed(format!(
                    "{method} requires a bound calling thread"
                )));
            }
            let requested = params.get("chatId").and_then(serde_json::Value::as_str);
            if requested != bound {
                tracing::warn!(method, thread = ?self.thread, "rpc: refused an agent's call on another thread");
                return Err(RpcError::Failed(format!(
                    "{method} acts on the calling thread only"
                )));
            }
        }
        let caller = crate::Caller::Agent { thread: self.thread.clone() };
        crate::with_caller(caller, self.inner.handle(method, params)).await
    }
}

async fn serve_ws_socket(stream: TcpStream, service: Arc<dyn RpcService>, tokens: Arc<IpcTokens>) {
    let scope: std::sync::Mutex<Option<Option<String>>> = std::sync::Mutex::new(None);
    #[allow(clippy::result_large_err)]
    let authorize = |req: &HandshakeRequest, resp: HandshakeResponse| {
        if let Some(origin) = req.headers().get("origin") {
            tracing::warn!(
                origin = %String::from_utf8_lossy(origin.as_bytes()),
                "rpc: rejecting handshake carrying an Origin header (cross-origin browser dial)"
            );
            let mut err = ErrorResponse::new(Some("origin not allowed on local IPC".to_string()));
            *err.status_mut() = StatusCode::FORBIDDEN;
            return Err(err);
        }
        let presented = req
            .headers()
            .get(tokio_tungstenite::tungstenite::http::header::AUTHORIZATION)
            .map(|value| value.as_bytes());
        let Some(agent) = crate::ipc_auth::bearer_scope(&tokens, presented) else {
            tracing::warn!(
                presented = presented.is_some(),
                "rpc: rejecting IPC handshake without the engine's bearer token"
            );
            let mut err = ErrorResponse::new(Some(
                "missing or wrong IPC token (see {data_dir}/ipc-token)".to_string(),
            ));
            *err.status_mut() = StatusCode::UNAUTHORIZED;
            return Err(err);
        };
        if agent {
            let thread = req
                .headers()
                .get(crate::ipc_auth::THREAD_HEADER)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|thread| !thread.is_empty())
                .map(|thread| thread.chars().take(128).collect::<String>());
            *scope.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(thread);
        }
        Ok(resp)
    };
    let _ = stream.set_nodelay(true);
    let ws = match tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        authorize,
        Some(crate::ws::config()),
    )
    .await
    {
        Ok(ws) => ws,
        Err(err) => {
            tracing::warn!(error = %err, "rpc: websocket handshake failed");
            return;
        }
    };
    let (out_tx, out_rx) = mpsc::channel::<String>(256);
    let (in_tx, in_rx) = mpsc::channel::<String>(256);

    let pump = tokio::spawn(async move {
        if let Some(reason) = crate::ws::pump(ws, out_rx, in_tx).await {
            tracing::warn!(%reason, "rpc: lost a viewport connection");
        }
    });

    let service: Arc<dyn RpcService> = match scope.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner) {
        Some(thread) => Arc::new(AgentGuard { inner: service, thread }),
        None => service,
    };
    serve_connection(service, out_tx, in_rx).await;
    pump.abort();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    struct Recorder(Mutex<Vec<(String, u64)>>);

    #[async_trait::async_trait]
    impl RpcService for Recorder {
        async fn handle(
            &self,
            _method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            let terminal = params["terminalId"].as_str().unwrap_or_default().to_owned();
            if terminal == "stuck" {
                std::future::pending::<()>().await;
            }
            tokio::task::yield_now().await;
            let n = params["n"].as_u64().unwrap_or_default();
            self.0.lock().unwrap().push((terminal, n));
            Ok(RpcReply::Value(serde_json::json!({})))
        }
    }

    fn connect() -> (Arc<Recorder>, mpsc::Sender<String>, mpsc::Receiver<String>) {
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let (to_server, server_in) = mpsc::channel::<String>(4096);
        let (server_out, from_server) = mpsc::channel::<String>(4096);
        tokio::spawn(serve_connection(recorder.clone(), server_out, server_in));
        (recorder, to_server, from_server)
    }

    fn call(id: u64, method: &str, terminal: &str, n: u64) -> String {
        serde_json::json!({ "id": id, "method": method, "params": { "terminalId": terminal, "n": n } })
            .to_string()
    }

    fn seen(recorder: &Recorder, terminal: &str) -> Vec<u64> {
        let calls = recorder.0.lock().unwrap();
        calls.iter().filter(|(t, _)| t == terminal).map(|(_, n)| *n).collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_terminal_s_writes_and_resizes_arrive_in_the_order_sent() {
        let (recorder, to_server, mut from_server) = connect();
        const CALLS: u64 = 400;
        for n in 0..CALLS {
            let method = if n % 7 == 3 {
                crate::methods::RESIZE_TERMINAL
            } else {
                crate::methods::WRITE_TERMINAL
            };
            let terminal = if n % 3 == 0 { "b" } else { "a" };
            to_server.send(call(n + 1, method, terminal, n)).await.unwrap();
        }
        for _ in 0..CALLS {
            tokio::time::timeout(Duration::from_secs(10), from_server.recv())
                .await
                .expect("every call answered")
                .expect("connection up");
        }
        assert_eq!(seen(&recorder, "a"), (0..CALLS).filter(|n| n % 3 != 0).collect::<Vec<_>>());
        assert_eq!(seen(&recorder, "b"), (0..CALLS).filter(|n| n % 3 == 0).collect::<Vec<_>>());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_stuck_terminal_holds_back_no_other() {
        let (recorder, to_server, mut from_server) = connect();
        let write = crate::methods::WRITE_TERMINAL;
        to_server.send(call(1, write, "stuck", 0)).await.unwrap();
        to_server.send(call(2, write, "stuck", 1)).await.unwrap();
        for n in 0..20 {
            to_server.send(call(10 + n, write, "free", n)).await.unwrap();
        }
        for _ in 0..20 {
            tokio::time::timeout(Duration::from_secs(10), from_server.recv())
                .await
                .expect("the free terminal's calls answered")
                .expect("connection up");
        }
        assert_eq!(seen(&recorder, "free"), (0..20).collect::<Vec<_>>());
        assert!(seen(&recorder, "stuck").is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn input_sent_before_the_connection_ends_still_goes_in() {
        let (recorder, to_server, from_server) = connect();
        for n in 0..50 {
            to_server
                .send(call(n + 1, crate::methods::WRITE_TERMINAL, "a", n))
                .await
                .unwrap();
        }
        drop(to_server);
        drop(from_server);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while seen(&recorder, "a").len() < 50 {
            assert!(tokio::time::Instant::now() < deadline, "{:?}", seen(&recorder, "a"));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(seen(&recorder, "a"), (0..50).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn pinned_agent_guard_scopes_meta_harness_calling_thread_methods() {
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let guarded = agent_service(recorder, "thread-self".into());

        for method in [
            crate::methods::SAVE_ARTIFACT,
            crate::methods::RECORD_PROGRESS_NOTE,
            crate::methods::INBOX_READ,
            crate::methods::BOARD_CLAIM,
            crate::methods::ARTIFACT_WRITE,
            crate::methods::VERIFY_THREAD,
            crate::methods::CODEMODE_EXEC,
        ] {
            let err = guarded
                .handle(method, serde_json::json!({ "chatId": "thread-other" }))
                .await
                .err()
                .expect("cross-thread call must be rejected");
            assert!(
                err.to_string().contains("calling thread only"),
                "{method}: {err}"
            );
            guarded
                .handle(method, serde_json::json!({ "chatId": "thread-self" }))
                .await
                .expect("self-thread call must be allowed");
            let missing_err = guarded
                .handle(method, serde_json::json!({}))
                .await
                .err()
                .expect("missing chatId must be rejected");
            assert!(missing_err.to_string().contains("calling thread only"), "{method}: {missing_err}");
            let null_err = guarded
                .handle(method, serde_json::json!({ "chatId": serde_json::Value::Null }))
                .await
                .err()
                .expect("null chatId must be rejected");
            assert!(null_err.to_string().contains("calling thread only"), "{method}: {null_err}");
        }
    }

    #[tokio::test]
    async fn ws_agent_guard_enforces_binding_when_present_and_fails_closed_for_all_calling_thread_methods() {
        let bound = Arc::new(AgentGuard {
            inner: Arc::new(Recorder(Mutex::new(Vec::new()))),
            thread: Some("ws-thread".into()),
        });
        assert_eq!(CALLING_THREAD_METHODS.len(), 33);
        assert!(!CALLING_THREAD_METHODS.contains(&crate::methods::TREE_POLICY_SET));
        assert!(!CALLING_THREAD_METHODS.contains(&crate::methods::REFINE_ROLLBACK));
        for &method in CALLING_THREAD_METHODS {
            assert!(crate::agent_allowed(method), "expected {method} to be agent_allowed");
            let err = bound
                .handle(method, serde_json::json!({ "chatId": "other-thread" }))
                .await
                .err()
                .expect("ws bound agent cross-thread call must fail");
            assert!(err.to_string().contains("calling thread only"), "{method}: {err}");
            bound
                .handle(method, serde_json::json!({ "chatId": "ws-thread" }))
                .await
                .expect("ws bound agent self-thread call must succeed");
        }

        let unbound = Arc::new(AgentGuard {
            inner: Arc::new(Recorder(Mutex::new(Vec::new()))),
            thread: None,
        });
        for &method in CALLING_THREAD_METHODS {
            let err = unbound
                .handle(method, serde_json::json!({ "chatId": "any" }))
                .await
                .err()
                .expect("unbound ws agent must fail closed on every calling-thread method");
            assert!(err.to_string().contains("bound calling thread"), "{method}: {err}");
        }
        let policy_err = unbound
            .handle(crate::methods::TREE_POLICY_SET, serde_json::json!({ "chatId": "any" }))
            .await
            .err()
            .expect("agent must be refused TREE_POLICY_SET");
        assert!(policy_err.to_string().contains("isn't open to agents"), "{policy_err}");
        let rollback_err = unbound
            .handle(crate::methods::REFINE_ROLLBACK, serde_json::json!({ "chatId": "any" }))
            .await
            .err()
            .expect("agent must be refused REFINE_ROLLBACK");
        assert!(rollback_err.to_string().contains("isn't open to agents"), "{rollback_err}");
    }

    #[tokio::test]
    async fn ws_handshake_treats_blank_thread_header_as_unbound() {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

        let tokens = crate::ipc_auth::IpcTokens::generate().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve_ws_listener_scoped(
            listener,
            Arc::new(Recorder(Mutex::new(Vec::new()))),
            tokens.clone(),
        ));

        for blank in ["", "   \t  "] {
            let mut req = format!("ws://127.0.0.1:{port}")
                .into_client_request()
                .unwrap();
            req.headers_mut().insert(
                tokio_tungstenite::tungstenite::http::header::AUTHORIZATION,
                format!("Bearer {}", tokens.agent).parse().unwrap(),
            );
            req.headers_mut().insert(
                tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(
                    crate::ipc_auth::THREAD_HEADER.as_bytes(),
                )
                .unwrap(),
                blank.parse().unwrap(),
            );
            let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
            for (idx, method) in [
                crate::methods::PUBLISH_VISUAL,
                crate::methods::PUBLISH_IMAGE,
                crate::methods::SAVE_ARTIFACT,
                crate::methods::INBOX_READ,
            ]
            .into_iter()
            .enumerate()
            {
                let frame = serde_json::to_string(&ClientFrame {
                    id: idx as u64 + 1,
                    method: Some(method.into()),
                    params: serde_json::json!({ "chatId": "any" }),
                    cancel: false,
                })
                .unwrap();
                ws.send(Message::Text(frame)).await.unwrap();
                let reply = match ws.next().await.unwrap().unwrap() {
                    Message::Text(t) => t,
                    other => panic!("unexpected frame: {other:?}"),
                };
                let server_frame: ServerFrame = serde_json::from_str(&reply).unwrap();
                assert!(
                    server_frame
                        .err
                        .as_deref()
                        .is_some_and(|e| e.contains("bound calling thread")),
                    "blank={blank:?} method={method}: {server_frame:?}"
                );
            }
        }
    }
}
