use serde_json::{json, Value};
use std::collections::HashMap;

pub struct MuxStats {
    pub deduped_tools: usize,
    pub context_compressed_msgs: usize,
    pub saved_chars: usize,
    pub system_merged: bool,
}

pub fn optimize_payload(payload: &mut Value) -> MuxStats {
    let mut stats = MuxStats {
        deduped_tools: 0,
        context_compressed_msgs: 0,
        saved_chars: 0,
        system_merged: false,
    };

    let Some(msgs) = payload.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return stats;
    };

    // 1. Consolidate system prompts at index 0 for KV-cache prefix reuse
    let mut system_parts: Vec<String> = Vec::new();
    let mut non_system: Vec<Value> = Vec::with_capacity(msgs.len());
    let mut sys_count = 0;

    for msg in msgs.drain(..) {
        if msg["role"].as_str() == Some("system") {
            sys_count += 1;
            if let Some(c) = msg["content"].as_str() {
                if !c.trim().is_empty() {
                    system_parts.push(c.to_string());
                }
            }
        } else {
            non_system.push(msg);
        }
    }

    if sys_count > 1 {
        stats.system_merged = true;
    }

    if !system_parts.is_empty() {
        msgs.push(json!({
            "role": "system",
            "content": system_parts.join("\n\n")
        }));
    }
    msgs.extend(non_system);

    // 2. Deduplicate identical tool outputs (keep latest intact)
    let mut seen_tools: HashMap<String, usize> = HashMap::new();
    let mut duplicates: Vec<(usize, usize)> = Vec::new();

    for (idx, msg) in msgs.iter().enumerate() {
        if msg["role"].as_str() == Some("tool") {
            if let Some(content) = msg["content"].as_str() {
                if content.len() >= 120 {
                    if let Some(&prev_idx) = seen_tools.get(content) {
                        duplicates.push((prev_idx, idx));
                    }
                    seen_tools.insert(content.to_string(), idx);
                }
            }
        }
    }

    for (old_idx, latest_idx) in duplicates {
        if let Some(old_str) = msgs[old_idx]["content"].as_str() {
            let old_len = old_str.len();
            let stub = format!(
                "[SpecMux KV-Mux: identical tool output ({} chars) superseded by turn #{}]",
                old_len, latest_idx
            );
            if old_len > stub.len() {
                stats.saved_chars += old_len - stub.len();
                stats.deduped_tools += 1;
                msgs[old_idx]["content"] = json!(stub);
            }
        }
    }

    // 3. Context-Guard: compress old verbose tool outputs beyond last 6 messages
    let total_chars: usize = msgs
        .iter()
        .filter_map(|m| m["content"].as_str())
        .map(|s| s.len())
        .sum();

    if total_chars > 36_000 && msgs.len() > 10 {
        let protect_from = msgs.len().saturating_sub(6);
        for idx in 1..protect_from {
            if msgs[idx]["role"].as_str() == Some("tool") {
                if let Some(content) = msgs[idx]["content"].as_str() {
                    if content.len() > 750 && !content.starts_with("[SpecMux ") {
                        let summary = summarize_tool_output(content);
                        if content.len() > summary.len() + 100 {
                            stats.saved_chars += content.len() - summary.len();
                            stats.context_compressed_msgs += 1;
                            msgs[idx]["content"] = json!(summary);
                        }
                    }
                }
            }
        }
    }

    stats
}

fn summarize_tool_output(content: &str) -> String {
    let lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut highlights: Vec<String> = Vec::new();

    if let Some(first) = lines.first() {
        highlights.push(first.chars().take(120).collect());
    }

    for line in &lines {
        let t = line.trim();
        if t.starts_with("fn ")
            || t.starts_with("pub fn ")
            || t.starts_with("struct ")
            || t.starts_with("pub struct ")
            || t.starts_with("def ")
            || t.starts_with("class ")
            || t.contains("error")
            || t.contains("Error")
            || t.contains("FAILED")
        {
            highlights.push(t.chars().take(110).collect());
            if highlights.len() >= 5 {
                break;
            }
        }
    }

    if lines.len() > 1 {
        if let Some(last) = lines.last() {
            let last_s: String = last.chars().take(120).collect();
            if highlights.last() != Some(&last_s) {
                highlights.push(last_s);
            }
        }
    }

    format!(
        "[SpecMux Context-Guard: compressed {} chars -> 16GB VRAM fast window]\n{}",
        content.len(),
        highlights.join("\n")
    )
}