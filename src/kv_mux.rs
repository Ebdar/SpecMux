use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

pub struct MuxStats {
    pub saved_chars: usize,
    pub deduped_tools: usize,
    pub system_merged: bool,
}

fn hash_str(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

pub fn optimize_payload(payload: &mut Value) -> MuxStats {
    let mut stats = MuxStats {
        saved_chars: 0,
        deduped_tools: 0,
        system_merged: false,
    };

    let Some(messages) = payload.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return stats;
    };

    // 1. Собираем все system-сообщения и закрепляем их единым блоком в самом начале (индекс 0),
    // чтобы префикс KV-кэша в Strata/llama.cpp оставался неизменным.
    let mut system_parts: Vec<String> = Vec::new();
    let mut non_system: Vec<Value> = Vec::with_capacity(messages.len());

    for msg in messages.drain(..) {
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role == "system" {
            if let Some(content) = msg.get("content").and_then(|c| c.as_str()) {
                if !content.trim().is_empty() {
                    system_parts.push(content.to_string());
                }
            }
        } else {
            non_system.push(msg);
        }
    }

    if system_parts.len() > 1 {
        stats.system_merged = true;
    }

    if !system_parts.is_empty() {
        messages.push(serde_json::json!({
            "role": "system",
            "content": system_parts.join("\n\n")
        }));
    }
    messages.extend(non_system);

    // 2. Идём с конца истории к началу: если один и тот же длинный вывод инструмента (например, read_file)
    // встречается повторно, старую копию заменяем на короткую заглушку.
    let mut seen_hashes: HashSet<u64> = HashSet::new();
    for msg in messages.iter_mut().rev() {
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role != "tool" {
            continue;
        }
        if let Some(content) = msg.get("content").and_then(|c| c.as_str()) {
            if content.len() > 400 {
                let h = hash_str(content);
                if !seen_hashes.insert(h) {
                    let placeholder = "[SpecMux KV-Mux: старый дубликат вывода файла сжат для экономии KV-кэша]";
                    stats.saved_chars += content.len().saturating_sub(placeholder.len());
                    stats.deduped_tools += 1;
                    msg["content"] = Value::String(placeholder.to_string());
                }
            }
        }
    }

    stats
}