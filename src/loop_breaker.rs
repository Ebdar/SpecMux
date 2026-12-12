use serde_json::{json, Value};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

pub struct LoopBreaker;

impl LoopBreaker {
    pub fn new() -> Self {
        Self
    }

    pub fn check_and_intervene(&self, payload: &mut Value) -> Option<String> {
        let msgs = payload.get_mut("messages")?.as_array_mut()?;
        let mut recent_calls: Vec<(u64, String)> = Vec::new();

        for msg in msgs.iter() {
            if msg["role"].as_str() == Some("assistant") {
                if let Some(tcs) = msg["tool_calls"].as_array() {
                    for tc in tcs {
                        let name = tc["function"]["name"].as_str().unwrap_or("");
                        let args = tc["function"]["arguments"].as_str().unwrap_or("").trim();
                        if !name.is_empty() {
                            let mut hasher = DefaultHasher::new();
                            name.hash(&mut hasher);
                            args.hash(&mut hasher);
                            recent_calls.push((hasher.finish(), name.to_string()));
                        }
                    }
                }
            }
        }

        let n = recent_calls.len();
        if n >= 3 {
            let (h1, ref name1) = recent_calls[n - 1];
            let (h2, _) = recent_calls[n - 2];
            let (h3, _) = recent_calls[n - 3];

            if h1 == h2 && h2 == h3 {
                let tool_name = name1.clone();
                msgs.push(json!({
                    "role": "user",
                    "content": format!(
                        "[SpecMux Loop-Breaker]: STOP. You already executed `{}` with the exact same arguments 3 times in a row. Do NOT repeat this call. Use the results you already have, change your strategy, or edit a different section.",
                        tool_name
                    )
                }));
                if payload.get("tool_choice").is_some() {
                    payload["tool_choice"] = json!("auto");
                }
                return Some(format!("3x repeated tool call `{}`", tool_name));
            }
        }

        None
    }
}