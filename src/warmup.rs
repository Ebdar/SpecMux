use crate::metrics::Metrics;
use serde_json::json;
use std::{
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

pub struct WarmupEngine {
    last_run: Mutex<(String, Instant)>,
}

impl WarmupEngine {
    pub fn new() -> Self {
        Self {
            last_run: Mutex::new((String::new(), Instant::now() - Duration::from_secs(60))),
        }
    }

    pub fn detect_domain(hint: &str) -> (&'static str, &'static str) {
        let lower = hint.to_lowercase();
        if lower.contains(".rs") || lower.contains("rust") || lower.contains("cargo") || lower.contains("tokio") {
            ("rust", "fn main() { let v: Vec<u8> = Vec::new(); }")
        } else if lower.contains(".py") || lower.contains("python") || lower.contains("def ") || lower.contains("pip") {
            ("python", "import asyncio, json\ndef run(data: dict) -> list:")
        } else if lower.contains("sql") || lower.contains("select ") || lower.contains("postgres") || lower.contains("sqlite") {
            ("sql", "SELECT id, created_at FROM events WHERE status = 'ok' ORDER BY id DESC;")
        } else if lower.contains("socket") || lower.contains("nmap") || lower.contains("http") || lower.contains("exploit") {
            ("security", "import socket, ssl, struct\ndef probe(host: str, port: int):")
        } else {
            ("general", "Разберём задачу по шагам:")
        }
    }

    pub fn trigger_async(
        self: &Arc<Self>,
        client: reqwest::Client,
        target_base: String,
        metrics: Arc<Metrics>,
        hint: String,
    ) {
        if metrics.gpu_busy.load(Ordering::SeqCst) {
            return;
        }

        let (domain, seed) = Self::detect_domain(&hint);
        if let Ok(mut guard) = self.last_run.lock() {
            if guard.0 == domain && guard.1.elapsed() < Duration::from_secs(12) {
                return;
            }
            *guard = (domain.to_string(), Instant::now());
        }

        tokio::spawn(async move {
            if metrics.gpu_busy.load(Ordering::SeqCst) {
                return;
            }

            let models_url = format!("{}/v1/models", target_base);
            let Ok(resp) = client
                .get(&models_url)
                .timeout(Duration::from_millis(800))
                .send()
                .await
            else {
                return;
            };
            let Ok(models_json) = resp.json::<serde_json::Value>().await else {
                return;
            };
            let model_id = models_json["data"][0]["id"]
                .as_str()
                .unwrap_or("default")
                .to_string();

            if metrics.gpu_busy.load(Ordering::SeqCst) {
                return;
            }

            let payload = json!({
                "model": model_id,
                "messages": [{"role": "user", "content": seed}],
                "max_tokens": 1,
                "temperature": 0.0,
                "stream": false
            });

            let chat_url = format!("{}/v1/chat/completions", target_base);
            if client
                .post(&chat_url)
                .json(&payload)
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .is_ok()
            {
                metrics.moe_warmups.fetch_add(1, Ordering::Relaxed);
                metrics.saved_ms.fetch_add(300, Ordering::Relaxed);
                metrics.log(
                    "MoE-Warmup",
                    &format!("Эксперты прогреты под домен: {} (1 токен)", domain),
                );
            }
        });
    }
}