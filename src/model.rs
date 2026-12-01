use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Supported coding-agent harnesses for any-to-any syncing.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ValueEnum, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    /// Anthropic Claude Code CLI
    Claude,
    /// Google Antigravity (App / CLI / IDE)
    Agy,
    /// OpenAI Codex CLI
    Codex,
    /// Pi Coding Agent (@earendil-works/pi-coding-agent)
    Pi,
    /// OpenCode (V2 default, V1 compat via --opencode-schema v1)
    Opencode,
}

impl Harness {
    pub const ALL: [Harness; 5] = [
        Harness::Claude,
        Harness::Agy,
        Harness::Codex,
        Harness::Pi,
        Harness::Opencode,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Agy => "agy",
            Harness::Codex => "codex",
            Harness::Pi => "pi",
            Harness::Opencode => "opencode",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Harness::Claude => "Claude Code CLI",
            Harness::Agy => "Google Antigravity",
            Harness::Codex => "OpenAI Codex CLI",
            Harness::Pi => "Pi Coding Agent",
            Harness::Opencode => "OpenCode",
        }
    }

    pub fn binary_name(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Agy => "agy",
            Harness::Codex => "codex",
            Harness::Pi => "pi",
            Harness::Opencode => "opencode",
        }
    }
}

impl fmt::Display for Harness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Target schema version for OpenCode configuration files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OpenCodeSchema {
    /// OpenCode V2 native schema (opencode >= 2.0.0: mcp.servers, disabled, timeout object, permissions list)
    #[default]
    V2,
    /// OpenCode V1 legacy schema (opencode 1.x: mcp.<name>, enabled, integer timeout, permission map)
    V1,
    /// Detect installed `opencode --version`: use V1 for 1.x, V2 for >= 2.0.0
    Auto,
}

impl fmt::Display for OpenCodeSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenCodeSchema::V2 => f.write_str("v2"),
            OpenCodeSchema::V1 => f.write_str("v1"),
            OpenCodeSchema::Auto => f.write_str("auto"),
        }
    }
}

/// Result of syncing a single item (shared across skills, agents, and MCP).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ItemAction {
    Created,
    Updated,
    Unchanged,
    Pruned,
    SkippedConflict,
    SkippedUnsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemOutcome {
    pub name: String,
    pub action: ItemAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CategoryReport {
    pub items: Vec<ItemOutcome>,
    pub warnings: Vec<String>,
}

/// Canonical intermediate representation of an Agent Skill.
#[derive(Debug, Clone)]
pub struct CanonicalSkill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: Option<serde_yaml::Value>,
    pub disable_model_invocation: Option<bool>,
    pub allowed_tools: Option<Vec<String>>,
    /// Source directory containing `SKILL.md` and optional supporting files (`scripts/`, `references/`, etc.).
    pub bundle_dir: Option<PathBuf>,
    /// Original raw `SKILL.md` text (used for `--raw-skills` passthrough).
    pub raw_skill_md: String,
    /// Whether this skill was synthesized from a legacy command / prompt template file.
    pub from_legacy_command: bool,
    pub source_warnings: Vec<String>,
}

/// Canonical model tier abstraction for cross-harness agent translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Fast,
    Balanced,
    Pro,
    Inherit,
}

/// Canonical execution / permission policy abstraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPolicy {
    ReadOnly,
    Sandbox,
    Auto,
    FullAccess,
}

/// Canonical agent mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    Subagent,
    Primary,
    #[default]
    All,
}

/// Canonical tool capability across harnesses.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CanonicalTool {
    Read,
    Write,
    Edit,
    Shell,
    Search,
    Glob,
    ListDir,
    WebFetch,
    WebSearch,
    Subagent,
    SendMessage,
    AskUser,
    Raw(String),
}

/// Canonical intermediate representation of a custom agent / subagent.
#[derive(Debug, Clone)]
pub struct CanonicalAgent {
    pub name: String,
    pub description: String,
    pub body: String,
    pub model_tier: Option<ModelTier>,
    pub raw_model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub policy: Option<ExecutionPolicy>,
    pub mode: AgentMode,
    pub tools: Vec<CanonicalTool>,
    pub disallowed_tools: Vec<CanonicalTool>,
    /// Bare skill names (without `skills/` prefix).
    pub skills: Vec<String>,
    pub inline_mcp_servers: BTreeMap<String, CanonicalMcpServer>,
    pub source_warnings: Vec<String>,
}

/// Canonical OAuth client credentials for remote MCP servers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CanonicalOAuth {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub callback_port: Option<u16>,
    pub callback_url: Option<String>,
}

/// Canonical MCP server transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalMcpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
    },
    StreamableHttp {
        url: String,
        headers: BTreeMap<String, String>,
        oauth: Option<CanonicalOAuth>,
        oauth_disabled: bool,
    },
    Sse {
        url: String,
        headers: BTreeMap<String, String>,
    },
    Ws {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

/// Canonical intermediate representation of an MCP server entry.
///
/// Environment variable placeholders in canonical form use `${VAR}` / `${VAR:-default}` syntax.
/// Timeouts in canonical form use **seconds**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalMcpServer {
    pub name: String,
    pub transport: CanonicalMcpTransport,
    pub timeout_seconds: Option<i64>,
    pub disabled: bool,
    pub enabled_tools: Vec<String>,
    pub disabled_tools: Vec<String>,
    pub description: Option<String>,
    pub source_warnings: Vec<String>,
}

/// Canonical intermediate representation of a harness instruction / rules file (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalInstruction {
    pub name: String,
    pub source_path: PathBuf,
    pub content: String,
    pub source_warnings: Vec<String>,
}

/// Canonical intermediate representation of an installed plugin bundle.
#[derive(Debug, Clone)]
pub struct CanonicalPlugin {
    pub name: String,
    pub marketplace: Option<String>,
    pub version: String,
    pub description: Option<String>,
    pub author: Option<Value>,
    pub homepage: Option<String>,
    pub repository: Option<Value>,
    pub license: Option<String>,
    pub keywords: Vec<String>,
    pub enabled: bool,
    pub source_dir: PathBuf,
    pub skills: BTreeMap<String, CanonicalSkill>,
    pub agents: BTreeMap<String, CanonicalAgent>,
    pub mcp_servers: BTreeMap<String, CanonicalMcpServer>,
    pub hooks_file: Option<PathBuf>,
    pub rules_files: Vec<PathBuf>,
    pub opencode_plugin_files: Vec<PathBuf>,
    pub pi_extension_files: Vec<PathBuf>,
    pub lsp_servers: Vec<String>,
    pub is_lsp_plugin: bool,
    pub source_warnings: Vec<String>,
}

/// Replace `${from_var}` with `${to_var}` across all string fields of a `CanonicalMcpServer`
/// (e.g. rewriting `${CLAUDE_PLUGIN_ROOT}` <-> `${PLUGIN_ROOT}` when cloning plugins across harnesses).
pub fn rewrite_canonical_mcp_var(
    server: &CanonicalMcpServer,
    from_var: &str,
    to_var: &str,
) -> CanonicalMcpServer {
    let from_pat = format!("${{{from_var}}}");
    let to_pat = format!("${{{to_var}}}");
    let mut cloned = server.clone();
    let rw = |s: &mut String| {
        if s.contains(&from_pat) {
            *s = s.replace(&from_pat, &to_pat);
        }
    };
    match &mut cloned.transport {
        CanonicalMcpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            rw(command);
            for a in args.iter_mut() {
                rw(a);
            }
            for v in env.values_mut() {
                rw(v);
            }
            if let Some(ref mut c) = cwd {
                rw(c);
            }
        }
        CanonicalMcpTransport::StreamableHttp {
            url,
            headers,
            oauth,
            ..
        } => {
            rw(url);
            for v in headers.values_mut() {
                rw(v);
            }
            if let Some(oa) = oauth {
                if let Some(ref mut cid) = oa.client_id {
                    rw(cid);
                }
                if let Some(ref mut csec) = oa.client_secret {
                    rw(csec);
                }
            }
        }
        CanonicalMcpTransport::Sse { url, headers }
        | CanonicalMcpTransport::Ws { url, headers } => {
            rw(url);
            for v in headers.values_mut() {
                rw(v);
            }
        }
    }
    cloned
}

// ============================================================================
// Environment Variable Placeholder & Expansion Utilities
// ============================================================================

/// Expand `${VAR}` and `${VAR:-default}` expressions in a string.
///
/// Per official Claude Code docs:
/// - If `VAR` is set (even to empty string `""`), expands to its value (NOT `default`).
/// - If `VAR` is unset and `:-default` is present, expands to `default`.
/// - If `VAR` is unset with no default, leaves `${VAR}` unexpanded and records `VAR` in `unset_vars`.
pub fn expand_env_str(
    input: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> (String, Vec<String>) {
    let mut out = String::with_capacity(input.len());
    let mut unset = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(rel_end) = input[i + 2..].find('}') {
                let expr = &input[i + 2..i + 2 + rel_end];
                if let Some((var_name, default_val)) = expr.split_once(":-") {
                    if !var_name.is_empty() && is_valid_env_name(var_name) {
                        match env_lookup(var_name) {
                            Some(val) => out.push_str(&val),
                            None => out.push_str(default_val),
                        }
                        i = i + 2 + rel_end + 1;
                        continue;
                    }
                } else if !expr.is_empty() && is_valid_env_name(expr) {
                    match env_lookup(expr) {
                        Some(val) => out.push_str(&val),
                        None => {
                            unset.push(expr.to_string());
                            out.push_str(&input[i..i + 2 + rel_end + 1]);
                        }
                    }
                    i = i + 2 + rel_end + 1;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, unset)
}

pub fn is_valid_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Detect whether a string contains `${VAR}` / `${VAR:-default}` syntax.
pub fn has_env_expr(s: &str) -> bool {
    let mut rest = s;
    while let Some(idx) = rest.find("${") {
        let after = &rest[idx + 2..];
        if let Some(end) = after.find('}') {
            let expr = &after[..end];
            let var_name = expr.split_once(":-").map_or(expr, |(v, _)| v);
            if is_valid_env_name(var_name) {
                return true;
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    false
}

/// Detect whether any string inside a JSON value contains `${VAR}` / `${VAR:-default}` syntax.
pub fn contains_env_placeholder(val: &Value) -> bool {
    match val {
        Value::String(s) => has_env_expr(s),
        Value::Array(arr) => arr.iter().any(contains_env_placeholder),
        Value::Object(map) => map.values().any(contains_env_placeholder),
        _ => false,
    }
}

/// Expand all `${VAR}` / `${VAR:-default}` strings recursively inside a `serde_json::Value`.
pub fn expand_json_strings(
    val: &Value,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    unset_vars: &mut Vec<String>,
) -> Value {
    match val {
        Value::String(s) => {
            let (expanded, mut missing) = expand_env_str(s, env_lookup);
            unset_vars.append(&mut missing);
            Value::String(expanded)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| expand_json_strings(v, env_lookup, unset_vars))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(k.clone(), expand_json_strings(v, env_lookup, unset_vars));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Expand `${VAR}` / `${VAR:-default}` across all string fields of a `CanonicalMcpServer`.
pub fn expand_canonical_mcp_env(
    server: &CanonicalMcpServer,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> (CanonicalMcpServer, Vec<String>) {
    let mut unset = Vec::new();
    let mut cloned = server.clone();

    let mut expand_s = |s: &str| -> String {
        let (res, mut missing) = expand_env_str(s, env_lookup);
        unset.append(&mut missing);
        res
    };

    match &mut cloned.transport {
        CanonicalMcpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            *command = expand_s(command);
            for a in args.iter_mut() {
                *a = expand_s(a);
            }
            for v in env.values_mut() {
                *v = expand_s(v);
            }
            if let Some(ref mut c) = cwd {
                *c = expand_s(c);
            }
        }
        CanonicalMcpTransport::StreamableHttp {
            url,
            headers,
            oauth,
            ..
        } => {
            *url = expand_s(url);
            for v in headers.values_mut() {
                *v = expand_s(v);
            }
            if let Some(oa) = oauth {
                if let Some(ref mut cid) = oa.client_id {
                    *cid = expand_s(cid);
                }
                if let Some(ref mut csec) = oa.client_secret {
                    *csec = expand_s(csec);
                }
            }
        }
        CanonicalMcpTransport::Sse { url, headers }
        | CanonicalMcpTransport::Ws { url, headers } => {
            *url = expand_s(url);
            for v in headers.values_mut() {
                *v = expand_s(v);
            }
        }
    }

    unset.sort();
    unset.dedup();
    (cloned, unset)
}

/// Detect whether a `CanonicalMcpServer` contains any `${VAR}` placeholders.
pub fn canonical_mcp_has_env_placeholders(server: &CanonicalMcpServer) -> bool {
    match &server.transport {
        CanonicalMcpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            has_env_expr(command)
                || args.iter().any(|a| has_env_expr(a))
                || env.values().any(|v| has_env_expr(v))
                || cwd.as_deref().is_some_and(has_env_expr)
        }
        CanonicalMcpTransport::StreamableHttp { url, headers, .. }
        | CanonicalMcpTransport::Sse { url, headers }
        | CanonicalMcpTransport::Ws { url, headers } => {
            has_env_expr(url) || headers.values().any(|v| has_env_expr(v))
        }
    }
}

/// Convert canonical `${VAR}` placeholders to OpenCode `{env:VAR}` syntax.
/// Returns `(converted_string, had_default_fallback)` if `${VAR:-default}` was encountered.
pub fn canonical_env_to_opencode(input: &str) -> (String, bool) {
    let mut out = String::with_capacity(input.len());
    let mut had_default = false;
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(rel_end) = input[i + 2..].find('}') {
                let expr = &input[i + 2..i + 2 + rel_end];
                if let Some((var_name, _default)) = expr.split_once(":-") {
                    if is_valid_env_name(var_name) {
                        had_default = true;
                        out.push_str(&format!("{{env:{var_name}}}"));
                        i = i + 2 + rel_end + 1;
                        continue;
                    }
                } else if is_valid_env_name(expr) {
                    out.push_str(&format!("{{env:{expr}}}"));
                    i = i + 2 + rel_end + 1;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, had_default)
}

/// Convert OpenCode `{env:VAR}` syntax to canonical `${VAR}` syntax.
pub fn opencode_env_to_canonical(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("{env:") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 5..];
        if let Some(end) = after.find('}') {
            let var_name = &after[..end];
            if is_valid_env_name(var_name) {
                out.push_str(&format!("${{{var_name}}}"));
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push_str("{env:");
        rest = after;
    }
    out.push_str(rest);
    out
}

/// If `val` is exactly `"${VAR}"`, returns `Some("VAR")`.
pub fn extract_pure_env_ref(val: &str) -> Option<&str> {
    let inner = val.trim().strip_prefix("${")?.strip_suffix('}')?;
    if is_valid_env_name(inner) {
        Some(inner)
    } else {
        None
    }
}

/// If `val` is `"Bearer ${VAR}"` (case-insensitive `Bearer `), returns `Some("VAR")`.
pub fn extract_bearer_env_ref(val: &str) -> Option<&str> {
    let trimmed = val.trim();
    if trimmed.len() <= 7 {
        return None;
    }
    let prefix = &trimmed[..7];
    if !prefix.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    extract_pure_env_ref(trimmed[7..].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_env_handles_var_default_empty_and_unset() {
        let env = |k: &str| match k {
            "HOST" => Some("example.com".to_string()),
            "EMPTY" => Some(String::new()),
            _ => None,
        };
        let (res, unset) = expand_env_str("https://${HOST}/api", &env);
        assert_eq!(res, "https://example.com/api");
        assert!(unset.is_empty());

        let (res2, unset2) = expand_env_str("${UNSET_URL:-https://fallback.dev}/mcp", &env);
        assert_eq!(res2, "https://fallback.dev/mcp");
        assert!(unset2.is_empty());

        // Empty string counts as SET per Claude Code docs!
        let (res3, unset3) = expand_env_str("${EMPTY:-fallback}/mcp", &env);
        assert_eq!(res3, "/mcp");
        assert!(unset3.is_empty());

        let (res4, unset4) = expand_env_str("Bearer ${MISSING_TOKEN}", &env);
        assert_eq!(res4, "Bearer ${MISSING_TOKEN}");
        assert_eq!(unset4, vec!["MISSING_TOKEN"]);
    }

    #[test]
    fn opencode_env_syntax_roundtrips() {
        let (oc, had_def) = canonical_env_to_opencode("Bearer ${GITHUB_PAT}");
        assert_eq!(oc, "Bearer {env:GITHUB_PAT}");
        assert!(!had_def);

        let (oc2, had_def2) = canonical_env_to_opencode("${API_URL:-https://default}/mcp");
        assert_eq!(oc2, "{env:API_URL}/mcp");
        assert!(had_def2);

        assert_eq!(
            opencode_env_to_canonical("Bearer {env:GITHUB_PAT}"),
            "Bearer ${GITHUB_PAT}"
        );
    }

    #[test]
    fn extracts_codex_bearer_and_pure_env_refs() {
        assert_eq!(extract_pure_env_ref("${API_KEY}"), Some("API_KEY"));
        assert_eq!(extract_pure_env_ref("prefix-${API_KEY}"), None);
        assert_eq!(
            extract_bearer_env_ref("Bearer ${DOCS_TOKEN}"),
            Some("DOCS_TOKEN")
        );
        assert_eq!(extract_bearer_env_ref("Bearer literal-tok"), None);
    }
}
