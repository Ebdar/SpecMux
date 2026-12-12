use serde_json::Value;
use std::{
    collections::{hash_map::DefaultHasher, HashMap, VecDeque},
    hash::{Hash, Hasher},
    sync::Mutex,
};

pub struct ExactCache {
    entries: Mutex<HashMap<u64, Vec<String>>>,
    order: Mutex<VecDeque<u64>>,
}

impl ExactCache {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::with_capacity(64)),
            order: Mutex::new(VecDeque::with_capacity(64)),
        }
    }

    pub fn compute_key(payload: &Value, workspace_fp: u64) -> Option<u64> {
        let temp = payload
            .get("temperature")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.2);
        if temp > 0.35 {
            return None;
        }

        let mut hasher = DefaultHasher::new();
        workspace_fp.hash(&mut hasher);
        if let Some(model) = payload.get("model").and_then(|m| m.as_str()) {
            model.hash(&mut hasher);
        }
        if let Some(msgs) = payload.get("messages") {
            msgs.to_string().hash(&mut hasher);
        }
        if let Some(tools) = payload.get("tools") {
            tools.to_string().hash(&mut hasher);
        }
        Some(hasher.finish())
    }

    pub fn get(&self, key: u64) -> Option<Vec<String>> {
        self.entries.lock().ok()?.get(&key).cloned()
    }

    pub fn put(&self, key: u64, events: Vec<String>) {
        if events.is_empty() || events.len() > 2500 {
            return;
        }
        let Ok(mut map) = self.entries.lock() else {
            return;
        };
        let Ok(mut order) = self.order.lock() else {
            return;
        };

        if !map.contains_key(&key) {
            if order.len() >= 64 {
                if let Some(oldest) = order.pop_front() {
                    map.remove(&oldest);
                }
            }
            order.push_back(key);
        }
        map.insert(key, events);
    }
}