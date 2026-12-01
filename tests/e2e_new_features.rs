use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harness_sync::cli::{CommonArgs, Scope, SyncFlags, SyncOptions};
use harness_sync::model::Harness;
use harness_sync::paths::PathOverrides;
use harness_sync::status::StatusReport;
use harness_sync::tui::app::{App, HarnessFocus, ItemTab, Screen};
use harness_sync::tui::ui::render;
use predicates::prelude::*;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use serde_json::{json, Value};
use tempfile::TempDir;

const CHROME_BIN: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const TERM_COLS: u16 = 136;
const TERM_ROWS: u16 = 30;

struct FeatureEnv {
    tmp: TempDir,
    claude_home: PathBuf,
    claude_json: PathBuf,
    agy_global: PathBuf,
    agy_cli: PathBuf,
    codex_home: PathBuf,
    codex_skills: PathBuf,
    pi_agent_dir: PathBuf,
    opencode_dir: PathBuf,
    state_dir: PathBuf,
}

impl FeatureEnv {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        Self {
            claude_home: root.join(".claude"),
            claude_json: root.join(".claude.json"),
            agy_global: root.join(".gemini/config"),
            agy_cli: root.join(".gemini/antigravity-cli"),
            codex_home: root.join(".codex"),
            codex_skills: root.join(".agents/skills"),
            pi_agent_dir: root.join(".pi/agent"),
            opencode_dir: root.join(".config/opencode"),
            state_dir: root.join("state"),
            tmp,
        }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn overrides(&self) -> PathOverrides {
        PathOverrides {
            home_dir: Some(self.root().to_path_buf()),
            claude_home: Some(self.claude_home.clone()),
            claude_json: Some(self.claude_json.clone()),
            agy_global_dir: Some(self.agy_global.clone()),
            agy_cli_dir: Some(self.agy_cli.clone()),
            codex_home: Some(self.codex_home.clone()),
            codex_skills_dir: Some(self.codex_skills.clone()),
            pi_agent_dir: Some(self.pi_agent_dir.clone()),
            opencode_config_dir: Some(self.opencode_dir.clone()),
            state_dir: Some(self.state_dir.clone()),
        }
    }

    fn cmd_for(&self, subcommand: Option<&str>) -> assert_cmd::Command {
        let mut c = assert_cmd::cargo::cargo_bin_cmd!("harness-sync");
        if let Some(sub) = subcommand {
            c.arg(sub);
        }
        c.env("HOME", self.root())
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("PI_CODING_AGENT_DIR")
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("HARNESS_SYNC_STATE_DIR")
            .arg("--skip-version-check")
            .arg("--claude-home")
            .arg(&self.claude_home)
            .arg("--claude-json")
            .arg(&self.claude_json)
            .arg("--agy-global-dir")
            .arg(&self.agy_global)
            .arg("--agy-cli-dir")
            .arg(&self.agy_cli)
            .arg("--codex-home")
            .arg(&self.codex_home)
            .arg("--codex-skills-dir")
            .arg(&self.codex_skills)
            .arg("--pi-agent-dir")
            .arg(&self.pi_agent_dir)
            .arg("--opencode-config-dir")
            .arg(&self.opencode_dir)
            .arg("--state-dir")
            .arg(&self.state_dir);
        c
    }

    fn cmd(&self) -> assert_cmd::Command {
        self.cmd_for(None)
    }

    fn tui_opts(&self, to: Vec<Harness>, scope: Scope, project: Option<PathBuf>) -> SyncOptions {
        SyncOptions::from_args(
            &CommonArgs {
                from: Some(Harness::Claude),
                to: Some(to),
                scope: Some(scope),
                project,
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags::default(),
        )
    }

    fn seed_claude_skill(&self, name: &str, desc: &str, body: &str) {
        let dir = self.claude_home.join(format!("skills/{name}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\n{body}\n"),
        )
        .unwrap();
    }

    fn seed_claude_agent(&self, name: &str, desc: &str, body: &str) {
        let dir = self.claude_home.join("agents");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: {desc}\nmodel: sonnet\n---\n{body}\n"),
        )
        .unwrap();
    }

    fn seed_claude_mcp(&self, servers: BTreeMap<&str, Value>) {
        let map: serde_json::Map<String, Value> = servers
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        fs::write(
            &self.claude_json,
            serde_json::to_string_pretty(&json!({ "mcpServers": map })).unwrap(),
        )
        .unwrap();
    }

    fn seed_claude_plugin(
        &self,
        short_name: &str,
        marketplace: &str,
        version: &str,
        manifest: Option<Value>,
        extra_files: &[(&str, &str)],
    ) {
        let plug_dir = self.claude_home.join(format!(
            "plugins/cache/{marketplace}/{short_name}/{version}"
        ));
        fs::create_dir_all(&plug_dir).unwrap();
        if let Some(m) = manifest {
            fs::create_dir_all(plug_dir.join(".claude-plugin")).unwrap();
            fs::write(
                plug_dir.join(".claude-plugin/plugin.json"),
                serde_json::to_string_pretty(&m).unwrap(),
            )
            .unwrap();
        }
        for (rel, content) in extra_files {
            let p = plug_dir.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(p, content).unwrap();
        }

        // Merge into installed_plugins.json and settings.json
        let full_id = format!("{short_name}@{marketplace}");
        let installed_path = self.claude_home.join("plugins/installed_plugins.json");
        let mut installed_root: serde_json::Map<String, Value> = if installed_path.is_file() {
            serde_json::from_str(&fs::read_to_string(&installed_path).unwrap()).unwrap()
        } else {
            serde_json::Map::new()
        };
        installed_root.insert("version".to_string(), json!(2));
        let mut plugins_map = installed_root
            .get("plugins")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        plugins_map.insert(
            full_id.clone(),
            json!([{
                "scope": "user",
                "installPath": plug_dir.to_string_lossy(),
                "version": version
            }]),
        );
        installed_root.insert("plugins".to_string(), Value::Object(plugins_map));
        fs::write(
            &installed_path,
            serde_json::to_string_pretty(&Value::Object(installed_root)).unwrap(),
        )
        .unwrap();

        let settings_path = self.claude_home.join("settings.json");
        let mut settings_root: serde_json::Map<String, Value> = if settings_path.is_file() {
            serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap()
        } else {
            serde_json::Map::new()
        };
        let mut enabled_map = settings_root
            .get("enabledPlugins")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        enabled_map.insert(full_id, Value::Bool(true));
        settings_root.insert("enabledPlugins".to_string(), Value::Object(enabled_map));
        fs::write(
            &settings_path,
            serde_json::to_string_pretty(&Value::Object(settings_root)).unwrap(),
        )
        .unwrap();
    }

    fn seed_claude_marketplace_entries(&self, marketplace: &str, entries: Vec<Value>) {
        let mp_dir = self
            .claude_home
            .join(format!("plugins/marketplaces/{marketplace}/.claude-plugin"));
        fs::create_dir_all(&mp_dir).unwrap();
        fs::write(
            mp_dir.join("marketplace.json"),
            serde_json::to_string_pretty(&json!({
                "name": marketplace,
                "plugins": entries
            }))
            .unwrap(),
        )
        .unwrap();
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn render_tui_buffer(app: &App, width: u16, height: u16) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_to_text(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut line = String::new();
        for x in 0..buf.area.width {
            line.push_str(buf[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn capture_enabled() -> bool {
    std::env::var_os("HARNESS_SYNC_CAPTURE_SCREENSHOTS").is_some()
}

fn color_to_css(c: Color, is_fg: bool) -> &'static str {
    match c {
        Color::Reset => {
            if is_fg {
                "#e6edf3"
            } else {
                "transparent"
            }
        }
        Color::Black => "#1b1f24",
        Color::Red => "#ff7b72",
        Color::Green => "#3fb950",
        Color::Yellow => "#e3b341",
        Color::Blue => "#58a6ff",
        Color::Magenta => "#bc8cff",
        Color::Cyan => "#39c5cf",
        Color::Gray => "#9da7b3",
        Color::DarkGray => "#6e7681",
        Color::White => "#f0f6fc",
        Color::LightRed => "#ffa198",
        Color::LightGreen => "#56d364",
        Color::LightYellow => "#f2cc60",
        Color::LightBlue => "#79c0ff",
        Color::LightMagenta => "#d2a8ff",
        Color::LightCyan => "#56d4dd",
        Color::Rgb(_, _, _) | Color::Indexed(_) => {
            if is_fg {
                "#e6edf3"
            } else {
                "#30363d"
            }
        }
    }
}

#[derive(Clone)]
struct TermCell {
    sym: char,
    fg: Color,
    bg: Color,
    bold: bool,
}

fn rewrite_home_in_row(cells: &mut [TermCell], needles: &[String], replacement: &str) {
    let repl_chars: Vec<char> = replacement.chars().collect();
    for needle in needles {
        if needle.is_empty() || needle == replacement {
            continue;
        }
        let needle_chars: Vec<char> = needle.chars().collect();
        if needle_chars.len() <= repl_chars.len() {
            continue;
        }
        let mut i = 0usize;
        while i + needle_chars.len() <= cells.len() {
            let matches = needle_chars
                .iter()
                .enumerate()
                .all(|(k, &ch)| cells[i + k].sym == ch);
            if !matches {
                i += 1;
                continue;
            }
            let border_idx = (i + needle_chars.len()..cells.len())
                .find(|&k| matches!(cells[k].sym, '│' | '┐' | '┘' | '┤'))
                .unwrap_or(cells.len());
            let shift = needle_chars.len() - repl_chars.len();
            if border_idx < i + needle_chars.len() {
                i += 1;
                continue;
            }
            for (k, &ch) in repl_chars.iter().enumerate() {
                cells[i + k].sym = ch;
            }
            for src_idx in (i + needle_chars.len())..border_idx {
                cells[src_idx - shift] = cells[src_idx].clone();
            }
            let is_top_bottom_rule = border_idx < cells.len()
                && matches!(cells[border_idx].sym, '┐' | '┘')
                && (i + needle_chars.len()..border_idx).any(|k| cells[k].sym == '─');
            let pad_char = if is_top_bottom_rule { '─' } else { ' ' };
            let pad_template = cells[border_idx - shift - 1].clone();
            for c in &mut cells[(border_idx - shift)..border_idx] {
                *c = TermCell {
                    sym: pad_char,
                    fg: pad_template.fg,
                    bg: pad_template.bg,
                    bold: false,
                };
            }
            i += repl_chars.len();
        }
    }
}

fn html_escape_char(ch: char, out: &mut String) {
    match ch {
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '&' => out.push_str("&amp;"),
        '"' => out.push_str("&quot;"),
        _ if !ch.is_ascii() => {
            out.push_str("<span class=\"u\">");
            out.push(ch);
            out.push_str("</span>");
        }
        _ => out.push(ch),
    }
}

fn wrap_macos_terminal_html(title: &str, body_html: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  html, body {{
    width: 1150px;
    height: 610px;
    overflow: hidden;
    background: #0d1117;
    color: #e6edf3;
    font-family: "Menlo", "SF Mono", "JetBrains Mono", "Monaco", monospace;
    font-variant-ligatures: none;
    -webkit-font-smoothing: antialiased;
  }}
  .window {{
    width: 1150px;
    height: 610px;
    display: flex;
    flex-direction: column;
    background: #0d1117;
  }}
  .titlebar {{
    height: 36px;
    min-height: 36px;
    background: #161b22;
    border-bottom: 1px solid #21262d;
    display: flex;
    align-items: center;
    padding: 0 14px;
    position: relative;
  }}
  .lights {{
    display: flex;
    gap: 8px;
    align-items: center;
  }}
  .dot {{
    width: 12px;
    height: 12px;
    border-radius: 50%;
    display: inline-block;
  }}
  .dot.red {{ background: #ff5f56; }}
  .dot.yellow {{ background: #ffbd2e; }}
  .dot.green {{ background: #27c93f; }}
  .title {{
    position: absolute;
    left: 0;
    right: 0;
    text-align: center;
    font-size: 12px;
    font-weight: 500;
    color: #8b949e;
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
    pointer-events: none;
  }}
  .screen {{
    flex: 1;
    padding: 10px 12px;
    font-size: 13.3px;
    line-height: 18px;
    white-space: pre;
    overflow: hidden;
    background: #0d1117;
  }}
  .u {{
    display: inline-block;
    width: 1ch;
    text-align: center;
    overflow: visible;
  }}
</style>
</head>
<body>
  <div class="window">
    <div class="titlebar">
      <div class="lights">
        <span class="dot red"></span>
        <span class="dot yellow"></span>
        <span class="dot green"></span>
      </div>
      <div class="title">{title}</div>
    </div>
    <div class="screen">{body_html}</div>
  </div>
</body>
</html>"#
    )
}

fn buffer_to_terminal_html(buf: &Buffer, home_prefix: &Path) -> String {
    let mut needles = vec![home_prefix.to_string_lossy().to_string()];
    if let Ok(canon) = fs::canonicalize(home_prefix) {
        let s = canon.to_string_lossy().to_string();
        if !needles.contains(&s) {
            needles.push(s);
        }
    }

    let mut body = String::new();
    for y in 0..buf.area.height {
        let mut row: Vec<TermCell> = (0..buf.area.width)
            .map(|x| {
                let cell = &buf[(x, y)];
                let sym = cell.symbol().chars().next().unwrap_or(' ');
                TermCell {
                    sym,
                    fg: cell.fg,
                    bg: cell.bg,
                    bold: cell.modifier.contains(Modifier::BOLD),
                }
            })
            .collect();
        rewrite_home_in_row(&mut row, &needles, "/Users/dev");

        let mut cur_fg: Option<Color> = None;
        let mut cur_bg: Option<Color> = None;
        let mut cur_bold = false;
        let mut span_open = false;

        for cell in row {
            if cur_fg != Some(cell.fg) || cur_bg != Some(cell.bg) || cur_bold != cell.bold {
                if span_open {
                    body.push_str("</span>");
                }
                let fg_css = color_to_css(cell.fg, true);
                let bg_css = color_to_css(cell.bg, false);
                let weight = if cell.bold { "700" } else { "400" };
                body.push_str(&format!(
                    "<span style=\"color:{fg_css};background:{bg_css};font-weight:{weight}\">"
                ));
                cur_fg = Some(cell.fg);
                cur_bg = Some(cell.bg);
                cur_bold = cell.bold;
                span_open = true;
            }
            html_escape_char(cell.sym, &mut body);
        }
        if span_open {
            body.push_str("</span>");
        }
        if y + 1 < buf.area.height {
            body.push('\n');
        }
    }
    wrap_macos_terminal_html("harness-sync — zsh — 136×30", &body)
}

fn cli_lines_to_terminal_html(lines: &[String], home_prefix: &Path) -> String {
    let raw_home = home_prefix.to_string_lossy().to_string();
    let canon_home = fs::canonicalize(home_prefix)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| raw_home.clone());

    let mut body = String::new();
    for (idx, raw) in lines.iter().take(TERM_ROWS as usize).enumerate() {
        let cleaned = raw.replace(&canon_home, "~").replace(&raw_home, "~");
        let (color, bold) = if cleaned.starts_with("$ ") {
            ("#f0f6fc", true)
        } else if cleaned.starts_with("=== harness-sync Update ===") {
            ("#79c0ff", true)
        } else if cleaned.starts_with("==> ") || cleaned.contains("Status     : already up to date")
        {
            ("#39c5cf", true)
        } else if cleaned.contains("Status     : updated") || cleaned.starts_with("  Verified   :")
        {
            ("#3fb950", true)
        } else if cleaned.contains("Status     : update available")
            || cleaned.contains("[REVIEW DUPLICATES]")
        {
            ("#e3b341", true)
        } else if cleaned.contains("(conflict)") || cleaned.contains("(unmanaged conflict)") {
            ("#ff7b72", true)
        } else if cleaned.contains("Source  :") {
            ("#39c5cf", false)
        } else if cleaned.contains("Existing:") || cleaned.contains("Path    :") {
            ("#9da7b3", false)
        } else if cleaned.contains("Overwrite?") || cleaned.contains("Overwrite existing") {
            ("#e3b341", true)
        } else if cleaned.contains("~>")
            || cleaned.contains("+ created")
            || cleaned.contains("~ updated")
        {
            ("#3fb950", false)
        } else if cleaned.contains("skipped") || cleaned.contains("-> Preserving") {
            ("#79c0ff", false)
        } else {
            ("#e6edf3", false)
        };
        let weight = if bold { "700" } else { "400" };
        body.push_str(&format!(
            "<span style=\"color:{color};font-weight:{weight}\">"
        ));
        for ch in cleaned.chars() {
            html_escape_char(ch, &mut body);
        }
        body.push_str("</span>");
        if idx + 1 < lines.len().min(TERM_ROWS as usize) {
            body.push('\n');
        }
    }
    wrap_macos_terminal_html("harness-sync — zsh — 136×30", &body)
}

fn capture_html_png(filename: &str, html: &str) {
    assert!(html.contains("harness-sync"));
    if !capture_enabled() {
        return;
    }
    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/screenshots");
    fs::create_dir_all(&out_dir).unwrap();
    let out_png = out_dir.join(filename);

    let tmp = TempDir::new().unwrap();
    let html_path = tmp.path().join("frame.html");
    fs::write(&html_path, html).unwrap();

    let status = StdCommand::new(CHROME_BIN)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--no-sandbox",
            "--window-size=1150,610",
            "--force-device-scale-factor=2",
        ])
        .arg(format!("--screenshot={}", out_png.display()))
        .arg(format!("file://{}", html_path.display()))
        .status()
        .expect("Google Chrome should launch in headless mode for screenshot capture");
    assert!(status.success(), "Chrome headless screenshot failed");
    assert!(
        out_png.is_file(),
        "Expected screenshot at {}",
        out_png.display()
    );
}

fn capture_ratatui_png(filename: &str, buf: &Buffer, home_prefix: &Path) {
    let html = buffer_to_terminal_html(buf, home_prefix);
    capture_html_png(filename, &html);
}

fn capture_cli_png(filename: &str, lines: &[String], home_prefix: &Path) {
    let html = cli_lines_to_terminal_html(lines, home_prefix);
    capture_html_png(filename, &html);
}

#[test]
fn e2e_instructions_sync_global_project_reverse_shared_clean_and_prune() {
    let env = FeatureEnv::new();
    fs::create_dir_all(&env.claude_home).unwrap();

    let global_claude_md =
        "# Global Engineering Rules\n\n- Write tests first.\n- Keep diffs small.\n";
    fs::write(env.claude_home.join("CLAUDE.md"), global_claude_md).unwrap();

    // 1. Global sync `--only instructions` to all 4 other harnesses
    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy,codex,pi,opencode",
            "--only",
            "instructions",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Instructions: +1 created"));

    for target_file in [
        env.agy_global.join("AGENTS.md"),
        env.codex_home.join("AGENTS.md"),
        env.pi_agent_dir.join("AGENTS.md"),
        env.opencode_dir.join("AGENTS.md"),
    ] {
        assert!(target_file.is_file(), "missing {}", target_file.display());
        assert_eq!(fs::read_to_string(&target_file).unwrap(), global_claude_md);
    }

    // 2. Idempotent second run + CLI category aliases (`rules`, `agents-md`, `claude-md`)
    for alias in ["rules", "agents-md", "claude-md"] {
        env.cmd()
            .args(["--from", "claude", "--to", "agy", "--only", alias])
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "Instructions: +0 created, ~0 updated, =1 unchanged",
            ));
    }

    // 3. Status reports synced, then out_of_date after edit, then updated on sync
    let status_out = env
        .cmd_for(Some("status"))
        .args(["--json", "--to", "agy", "--only", "instructions"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: StatusReport = serde_json::from_slice(&status_out).unwrap();
    assert_eq!(report.scopes[0].instructions.len(), 1);
    assert_eq!(
        serde_json::to_value(&report.scopes[0].instructions[0].state).unwrap(),
        json!("synced")
    );

    let updated_claude_md = "# Global Engineering Rules v2\n\n- Verify after edits.\n";
    fs::write(env.claude_home.join("CLAUDE.md"), updated_claude_md).unwrap();

    let status_out2 = env
        .cmd_for(Some("status"))
        .args(["--json", "--to", "agy", "--only", "instructions"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report2: StatusReport = serde_json::from_slice(&status_out2).unwrap();
    assert_eq!(
        serde_json::to_value(&report2.scopes[0].instructions[0].state).unwrap(),
        json!("out_of_date")
    );

    env.cmd()
        .args(["--to", "agy,codex,pi,opencode", "--only", "instructions"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Instructions: +0 created, ~1 updated",
        ));
    assert_eq!(
        fs::read_to_string(env.agy_global.join("AGENTS.md")).unwrap(),
        updated_claude_md
    );

    // 4. Doctor warning when AGY AGENTS.md exceeds 24,000 bytes
    let oversized = format!("# Huge Rules\n{}", "a".repeat(24_500));
    fs::write(env.agy_global.join("AGENTS.md"), &oversized).unwrap();
    env.cmd_for(Some("doctor"))
        .args(["--to", "agy", "--only", "instructions"])
        .assert()
        .success()
        .stdout(predicate::str::contains("24,000 bytes"));
    // Restore clean size
    fs::write(env.agy_global.join("AGENTS.md"), updated_claude_md).unwrap();

    // 5. Reverse sync: Codex -> Claude, and AGY GEMINI.md fallback -> Claude
    let codex_rules = "# Codex Custom Rules\nFollow strict types.\n";
    fs::write(env.codex_home.join("AGENTS.md"), codex_rules).unwrap();
    // Clean Claude CLAUDE.md or confirm overwrite from Codex -> Claude
    env.cmd()
        .args([
            "--from",
            "codex",
            "--to",
            "claude",
            "--only",
            "instructions",
            "--force",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Instructions: +0 created, ~1 updated")
                .or(predicate::str::contains("Instructions: +1 created")),
        );
    assert_eq!(
        fs::read_to_string(env.claude_home.join("CLAUDE.md")).unwrap(),
        codex_rules
    );

    fs::remove_file(env.agy_global.join("AGENTS.md")).unwrap();
    let gemini_rules = "# Antigravity GEMINI Rules\nAlways capture verification evidence.\n";
    fs::write(env.agy_global.join("GEMINI.md"), gemini_rules).unwrap();
    env.cmd()
        .args([
            "--from",
            "agy",
            "--to",
            "claude",
            "--only",
            "instructions",
            "--force",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(env.claude_home.join("CLAUDE.md")).unwrap(),
        gemini_rules
    );
    fs::remove_file(env.agy_global.join("GEMINI.md")).unwrap();
    fs::write(env.agy_global.join("AGENTS.md"), gemini_rules).unwrap();

    // 6. Project & Local scope (`CLAUDE.md` -> `AGENTS.md`, `CLAUDE.local.md` -> `AGENTS.md`)
    let repo = env.root().join("workspace-app");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("CLAUDE.md"), "# Project Rules\nRun cargo test.\n").unwrap();
    fs::write(
        repo.join("CLAUDE.local.md"),
        "# Local Personal Override\nVerbose logging.\n",
    )
    .unwrap();

    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy,codex,opencode,pi",
            "--scope",
            "project",
            "--project",
            repo.to_str().unwrap(),
            "--only",
            "instructions",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Instructions: +1 created"));
    assert_eq!(
        fs::read_to_string(repo.join("AGENTS.md")).unwrap(),
        "# Project Rules\nRun cargo test.\n"
    );

    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "codex",
            "--scope",
            "local",
            "--project",
            repo.to_str().unwrap(),
            "--only",
            "instructions",
            "--force",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(repo.join("AGENTS.md")).unwrap(),
        "# Local Personal Override\nVerbose logging.\n"
    );

    // 7. Shared-file / symlink guard: symlink `~/.codex/AGENTS.md` -> `~/.gemini/config/AGENTS.md`
    let codex_agents = env.codex_home.join("AGENTS.md");
    if codex_agents.exists() {
        fs::remove_file(&codex_agents).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(env.agy_global.join("AGENTS.md"), &codex_agents).unwrap();
    env.cmd()
        .args(["--from", "agy", "--to", "codex", "--only", "instructions"])
        .assert()
        .success()
        .stdout(predicate::str::contains("shared file").or(predicate::str::contains("skipped")));
    assert_eq!(
        fs::read_to_string(env.agy_global.join("AGENTS.md")).unwrap(),
        gemini_rules
    );
    if codex_agents.is_symlink() {
        fs::remove_file(&codex_agents).unwrap();
    }

    // 8. `--clean` decline preserves managed file, `--clean` confirm clears before sync, and `--prune` removes deleted source
    fs::write(
        env.claude_home.join("CLAUDE.md"),
        "# Fresh Source Rules\nBe concise.\n",
    )
    .unwrap();
    env.cmd()
        .args(["--from", "claude", "--to", "pi", "--only", "instructions"])
        .write_stdin("y\n")
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(env.pi_agent_dir.join("AGENTS.md")).unwrap(),
        "# Fresh Source Rules\nBe concise.\n"
    );

    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "pi",
            "--only",
            "instructions",
            "--clean",
        ])
        .write_stdin("n\ny\n")
        .assert()
        .success();
    // Since --clean was declined (`n`), the pre-existing file was preserved or confirmed by second line
    assert!(env.pi_agent_dir.join("AGENTS.md").is_file());

    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "pi",
            "--only",
            "instructions",
            "--clean",
        ])
        .write_stdin("y\n")
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Cleaned (before sync):")
                .and(predicate::str::contains("-1 instructions")),
        )
        .stdout(predicate::str::contains("Instructions: +1 created"));

    fs::remove_file(env.claude_home.join("CLAUDE.md")).unwrap();
    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "pi",
            "--only",
            "instructions",
            "--prune",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Instructions:").and(predicate::str::contains("-1 pruned")),
        );
    assert!(!env.pi_agent_dir.join("AGENTS.md").exists());

    // 9. TUI Instructions Tab check + PNG screenshot
    fs::write(
        env.claude_home.join("CLAUDE.md"),
        "# Workspace Instructions\n\n- Always run cargo fmt and cargo clippy\n- Require user confirmation on duplicate overwrites\n",
    )
    .unwrap();
    fs::write(
        env.agy_global.join("AGENTS.md"),
        "# Old Antigravity Rules\nLegacy instructions.\n",
    )
    .unwrap();
    fs::write(
        env.codex_home.join("AGENTS.md"),
        "# Old Codex Rules\nLegacy codex instructions.\n",
    )
    .unwrap();

    let opts = env.tui_opts(vec![Harness::Agy, Harness::Codex], Scope::Global, None);
    let mut app = App::new(opts, env.overrides());
    app.handle_key(key(KeyCode::Char('2')));
    app.item_tab = ItemTab::Instructions;
    let buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    let screen_text = buffer_to_text(&buf);
    assert!(screen_text.contains("Instructions (1/1)"), "{screen_text}");
    assert!(screen_text.contains("CLAUDE.md"), "{screen_text}");
    assert!(
        screen_text.contains("[UPDATE: agy,codex]"),
        "expected duplicate badge on Instructions tab:\n{screen_text}"
    );
    capture_ratatui_png("tui-instructions-tab.png", &buf, env.root());
}

#[test]
fn e2e_duplicate_review_and_confirm_cli_all_categories() {
    let env = FeatureEnv::new();

    // Seed Claude source across all 5 categories + 1 fresh non-colliding skill
    env.seed_claude_skill(
        "review-pr",
        "Review pull requests thoroughly",
        "Check tests, edge cases, and diffs carefully.",
    );
    env.seed_claude_skill(
        "fresh-skill",
        "Brand new non-colliding skill",
        "Should sync immediately without conflict.",
    );
    env.seed_claude_agent(
        "code-reviewer",
        "Audits code quality and architecture",
        "Review strictly for regressions.",
    );
    let mut mcps = BTreeMap::new();
    mcps.insert(
        "tracker-mcp",
        json!({ "type": "http", "url": "https://tracker.example.com/mcp/" }),
    );
    env.seed_claude_mcp(mcps);
    env.seed_claude_plugin(
        "starter-pack",
        "example-marketplace",
        "5.0.2",
        Some(json!({
            "name": "starter-pack",
            "version": "5.0.2",
            "description": "Portable workflow & planning skills"
        })),
        &[(
            "skills/test-workflow/SKILL.md",
            "---\nname: test-workflow\ndescription: Red-green-refactor workflow\n---\nSource v5.0.2.\n",
        )],
    );
    fs::write(
        env.claude_home.join("CLAUDE.md"),
        "# Source Rules v2\nUpdated team engineering guide.\n",
    )
    .unwrap();

    // Pre-populate AGY target with existing/unmanaged differing configs for all 5 categories
    let old_skill = "---\nname: review-pr\ndescription: Old local skill\n---\nLOCAL AGY VERSION\n";
    fs::create_dir_all(env.agy_global.join("skills/review-pr")).unwrap();
    fs::write(env.agy_global.join("skills/review-pr/SKILL.md"), old_skill).unwrap();

    let old_agent = "---\nname: code-reviewer\ndescription: Old AGY agent\n---\nOLD AGENT BODY\n";
    fs::create_dir_all(env.agy_global.join("agents")).unwrap();
    fs::write(env.agy_global.join("agents/code-reviewer.md"), old_agent).unwrap();

    let old_mcp = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "tracker-mcp": { "serverUrl": "https://legacy-internal.example.com/mcp" }
        }
    }))
    .unwrap();
    fs::create_dir_all(&env.agy_global).unwrap();
    fs::write(env.agy_global.join("mcp_config.json"), &old_mcp).unwrap();

    let old_plug_dir = env.agy_global.join("plugins/starter-pack");
    fs::create_dir_all(old_plug_dir.join("skills/test-workflow")).unwrap();
    fs::write(
        old_plug_dir.join("plugin.json"),
        serde_json::to_string_pretty(&json!({ "name": "starter-pack", "version": "4.0.0" }))
            .unwrap(),
    )
    .unwrap();
    fs::write(
        old_plug_dir.join("skills/test-workflow/SKILL.md"),
        "---\nname: test-workflow\ndescription: Legacy\n---\nLEGACY v4\n",
    )
    .unwrap();

    let old_instr = "# Old AGY AGENTS.md\nKeep existing workspace notes.\n";
    fs::write(env.agy_global.join("AGENTS.md"), old_instr).unwrap();

    // 1. Non-interactive / EOF -> prints [REVIEW DUPLICATES] for all 5 items and skips overwriting all 5, while creating fresh-skill
    let eof_out = env
        .cmd()
        .args(["--from", "claude", "--to", "agy"])
        .write_stdin("")
        .assert()
        .success()
        .get_output()
        .clone();
    let eof_stderr = String::from_utf8_lossy(&eof_out.stderr);
    let eof_stdout = String::from_utf8_lossy(&eof_out.stdout);
    assert!(
        eof_stderr
            .contains("[REVIEW DUPLICATES] Found 5 existing item(s) in Google Antigravity (agy)"),
        "stderr was:\n{eof_stderr}"
    );
    assert!(eof_stdout.contains("Skills: +1 created"), "{eof_stdout}");
    assert!(env.agy_global.join("skills/fresh-skill/SKILL.md").is_file());
    assert_eq!(
        fs::read_to_string(env.agy_global.join("skills/review-pr/SKILL.md")).unwrap(),
        old_skill
    );
    assert_eq!(
        fs::read_to_string(env.agy_global.join("agents/code-reviewer.md")).unwrap(),
        old_agent
    );
    assert!(fs::read_to_string(env.agy_global.join("mcp_config.json"))
        .unwrap()
        .contains("legacy-internal.example.com"));
    assert!(fs::read_to_string(old_plug_dir.join("plugin.json"))
        .unwrap()
        .contains("4.0.0"));
    assert_eq!(
        fs::read_to_string(env.agy_global.join("AGENTS.md")).unwrap(),
        old_instr
    );

    // 2. Explicit skip all (`n`) -> preserves all 5 unmanaged conflicts
    env.cmd()
        .args(["--from", "claude", "--to", "agy"])
        .write_stdin("n\n")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Preserving existing duplicate item(s) in agy",
        ));
    assert_eq!(
        fs::read_to_string(env.agy_global.join("skills/review-pr/SKILL.md")).unwrap(),
        old_skill
    );

    // 3. Per-item inspect (`i`):
    //    Order of categories inspected in `inspect_scope_duplicates`: skills, agents, mcp, plugins, instructions.
    //    Approve skill (`y`), decline agent (`n`), approve mcp (`y`), decline plugin (`n`), approve instructions (`y`).
    let inspect_res = env
        .cmd()
        .args(["--from", "claude", "--to", "agy"])
        .write_stdin("i\ny\nn\ny\nn\ny\n")
        .assert()
        .success()
        .get_output()
        .clone();
    let inspect_stderr = String::from_utf8_lossy(&inspect_res.stderr).to_string();
    let inspect_stdout = String::from_utf8_lossy(&inspect_res.stdout).to_string();

    assert!(inspect_stderr.contains("(1/5) [agy / global / skill] review-pr"));
    assert!(inspect_stderr.contains("(2/5) [agy / global / agent] code-reviewer"));
    assert!(inspect_stderr.contains("(3/5) [agy / global / mcp] tracker-mcp"));
    assert!(inspect_stderr.contains("(4/5) [agy / global / plugin] starter-pack"));
    assert!(inspect_stderr.contains("(5/5) [agy / global / instructions] CLAUDE.md -> AGENTS.md"));

    // Confirmed items overwritten:
    assert!(
        fs::read_to_string(env.agy_global.join("skills/review-pr/SKILL.md"))
            .unwrap()
            .contains("Check tests, edge cases")
    );
    assert!(fs::read_to_string(env.agy_global.join("mcp_config.json"))
        .unwrap()
        .contains("tracker.example.com"));
    assert!(fs::read_to_string(env.agy_global.join("AGENTS.md"))
        .unwrap()
        .contains("Source Rules v2"));

    // Declined items preserved:
    assert_eq!(
        fs::read_to_string(env.agy_global.join("agents/code-reviewer.md")).unwrap(),
        old_agent
    );
    assert!(fs::read_to_string(old_plug_dir.join("plugin.json"))
        .unwrap()
        .contains("4.0.0"));

    // Capture CLI screenshot showing interactive `[REVIEW DUPLICATES]` + per-item review + summary
    let mut cli_lines = vec![
        "$ harness-sync --from claude --to agy".to_string(),
        "[REVIEW DUPLICATES] Found 5 existing item(s) in Google Antigravity (agy):".to_string(),
        "  1. [global] [skill] review-pr (conflict) -> ~/.gemini/config/skills/review-pr".to_string(),
        "     Source  : Review pull requests thoroughly (1 file(s))".to_string(),
        "     Existing: Old local skill (1 file(s))".to_string(),
        "  2. [global] [agent] code-reviewer (conflict) -> ~/.gemini/config/agents/code-reviewer.md".to_string(),
        "  3. [global] [mcp] tracker-mcp (conflict) -> ~/.gemini/config/mcp_config.json".to_string(),
        "     Source  : http: https://tracker.example.com/mcp/".to_string(),
        "     Existing: http: https://legacy-internal.example.com/mcp".to_string(),
        "  4. [global] [plugin] starter-pack (conflict) -> ~/.gemini/config/plugins/starter-pack".to_string(),
        "  5. [global] [instructions] CLAUDE.md -> AGENTS.md (conflict) -> ~/.gemini/config/AGENTS.md".to_string(),
        "Overwrite existing item(s) in Google Antigravity (agy)? [y=all / n=skip all / i=inspect per-item]: i".to_string(),
        "  (1/5) [agy / global / skill] review-pr (unmanaged conflict)           -> Overwrite? [y/N]: y".to_string(),
        "  (2/5) [agy / global / agent] code-reviewer (unmanaged conflict)       -> Overwrite? [y/N]: n".to_string(),
        "  (3/5) [agy / global / mcp] tracker-mcp (unmanaged conflict)           -> Overwrite? [y/N]: y".to_string(),
        "  (4/5) [agy / global / plugin] starter-pack (unmanaged conflict)       -> Overwrite? [y/N]: n".to_string(),
        "  (5/5) [agy / global / instructions] CLAUDE.md -> AGENTS.md (conflict) -> Overwrite? [y/N]: y".to_string(),
    ];
    for line in inspect_stdout
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("[warn]"))
        .take(13)
    {
        cli_lines.push(line.to_string());
    }
    capture_cli_png("cli-duplicate-review.png", &cli_lines, env.root());

    // 4. Final `y` confirms the 2 remaining duplicates (agent + plugin)
    env.cmd()
        .args(["--from", "claude", "--to", "agy"])
        .write_stdin("y\n")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Found 2 existing item(s) in Google Antigravity (agy)",
        ));
    assert!(
        fs::read_to_string(env.agy_global.join("agents/code-reviewer.md"))
            .unwrap()
            .contains("Review strictly for regressions")
    );
    assert!(fs::read_to_string(old_plug_dir.join("plugin.json"))
        .unwrap()
        .contains("5.0.2"));
}

#[test]
fn e2e_duplicate_review_and_confirm_tui_modal_all_categories() {
    let env = FeatureEnv::new();

    // Seed managed skill (`managed-modified`) first so it becomes ManagedModified after editing source
    env.seed_claude_skill("managed-mod", "Managed skill v1", "Initial managed body.");
    env.cmd()
        .args(["--from", "claude", "--to", "agy", "--only", "skills"])
        .assert()
        .success();
    // Now modify source `managed-mod` -> triggers [UPDATE: agy] / MODIFIED in TUI duplicate modal!
    env.seed_claude_skill("managed-mod", "Managed skill v2", "Updated source v2 body.");

    // Seed unmanaged conflicts across all 5 categories + brand new skill
    env.seed_claude_skill(
        "fresh-skill",
        "New brand-new skill",
        "Never existed in target.",
    );
    env.seed_claude_skill(
        "review-pr",
        "Review PRs cleanly",
        "Claude source review-pr.",
    );
    env.seed_claude_agent(
        "trace-helper",
        "Root-cause tracer",
        "Claude source trace-helper.",
    );
    let mut mcps = BTreeMap::new();
    mcps.insert(
        "docs-mcp",
        json!({ "type": "http", "url": "https://docs.example.com/mcp" }),
    );
    env.seed_claude_mcp(mcps);
    env.seed_claude_plugin(
        "qa-kit",
        "official",
        "2.1.0",
        Some(json!({ "name": "qa-kit", "version": "2.1.0" })),
        &[(
            "skills/unit-testing/SKILL.md",
            "---\nname: unit-testing\ndescription: Unit testing\n---\nSource unit-testing.\n",
        )],
    );
    fs::write(
        env.claude_home.join("CLAUDE.md"),
        "# Claude Global Rules\nUse test-first workflow.\n",
    )
    .unwrap();

    // Pre-populate AGY with differing unmanaged versions
    let existing_pr = "---\nname: review-pr\ndescription: Custom AGY PR skill\n---\nKEEP ME PR\n";
    fs::create_dir_all(env.agy_global.join("skills/review-pr")).unwrap();
    fs::write(
        env.agy_global.join("skills/review-pr/SKILL.md"),
        existing_pr,
    )
    .unwrap();

    let existing_dbg =
        "---\nname: trace-helper\ndescription: Existing AGY tracer\n---\nKEEP ME TRACE\n";
    fs::create_dir_all(env.agy_global.join("agents")).unwrap();
    fs::write(env.agy_global.join("agents/trace-helper.md"), existing_dbg).unwrap();

    fs::write(
        env.agy_global.join("mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "docs-mcp": { "serverUrl": "https://legacy-docs.example.com/mcp" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::create_dir_all(env.agy_global.join("plugins/qa-kit/skills/unit-testing")).unwrap();
    fs::write(
        env.agy_global.join("plugins/qa-kit/plugin.json"),
        serde_json::to_string_pretty(&json!({ "name": "qa-kit", "version": "1.0.0" })).unwrap(),
    )
    .unwrap();

    let existing_rules = "# Existing AGY Rules\nHand-written AGY guidance.\n";
    fs::write(env.agy_global.join("AGENTS.md"), existing_rules).unwrap();

    let opts = env.tui_opts(vec![Harness::Agy], Scope::Global, None);
    let mut app = App::new(opts, env.overrides());

    // Step 1: Enter [2] Items and verify live duplicate badges
    app.handle_key(key(KeyCode::Char('2')));
    assert_eq!(app.screen, Screen::Items);
    let items_buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    let items_text = buffer_to_text(&items_buf);
    assert!(items_text.contains("[DUP: agy]"), "{items_text}");
    assert!(items_text.contains("[UPDATE: agy]"), "{items_text}");
    capture_ratatui_png("tui-items-duplicates.png", &items_buf, env.root());

    // Step 2: Jump to [4] Review -> shows duplicate confirmation warning
    app.handle_key(key(KeyCode::Char('4')));
    assert_eq!(app.screen, Screen::Review);
    let review_text = buffer_to_text(&render_tui_buffer(&app, TERM_COLS, TERM_ROWS));
    assert!(
        review_text.contains("duplicate/existing item(s) detected"),
        "{review_text}"
    );

    // Step 3: Press Enter -> opens Screen::DuplicateConfirm with all items defaulting unchecked
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.screen, Screen::DuplicateConfirm);
    let total_dups = app.duplicate_entries.len();
    assert_eq!(total_dups, 6, "2 skills + agent + mcp + plugin + instr");
    assert!(app.duplicate_entries.iter().all(|e| !e.approve_overwrite));

    // Esc cancels cleanly without modifying disk
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.screen, Screen::Review);
    assert_eq!(
        fs::read_to_string(env.agy_global.join("skills/review-pr/SKILL.md")).unwrap(),
        existing_pr
    );

    // Reopen DuplicateConfirm and selectively tick `review-pr`, `docs-mcp`, and `CLAUDE.md -> AGENTS.md`,
    // leaving `trace-helper` and `qa-kit` unticked so both [x] OVERWRITE and [ ] SKIP appear clearly.
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.screen, Screen::DuplicateConfirm);
    for idx in 0..app.duplicate_entries.len() {
        app.duplicate_cursor = idx;
        let name = app.duplicate_entries[idx].item.display_name.clone();
        if matches!(
            name.as_str(),
            "review-pr" | "docs-mcp" | "CLAUDE.md -> AGENTS.md"
        ) {
            app.handle_key(key(KeyCode::Char(' ')));
        }
    }
    // Focus docs-mcp for an informative Diff Preview in the screenshot
    app.duplicate_cursor = app
        .duplicate_entries
        .iter()
        .position(|e| e.item.display_name == "docs-mcp")
        .unwrap_or(0);

    let confirm_buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    let confirm_text = buffer_to_text(&confirm_buf);
    assert!(
        confirm_text.contains("3/6 confirmed to overwrite"),
        "{confirm_text}"
    );
    assert!(
        confirm_text.contains("OVERWRITE existing target"),
        "{confirm_text}"
    );
    assert!(
        confirm_text.contains("Selected Item Diff Preview"),
        "{confirm_text}"
    );
    assert!(
        confirm_text.contains("Action  :"),
        "Action line clipped:\n{confirm_text}"
    );
    capture_ratatui_png("tui-duplicate-confirm.png", &confirm_buf, env.root());

    // Execute selectively approved sync
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.screen, Screen::Result);
    let res_buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    let res_text = buffer_to_text(&res_buf);
    assert!(res_text.contains("SYNC COMPLETE"), "{res_text}");
    capture_ratatui_png("tui-duplicate-result.png", &res_buf, env.root());

    // Disk verification:
    // - new item created:
    assert!(env.agy_global.join("skills/fresh-skill/SKILL.md").is_file());
    // - ticked duplicates overwritten:
    assert!(
        fs::read_to_string(env.agy_global.join("skills/review-pr/SKILL.md"))
            .unwrap()
            .contains("Claude source review-pr")
    );
    assert!(fs::read_to_string(env.agy_global.join("mcp_config.json"))
        .unwrap()
        .contains("docs.example.com"));
    assert!(fs::read_to_string(env.agy_global.join("AGENTS.md"))
        .unwrap()
        .contains("Use test-first workflow"));
    // - unticked duplicates preserved:
    let preserved_managed =
        fs::read_to_string(env.agy_global.join("skills/managed-mod/SKILL.md")).unwrap();
    assert!(preserved_managed.contains("Managed skill v1"));
    assert!(preserved_managed.contains("Initial managed body."));
    assert!(!preserved_managed.contains("Updated source v2"));
    assert_eq!(
        fs::read_to_string(env.agy_global.join("agents/trace-helper.md")).unwrap(),
        existing_dbg
    );
    assert!(
        fs::read_to_string(env.agy_global.join("plugins/qa-kit/plugin.json"))
            .unwrap()
            .contains("1.0.0")
    );
}

#[test]
fn e2e_plugin_compatibility_lsp_and_harness_specific_plugins() {
    let env = FeatureEnv::new();

    // 1. Claude `strict: false` marketplace LSP plugin (`go-lang-lsp`: cache only has `.in_use` + `README.md`, lspServers in marketplace.json)
    env.seed_claude_marketplace_entries(
        "example-marketplace",
        vec![json!({
            "name": "go-lang-lsp",
            "description": "Go language server integration",
            "version": "1.0.0",
            "strict": false,
            "lspServers": {
                "go": { "command": "go-lsp", "extensionToLanguage": { ".go": "go" } }
            }
        })],
    );
    env.seed_claude_plugin(
        "go-lang-lsp",
        "example-marketplace",
        "1.0.0",
        None,
        &[
            (".in_use", "1773986431"),
            (
                "README.md",
                "# go-lang-lsp\n\nGo language server integration for Claude Code.\n",
            ),
        ],
    );

    // 2. `.lsp.json`-based LSP plugin (`ts-lang-lsp`)
    env.seed_claude_plugin(
        "ts-lang-lsp",
        "example-marketplace",
        "1.0.0",
        Some(json!({ "name": "ts-lang-lsp", "version": "1.0.0" })),
        &[(
            ".lsp.json",
            r#"{"typescript":{"command":"ts-language-server","args":["--stdio"]}}"#,
        )],
    );

    // 3. Hooks/UI-only Claude plugin (`hooks-only-style`)
    env.seed_claude_plugin(
        "hooks-only-style",
        "example-marketplace",
        "1.0.0",
        Some(json!({
            "name": "hooks-only-style",
            "description": "SessionStart hook injecting output style"
        })),
        &[("hooks/hooks.json", r#"{"hooks":{"SessionStart":[]}}"#)],
    );

    // 4. OpenCode-only JS/TS plugin (`custom-opencode-ext`: compatible ONLY on opencode, ignored on agy/codex)
    env.seed_claude_plugin(
        "custom-opencode-ext",
        "local",
        "1.0.0",
        Some(json!({
            "name": "custom-opencode-ext",
            "description": "Custom OpenCode runtime plugin"
        })),
        &[(
            ".opencode/plugins/custom-oc.js",
            "export const CustomPlugin = async () => ({});\n",
        )],
    );

    // 5. Portable cross-harness plugins (`starter-pack`, `workflow-kit`)
    env.seed_claude_plugin(
        "starter-pack",
        "example-marketplace",
        "5.0.2",
        Some(json!({
            "name": "starter-pack",
            "version": "5.0.2",
            "description": "Core skills & workflows library"
        })),
        &[(
            "skills/plan-guide/SKILL.md",
            "---\nname: plan-guide\ndescription: Explore design before implementation\n---\nThink first.\n",
        )],
    );
    env.seed_claude_plugin(
        "workflow-kit",
        "official",
        "1.4.0",
        Some(json!({
            "name": "workflow-kit",
            "version": "1.4.0",
            "description": "Review & engineering workflows"
        })),
        &[(
            "skills/test-workflow/SKILL.md",
            "---\nname: test-workflow\ndescription: Test-first development workflow\n---\nWrite failing tests first.\n",
        )],
    );

    // Also add skills, agents, MCPs, and CLAUDE.md (with AGY duplicate) for Review & baseline TUI screenshots
    env.seed_claude_skill(
        "arch-review",
        "Review system architecture cleanly",
        "Review architecture.",
    );
    env.seed_claude_skill(
        "doc-writer",
        "Generate clear API and SDK docs",
        "Document public APIs.",
    );
    env.seed_claude_agent(
        "reviewer",
        "Reviews changes and catches regressions",
        "Check invariants.",
    );
    let mut mcps = BTreeMap::new();
    mcps.insert(
        "docs-mcp",
        json!({ "type": "http", "url": "https://docs.example.com/mcp" }),
    );
    env.seed_claude_mcp(mcps);
    fs::write(
        env.claude_home.join("CLAUDE.md"),
        "# Engineering Guidelines\nVerify every change with tests.\n",
    )
    .unwrap();
    fs::create_dir_all(&env.agy_global).unwrap();
    fs::write(env.agy_global.join("AGENTS.md"), "# Old AGENTS.md\n").unwrap();

    // CLI sync `--only plugins --to agy,codex,opencode`:
    // - go-lang-lsp, ts-lang-lsp, hooks-only-style skipped on all 3 targets
    // - custom-opencode-ext skipped on agy & codex, created on opencode
    // - starter-pack & workflow-kit created on all 3
    let sync_out = env
        .cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy,codex,opencode",
            "--only",
            "plugins",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&sync_out);
    assert!(
        stdout.contains("Plugins: +2 created"),
        "AGY/Codex should create 2 plugins:\n{stdout}"
    );
    assert!(
        stdout.contains("Plugins: +3 created"),
        "OpenCode should create 3 plugins (starter-pack, workflow-kit, custom-opencode-ext):\n{stdout}"
    );
    assert!(
        stdout.contains("! go-lang-lsp (LSP plugin (Claude-only; not supported by agy))"),
        "{stdout}"
    );
    assert!(
        stdout.contains("OpenCode configures built-in LSP in opencode.json"),
        "{stdout}"
    );

    assert!(!env.agy_global.join("plugins/go-lang-lsp").exists());
    assert!(!env.agy_global.join("plugins/ts-lang-lsp").exists());
    assert!(!env.agy_global.join("plugins/hooks-only-style").exists());
    assert!(!env.agy_global.join("plugins/custom-opencode-ext").exists());
    assert!(env
        .agy_global
        .join("plugins/starter-pack/plugin.json")
        .is_file());
    assert!(env
        .agy_global
        .join("plugins/workflow-kit/plugin.json")
        .is_file());

    assert!(!env
        .codex_home
        .join("plugins/cache/example-marketplace/go-lang-lsp")
        .exists());
    assert!(env.opencode_dir.join("plugins/custom-oc.js").is_file());

    // `status --json --only plugins --to agy` marks incompatible plugins as `unsupported`
    let status_out = env
        .cmd_for(Some("status"))
        .args(["--json", "--to", "agy", "--only", "plugins"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status_report: StatusReport = serde_json::from_slice(&status_out).unwrap();
    let find_state = |name: &str| {
        status_report.scopes[0]
            .plugins
            .iter()
            .find(|p| p.name == name)
            .map(|p| serde_json::to_value(&p.state).unwrap())
    };
    assert_eq!(find_state("go-lang-lsp"), Some(json!("unsupported")));
    assert_eq!(find_state("ts-lang-lsp"), Some(json!("unsupported")));
    assert_eq!(find_state("hooks-only-style"), Some(json!("unsupported")));
    assert_eq!(find_state("starter-pack"), Some(json!("synced")));

    // TUI compatibility check for targets `agy, codex`:
    let opts = env.tui_opts(vec![Harness::Agy, Harness::Codex], Scope::Global, None);
    let mut app = App::new(opts, env.overrides());
    app.handle_key(key(KeyCode::Char('2')));

    // Capture clean synthetic Skills tab for `tui-items.png`
    app.item_tab = ItemTab::Skills;
    let skills_buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    capture_ratatui_png("tui-items.png", &skills_buf, env.root());

    app.item_tab = ItemTab::Plugins;

    // Locate go-lang-lsp index and try ticking it with Space, then `a` (all in tab), then `A` (all tabs)
    let lsp_idx = app
        .plugins
        .iter()
        .position(|p| p.name.starts_with("go-lang-lsp"))
        .unwrap();
    assert!(!app.plugins[lsp_idx].selectable);
    assert!(!app.plugins[lsp_idx].checked);

    app.item_cursor = lsp_idx;
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(
        !app.plugins[lsp_idx].checked,
        "Space must not tick go-lang-lsp"
    );

    app.handle_key(key(KeyCode::Char('x'))); // untick portable ones
    app.handle_key(key(KeyCode::Char('a'))); // select all in Plugins tab
    assert!(
        !app.plugins[lsp_idx].checked,
        "`a` must not tick go-lang-lsp"
    );
    assert!(
        app.plugins
            .iter()
            .filter(|p| p.selectable)
            .all(|p| p.checked),
        "portable plugins should be ticked by `a`"
    );

    app.handle_key(key(KeyCode::Char('A'))); // select all across all tabs
    assert!(
        app.plugins
            .iter()
            .filter(|p| !p.selectable)
            .all(|p| !p.checked),
        "`A` must never tick non-selectable plugins"
    );

    let plugins_buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    let plugins_text = buffer_to_text(&plugins_buf);
    assert!(plugins_text.contains("Plugins (2/6)"), "{plugins_text}");
    assert!(
        plugins_text.contains("[-] go-lang-lsp") && plugins_text.contains("[ignored]"),
        "{plugins_text}"
    );
    assert!(
        plugins_text.contains("Ignored 4 harness-specific plugin(s)"),
        "{plugins_text}"
    );
    capture_ratatui_png("tui-plugins-compat.png", &plugins_buf, env.root());

    // Jump to [4] Review and capture updated `tui-review.png`
    app.handle_key(key(KeyCode::Char('4')));
    assert_eq!(app.screen, Screen::Review);
    let _ = HarnessFocus::Source;
    let review_buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    let review_text = buffer_to_text(&review_buf);
    assert!(review_text.contains("Instructions :"), "{review_text}");
    assert!(
        review_text.contains("4 incompatible plugin(s)"),
        "{review_text}"
    );
    assert!(
        review_text.contains("duplicate/existing item(s) detected"),
        "{review_text}"
    );
    capture_ratatui_png("tui-review.png", &review_buf, env.root());

    // Seed native items & capture clean synthetic CleanConfirm modal for `tui-clean-confirm.png`
    fs::create_dir_all(env.agy_global.join("skills/legacy-workflow")).unwrap();
    fs::write(
        env.agy_global.join("skills/legacy-workflow/SKILL.md"),
        "---\nname: legacy-workflow\ndescription: Old native skill\n---\nOld\n",
    )
    .unwrap();
    fs::create_dir_all(env.agy_global.join("plugins/stale-plugin")).unwrap();
    fs::write(
        env.agy_global.join("plugins/stale-plugin/plugin.json"),
        r#"{"name":"stale-plugin","version":"0.1.0"}"#,
    )
    .unwrap();
    app.clean = true;
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.screen, Screen::CleanConfirm);
    let clean_buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    capture_ratatui_png("tui-clean-confirm.png", &clean_buf, env.root());
}

#[test]
fn e2e_project_plugins_local_scope_settings_enabled_and_in_repo_sync_to_agy() {
    let env = FeatureEnv::new();
    let repo = env.root().join("sample-app");
    let other_repo = env.root().join("other-app");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&other_repo).unwrap();

    // 1. `scope: "local"` record for `<repo>` in `installed_plugins.json` (must show in --scope project & --scope all!)
    let local_kit_dir = env
        .claude_home
        .join("plugins/cache/team-mp/local-scoped-kit/1.0.0");
    fs::create_dir_all(local_kit_dir.join(".claude-plugin")).unwrap();
    fs::create_dir_all(local_kit_dir.join("skills/repo-checks")).unwrap();
    fs::write(
        local_kit_dir.join(".claude-plugin/plugin.json"),
        serde_json::to_string_pretty(&json!({
            "name": "local-scoped-kit",
            "version": "1.0.0",
            "description": "Local-scoped workspace plugin"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        local_kit_dir.join("skills/repo-checks/SKILL.md"),
        "---\nname: repo-checks\ndescription: Workspace sanity checks\n---\nRun checks.\n",
    )
    .unwrap();

    // 2. Plugin enabled in `<repo>/.claude/settings.json` with NO projectPath record in `installed_plugins.json`,
    //    resolved directly from `~/.claude/plugins/marketplaces/team-mp/`
    let mp_kit_dir = env
        .claude_home
        .join("plugins/marketplaces/team-mp/plugins/marketplace-kit");
    fs::create_dir_all(mp_kit_dir.join(".claude-plugin")).unwrap();
    fs::create_dir_all(mp_kit_dir.join("skills/api-linter")).unwrap();
    fs::write(
        mp_kit_dir.join(".claude-plugin/plugin.json"),
        serde_json::to_string_pretty(&json!({
            "name": "marketplace-kit",
            "version": "2.1.0",
            "description": "Enabled via .claude/settings.json"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        mp_kit_dir.join("skills/api-linter/SKILL.md"),
        "---\nname: api-linter\ndescription: API schema linter\n---\nLint APIs.\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join(".claude")).unwrap();
    fs::write(
        repo.join(".claude/settings.json"),
        serde_json::to_string_pretty(&json!({
            "enabledPlugins": {
                "marketplace-kit@team-mp": true
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        repo.join(".claude/settings.local.json"),
        serde_json::to_string_pretty(&json!({
            "enabledPlugins": {
                "local-scoped-kit@team-mp": true
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 3. Unpacked in-repo plugin directly under `<repo>/.claude/plugins/repo-local-kit/`
    let in_repo_dir = repo.join(".claude/plugins/repo-local-kit");
    fs::create_dir_all(in_repo_dir.join(".claude-plugin")).unwrap();
    fs::create_dir_all(in_repo_dir.join("skills/deploy-preview")).unwrap();
    fs::write(
        in_repo_dir.join(".claude-plugin/plugin.json"),
        serde_json::to_string_pretty(&json!({
            "name": "repo-local-kit",
            "version": "0.4.0",
            "description": "In-repo unpacked Claude plugin"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        in_repo_dir.join("skills/deploy-preview/SKILL.md"),
        "---\nname: deploy-preview\ndescription: Preview deployments\n---\nPreview deploy.\n",
    )
    .unwrap();

    // Global plugin + another repo's plugin (must NOT leak into `<repo>/.agents/plugins/`)
    let global_kit_dir = env
        .claude_home
        .join("plugins/cache/official/user-global-kit/1.0.0");
    fs::create_dir_all(global_kit_dir.join(".claude-plugin")).unwrap();
    fs::create_dir_all(global_kit_dir.join("skills/global-helper")).unwrap();
    fs::write(
        global_kit_dir.join(".claude-plugin/plugin.json"),
        r#"{"name":"user-global-kit","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(
        global_kit_dir.join("skills/global-helper/SKILL.md"),
        "---\nname: global-helper\ndescription: Global\n---\nHi.\n",
    )
    .unwrap();

    let other_kit_dir = env
        .claude_home
        .join("plugins/cache/team-mp/other-repo-kit/1.0.0");
    fs::create_dir_all(other_kit_dir.join(".claude-plugin")).unwrap();
    fs::create_dir_all(other_kit_dir.join("skills/other-only")).unwrap();
    fs::write(
        other_kit_dir.join(".claude-plugin/plugin.json"),
        r#"{"name":"other-repo-kit","version":"1.0.0"}"#,
    )
    .unwrap();

    fs::create_dir_all(env.claude_home.join("plugins")).unwrap();
    fs::write(
        env.claude_home.join("plugins/installed_plugins.json"),
        serde_json::to_string_pretty(&json!({
            "version": 2,
            "plugins": {
                "local-scoped-kit@team-mp": [{
                    "scope": "local",
                    "projectPath": repo.to_string_lossy(),
                    "installPath": local_kit_dir.to_string_lossy(),
                    "version": "1.0.0"
                }],
                "user-global-kit@official": [{
                    "scope": "user",
                    "installPath": global_kit_dir.to_string_lossy(),
                    "version": "1.0.0"
                }],
                "other-repo-kit@team-mp": [{
                    "scope": "project",
                    "projectPath": other_repo.to_string_lossy(),
                    "installPath": other_kit_dir.to_string_lossy(),
                    "version": "1.0.0"
                }]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. CLI sync `-p <repo> --only plugins` -> discovers and clones ALL 3 project plugins to AGY `.agents/plugins/`!
    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy",
            "-p",
            repo.to_str().unwrap(),
            "--only",
            "plugins",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Plugins: +3 created"));

    assert!(repo
        .join(".agents/plugins/local-scoped-kit/plugin.json")
        .is_file());
    assert!(repo
        .join(".agents/plugins/local-scoped-kit/skills/repo-checks/SKILL.md")
        .is_file());
    assert!(repo
        .join(".agents/plugins/marketplace-kit/plugin.json")
        .is_file());
    assert!(repo
        .join(".agents/plugins/marketplace-kit/skills/api-linter/SKILL.md")
        .is_file());
    assert!(repo
        .join(".agents/plugins/repo-local-kit/plugin.json")
        .is_file());
    assert!(repo
        .join(".agents/plugins/repo-local-kit/skills/deploy-preview/SKILL.md")
        .is_file());
    assert!(!repo.join(".agents/plugins/user-global-kit").exists());
    assert!(!repo.join(".agents/plugins/other-repo-kit").exists());

    // 2. `status --json -p <repo> --only plugins` reports all 3 synced
    let status_out = env
        .cmd_for(Some("status"))
        .args([
            "--json",
            "--to",
            "agy",
            "-p",
            repo.to_str().unwrap(),
            "--only",
            "plugins",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status_rep: StatusReport = serde_json::from_slice(&status_out).unwrap();
    assert_eq!(status_rep.scopes[0].plugins.len(), 3);
    assert!(status_rep.scopes[0]
        .plugins
        .iter()
        .all(|p| serde_json::to_value(&p.state).unwrap() == json!("synced")));

    // 3. `--scope all -p <repo> --only plugins` syncs both global AND project plugins cleanly
    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy",
            "--scope",
            "all",
            "-p",
            repo.to_str().unwrap(),
            "--only",
            "plugins",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Plugins: +1 created"))
        .stdout(predicate::str::contains(
            "Plugins: +0 created, ~0 updated, =3 unchanged",
        ));
    assert!(env
        .agy_global
        .join("plugins/user-global-kit/plugin.json")
        .is_file());

    // 4. TUI workspace path edit + Plugins tab immediately discovers all 3 project plugins
    let opts = env.tui_opts(vec![Harness::Agy], Scope::Project, Some(other_repo));
    let mut app = App::new(opts, env.overrides());
    assert_eq!(app.plugins.len(), 1); // initially other_repo has only other-repo-kit

    // Focus Scope panel, press `e`, clear and enter `<repo>`, press Enter -> reloads immediately!
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Char('e')));
    for _ in 0..200 {
        app.handle_key(key(KeyCode::Backspace));
    }
    for ch in repo.to_string_lossy().chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        app.plugins.len(),
        3,
        "workspace plugins must refresh on Enter"
    );

    app.handle_key(key(KeyCode::Char('2')));
    app.item_tab = ItemTab::Plugins;
    let buf = render_tui_buffer(&app, TERM_COLS, TERM_ROWS);
    let text = buffer_to_text(&buf);
    assert!(text.contains("Plugins (3/3)"), "{text}");
    assert!(text.contains("local-scoped-kit"), "{text}");
    assert!(text.contains("marketplace-kit"), "{text}");
    assert!(text.contains("repo-local-kit"), "{text}");
    capture_ratatui_png("tui-project-plugins.png", &buf, env.root());
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = StdCommand::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git should run cleanly");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_minimal_update_crate(work_dir: &Path, version: &str) {
    fs::create_dir_all(work_dir.join("src")).unwrap();
    fs::write(
        work_dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"harness-sync\"\nversion = \"{version}\"\nedition = \"2021\"\n\n[[bin]]\nname = \"harness-sync\"\npath = \"src/main.rs\"\n"
        ),
    )
    .unwrap();
    fs::write(
        work_dir.join("build.rs"),
        r#"use std::env;
use std::process::Command;

fn main() {
    let ver = env::var("CARGO_PKG_VERSION").unwrap();
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let short = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().chars().take(7).collect::<String>())
        .unwrap_or_default();
    if short.is_empty() {
        println!("cargo:rustc-env=MOCK_VERSION={ver}");
    } else {
        println!("cargo:rustc-env=MOCK_VERSION={ver} ({short})");
    }
}
"#,
    )
    .unwrap();
    fs::write(
        work_dir.join("src/main.rs"),
        r#"fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("harness-sync {}", env!("MOCK_VERSION"));
    }
}
"#,
    )
    .unwrap();
}

#[test]
fn e2e_update_command_check_install_up_to_date_force_and_tags() {
    let tmp = TempDir::new().unwrap();
    let bare_repo = tmp.path().join("repos/harness-sync.git");
    let work_dir = tmp.path().join("work");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bare_repo).unwrap();
    fs::create_dir_all(&work_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    run_git(&bare_repo, &["init", "--bare", "-b", "main"]);
    run_git(&work_dir, &["init", "-b", "main"]);
    run_git(&work_dir, &["config", "user.name", "Dev Tester"]);
    run_git(&work_dir, &["config", "user.email", "dev@example.com"]);
    run_git(
        &work_dir,
        &["remote", "add", "origin", bare_repo.to_str().unwrap()],
    );

    // Commit 1: v0.2.0 on main
    write_minimal_update_crate(&work_dir, "0.2.0");
    run_git(&work_dir, &["add", "."]);
    run_git(&work_dir, &["commit", "-m", "release 0.2.0"]);
    run_git(&work_dir, &["push", "-u", "origin", "main"]);
    let sha1 = run_git(&work_dir, &["rev-parse", "HEAD"]);
    let sha1_short = &sha1[..7];

    let installed_bin = bin_dir.join(harness_sync::update::BINARY_FILE_NAME);
    let current_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_dirs: Vec<PathBuf> = vec![bin_dir.clone()];
    path_dirs.extend(std::env::split_paths(&current_path));
    let test_path = std::env::join_paths(path_dirs).unwrap();

    let update_cmd = |extra: &[&str]| {
        let mut cmd = assert_cmd::cargo::cargo_bin_cmd!("harness-sync");
        cmd.arg("update")
            .arg("--repo")
            .arg(&bare_repo)
            .arg("--install-dir")
            .arg(&bin_dir)
            .env("HOME", tmp.path())
            .env("PATH", &test_path)
            .args(extra);
        cmd
    };

    // 1. `--check --json` reports `update_available` without installing the binary
    let check1 = update_cmd(&["--check", "--json"]).assert().success();
    let check1_json: Value = serde_json::from_slice(&check1.get_output().stdout).unwrap();
    assert_eq!(check1_json["status"], json!("update_available"));
    assert_eq!(check1_json["target_ref"], json!("main"));
    assert_eq!(check1_json["target_sha"], json!(sha1));
    assert!(!installed_bin.exists());

    // 2. First `update` clones, builds, installs atomically, and verifies `--version`
    let install1 = update_cmd(&[]).assert().success();
    let install1_stdout = String::from_utf8_lossy(&install1.get_output().stdout);
    assert!(
        install1_stdout.contains("Status     : updated to 0.2.0"),
        "{install1_stdout}"
    );
    let ver1 = StdCommand::new(&installed_bin)
        .arg("--version")
        .output()
        .unwrap();
    assert!(ver1.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ver1.stdout).trim(),
        format!("harness-sync 0.2.0 ({sha1_short})")
    );

    // 3. Re-running `update --json` detects matching commit SHA -> `already_up_to_date`
    let up_to_date = update_cmd(&["--json"]).assert().success();
    let up_to_date_json: Value = serde_json::from_slice(&up_to_date.get_output().stdout).unwrap();
    assert_eq!(up_to_date_json["status"], json!("already_up_to_date"));

    // 4. `--force --json` rebuilds even when commit SHA matches
    let forced = update_cmd(&["--force", "--json"]).assert().success();
    let forced_json: Value = serde_json::from_slice(&forced.get_output().stdout).unwrap();
    assert_eq!(forced_json["status"], json!("updated"));
    assert_eq!(forced_json["forced"], json!(true));

    // Commit 2: v0.3.0 with annotated tag `v0.3.0`, then Commit 3: 0.4.0 untagged on main
    write_minimal_update_crate(&work_dir, "0.3.0");
    run_git(&work_dir, &["add", "."]);
    run_git(&work_dir, &["commit", "-m", "release 0.3.0"]);
    run_git(&work_dir, &["tag", "-a", "v0.3.0", "-m", "v0.3.0"]);
    let sha2 = run_git(&work_dir, &["rev-parse", "HEAD"]);
    let sha2_short = &sha2[..7];

    write_minimal_update_crate(&work_dir, "0.4.0");
    run_git(&work_dir, &["add", "."]);
    run_git(&work_dir, &["commit", "-m", "dev 0.4.0"]);
    run_git(&work_dir, &["push", "origin", "main", "--tags"]);
    let sha3 = run_git(&work_dir, &["rev-parse", "HEAD"]);
    let sha3_short = &sha3[..7];

    // 5. `--check` sees newer commit `sha3` on `main` (and latest tag `v0.3.0`)
    let check_next = update_cmd(&["--check"]).assert().success();
    let check_next_out = String::from_utf8_lossy(&check_next.get_output().stdout).to_string();
    assert!(
        check_next_out.contains(&format!("main @ {sha3_short}"))
            && check_next_out.contains("Latest tag : v0.3.0")
            && check_next_out.contains("Status     : update available"),
        "{check_next_out}"
    );

    // 6. `--latest-tag` installs tagged `v0.3.0` instead of untagged `main`
    let tag_out = update_cmd(&["--latest-tag"]).assert().success();
    let tag_stdout = String::from_utf8_lossy(&tag_out.get_output().stdout).to_string();
    assert!(
        tag_stdout.contains(&format!("Target     : v0.3.0 @ {sha2_short}"))
            && tag_stdout.contains("Status     : updated to 0.3.0"),
        "{tag_stdout}"
    );
    let ver2 = StdCommand::new(&installed_bin)
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ver2.stdout).trim(),
        format!("harness-sync 0.3.0 ({sha2_short})")
    );

    // 7. Re-running `update --check` then `update` moves from `0.3.0` (`sha2`) to `main` (`0.4.0` @ `sha3`)
    let check_to_main = update_cmd(&["--check"]).assert().success();
    let check_to_main_stdout =
        String::from_utf8_lossy(&check_to_main.get_output().stdout).to_string();
    assert!(
        check_to_main_stdout.contains(&format!("0.3.0 ({sha2_short})")),
        "{check_to_main_stdout}"
    );

    let main_out = update_cmd(&[]).assert().success();
    let main_stderr = String::from_utf8_lossy(&main_out.get_output().stderr).to_string();
    let main_stdout = String::from_utf8_lossy(&main_out.get_output().stdout).to_string();
    assert!(
        main_stdout.contains(&format!("Target     : main @ {sha3_short}"))
            && main_stdout.contains("Status     : updated to 0.4.0"),
        "{main_stdout}"
    );
    let ver3 = StdCommand::new(&installed_bin)
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ver3.stdout).trim(),
        format!("harness-sync 0.4.0 ({sha3_short})")
    );

    // Run one final `update` right after to capture the up-to-date message
    let final_check = update_cmd(&[]).assert().success();
    let final_stderr = String::from_utf8_lossy(&final_check.get_output().stderr).to_string();
    let final_stdout = String::from_utf8_lossy(&final_check.get_output().stdout).to_string();
    assert!(
        final_stdout.contains("Status     : already up to date"),
        "{final_stdout}"
    );

    // Capture sanitized CLI terminal screenshot (`assets/screenshots/cli-update.png`)
    let mut lines = Vec::new();
    lines.push("$ harness-sync update --check".to_string());
    for l in check_to_main_stdout.lines() {
        lines.push(l.to_string());
    }
    lines.push("$ harness-sync update".to_string());
    for l in main_stderr.lines().filter(|l| !l.trim().is_empty()) {
        lines.push(l.to_string());
    }
    for l in main_stdout.lines() {
        lines.push(l.to_string());
    }
    lines.push("$ harness-sync update".to_string());
    for l in final_stderr.lines().filter(|l| !l.trim().is_empty()) {
        lines.push(l.to_string());
    }
    for l in final_stdout.lines() {
        lines.push(l.to_string());
    }
    capture_cli_png("cli-update.png", &lines, tmp.path());

    // 8. Unknown `--ref` fails cleanly and lists available refs
    let bad_ref = update_cmd(&["--ref", "does-not-exist"]).assert().failure();
    let bad_err = String::from_utf8_lossy(&bad_ref.get_output().stderr).to_string();
    assert!(
        bad_err.contains("not found") && bad_err.contains("main") && bad_err.contains("v0.3.0"),
        "{bad_err}"
    );
}
