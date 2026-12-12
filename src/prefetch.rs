use std::{
    collections::HashMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

struct CachedFile {
    mtime: SystemTime,
    content: String,
}

pub struct FileCache {
    inner: Mutex<HashMap<PathBuf, CachedFile>>,
}

impl FileCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    pub fn read_fast(&self, workspace: &Path, rel_path: &str) -> Result<(String, bool), String> {
        let full_path = resolve_safe_path(workspace, rel_path)?;
        let meta = fs::metadata(&full_path).map_err(|e| format!("File not found: {}", e))?;
        if meta.len() > 2 * 1024 * 1024 {
            return Err("File exceeds 2 MB cache limit".to_string());
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);

        if let Ok(guard) = self.inner.lock() {
            if let Some(entry) = guard.get(&full_path) {
                if entry.mtime == mtime {
                    return Ok((entry.content.clone(), true));
                }
            }
        }

        let content = fs::read_to_string(&full_path)
            .map_err(|e| format!("Failed to read file: {}", e))?;

        if let Ok(mut guard) = self.inner.lock() {
            if guard.len() > 256 {
                guard.clear();
            }
            guard.insert(
                full_path,
                CachedFile {
                    mtime,
                    content: content.clone(),
                },
            );
        }

        Ok((content, false))
    }

    pub fn prefetch_async(self: &Arc<Self>, workspace: PathBuf, rel_path: String) {
        let cache = Arc::clone(self);
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = cache.read_fast(&workspace, &rel_path);
            })
            .await;
        });
    }
}

pub fn prefetch_mentioned_paths(cache: &Arc<FileCache>, workspace: &Path, text_chunk: &str) {
    for raw_tok in text_chunk.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | ',' | ':')) {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '.' | ';' | '!' | '?'));
        if tok.len() < 4 || tok.len() > 90 || tok.contains("..") {
            continue;
        }
        let lower = tok.to_lowercase();
        let is_code_file = lower.ends_with(".rs")
            || lower.ends_with(".py")
            || lower.ends_with(".toml")
            || lower.ends_with(".json")
            || lower.ends_with(".sql")
            || lower.ends_with(".ts")
            || lower.ends_with(".js")
            || lower.ends_with(".md");
        if is_code_file {
            if let Ok(full) = resolve_safe_path(workspace, tok) {
                if full.is_file() {
                    cache.prefetch_async(workspace.to_path_buf(), tok.to_string());
                }
            }
        }
    }
}

pub fn extract_completed_path(json_args: &str) -> Option<String> {
    let key_pos = json_args.find("\"path\"")?;
    let after_key = key_pos + 6;
    let colon_rel = json_args[after_key..].find(':')?;
    let after_colon = after_key + colon_rel + 1;
    let trimmed = json_args[after_colon..].trim_start();
    if !trimmed.starts_with('"') {
        return None;
    }
    let val_slice = &trimmed[1..];
    let mut out = String::new();
    let mut escaped = false;
    for ch in val_slice.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return if out.is_empty() { None } else { Some(out) };
        } else {
            out.push(ch);
        }
    }
    None
}

fn resolve_safe_path(workspace: &Path, rel_path: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel_path);
    for comp in p.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("Parent directory traversal is forbidden".to_string());
        }
    }
    Ok(if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace.join(p)
    })
}