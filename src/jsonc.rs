use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::error::SyncError;

/// Strip `//` line comments, `/* ... */` block comments, and trailing commas before `}` or `]`
/// from JSONC text while preserving string literals (including URLs like `"https://..."` and
/// escaped quotes `\"`).
pub fn strip_jsonc(input: &str) -> String {
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut no_comments = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string = false;

    while i < len {
        let c = chars[i];
        if in_string {
            no_comments.push(c);
            if c == '\\' && i + 1 < len {
                no_comments.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' {
            in_string = true;
            no_comments.push(c);
            i += 1;
            continue;
        }

        // Line comment `// ...`
        if c == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // Block comment `/* ... */`
        if c == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                if chars[i] == '\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            continue;
        }

        no_comments.push(c);
        i += 1;
    }

    // Second pass: remove trailing commas before `}` or `]` outside strings
    let nc: Vec<char> = no_comments.chars().collect();
    let nlen = nc.len();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    let mut in_str = false;

    while j < nlen {
        let c = nc[j];
        if in_str {
            out.push(c);
            if c == '\\' && j + 1 < nlen {
                out.push(nc[j + 1]);
                j += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            j += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            j += 1;
            continue;
        }
        if c == ',' {
            let mut k = j + 1;
            while k < nlen && nc[k].is_whitespace() {
                k += 1;
            }
            if k < nlen && (nc[k] == '}' || nc[k] == ']') {
                // Skip trailing comma
                j += 1;
                continue;
            }
        }
        out.push(c);
        j += 1;
    }

    out
}

/// Read and parse a JSON or JSONC file into a `serde_json::Value`.
pub fn parse_jsonc_file(path: &Path) -> Result<Value, SyncError> {
    let raw = fs::read_to_string(path).map_err(|e| SyncError::io(path, e))?;
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let clean = strip_jsonc(&raw);
    serde_json::from_str(&clean).map_err(|e| SyncError::json_parse(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_and_trailing_commas_while_preserving_urls() {
        let jsonc = r#"{
            // Top comment
            "$schema": "https://opencode.ai/config.json",
            /* Multi-line
               block comment */
            "mcp": {
                "servers": {
                    "docs": {
                        "type": "remote",
                        "url": "https://example.com/mcp", // inline comment
                        "headers": {
                            "X-Test": "value with // slashes and \"quotes\"",
                        },
                    },
                },
            },
            "list": [1, 2, 3,],
        }"#;

        let clean = strip_jsonc(jsonc);
        let val: Value = serde_json::from_str(&clean).unwrap();
        assert_eq!(val["$schema"], "https://opencode.ai/config.json");
        assert_eq!(
            val["mcp"]["servers"]["docs"]["url"],
            "https://example.com/mcp"
        );
        assert_eq!(
            val["mcp"]["servers"]["docs"]["headers"]["X-Test"],
            "value with // slashes and \"quotes\""
        );
        assert_eq!(val["list"], serde_json::json!([1, 2, 3]));
    }
}
