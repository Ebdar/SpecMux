mod killswitch;
mod kv_mux;
mod metrics;
mod prefetch;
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
use futures_util::{Stream, StreamExt};
use killswitch::KillSwitch;
use metrics::Metrics;
use prefetch::{extract_completed_path, FileCache};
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
    file_cache: Arc<FileCache>,
    warmup: Arc<WarmupEngine>,
    metrics: Arc<Metrics>,
}

struct ChannelStream(mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl Stream for ChannelStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn parse_cli_args() -> (String, String) {
    let mut port = "8081".to_string();
    let mut target = "http://127.0.0.1:8080".to_string();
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
            "--help" | "-h" => {
                println!("SpecMux v1.0.0 - CPU+GPU Acceleration Proxy for Local LLM Agents");
                println!("Usage: specmux [--port 8081] [--target http://127.0.0.1:8080]");
                std::process::exit(0);
            }
            _ => {}
        }
        i += 1;
    }
    (format!("127.0.0.1:{}", port), target)
}

#[tokio::main]
async fn main() {
    let (listen_addr, target_base) = parse_cli_args();
    let metrics = Arc::new(Metrics::new());

    let state = Arc::new(AppState {
        client: reqwest::Client::new(),
        target_base: target_base.clone(),
        file_cache: Arc::new(FileCache::new()),
        warmup: Arc::new(WarmupEngine::new()),
        metrics: Arc::clone(&metrics),
    });

    let app = Router::new()
        .route("/v1/chat/completions", post(handle_chat_completions))
        .route("/v1/specmux/read", post(handle_fast_read))
        .route("/v1/specmux/warmup", post(handle_warmup))
        .route("/v1/specmux/stats", get(handle_stats))
        .route("/{*path}", any(handle_fallback))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&listen_addr)
        .await
        .expect("Не удалось занять порт 8081 — возможно, SpecMux уже запущен");

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tui::spawn_tui(
        metrics,
        listen_addr,
        target_base,
        shutdown_tx,
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        })
        .await
        .unwrap();
}

async fn handle_stats(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "version": "1.0.0",
        "requests": state.metrics.requests.load(Ordering::Relaxed),
        "kv_deduped": state.metrics.kv_deduped.load(Ordering::Relaxed),
        "kv_saved_chars": state.metrics.kv_saved_chars.load(Ordering::Relaxed),
        "killswitch_aborts": state.metrics.killswitch_aborts.load(Ordering::Relaxed),
        "ram_cache_hits": state.metrics.ram_hits.load(Ordering::Relaxed),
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
        .unwrap_or_else(|| PathBuf::from("."));
    let path = body["path"].as_str().unwrap_or("");

    match state.file_cache.read_fast(&ws, path) {
        Ok((content, hit)) => {
            if hit {
                state.metrics.ram_hits.fetch_add(1, Ordering::Relaxed);
                state.metrics.saved_ms.fetch_add(15, Ordering::Relaxed);
                state
                    .metrics
                    .log("RAM-Prefetch", &format!("Выдача из памяти: {}", path));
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
    let busy_guard = BusyGuard::acquire(&state.metrics);

    let workspace = headers
        .get("x-workspace-dir")
        .and_then(|v| v.to_str().ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let t0 = Instant::now();
    let mux_stats = kv_mux::optimize_payload(&mut payload);
    if mux_stats.deduped_tools > 0 || mux_stats.system_merged {
        state
            .metrics
            .kv_deduped
            .fetch_add(mux_stats.deduped_tools as u64, Ordering::Relaxed);
        state
            .metrics
            .kv_saved_chars
            .fetch_add(mux_stats.saved_chars as u64, Ordering::Relaxed);
        state
            .metrics
            .saved_ms
            .fetch_add((mux_stats.deduped_tools as u64) * 350, Ordering::Relaxed);
        state.metrics.log(
            "KV-Mux",
            &format!(
                "Сжато дублей: {}, -{} симв. ({:.2} мс)",
                mux_stats.deduped_tools,
                mux_stats.saved_chars,
                t0.elapsed().as_secs_f64() * 1000.0
            ),
        );
    }

    let is_stream = payload
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);

    let upstream_url = format!("{}/v1/chat/completions", state.target_base);
    let upstream_res = match state.client.post(&upstream_url).json(&payload).send().await {
        Ok(res) => res,
        Err(e) => {
            state
                .metrics
                .log("ERROR", &format!("Сервер модели недоступен: {}", e));
            return (
                StatusCode::BAD_GATEWAY,
                format!("SpecMux: сервер модели на {} недоступен: {}", upstream_url, e),
            )
                .into_response();
        }
    };

    if !is_stream {
        let status = StatusCode::from_u16(upstream_res.status().as_u16())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = upstream_res.bytes().await.unwrap_or_default();
        return (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response();
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let file_cache = Arc::clone(&state.file_cache);
    let metrics = Arc::clone(&state.metrics);

    tokio::spawn(async move {
        let _keep_busy = busy_guard;
        let mut byte_stream = upstream_res.bytes_stream();
        let mut sse_buf = String::new();
        let mut ks = KillSwitch::new();
        let stream_start = Instant::now();

        let mut active_tool_name = String::new();
        let mut active_tool_args = String::new();
        let mut prefetched_for_turn = false;

        while let Some(chunk_res) = byte_stream.next().await {
            let Ok(chunk) = chunk_res else {
                break;
            };

            sse_buf.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(nl_pos) = sse_buf.find('\n') {
                let line = sse_buf[..nl_pos].trim_end_matches('\r').to_string();
                sse_buf.drain(..=nl_pos);

                if let Some(data_str) = line.strip_prefix("data: ") {
                    if data_str != "[DONE]" {
                        if let Ok(json_chunk) = serde_json::from_str::<Value>(data_str) {
                            let delta = &json_chunk["choices"][0]["delta"];

                            if let Some(content) = delta["content"].as_str() {
                                if let Some(abort_reason) = ks.feed_content_chunk(content) {
                                    metrics.killswitch_aborts.fetch_add(1, Ordering::Relaxed);
                                    metrics.saved_ms.fetch_add(4500, Ordering::Relaxed);
                                    metrics.log(
                                        "Kill-Switch",
                                        &format!(
                                            "Обрыв на {:.1}с: {}",
                                            stream_start.elapsed().as_secs_f64(),
                                            abort_reason
                                        ),
                                    );
                                    send_abort(&tx, &abort_reason).await;
                                    return;
                                }
                            }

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

                                    if let Some(abort_reason) =
                                        ks.feed_tool_chunk(fn_name_delta, args_delta)
                                    {
                                        metrics.killswitch_aborts.fetch_add(1, Ordering::Relaxed);
                                        metrics.saved_ms.fetch_add(4500, Ordering::Relaxed);
                                        metrics.log(
                                            "Kill-Switch",
                                            &format!(
                                                "Обрыв write_file на {:.1}с: {}",
                                                stream_start.elapsed().as_secs_f64(),
                                                abort_reason
                                            ),
                                        );
                                        send_abort(&tx, &abort_reason).await;
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }

                if tx
                    .send(Ok(Bytes::from(format!("{}\n", line))))
                    .await
                    .is_err()
                {
                    return;
                }
            }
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
                "content": format!("\n\n⚠️ [SpecMux Kill-Switch]: {}\n", reason)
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