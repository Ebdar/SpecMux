use crate::prefetch::extract_completed_path;
use tree_sitter::{Node, Parser};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeLang {
    Python,
    Rust,
}

impl CodeLang {
    fn label(self) -> &'static str {
        match self {
            CodeLang::Python => "Python",
            CodeLang::Rust => "Rust",
        }
    }

    fn from_path(path: &str) -> Option<Self> {
        let lower = path.trim().to_lowercase();
        if lower.ends_with(".py") {
            Some(CodeLang::Python)
        } else if lower.ends_with(".rs") {
            Some(CodeLang::Rust)
        } else {
            None
        }
    }
}

pub struct KillSwitch {
    py_parser: Parser,
    rust_parser: Parser,
    generated_text: String,

    md_line_acc: String,
    md_lang: Option<CodeLang>,
    md_buf: String,
    md_lines: usize,

    tool_name: String,
    tool_args_buf: String,
    tool_lang: Option<CodeLang>,
    tool_lang_checked: bool,
    tool_content_cursor: Option<usize>,
    tool_content_done: bool,
    tool_line_acc: String,
    tool_buf: String,
    tool_lines: usize,
}

impl KillSwitch {
    pub fn new() -> Self {
        let mut py_parser = Parser::new();
        py_parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .expect("Ошибка загрузки tree-sitter-python");

        let mut rust_parser = Parser::new();
        rust_parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("Ошибка загрузки tree-sitter-rust");

        Self {
            py_parser,
            rust_parser,
            generated_text: String::new(),
            md_line_acc: String::new(),
            md_lang: None,
            md_buf: String::new(),
            md_lines: 0,
            tool_name: String::new(),
            tool_args_buf: String::new(),
            tool_lang: None,
            tool_lang_checked: false,
            tool_content_cursor: None,
            tool_content_done: false,
            tool_line_acc: String::new(),
            tool_buf: String::new(),
            tool_lines: 0,
        }
    }

    pub fn feed_content_chunk(&mut self, text: &str) -> Option<String> {
        self.generated_text.push_str(text);

        if let Some(loop_reason) = self.check_repetition_loop() {
            return Some(loop_reason);
        }

        self.md_line_acc.push_str(text);
        while let Some(nl_pos) = self.md_line_acc.find('\n') {
            let line = self.md_line_acc[..nl_pos]
                .trim_end_matches('\r')
                .to_string();
            self.md_line_acc.drain(..=nl_pos);

            if let Some(err) = self.process_md_line(&line) {
                return Some(err);
            }
        }
        None
    }

    pub fn feed_tool_chunk(&mut self, fn_name_delta: Option<&str>, args_delta: &str) -> Option<String> {
        if let Some(name) = fn_name_delta {
            self.tool_name.push_str(name);
        }
        if args_delta.is_empty() {
            return None;
        }
        self.tool_args_buf.push_str(args_delta);

        if self.tool_name != "write_file" || self.tool_content_done {
            return None;
        }

        if !self.tool_lang_checked {
            if let Some(path) = extract_completed_path(&self.tool_args_buf) {
                self.tool_lang = CodeLang::from_path(&path);
                self.tool_lang_checked = true;
            }
        }

        let Some(lang) = self.tool_lang else {
            return None;
        };

        if self.tool_content_cursor.is_none() {
            if let Some(start_idx) = find_json_string_start(&self.tool_args_buf, "content") {
                self.tool_content_cursor = Some(start_idx);
            } else {
                return None;
            }
        }

        let mut cursor = self.tool_content_cursor.unwrap();
        while cursor < self.tool_args_buf.len() {
            let slice = &self.tool_args_buf[cursor..];
            let mut chars = slice.chars();
            let Some(ch) = chars.next() else {
                break;
            };

            if ch == '\\' {
                let Some(esc) = chars.next() else {
                    break;
                };
                let decoded = match esc {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    other => other,
                };
                cursor += ch.len_utf8() + esc.len_utf8();
                self.tool_line_acc.push(decoded);
            } else if ch == '"' {
                cursor += 1;
                self.tool_content_done = true;
                if !self.tool_line_acc.is_empty() {
                    let last_line = std::mem::take(&mut self.tool_line_acc);
                    self.tool_buf.push_str(&last_line);
                    self.tool_buf.push('\n');
                }
                self.tool_content_cursor = Some(cursor);
                return self.check_syntax(lang, &self.tool_buf.clone(), "write_file", false);
            } else {
                cursor += ch.len_utf8();
                self.tool_line_acc.push(ch);
            }

            while let Some(nl_pos) = self.tool_line_acc.find('\n') {
                let line = self.tool_line_acc[..nl_pos]
                    .trim_end_matches('\r')
                    .to_string();
                self.tool_line_acc.drain(..=nl_pos);

                self.tool_buf.push_str(&line);
                self.tool_buf.push('\n');
                self.tool_lines += 1;

                if self.tool_lines >= 3 {
                    if let Some(err) = self.check_syntax(lang, &self.tool_buf.clone(), "write_file", true) {
                        return Some(err);
                    }
                }
            }
        }

        self.tool_content_cursor = Some(cursor);
        None
    }

    fn process_md_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();

        let Some(lang) = self.md_lang else {
            if trimmed.starts_with("```python") || trimmed == "```py" {
                self.md_lang = Some(CodeLang::Python);
                self.md_buf.clear();
                self.md_lines = 0;
            } else if trimmed.starts_with("```rust") || trimmed == "```rs" {
                self.md_lang = Some(CodeLang::Rust);
                self.md_buf.clear();
                self.md_lines = 0;
            }
            return None;
        };

        if trimmed == "```" {
            self.md_lang = None;
            return self.check_syntax(lang, &self.md_buf.clone(), "блоке кода", false);
        }

        self.md_buf.push_str(line);
        self.md_buf.push('\n');
        self.md_lines += 1;

        if self.md_lines >= 3 {
            if let Some(err) = self.check_syntax(lang, &self.md_buf.clone(), "блоке кода", true) {
                return Some(err);
            }
        }
        None
    }

    fn check_syntax(
        &mut self,
        lang: CodeLang,
        code: &str,
        context: &str,
        live_stream: bool,
    ) -> Option<String> {
        if code.trim().is_empty() {
            return None;
        }
        let total_lines = code.lines().count();
        let parser = match lang {
            CodeLang::Python => &mut self.py_parser,
            CodeLang::Rust => &mut self.rust_parser,
        };
        let tree = parser.parse(code, None)?;
        let root = tree.root_node();
        if root.has_error() {
            let err_line = find_first_error_line(root).unwrap_or(1);
            // В живом потоке игнорируем ошибки на 1-2 последних строках (незакрытый if/def без тела)
            if live_stream && err_line + 1 >= total_lines {
                return None;
            }
            return Some(format!(
                "Синтаксическая ошибка ({}) в {} на строке {} — генерация остановлена до завершения",
                lang.label(),
                context,
                err_line
            ));
        }
        None
    }

    fn check_repetition_loop(&self) -> Option<String> {
        let len = self.generated_text.len();
        if len < 150 {
            return None;
        }
        let start = self
            .generated_text
            .char_indices()
            .rev()
            .find(|(idx, _)| len - idx >= 500)
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        let tail = &self.generated_text[start..];
        let chars: Vec<char> = tail.chars().collect();
        let c_len = chars.len();

        for unit_len in (40..=120).step_by(10) {
            if c_len < unit_len * 3 {
                continue;
            }
            let u1 = &chars[c_len - unit_len..c_len];
            let u2 = &chars[c_len - unit_len * 2..c_len - unit_len];
            let u3 = &chars[c_len - unit_len * 3..c_len - unit_len * 2];
            if u1 == u2 && u2 == u3 {
                return Some("Обнаружено зацикливание генерации (повтор фразы 3 раза)".to_string());
            }
        }
        None
    }
}

fn find_json_string_start(buf: &str, key: &str) -> Option<usize> {
    let pattern = format!("\"{}\"", key);
    let key_pos = buf.find(&pattern)?;
    let after_key = key_pos + pattern.len();
    let colon_rel = buf[after_key..].find(':')?;
    let after_colon = after_key + colon_rel + 1;
    let trimmed = buf[after_colon..].trim_start();
    let ws_len = buf[after_colon..].len() - trimmed.len();
    if trimmed.starts_with('"') {
        Some(after_colon + ws_len + 1)
    } else {
        None
    }
}

fn find_first_error_line(node: Node) -> Option<usize> {
    if node.is_error() || node.is_missing() {
        return Some(node.start_position().row + 1);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.has_error() {
            if let Some(line) = find_first_error_line(child) {
                return Some(line);
            }
        }
    }
    None
}