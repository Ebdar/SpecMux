mod exact_cache;
mod killswitch;
mod kv_mux;
mod loop_breaker;
mod metrics;
mod prefetch;
mod repo_map;
mod tui;
mod warmup;

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json, Router,
};
use bytes::Bytes;
use exact_cache::ExactCache;
use futures_util::{Stream, StreamExt};
use killswitch::KillSwitch;
use loop_breaker::LoopBreaker;
use metrics::Metrics;
use prefetch::{extract_completed_path, prefetch_mentioned_paths, FileCache};
use repo_map::RepoMapEngine;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    pin::Pin,
    sync::{atomic::Ordering, Arc},
    task::{Context, Poll},
    time::Instant,
};
use tokio::sync::{mpsc, oneshot};
use warmup::WarmupEngine;

struct BusyGuard(Arc<Metrics>);

impl BusyGuard {
    fn acquire(metrics: &Arc<Metrics>) -> Self {
        metrics.gpu_busy.store(true, Ordering::SeqCst);
        Self(Arc::clone(metrics))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.gpu_busy.store(false, Ordering::SeqCst);
    }
}

struct AppState {
    client: reqwest::Client,
    target_base: String,
    default_workspace: PathBuf,
    demo_mode: bool,
    file_cache: Arc<FileCache>,
    warmup: Arc<WarmupEngine>,
    loop_breaker: Arc<LoopBreaker>,
    repo_map: Arc<RepoMapEngine>,
    exact_cache: Arc<ExactCache>,
    metrics: Arc<Metrics>,
}

struct ChannelStream(mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl Stream for ChannelStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn parse_cli_args() -> (String, String, PathBuf, bool) {
    let mut port = "8081".to_string();
    let mut target = "http://127.0.0.1:8080".to_string();
    let mut workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut demo_mode = false;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--port" | "-p" if i + 1 < args.len() => {
                port = args[i + 1].clone();
                i += 1;
            }
            "--target" | "-t" if i + 1 < args.len() => {
                target = args[i + 1].trim_end_matches('/').to_string();
                i += 1;
            }
            "--workspace" | "-w" if i + 1 < args.len() => {
                workspace = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            "--demo" => {
                demo_mode = true;
            }
            "--help" | "-h" => {
                println!("SpecMux v1.1.0 - CPU+GPU Co-Processor Proxy for Local LLM Agents");
                println!("Usage: specmux [--port 8081] [--target http://127.0.0.1:8080] [--workspace <DIR>] [--demo]");
                std::process::exit(0);
            }
            _ => {}
        }
        i += 1;
    }
    (format!("127.0.0.1:{}", port), target, workspace, demo_mode)
}

#[tokio::main]
async fn main() {
    let (listen_addr, target_base, default_ws, demo_mode) = parse_cli_args();
    let metrics = Arc::new(Metrics::new());
    let warmup = Arc::new(WarmupEngine::new());
    let client = reqwest::Client::new();

    warmup::spawn_auto_warmup_loop(
        Arc::clone(&warmup),
        client.clone(),
        target_base.clone(),
        Arc::clone(&metrics),
        default_ws.clone(),
    );

    let state = Arc::new(AppState {
        client,
        target_base: target_base.clone(),
        default_workspace: default_ws,
        demo_mode,
        file_cache: Arc::new(FileCache::new()),
        warmup,
        loop_breaker: Arc::new(LoopBreaker::new()),
        repo_map: Arc::new(RepoMapEngine::new()),
        exact_cache: Arc::new(ExactCache::new()),
        metrics: Arc::clone(&metrics),
    });

    let app = Router::new()
        .route("/v1/chat/completions", post(handle_chat_completions))
        .route("/chat/completions", post(handle_chat_completions))
        .route("/v1/specmux/read", post(handle_fast_read))
        .route("/v1/specmux/warmup", post(handle_warmup))
        .route("/v1/specmux/stats", get(handle_stats))
        .route("/", any(handle_fallback))
        .route("/{*path}", any(handle_fallback))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&listen_addr)
        .await
        .expect("Failed to bind port 8081");

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tui::spawn_tui(metrics, listen_addr, target_base, shutdown_tx);

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        })
        .await
        .unwrap();
}

async fn handle_stats(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "version": "1.1.0",
        "demo_mode": state.demo_mode,
        "requests": state.metrics.requests.load(Ordering::Relaxed),
        "kv_deduped": state.metrics.kv_deduped.load(Ordering::Relaxed),
        "kv_saved_chars": state.metrics.kv_saved_chars.load(Ordering::Relaxed),
        "killswitch_aborts": state.metrics.killswitch_aborts.load(Ordering::Relaxed),
        "loop_breaks": state.metrics.loop_breaks.load(Ordering::Relaxed),
        "ram_cache_hits": state.metrics.ram_hits.load(Ordering::Relaxed),
        "exact_cache_hits": state.metrics.exact_cache_hits.load(Ordering::Relaxed),
        "repo_map_injects": state.metrics.repo_map_injects.load(Ordering::Relaxed),
        "moe_warmups": state.metrics.moe_warmups.load(Ordering::Relaxed),
        "saved_ms": state.metrics.saved_ms.load(Ordering::Relaxed),
    }))
}

async fn handle_warmup(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> StatusCode {
    let hint = body["hint"].as_str().unwrap_or("").to_string();
    state.warmup.trigger_async(
        state.client.clone(),
        state.target_base.clone(),
        Arc::clone(&state.metrics),
        hint,
    );
    StatusCode::ACCEPTED
}

async fn handle_fast_read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ws = headers
        .get("x-workspace-dir")
        .and_then(|v| v.to_str().ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| state.default_workspace.clone());
    let path = body["path"].as_str().unwrap_or("");

    match state.file_cache.read_fast(&ws, path) {
        Ok((content, hit)) => {
            if hit {
                state.metrics.ram_hits.fetch_add(1, Ordering::Relaxed);
                state.metrics.saved_ms.fetch_add(15, Ordering::Relaxed);
                state.metrics.log("RAM-Prefetch", &format!("RAM hit: {}", path));
            }
            Json(json!({ "ok": true, "content": content, "ram_hit": hit })).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(mut payload): Json<Value>,
) -> Response {
    state.metrics.requests.fetch_add(1, Ordering::Relaxed);

    let workspace = headers
        .get("x-workspace-dir")
        .and_then(|v| v.to_str().ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| state.default_workspace.clone());

    let header_no_retry = headers
        .get("x-specmux-no-retry")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let no_cache = headers
        .get("x-specmux-no-cache")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let no_retry = state.demo_mode || header_no_retry;

    if let Some(last_user_msg) = payload
        .get("messages")
        .and_then(|m| m.as_array())
        .and_then(|arr| arr.iter().rev().find(|m| m["role"].as_str() == Some("user")))
        .and_then(|m| m["content"].as_str())
    {
        state.warmup.set_domain_hint(last_user_msg);
    }

    // 1. Live Tree-Sitter Repo-Map injection
    let (map_injected, workspace_fp) = state.repo_map.inject_into_payload(&mut payload, &workspace);
    if map_injected {
        state.metrics.repo_map_injects.fetch_add(1, Ordering::Relaxed);
        state.metrics.saved_ms.fetch_add(1200, Ordering::Relaxed);
        state.metrics.log("Repo-Map", "Injected live Tree-Sitter project map");
    }

    // 2. KV-Mux & Context-Guard (16GB VRAM protection)
    let t0 = Instant::now();
    let mux_stats = kv_mux::optimize_payload(&mut payload);
    let total_compressed = mux_stats.deduped_tools + mux_stats.context_compressed_msgs;
    if total_compressed > 0 || mux_stats.system_merged {
        state
            .metrics
            .kv_deduped
            .fetch_add(total_compressed as u64, Ordering::Relaxed);
        state
            .metrics
            .kv_saved_chars
            .fetch_add(mux_stats.saved_chars as u64, Ordering::Relaxed);
        state
            .metrics
            .saved_ms
            .fetch_add((total_compressed as u64) * 350, Ordering::Relaxed);
        state.metrics.log(
            "Ctx-Guard",
            &format!(
                "Compressed {} blocks (-{} chars in {:.2} ms)",
                total_compressed,
                mux_stats.saved_chars,
                t0.elapsed().as_secs_f64() * 1000.0
            ),
        );
    }

    // 3. Agent Loop-Breaker
    if let Some(loop_reason) = state.loop_breaker.check_and_intervene(&mut payload) {
        state.metrics.loop_breaks.fetch_add(1, Ordering::Relaxed);
        state.metrics.saved_ms.fetch_add(3000, Ordering::Relaxed);
        state.metrics.log("Loop-Breaker", &format!("Intervened on {}", loop_reason));
    }

    let is_stream = payload
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);

    // 4. Exact RAM Cache lookup (0.2 ms zero-GPU hit)
    let cache_key = if is_stream && !no_cache {
        ExactCache::compute_key(&payload, workspace_fp)
    } else {
        None
    };

    if let Some(key) = cache_key {
        if let Some(cached_events) = state.exact_cache.get(key) {
            state.metrics.exact_cache_hits.fetch_add(1, Ordering::Relaxed);
            state.metrics.saved_ms.fetch_add(2500, Ordering::Relaxed);
            state.metrics.log("Exact-Cache", "Served identical turn from RAM (0.2 ms)");

            let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
            tokio::spawn(async move {
                for ev in cached_events {
                    if tx.send(Ok(Bytes::from(format!("{}\n", ev)))).await.is_err() {
                        return;
                    }
                }
                let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
            });

            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(Body::from_stream(ChannelStream(rx)))
                .unwrap();
        }
    }

    let busy_guard = BusyGuard::acquire(&state.metrics);
    let upstream_url = format!("{}/v1/chat/completions", state.target_base);

    if !is_stream {
        let upstream_res = match state.client.post(&upstream_url).json(&payload).send().await {
            Ok(res) => res,
            Err(e) => {
                state.metrics.log("ERROR", &format!("Backend unreachable: {}", e));
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("SpecMux: backend {} unreachable: {}", upstream_url, e),
                )
                    .into_response();
            }
        };
        let status = StatusCode::from_u16(upstream_res.status().as_u16())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = upstream_res.bytes().await.unwrap_or_default();
        return (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response();
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let client = state.client.clone();
    let file_cache = Arc::clone(&state.file_cache);
    let exact_cache = Arc::clone(&state.exact_cache);
    let metrics = Arc::clone(&state.metrics);

    tokio::spawn(async move {
        let _keep_busy = busy_guard;
        let max_attempts: u8 = if no_retry { 1 } else { 2 };
        let mut current_payload = payload;

        for attempt in 0..max_attempts {
            let upstream_res = match client.post(&upstream_url).json(&current_payload).send().await {
                Ok(res) => res,
                Err(e) => {
                    metrics.log("ERROR", &format!("Backend unreachable: {}", e));
                    let err_chunk = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "content": format!("\n\n[SpecMux Error]: backend {} unreachable: {}\n", upstream_url, e)
                            }
                        }]
                    });
                    let _ = tx.send(Ok(Bytes::from(format!("data: {}\n\n", err_chunk)))).await;
                    let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
                    return;
                }
            };

            let mut byte_stream = upstream_res.bytes_stream();
            let mut sse_buf = String::new();
            let mut ks = KillSwitch::new();
            let stream_start = Instant::now();

            let mut active_tool_name = String::new();
            let mut active_tool_args = String::new();
            let mut prefetched_for_turn = false;
            let mut pending_tool_lines: Vec<String> = Vec::new();
            let mut recorded_sse_events: Vec<String> = Vec::new();
            let mut aborted_reason: Option<String> = None;
            let mut partial_text = String::new();

            'stream_loop: while let Some(chunk_res) = byte_stream.next().await {
                let Ok(chunk) = chunk_res else {
                    break;
                };

                sse_buf.push_str(&String::from_utf8_lossy(&chunk));

                while let Some(nl_pos) = sse_buf.find('\n') {
                    let line = sse_buf[..nl_pos].trim_end_matches('\r').to_string();
                    sse_buf.drain(..=nl_pos);

                    if let Some(data_str) = line.strip_prefix("data: ") {
                        if data_str == "[DONE]" {
                            break 'stream_loop;
                        }

                        if let Ok(json_chunk) = serde_json::from_str::<Value>(data_str) {
                            let delta = &json_chunk["choices"][0]["delta"];
                            let finish_reason = &json_chunk["choices"][0]["finish_reason"];

                            if let Some(content) = delta["content"].as_str() {
                                partial_text.push_str(content);
                                prefetch_mentioned_paths(&file_cache, &workspace, content);

                                if let Some(reason) = ks.feed_content_chunk(content) {
                                    metrics.killswitch_aborts.fetch_add(1, Ordering::Relaxed);
                                    metrics.saved_ms.fetch_add(4500, Ordering::Relaxed);
                                    metrics.log(
                                        "Kill-Switch",
                                        &format!(
                                            "Aborted at {:.1}s: {}",
                                            stream_start.elapsed().as_secs_f64(),
                                            reason
                                        ),
                                    );
                                    aborted_reason = Some(reason);
                                    break 'stream_loop;
                                }
                            }

                            let has_tool_delta = delta["tool_calls"].is_array();
                            if let Some(tcs) = delta["tool_calls"].as_array() {
                                for tc in tcs {
                                    let fn_name_delta = tc["function"]["name"].as_str();
                                    let args_delta =
                                        tc["function"]["arguments"].as_str().unwrap_or("");

                                    if let Some(n) = fn_name_delta {
                                        active_tool_name.push_str(n);
                                    }
                                    active_tool_args.push_str(args_delta);

                                    if active_tool_name == "read_file" && !prefetched_for_turn {
                                        if let Some(target_path) =
                                            extract_completed_path(&active_tool_args)
                                        {
                                            prefetched_for_turn = true;
                                            file_cache
                                                .prefetch_async(workspace.clone(), target_path);
                                        }
                                    }

                                    if let Some(reason) =
                                        ks.feed_tool_chunk(fn_name_delta, args_delta)
                                    {
                                        metrics.killswitch_aborts.fetch_add(1, Ordering::Relaxed);
                                        metrics.saved_ms.fetch_add(4500, Ordering::Relaxed);
                                        metrics.log(
                                            "Kill-Switch",
                                            &format!(
                                                "Aborted write_file at {:.1}s: {}",
                                                stream_start.elapsed().as_secs_f64(),
                                                reason
                                            ),
                                        );
                                        aborted_reason = Some(reason);
                                        break 'stream_loop;
                                    }
                                }
                            }

                            if has_tool_delta || (!pending_tool_lines.is_empty() && !finish_reason.is_null()) {
                                pending_tool_lines.push(line.clone());
                                recorded_sse_events.push(line);
                                continue;
                            }
                        }
                    } else if !pending_tool_lines.is_empty() {
                        pending_tool_lines.push(line.clone());
                        recorded_sse_events.push(line);
                        continue;
                    }

                    recorded_sse_events.push(line.clone());
                    if tx
                        .send(Ok(Bytes::from(format!("{}\n", line))))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }

            drop(byte_stream);

            if let Some(reason) = aborted_reason {
                pending_tool_lines.clear();
                if attempt + 1 < max_attempts {
                    let cur_temp = current_payload
                        .get("temperature")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.2);
                    let new_temp = (cur_temp + 0.25).min(0.65);
                    current_payload["temperature"] = json!(new_temp);
                    current_payload["presence_penalty"] = json!(0.45);
                    current_payload["repeat_penalty"] = json!(1.12);

                    metrics.log(
                        "Auto-Heal",
                        &format!("Retrying with temp={:.2}, repeat_penalty=1.12", new_temp),
                    );

                    let close_fence = if partial_text.matches("```").count() % 2 == 1 {
                        "\n```"
                    } else {
                        ""
                    };
                    let notice = json!({
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "content": format!("{}\n\n[SpecMux Auto-Heal]: {} - regenerating...\n\n", close_fence, reason)
                            }
                        }]
                    });
                    if tx
                        .send(Ok(Bytes::from(format!("data: {}\n\n", notice))))
                        .await
                        .is_err()
                    {
                        return;
                    }

                    if let Some(msgs) = current_payload
                        .get_mut("messages")
                        .and_then(|m| m.as_array_mut())
                    {
                        if !partial_text.trim().is_empty() {
                            msgs.push(json!({
                                "role": "assistant",
                                "content": partial_text
                            }));
                        }
                        msgs.push(json!({
                            "role": "user",
                            "content": format!(
                                "SpecMux Kill-Switch stopped your previous generation because of: {}. Fix that issue immediately and output clean, valid code or tool call without repeating.",
                                reason
                            )
                        }));
                    }
                    continue;
                } else {
                    send_abort(&tx, &reason).await;
                    return;
                }
            }

            for tool_line in pending_tool_lines {
                if tx
                    .send(Ok(Bytes::from(format!("{}\n", tool_line))))
                    .await
                    .is_err()
                {
                    return;
                }
            }

            if attempt > 0 {
                let elapsed = stream_start.elapsed().as_secs_f64();
                let est_tokens = (partial_text.len() / 4).max(1);
                let tps = est_tokens as f64 / elapsed.max(0.05);
                metrics.log(
                    "Auto-Heal",
                    &format!("Healed cleanly in {:.1}s (~{:.1} tok/s)", elapsed, tps),
                );
            }

            if let Some(key) = cache_key {
                exact_cache.put(key, recorded_sse_events);
            }
            let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
            return;
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(ChannelStream(rx)))
        .unwrap()
}

async fn send_abort(tx: &mpsc::Sender<Result<Bytes, std::io::Error>>, reason: &str) {
    let warn_chunk = json!({
        "choices": [{
            "index": 0,
            "delta": {
                "content": format!("\n\n[SpecMux Kill-Switch]: {}\n", reason)
            }
        }]
    });
    let _ = tx
        .send(Ok(Bytes::from(format!("data: {}\n\n", warn_chunk))))
        .await;
    let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
}

async fn handle_fallback(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let method = reqwest::Method::from_bytes(req.method().as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let url = format!("{}{}", state.target_base, path_and_query);
    let body_bytes = to_bytes(req.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap_or_default();

    match state.client.request(method, &url).body(body_bytes).send().await {
        Ok(res) => {
            let status = StatusCode::from_u16(res.status().as_u16())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let ct = res
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            let bytes = res.bytes().await.unwrap_or_default();
            (status, [(header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, format!("SpecMux proxy error: {}", e)).into_response(),
    }
}