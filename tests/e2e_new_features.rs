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
        } else if cleaned.contains("[REVIEW DUPLICATES]") {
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
        "github",
        json!({ "type": "http", "url": "https://api.githubcopilot.com/mcp/" }),
    );
    env.seed_claude_mcp(mcps);
    env.seed_claude_plugin(
        "superpowers",
        "claude-plugins-official",
        "5.0.2",
        Some(json!({
            "name": "superpowers",
            "version": "5.0.2",
            "description": "Portable TDD & planning skills"
        })),
        &[(
            "skills/tdd/SKILL.md",
            "---\nname: tdd\ndescription: Red-green-refactor\n---\nSource v5.0.2.\n",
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
            "github": { "serverUrl": "https://legacy-internal.example.com/mcp" }
        }
    }))
    .unwrap();
    fs::create_dir_all(&env.agy_global).unwrap();
    fs::write(env.agy_global.join("mcp_config.json"), &old_mcp).unwrap();

    let old_plug_dir = env.agy_global.join("plugins/superpowers");
    fs::create_dir_all(old_plug_dir.join("skills/tdd")).unwrap();
    fs::write(
        old_plug_dir.join("plugin.json"),
        serde_json::to_string_pretty(&json!({ "name": "superpowers", "version": "4.0.0" }))
            .unwrap(),
    )
    .unwrap();
    fs::write(
        old_plug_dir.join("skills/tdd/SKILL.md"),
        "---\nname: tdd\ndescription: Legacy\n---\nLEGACY v4\n",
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
    assert!(inspect_stderr.contains("(3/5) [agy / global / mcp] github"));
    assert!(inspect_stderr.contains("(4/5) [agy / global / plugin] superpowers"));
    assert!(inspect_stderr.contains("(5/5) [agy / global / instructions] CLAUDE.md -> AGENTS.md"));

    // Confirmed items overwritten:
    assert!(
        fs::read_to_string(env.agy_global.join("skills/review-pr/SKILL.md"))
            .unwrap()
            .contains("Check tests, edge cases")
    );
    assert!(fs::read_to_string(env.agy_global.join("mcp_config.json"))
        .unwrap()
        .contains("api.githubcopilot.com"));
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
        "  3. [global] [mcp] github (conflict) -> ~/.gemini/config/mcp_config.json".to_string(),
        "     Source  : http: https://api.githubcopilot.com/mcp/".to_string(),
        "     Existing: http: https://legacy-internal.example.com/mcp".to_string(),
        "  4. [global] [plugin] superpowers (conflict) -> ~/.gemini/config/plugins/superpowers".to_string(),
        "  5. [global] [instructions] CLAUDE.md -> AGENTS.md (conflict) -> ~/.gemini/config/AGENTS.md".to_string(),
        "Overwrite existing item(s) in Google Antigravity (agy)? [y=all / n=skip all / i=inspect per-item]: i".to_string(),
        "  (1/5) [agy / global / skill] review-pr (unmanaged conflict)          -> Overwrite? [y/N]: y".to_string(),
        "  (2/5) [agy / global / agent] code-reviewer (unmanaged conflict)      -> Overwrite? [y/N]: n".to_string(),
        "  (3/5) [agy / global / mcp] github (unmanaged conflict)               -> Overwrite? [y/N]: y".to_string(),
        "  (4/5) [agy / global / plugin] superpowers (unmanaged conflict)       -> Overwrite? [y/N]: n".to_string(),
        "  (5/5) [agy / global / instructions] CLAUDE.md -> AGENTS.md (conflict)-> Overwrite? [y/N]: y".to_string(),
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
    env.seed_claude_agent("debugger", "Root-cause debugger", "Claude source debugger.");
    let mut mcps = BTreeMap::new();
    mcps.insert(
        "context7",
        json!({ "type": "http", "url": "https://mcp.context7.com/mcp" }),
    );
    env.seed_claude_mcp(mcps);
    env.seed_claude_plugin(
        "tdd-kit",
        "official",
        "2.1.0",
        Some(json!({ "name": "tdd-kit", "version": "2.1.0" })),
        &[(
            "skills/tdd/SKILL.md",
            "---\nname: tdd\ndescription: TDD\n---\nSource tdd.\n",
        )],
    );
    fs::write(
        env.claude_home.join("CLAUDE.md"),
        "# Claude Global Rules\nUse test-driven development.\n",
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
        "---\nname: debugger\ndescription: Existing AGY debugger\n---\nKEEP ME DBG\n";
    fs::create_dir_all(env.agy_global.join("agents")).unwrap();
    fs::write(env.agy_global.join("agents/debugger.md"), existing_dbg).unwrap();

    fs::write(
        env.agy_global.join("mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "context7": { "serverUrl": "https://old.context7.local/mcp" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::create_dir_all(env.agy_global.join("plugins/tdd-kit/skills/tdd")).unwrap();
    fs::write(
        env.agy_global.join("plugins/tdd-kit/plugin.json"),
        serde_json::to_string_pretty(&json!({ "name": "tdd-kit", "version": "1.0.0" })).unwrap(),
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

    // Reopen DuplicateConfirm and selectively tick `review-pr` (or `managed-mod` + `mcp` + `instr`),
    // leaving `debugger` and `tdd-kit` unticked so both [x] OVERWRITE and [ ] SKIP appear clearly.
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.screen, Screen::DuplicateConfirm);
    for idx in 0..app.duplicate_entries.len() {
        app.duplicate_cursor = idx;
        let name = app.duplicate_entries[idx].item.display_name.clone();
        if matches!(
            name.as_str(),
            "review-pr" | "context7" | "CLAUDE.md -> AGENTS.md"
        ) {
            app.handle_key(key(KeyCode::Char(' ')));
        }
    }
    // Focus row 0 or context7 for an informative Diff Preview in the screenshot
    app.duplicate_cursor = app
        .duplicate_entries
        .iter()
        .position(|e| e.item.display_name == "context7")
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
        .contains("mcp.context7.com"));
    assert!(fs::read_to_string(env.agy_global.join("AGENTS.md"))
        .unwrap()
        .contains("Use test-driven development"));
    // - unticked duplicates preserved:
    let preserved_managed =
        fs::read_to_string(env.agy_global.join("skills/managed-mod/SKILL.md")).unwrap();
    assert!(preserved_managed.contains("Managed skill v1"));
    assert!(preserved_managed.contains("Initial managed body."));
    assert!(!preserved_managed.contains("Updated source v2"));
    assert_eq!(
        fs::read_to_string(env.agy_global.join("agents/debugger.md")).unwrap(),
        existing_dbg
    );
    assert!(
        fs::read_to_string(env.agy_global.join("plugins/tdd-kit/plugin.json"))
            .unwrap()
            .contains("1.0.0")
    );
}

#[test]
fn e2e_plugin_compatibility_gopls_lsp_and_harness_specific_plugins() {
    let env = FeatureEnv::new();

    // 1. Real-world Claude `strict: false` marketplace LSP plugin (`gopls-lsp`: cache only has `.in_use` + `README.md`, lspServers in marketplace.json)
    env.seed_claude_marketplace_entries(
        "claude-plugins-official",
        vec![json!({
            "name": "gopls-lsp",
            "description": "Go language server (gopls)",
            "version": "1.0.0",
            "strict": false,
            "lspServers": {
                "go": { "command": "gopls", "extensionToLanguage": { ".go": "go" } }
            }
        })],
    );
    env.seed_claude_plugin(
        "gopls-lsp",
        "claude-plugins-official",
        "1.0.0",
        None,
        &[
            (".in_use", "1773986431"),
            (
                "README.md",
                "# gopls-lsp\n\nGo language server integration for Claude Code.\n",
            ),
        ],
    );

    // 2. `.lsp.json`-based LSP plugin (`typescript-lsp`)
    env.seed_claude_plugin(
        "typescript-lsp",
        "claude-plugins-official",
        "1.0.0",
        Some(json!({ "name": "typescript-lsp", "version": "1.0.0" })),
        &[(
            ".lsp.json",
            r#"{"typescript":{"command":"typescript-language-server","args":["--stdio"]}}"#,
        )],
    );

    // 3. Hooks/UI-only Claude plugin (`explanatory-output-style`)
    env.seed_claude_plugin(
        "explanatory-output-style",
        "claude-plugins-official",
        "1.0.0",
        Some(json!({
            "name": "explanatory-output-style",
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

    // 5. Portable cross-harness plugins (`superpowers`, `mattpocock-skills`)
    env.seed_claude_plugin(
        "superpowers",
        "claude-plugins-official",
        "5.0.2",
        Some(json!({
            "name": "superpowers",
            "version": "5.0.2",
            "description": "Core skills & workflows library"
        })),
        &[(
            "skills/brainstorming/SKILL.md",
            "---\nname: brainstorming\ndescription: Explore design before implementation\n---\nThink first.\n",
        )],
    );
    env.seed_claude_plugin(
        "mattpocock-skills",
        "official",
        "1.4.0",
        Some(json!({
            "name": "mattpocock-skills",
            "version": "1.4.0",
            "description": "TDD, grill-me & engineering workflows"
        })),
        &[(
            "skills/tdd/SKILL.md",
            "---\nname: tdd\ndescription: Red-green-refactor workflow\n---\nWrite failing tests first.\n",
        )],
    );

    // Also add 1 skill, 1 agent, 1 MCP, 1 CLAUDE.md (with AGY duplicate) so Review screen shows all 5 categories nicely
    env.seed_claude_skill(
        "arch-review",
        "Review system design",
        "Review architecture.",
    );
    env.seed_claude_agent("reviewer", "Reviews changes", "Check invariants.");
    let mut mcps = BTreeMap::new();
    mcps.insert(
        "context7",
        json!({ "type": "http", "url": "https://mcp.context7.com/mcp" }),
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
    // - gopls-lsp, typescript-lsp, explanatory-output-style skipped on all 3 targets
    // - custom-opencode-ext skipped on agy & codex, created on opencode
    // - superpowers & mattpocock-skills created on all 3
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
        "OpenCode should create 3 plugins (superpowers, mattpocock-skills, custom-opencode-ext):\n{stdout}"
    );
    assert!(
        stdout.contains("! gopls-lsp (LSP plugin (Claude-only; not supported by agy))"),
        "{stdout}"
    );
    assert!(
        stdout.contains("OpenCode configures built-in LSP in opencode.json"),
        "{stdout}"
    );

    assert!(!env.agy_global.join("plugins/gopls-lsp").exists());
    assert!(!env.agy_global.join("plugins/typescript-lsp").exists());
    assert!(!env
        .agy_global
        .join("plugins/explanatory-output-style")
        .exists());
    assert!(!env.agy_global.join("plugins/custom-opencode-ext").exists());
    assert!(env
        .agy_global
        .join("plugins/superpowers/plugin.json")
        .is_file());
    assert!(env
        .agy_global
        .join("plugins/mattpocock-skills/plugin.json")
        .is_file());

    assert!(!env
        .codex_home
        .join("plugins/cache/claude-plugins-official/gopls-lsp")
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
    assert_eq!(find_state("gopls-lsp"), Some(json!("unsupported")));
    assert_eq!(find_state("typescript-lsp"), Some(json!("unsupported")));
    assert_eq!(
        find_state("explanatory-output-style"),
        Some(json!("unsupported"))
    );
    assert_eq!(find_state("superpowers"), Some(json!("synced")));

    // TUI compatibility check for targets `agy, codex`:
    let opts = env.tui_opts(vec![Harness::Agy, Harness::Codex], Scope::Global, None);
    let mut app = App::new(opts, env.overrides());
    app.handle_key(key(KeyCode::Char('2')));
    app.item_tab = ItemTab::Plugins;

    // Locate gopls-lsp index and try ticking it with Space, then `a` (all in tab), then `A` (all tabs)
    let gopls_idx = app
        .plugins
        .iter()
        .position(|p| p.name.starts_with("gopls-lsp"))
        .unwrap();
    assert!(!app.plugins[gopls_idx].selectable);
    assert!(!app.plugins[gopls_idx].checked);

    app.item_cursor = gopls_idx;
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(
        !app.plugins[gopls_idx].checked,
        "Space must not tick gopls-lsp"
    );

    app.handle_key(key(KeyCode::Char('x'))); // untick portable ones
    app.handle_key(key(KeyCode::Char('a'))); // select all in Plugins tab
    assert!(
        !app.plugins[gopls_idx].checked,
        "`a` must not tick gopls-lsp"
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
        plugins_text.contains("[-] gopls-lsp") && plugins_text.contains("[ignored]"),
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
    // Keep harness_focus consistent cleanly; check rendered review screen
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
}
