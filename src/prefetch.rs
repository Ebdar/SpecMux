use std::{
    collections::HashMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::RwLock,
    time::SystemTime,
};

struct CachedFile {
    content: String,
    mtime: Option<SystemTime>,
}

pub struct FileCache {
    files: RwLock<HashMap<PathBuf, CachedFile>>,
}

impl FileCache {
    pub fn new() -> Self {
        Self {
            files: RwLock::new(HashMap::new()),
        }
    }

    /// Безопасно разрешает путь относительно рабочей папки проекта (запрещает выход через ..)
    pub fn resolve_safe(workspace: &Path, raw_path: &str) -> Option<PathBuf> {
        let p = Path::new(raw_path.trim());
        if p.as_os_str().is_empty() {
            return None;
        }
        for comp in p.components() {
            if matches!(comp, Component::ParentDir) {
                return None;
            }
        }
        if p.is_absolute() {
            Some(p.to_path_buf())
        } else {
            Some(workspace.join(p))
        }
    }

    /// Фоновая предзагрузка файла в RAM во время генерации tool_call на GPU
    pub fn prefetch_async(self: &std::sync::Arc<Self>, workspace: PathBuf, raw_path: String) {
        let cache = std::sync::Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _ = cache.read_fast(&workspace, &raw_path);
        });
    }

    /// Чтение из RAM-кэша (если mtime не изменился) или с диска с записью в кэш.
    /// Возвращает Ok((содержимое, было_ли_попадание_в_RAM)).
    pub fn read_fast(&self, workspace: &Path, raw_path: &str) -> Result<(String, bool), String> {
        let full_path = Self::resolve_safe(workspace, raw_path)
            .ok_or_else(|| "Недопустимый путь к файлу".to_string())?;

        let meta = fs::metadata(&full_path).map_err(|e| format!("Ошибка доступа: {}", e))?;
        if !meta.is_file() {
            return Err("Указанный путь не является файлом".to_string());
        }
        if meta.len() > 256 * 1024 {
            return Err("Файл больше 256 КБ — пропускаем RAM-кэш".to_string());
        }

        let disk_mtime = meta.modified().ok();

        if let Ok(guard) = self.files.read() {
            if let Some(entry) = guard.get(&full_path) {
                if entry.mtime == disk_mtime {
                    return Ok((entry.content.clone(), true));
                }
            }
        }

        let content = fs::read_to_string(&full_path).map_err(|e| format!("Ошибка чтения: {}", e))?;
        if let Ok(mut guard) = self.files.write() {
            if guard.len() > 512 {
                guard.clear();
            }
            guard.insert(
                full_path,
                CachedFile {
                    content: content.clone(),
                    mtime: disk_mtime,
                },
            );
        }

        Ok((content, false))
    }
}

/// Извлекает завершённое строковое значение поля "path" из неполного JSON-потока
pub fn extract_completed_path(partial_json: &str) -> Option<String> {
    let key_pos = partial_json.find("\"path\"")?;
    let after_key = &partial_json[key_pos + 6..];
    let colon_pos = after_key.find(':')?;
    let after_colon = after_key[colon_pos + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }

    let mut out = String::new();
    let mut chars = after_colon[1..].chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}