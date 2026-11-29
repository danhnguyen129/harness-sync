use std::fmt;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::SyncError;
use crate::model::{Harness, OpenCodeSchema};

/// Simple semantic version (`MAJOR.MINOR.PATCH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Extract the first `MAJOR.MINOR.PATCH` token from a CLI `--version` output string.
    ///
    /// Examples:
    /// - `"2.1.332 (Claude Code)"` -> `2.1.332`
    /// - `"1.5.20"` -> `1.5.20`
    /// - `"codex-cli 0.151.0"` -> `0.151.0`
    /// - `"v1.4.1-beta.2"` -> `1.4.1`
    pub fn parse_from_output(output: &str) -> Option<Self> {
        for raw_token in
            output.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',')
        {
            let token = raw_token.trim().trim_start_matches(['v', 'V']);
            if token.is_empty() {
                continue;
            }
            // Strip prerelease/build suffix like `-beta.1` or `+build`
            let core = token.split(['-', '+']).next().unwrap_or(token);
            let mut parts = core.split('.');
            let (Some(maj), Some(min), Some(pat), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if let (Ok(major), Ok(minor), Ok(patch)) = (maj.parse(), min.parse(), pat.parse()) {
                return Some(Self::new(major, minor, patch));
            }
        }
        None
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Official documentation version requirement for a harness.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessVersionSpec {
    pub harness: Harness,
    pub binary_name: String,
    pub min_version: SemVer,
    pub docs_url: String,
    pub feature_note: String,
}

/// Return the official-docs minimum required version spec for a harness.
pub fn version_spec(harness: Harness, opencode_schema: OpenCodeSchema) -> HarnessVersionSpec {
    match harness {
        Harness::Claude => HarnessVersionSpec {
            harness,
            binary_name: "claude".to_string(),
            min_version: SemVer::new(2, 1, 0),
            docs_url: "https://code.claude.com/docs/en/claude-directory".to_string(),
            feature_note:
                "Skills, custom subagents, .mcp.json / ~/.claude.json, streamable-http, CLAUDE_CONFIG_DIR"
                    .to_string(),
        },
        Harness::Agy => HarnessVersionSpec {
            harness,
            binary_name: "agy".to_string(),
            min_version: SemVer::new(1, 5, 0),
            docs_url: "https://antigravity.google/docs/customization-discovery".to_string(),
            feature_note:
                "~/.gemini/config/{skills,agents,mcp_config.json}, .agents/, custom subagents (1.5.16+ also discovers ~/.agents/skills)"
                    .to_string(),
        },
        Harness::Codex => HarnessVersionSpec {
            harness,
            binary_name: "codex".to_string(),
            min_version: SemVer::new(0, 115, 0),
            docs_url: "https://learn.chatgpt.com/docs/customization/overview".to_string(),
            feature_note:
                "Standalone .codex/agents/*.toml, ~/.agents/skills, [mcp_servers.<id>] in config.toml"
                    .to_string(),
        },
        Harness::Pi => HarnessVersionSpec {
            harness,
            binary_name: "pi".to_string(),
            min_version: SemVer::new(1, 0, 1),
            docs_url: "https://pi.dev".to_string(),
            feature_note:
                "Built-in ~/.pi/agent/mcp.json & .pi/mcp.json (0.99.0+, project overrides 1.0.1+), skills/, PI_CODING_AGENT_DIR"
                    .to_string(),
        },
        Harness::Opencode => match opencode_schema {
            OpenCodeSchema::V1 => HarnessVersionSpec {
                harness,
                binary_name: "opencode".to_string(),
                min_version: SemVer::new(1, 0, 0),
                docs_url: "https://opencode.ai/docs/migrate-v1/".to_string(),
                feature_note:
                    "OpenCode V1 compatibility schema (mcp.<name>, enabled, integer timeout, permission map)"
                        .to_string(),
            },
            OpenCodeSchema::V2 | OpenCodeSchema::Auto => HarnessVersionSpec {
                harness,
                binary_name: "opencode".to_string(),
                min_version: SemVer::new(2, 0, 0),
                docs_url: "https://opencode.ai/docs/migrate-v1/".to_string(),
                feature_note:
                    "OpenCode V2 schema (mcp.servers.<name>, disabled, timeout object, agents, permissions list)"
                        .to_string(),
            },
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionCheckStatus {
    Satisfied,
    Outdated,
    NotFound,
    Unparseable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionCheckResult {
    pub harness: Harness,
    pub binary_name: String,
    pub required_version: SemVer,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_version: Option<SemVer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<String>,
    pub status: VersionCheckStatus,
    pub docs_url: String,
    pub feature_note: String,
}

/// Probe the installed binary version of `harness` by invoking `<binary> --version`.
pub fn probe_harness_version(
    harness: Harness,
    opencode_schema: OpenCodeSchema,
) -> VersionCheckResult {
    let spec = version_spec(harness, opencode_schema);
    let output = Command::new(&spec.binary_name).arg("--version").output();

    match output {
        Err(_) => VersionCheckResult {
            harness,
            binary_name: spec.binary_name,
            required_version: spec.min_version,
            detected_version: None,
            raw_output: None,
            status: VersionCheckStatus::NotFound,
            docs_url: spec.docs_url,
            feature_note: spec.feature_note,
        },
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let combined = if !stdout.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                stderr.trim().to_string()
            };

            match SemVer::parse_from_output(&combined) {
                Some(ver) => {
                    let status = if ver >= spec.min_version {
                        VersionCheckStatus::Satisfied
                    } else {
                        VersionCheckStatus::Outdated
                    };
                    VersionCheckResult {
                        harness,
                        binary_name: spec.binary_name,
                        required_version: spec.min_version,
                        detected_version: Some(ver),
                        raw_output: Some(combined),
                        status,
                        docs_url: spec.docs_url,
                        feature_note: spec.feature_note,
                    }
                }
                None => VersionCheckResult {
                    harness,
                    binary_name: spec.binary_name,
                    required_version: spec.min_version,
                    detected_version: None,
                    raw_output: Some(combined),
                    status: VersionCheckStatus::Unparseable,
                    docs_url: spec.docs_url,
                    feature_note: spec.feature_note,
                },
            }
        }
    }
}

/// Resolve the effective OpenCode schema (`V1` or `V2`) when `--opencode-schema auto` is requested.
pub fn resolve_effective_opencode_schema(
    requested: OpenCodeSchema,
    check: &VersionCheckResult,
) -> (OpenCodeSchema, Option<String>) {
    match requested {
        OpenCodeSchema::V2 => (OpenCodeSchema::V2, None),
        OpenCodeSchema::V1 => (OpenCodeSchema::V1, None),
        OpenCodeSchema::Auto => {
            if let Some(ver) = check.detected_version {
                if ver < SemVer::new(2, 0, 0) {
                    return (
                        OpenCodeSchema::V1,
                        Some(format!(
                            "Detected opencode {ver} (< 2.0.0); --opencode-schema auto selected V1 legacy schema"
                        )),
                    );
                }
            }
            (OpenCodeSchema::V2, None)
        }
    }
}

/// Evaluate a version check result according to `--skip-version-check` and `--strict-version`.
///
/// - `Outdated` installed binaries ALWAYS return `Err(SyncError::VersionMismatch)` unless `skip == true`
///   to prevent silently writing incompatible config formats (e.g., OpenCode V2 onto OpenCode 1.x).
/// - `NotFound` / `Unparseable` return a non-fatal warning unless `strict == true`.
pub fn enforce_version_check(
    result: &VersionCheckResult,
    role: &str,
    strict: bool,
    skip: bool,
) -> Result<Option<String>, SyncError> {
    if skip {
        return Ok(None);
    }

    match result.status {
        VersionCheckStatus::Satisfied => Ok(None),
        VersionCheckStatus::Outdated => {
            let detected = result
                .detected_version
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let extra_hint = if result.harness == Harness::Opencode
                && result.required_version >= SemVer::new(2, 0, 0)
            {
                " Upgrade opencode to >= 2.0.0, pass --opencode-schema v1 (or --opencode-schema auto) for OpenCode 1.x compatibility, or pass --skip-version-check to override."
            } else {
                " Upgrade the CLI to the required version, or pass --skip-version-check to override."
            };
            Err(SyncError::VersionMismatch(format!(
                "{role} harness '{}' ({}) version {detected} is below the minimum required version {} ({} — see {}).{extra_hint}",
                result.harness,
                result.binary_name,
                result.required_version,
                result.feature_note,
                result.docs_url
            )))
        }
        VersionCheckStatus::NotFound => {
            let msg = format!(
                "{role} harness '{}' binary '{}' was not found on PATH (minimum required version: {}, see {})",
                result.harness, result.binary_name, result.required_version, result.docs_url
            );
            if strict {
                Err(SyncError::VersionMismatch(msg))
            } else {
                Ok(Some(msg))
            }
        }
        VersionCheckStatus::Unparseable => {
            let raw = result.raw_output.as_deref().unwrap_or("<empty>");
            let msg = format!(
                "Could not parse version from '{} --version' output '{}' (minimum required: {})",
                result.binary_name, raw, result.required_version
            );
            if strict {
                Err(SyncError::VersionMismatch(msg))
            } else {
                Ok(Some(msg))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_five_real_harness_version_outputs() {
        assert_eq!(
            SemVer::parse_from_output("2.1.332 (Claude Code)"),
            Some(SemVer::new(2, 1, 332))
        );
        assert_eq!(
            SemVer::parse_from_output("1.5.20\n"),
            Some(SemVer::new(1, 5, 20))
        );
        assert_eq!(
            SemVer::parse_from_output("codex-cli 0.151.0"),
            Some(SemVer::new(0, 151, 0))
        );
        assert_eq!(
            SemVer::parse_from_output("1.5.0"),
            Some(SemVer::new(1, 5, 0))
        );
        assert_eq!(
            SemVer::parse_from_output("1.4.1"),
            Some(SemVer::new(1, 4, 1))
        );
        assert_eq!(
            SemVer::parse_from_output("v2.0.0-rc.1"),
            Some(SemVer::new(2, 0, 0))
        );
        assert_eq!(SemVer::parse_from_output("no version here"), None);
    }

    #[test]
    fn opencode_auto_schema_adapts_for_v1_and_v2() {
        let v1_check = VersionCheckResult {
            harness: Harness::Opencode,
            binary_name: "opencode".to_string(),
            required_version: SemVer::new(2, 0, 0),
            detected_version: Some(SemVer::new(1, 4, 1)),
            raw_output: Some("1.4.1".to_string()),
            status: VersionCheckStatus::Outdated,
            docs_url: "https://opencode.ai/docs/migrate-v1/".to_string(),
            feature_note: String::new(),
        };
        let (eff, note) = resolve_effective_opencode_schema(OpenCodeSchema::Auto, &v1_check);
        assert_eq!(eff, OpenCodeSchema::V1);
        assert!(note.is_some());

        let v2_check = VersionCheckResult {
            detected_version: Some(SemVer::new(2, 0, 1)),
            status: VersionCheckStatus::Satisfied,
            ..v1_check
        };
        let (eff2, note2) = resolve_effective_opencode_schema(OpenCodeSchema::Auto, &v2_check);
        assert_eq!(eff2, OpenCodeSchema::V2);
        assert!(note2.is_none());
    }

    #[test]
    fn enforce_blocks_outdated_unless_skipped_and_warns_not_found_unless_strict() {
        let outdated = VersionCheckResult {
            harness: Harness::Opencode,
            binary_name: "opencode".to_string(),
            required_version: SemVer::new(2, 0, 0),
            detected_version: Some(SemVer::new(1, 4, 1)),
            raw_output: Some("1.4.1".to_string()),
            status: VersionCheckStatus::Outdated,
            docs_url: "https://opencode.ai/docs/migrate-v1/".to_string(),
            feature_note: "OpenCode V2".to_string(),
        };
        let err = enforce_version_check(&outdated, "target", false, false).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("1.4.1"));
        assert!(msg.contains("2.0.0"));
        assert!(msg.contains("--opencode-schema v1"));
        assert!(enforce_version_check(&outdated, "target", false, true)
            .unwrap()
            .is_none());

        let missing = VersionCheckResult {
            status: VersionCheckStatus::NotFound,
            detected_version: None,
            ..outdated
        };
        assert!(enforce_version_check(&missing, "target", false, false)
            .unwrap()
            .is_some());
        assert!(enforce_version_check(&missing, "target", true, false).is_err());
    }
}
