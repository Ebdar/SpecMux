use crate::{metrics::Metrics, repo_map::RepoMapEngine};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

pub struct WarmupEngine {
    last_warmup: Mutex<Option<Instant>>,
    active_domain: Mutex<String>,
}

impl WarmupEngine {
    pub fn new() -> Self {
        Self {
            last_warmup: Mutex::new(None),
            active_domain: Mutex::new(String::new()),
        }
    }

    pub fn set_domain_hint(&self, text: &str) {
        let lower = text.to_lowercase();
        let detected = if lower.contains(".py") || lower.contains("python") || lower.contains("def ") {
            Some("python")
        } else if lower.contains(".rs") || lower.contains("rust") || lower.contains("cargo") || lower.contains("fn ") {
            Some("rust")
        } else if lower.contains(".sql") || lower.contains("select ") {
            Some("sql")
        } else {
            None
        };

        if let Some(dom) = detected {
            if let Ok(mut guard) = self.active_domain.lock() {
                *guard = dom.to_string();
            }
        }
    }

    pub fn get_active_domain(&self) -> Option<String> {
        self.active_domain
            .lock()
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.clone())
    }

    pub fn trigger_async(
        &self,
        client: reqwest::Client,
        target_base: String,
        metrics: Arc<Metrics>,
        hint: String,
    ) {
        if metrics.gpu_busy.load(Ordering::SeqCst) {
            return;
        }

        if let Ok(mut guard) = self.last_warmup.lock() {
            if let Some(prev) = *guard {
                if prev.elapsed() < Duration::from_secs(20) {
                    return;
                }
            }
            *guard = Some(Instant::now());
        }

        tokio::spawn(async move {
            if metrics
                .gpu_busy
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            struct Guard(Arc<Metrics>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.gpu_busy.store(false, Ordering::SeqCst);
                }
            }
            let _guard = Guard(Arc::clone(&metrics));

            let domain = detect_domain(&hint);
            let probe_prompt = match domain {
                "rust" => "fn main() {",
                "python" => "import os\ndef main():",
                "sql" => "SELECT id FROM",
                _ => "fn init() {",
            };

            let url = format!("{}/v1/chat/completions", target_base);
            let body = json!({
                "messages": [{"role": "user", "content": probe_prompt}],
                "max_tokens": 1,
                "temperature": 0.0,
                "reasoning_effort": "none",
                "chat_template_kwargs": {"enable_thinking": false},
                "stream": false
            });

            if let Ok(res) = client
                .post(&url)
                .json(&body)
                .timeout(Duration::from_secs(8))
                .send()
                .await
            {
                if res.status().is_success() {
                    metrics.moe_warmups.fetch_add(1, Ordering::Relaxed);
                    metrics.saved_ms.fetch_add(300, Ordering::Relaxed);
                    metrics.log(
                        "MoE-Warmup",
                        &format!("Experts pre-warmed for `{}` domain (1 token)", domain),
                    );
                }
            }
        });
    }
}

pub fn spawn_auto_warmup_loop(
    engine: Arc<WarmupEngine>,
    client: reqwest::Client,
    target_base: String,
    metrics: Arc<Metrics>,
    default_ws: PathBuf,
) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            let lang = engine
                .get_active_domain()
                .unwrap_or_else(|| RepoMapEngine::detect_primary_lang(&default_ws).to_string());
            engine.trigger_async(
                client.clone(),
                target_base.clone(),
                Arc::clone(&metrics),
                lang,
            );
            tokio::time::sleep(Duration::from_secs(45)).await;
        }
    });
}

fn detect_domain(hint: &str) -> &'static str {
    let h = hint.to_lowercase();
    if h.contains("py") || h.contains("python") {
        "python"
    } else if h.contains("sql") {
        "sql"
    } else {
        "rust"
    }
}