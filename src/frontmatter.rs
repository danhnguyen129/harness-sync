use serde_yaml::{Mapping, Value};

use crate::error::SyncError;

/// A Markdown document parsed into optional YAML frontmatter and body text.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedMarkdown {
    pub frontmatter: Option<Mapping>,
    pub body: String,
    pub raw_frontmatter: Option<String>,
}

/// Parse a Markdown document with optional YAML frontmatter.
///
/// Matches Claude Code's documented rule: opening `---` MUST be on line 1 (after optional UTF-8 BOM).
/// Handles LF and CRLF line endings, closing `---` or `...` (including at EOF without trailing newline),
/// and preserves `---` horizontal rules inside the Markdown body.
pub fn parse_markdown(input: &str) -> Result<ParsedMarkdown, SyncError> {
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);

    // Check first line strictly equals "---" (ignoring trailing \r or spaces/tabs)
    let first_newline = text.find('\n');
    let first_line = match first_newline {
        Some(idx) => text[..idx].trim_end_matches('\r'),
        None => text.trim_end_matches('\r'),
    };

    if first_line.trim() != "---" {
        return Ok(ParsedMarkdown {
            frontmatter: None,
            body: text.to_string(),
            raw_frontmatter: None,
        });
    }

    let after_open = match first_newline {
        Some(idx) => &text[idx + 1..],
        None => {
            // File only contains "---"
            return Ok(ParsedMarkdown {
                frontmatter: None,
                body: text.to_string(),
                raw_frontmatter: None,
            });
        }
    };

    // Scan line by line for closing "---" or "..."
    let mut offset = 0usize;
    let mut close_range: Option<(usize, usize)> = None;
    for segment in after_open.split_inclusive('\n') {
        let line_no_nl = segment.trim_end_matches('\n').trim_end_matches('\r');
        if line_no_nl.trim() == "---" || line_no_nl.trim() == "..." {
            close_range = Some((offset, offset + segment.len()));
            break;
        }
        offset += segment.len();
    }

    let Some((yaml_end, body_start)) = close_range else {
        // No closing delimiter: treat entire file as body without frontmatter
        return Ok(ParsedMarkdown {
            frontmatter: None,
            body: text.to_string(),
            raw_frontmatter: None,
        });
    };

    let raw_yaml = &after_open[..yaml_end];
    let body = &after_open[body_start..];

    let mapping = if raw_yaml.trim().is_empty() {
        Mapping::new()
    } else {
        let val: Value = serde_yaml::from_str(raw_yaml)?;
        match val {
            Value::Mapping(m) => m,
            Value::Null => Mapping::new(),
            _ => {
                return Err(SyncError::InvalidArgument(
                    "YAML frontmatter root must be a mapping".to_string(),
                ));
            }
        }
    };

    Ok(ParsedMarkdown {
        frontmatter: Some(mapping),
        body: body.to_string(),
        raw_frontmatter: Some(raw_yaml.to_string()),
    })
}

/// Serialize YAML frontmatter + Markdown body into a canonical Markdown document.
pub fn serialize_markdown(frontmatter: &Mapping, body: &str) -> Result<String, SyncError> {
    let yaml_raw = serde_yaml::to_string(frontmatter)?;
    // serde_yaml may emit a leading "---\n" document marker; strip it so we don't double it.
    let yaml_clean = yaml_raw
        .strip_prefix("---\n")
        .unwrap_or(&yaml_raw)
        .trim_end_matches('\n');

    let trimmed_body = body.trim_start_matches(['\r', '\n']);
    let mut out = String::new();
    out.push_str("---\n");
    if !yaml_clean.is_empty() && yaml_clean != "{}" {
        out.push_str(yaml_clean);
        out.push('\n');
    }
    out.push_str("---\n");
    if !trimmed_body.is_empty() {
        out.push('\n');
        out.push_str(trimmed_body);
        if !trimmed_body.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
}

/// Parse a YAML value that may be either a YAML sequence of strings OR a comma/space-separated string.
pub fn parse_string_or_list(val: &Value, split_whitespace: bool) -> Vec<String> {
    match val {
        Value::Sequence(seq) => seq
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) => {
            if s.contains(',') || !split_whitespace {
                s.split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect()
            } else {
                s.split_whitespace().map(|p| p.to_string()).collect()
            }
        }
        _ => Vec::new(),
    }
}

/// Helper to read a string field from a YAML mapping.
pub fn get_str<'a>(map: &'a Mapping, key: &str) -> Option<&'a str> {
    map.get(Value::String(key.to_string()))
        .and_then(|v| v.as_str())
}

/// Helper to read a value by string key from a YAML mapping.
pub fn get_val<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(Value::String(key.to_string()))
}

/// Helper to insert a string key/value into a YAML mapping.
pub fn insert_str(map: &mut Mapping, key: &str, val: impl Into<String>) {
    map.insert(Value::String(key.to_string()), Value::String(val.into()));
}

/// Synthesize a concise description from the first non-empty line of a Markdown body.
pub fn synthesize_description_from_body(body: &str, fallback_name: &str) -> String {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "---" {
            continue;
        }
        let cleaned = trimmed.trim_start_matches('#').trim();
        if !cleaned.is_empty() {
            let truncated: String = cleaned.chars().take(200).collect();
            return truncated;
        }
    }
    format!("Skill synced from Claude Code ({fallback_name})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_lf_frontmatter_and_preserves_body_hr() {
        let doc = "---\nname: reviewer\ndescription: Reviews code\n---\n\n# Heading\n\n---\n\nBody text\n";
        let parsed = parse_markdown(doc).unwrap();
        let fm = parsed.frontmatter.unwrap();
        assert_eq!(get_str(&fm, "name"), Some("reviewer"));
        assert_eq!(get_str(&fm, "description"), Some("Reviews code"));
        assert!(parsed.body.contains("# Heading"));
        assert!(parsed.body.contains("\n---\n"));
    }

    #[test]
    fn parses_crlf_and_bom() {
        let doc =
            "\u{feff}---\r\nname: win-skill\r\ndescription: Works on Windows\r\n---\r\nHello\r\n";
        let parsed = parse_markdown(doc).unwrap();
        let fm = parsed.frontmatter.unwrap();
        assert_eq!(get_str(&fm, "name"), Some("win-skill"));
        assert_eq!(parsed.body, "Hello\r\n");
    }

    #[test]
    fn closing_delimiter_at_eof_without_newline() {
        let doc = "---\nname: empty-body\ndescription: Desc\n---";
        let parsed = parse_markdown(doc).unwrap();
        let fm = parsed.frontmatter.unwrap();
        assert_eq!(get_str(&fm, "name"), Some("empty-body"));
        assert_eq!(parsed.body, "");
    }

    #[test]
    fn ignores_frontmatter_when_not_on_line_one() {
        let doc = "\n---\nname: not-fm\n---\nBody\n";
        let parsed = parse_markdown(doc).unwrap();
        assert!(parsed.frontmatter.is_none());
        assert_eq!(parsed.body, doc);
    }

    #[test]
    fn returns_error_on_invalid_yaml() {
        let doc = "---\nname: [unclosed\n---\nBody\n";
        assert!(parse_markdown(doc).is_err());
    }

    #[test]
    fn roundtrip_serialize_markdown() {
        let mut fm = Mapping::new();
        insert_str(&mut fm, "name", "my-skill");
        insert_str(&mut fm, "description", "Does cool stuff: fast & reliable");
        let serialized = serialize_markdown(&fm, "# Title\n\nStep 1\n").unwrap();
        let reparsed = parse_markdown(&serialized).unwrap();
        let rfm = reparsed.frontmatter.unwrap();
        assert_eq!(get_str(&rfm, "name"), Some("my-skill"));
        assert_eq!(
            get_str(&rfm, "description"),
            Some("Does cool stuff: fast & reliable")
        );
        assert!(reparsed.body.contains("# Title"));
    }

    #[test]
    fn parses_tools_as_comma_string_or_list() {
        let s = Value::String("Read, Grep, Glob, Bash".to_string());
        assert_eq!(
            parse_string_or_list(&s, false),
            vec!["Read", "Grep", "Glob", "Bash"]
        );
        let l: Value = serde_yaml::from_str("- Read\n- Bash\n").unwrap();
        assert_eq!(parse_string_or_list(&l, false), vec!["Read", "Bash"]);
    }

    #[test]
    fn synthesizes_description_from_body() {
        assert_eq!(
            synthesize_description_from_body("\n\n# Deploy Staging\nDetails", "deploy"),
            "Deploy Staging"
        );
        assert_eq!(
            synthesize_description_from_body("   \n\n", "empty"),
            "Skill synced from Claude Code (empty)"
        );
    }
}
