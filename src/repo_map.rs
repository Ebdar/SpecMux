use serde_json::{json, Value};
use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::Mutex,
    time::UNIX_EPOCH,
};
use tree_sitter::{Node, Parser};

struct CachedRepoMap {
    fingerprint: u64,
    map_text: String,
}

pub struct RepoMapEngine {
    cache: Mutex<HashMap<PathBuf, CachedRepoMap>>,
}

impl RepoMapEngine {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn workspace_fingerprint(ws: &Path) -> u64 {
        let mut files = Vec::new();
        collect_files(ws, ws, 0, &mut files);
        if files.is_empty() {
            return 0;
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        let mut hasher = DefaultHasher::new();
        for (rel, full) in files {
            rel.hash(&mut hasher);
            if let Ok(meta) = fs::metadata(&full) {
                meta.len().hash(&mut hasher);
                if let Ok(mod_t) = meta.modified() {
                    let secs = mod_t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                    secs.hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    pub fn detect_primary_lang(ws: &Path) -> &'static str {
        let mut files = Vec::new();
        collect_files(ws, ws, 0, &mut files);
        let mut rs = 0;
        let mut py = 0;
        let mut sql = 0;
        for (rel, _) in files {
            let lower = rel.to_lowercase();
            if lower.ends_with(".rs") || lower == "cargo.toml" {
                rs += 1;
            } else if lower.ends_with(".py") {
                py += 1;
            } else if lower.ends_with(".sql") {
                sql += 1;
            }
        }
        if py > rs && py >= sql {
            "python"
        } else if sql > rs && sql > py {
            "sql"
        } else {
            "rust"
        }
    }

    pub fn get_or_build_map(&self, ws: &Path) -> Option<(String, u64)> {
        let fp = Self::workspace_fingerprint(ws);
        if fp == 0 {
            return None;
        }

        if let Ok(guard) = self.cache.lock() {
            if let Some(entry) = guard.get(ws) {
                if entry.fingerprint == fp {
                    return Some((entry.map_text.clone(), fp));
                }
            }
        }

        let mut files = Vec::new();
        collect_files(ws, ws, 0, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let mut py_parser = Parser::new();
        let _ = py_parser.set_language(&tree_sitter_python::LANGUAGE.into());
        let mut rs_parser = Parser::new();
        let _ = rs_parser.set_language(&tree_sitter_rust::LANGUAGE.into());

        let mut lines = vec!["[SpecMux Live Repo-Map]".to_string()];
        let mut total_chars = 30;

        for (rel, full) in files.into_iter().take(45) {
            let syms = extract_symbols(&full, &mut rs_parser, &mut py_parser);
            let entry_line = if syms.is_empty() {
                format!("- {}", rel)
            } else {
                format!("- {}: {}", rel, syms.join(", "))
            };
            total_chars += entry_line.len() + 1;
            if total_chars > 2400 {
                lines.push("- ... (truncated)".to_string());
                break;
            }
            lines.push(entry_line);
        }

        let map_text = lines.join("\n");
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(
                ws.to_path_buf(),
                CachedRepoMap {
                    fingerprint: fp,
                    map_text: map_text.clone(),
                },
            );
        }

        Some((map_text, fp))
    }

    pub fn inject_into_payload(&self, payload: &mut Value, ws: &Path) -> (bool, u64) {
        let has_tools = payload
            .get("tools")
            .and_then(|t| t.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false);

        let Some((map_text, fp)) = self.get_or_build_map(ws) else {
            return (false, 0);
        };

        let mentions_project = payload
            .get("messages")
            .and_then(|m| m.as_array())
            .and_then(|arr| arr.iter().rev().find(|m| m["role"].as_str() == Some("user")))
            .and_then(|m| m["content"].as_str())
            .map(|txt| {
                let l = txt.to_lowercase();
                l.contains("src/")
                    || l.contains(".rs")
                    || l.contains(".py")
                    || l.contains("cargo.toml")
                    || l.contains("project")
                    || l.contains("codebase")
                    || l.contains("repo")
                    || l.contains("проект")
                    || l.contains("репозитор")
            })
            .unwrap_or(false);

        if !has_tools && !mentions_project {
            return (false, fp);
        }

        let Some(msgs) = payload.get_mut("messages").and_then(|m| m.as_array_mut()) else {
            return (false, fp);
        };

        if let Some(first) = msgs.first_mut() {
            if first["role"].as_str() == Some("system") {
                if let Some(sys_str) = first["content"].as_str() {
                    if !sys_str.contains("[SpecMux Live Repo-Map]") {
                        first["content"] = json!(format!("{}\n\n{}", sys_str, map_text));
                        return (true, fp);
                    }
                }
                return (false, fp);
            }
        }

        msgs.insert(
            0,
            json!({
                "role": "system",
                "content": map_text
            }),
        );
        (true, fp)
    }
}

fn collect_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<(String, PathBuf)>) {
    if depth > 4 || out.len() >= 60 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 60 {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "__pycache__" | ".venv" | "venv" | "dist" | "build" | "assets"
        ) {
            continue;
        }
        if path.is_dir() {
            collect_files(root, &path, depth + 1, out);
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn extract_symbols(path: &Path, rs_parser: &mut Parser, py_parser: &mut Parser) -> Vec<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext != "rs" && ext != "py" {
        return Vec::new();
    }
    let Ok(code) = fs::read_to_string(path) else {
        return Vec::new();
    };
    if code.len() > 128 * 1024 {
        return Vec::new();
    }
    let tree = if ext == "rs" {
        rs_parser.parse(&code, None)
    } else {
        py_parser.parse(&code, None)
    };
    let Some(tree) = tree else {
        return Vec::new();
    };
    let mut syms = Vec::new();
    collect_ast_symbols(tree.root_node(), code.as_bytes(), &mut syms);
    syms.truncate(12);
    syms
}

fn collect_ast_symbols(node: Node, src: &[u8], out: &mut Vec<String>) {
    if out.len() >= 12 {
        return;
    }
    match node.kind() {
        "function_item" | "struct_item" | "enum_item" | "trait_item" | "function_definition" | "class_definition" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                if let Ok(name) = name_node.utf8_text(src) {
                    let prefix = match node.kind() {
                        "struct_item" => "struct ",
                        "enum_item" => "enum ",
                        "trait_item" => "trait ",
                        "class_definition" => "class ",
                        "function_definition" => "def ",
                        _ => "fn ",
                    };
                    out.push(format!("{}{}", prefix, name));
                }
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ast_symbols(child, src, out);
    }
}