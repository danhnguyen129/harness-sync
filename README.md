<p align="center">
  <img src="assets/logo.png" alt="harness-sync logo" width="180" />
</p>

<h1 align="center">harness-sync</h1>

<p align="center">
  Fast, non-destructive Rust TUI &amp; CLI to sync <strong>skills</strong>, <strong>custom agents</strong>, <strong>MCP configs</strong>, and <strong>installed plugins</strong> across <strong>Claude Code</strong>, <strong>Antigravity</strong>, <strong>Codex</strong>, <strong>Pi</strong>, and <strong>OpenCode</strong>.
</p>

---

**`harness-sync`** syncs **skills**, **custom agents (subagents)**, **MCP server configurations**, and **installed plugins** across **five coding-agent harnesses** in **any direction** (`--from <src> --to <dst1,dst2,...>`):

- **Claude Code CLI** (`claude`)
- **Google Antigravity** (`agy` — App / CLI / IDE)
- **OpenAI Codex CLI** (`codex`)
- **Pi Coding Agent** (`pi` — `@earendil-works/pi-coding-agent`)
- **OpenCode** (`opencode` — V2 native schema default, V1 compatibility mode supported)

Running `harness-sync` with no arguments in an interactive terminal launches the **Interactive TUI** (or run `harness-sync tui`), letting you choose source/target harnesses, scope, options, and tick individual skills, agents, MCP servers, and plugins. Passing CLI flags or subcommands (`sync`, `--from`, `--to`, `status`, `doctor`, `versions`) runs non-interactively for scripts and automation. Every harness enforces **minimum version requirements from the official documentation**, protecting you from silently writing incompatible configs (e.g., OpenCode V2 schema onto OpenCode 1.x).

---

## Interactive TUI

Launch the interactive TUI with no arguments in a terminal (or pre-fill options via `harness-sync tui`):

```bash
# Open interactive TUI
harness-sync

# Open TUI pre-populated with initial harness/scope/flags
harness-sync tui --from claude --to agy,codex --include-local-mcp
harness-sync tui -p /path/to/repo --clean
```

The TUI walks through 4 steps (`1`–`4` to jump directly):
1. **`[1] Harnesses`**: Pick Source harness (with live installed version badges), tick Target harness(es) (`Space`, `a` all, `x` none), and choose Scope (`global` / `project` / `local` / `all`) + editable workspace path (`e`).
2. **`[2] Items`**: Tick individual **Skills**, **Agents**, **MCP Servers**, and **Installed Plugins** across 4 tabs (`Space` tick, `a`/`x` all/none, `A` all tabs, `/` live search filter, `L` quick-toggle `--include-local-mcp`, `D` quick-toggle `--include-disabled-plugins`).
3. **`[3] Options`**: Toggle `--dry-run`, `--clean`, `--prune`, `--force`, `--include-local-mcp`, `--include-disabled-plugins`, `--include-builtin-plugins`, `--bridge-sse`, `--opencode-schema` (`v2`/`auto`/`v1`), and more.
4. **`[4] Review`**: Review ticked items, version checks, and active flags, then press **`d`** for an instant Dry-Run Preview or **`Enter`/`r`** to run sync (showing an in-TUI per-harness `[y/N]` Clean Confirmation modal whenever `--clean` is ticked, followed by a scrollable report).

### Screenshots

#### 1. Pick Source Harness, Target Harness(es) & Scope
![Select Source, Targets, and Scope](assets/screenshots/tui-harnesses.png)

#### 2. Tick Individual Skills, Agents, MCP Servers & Installed Plugins
![Tick Individual Items to Sync](assets/screenshots/tui-items.png)

#### 3. Review Ticked Items & Sync Options
![Review and Run Sync](assets/screenshots/tui-review.png)

#### 4. Per-Harness `[y/N]` Force-Clean Confirmation Modal
![Per-Harness Force-Clean Confirmation](assets/screenshots/tui-clean-confirm.png)

---

## Single-Command Install

### Option 1: One-command clone & install (auto-installs Rust if missing)
```bash
curl -fsSL https://raw.githubusercontent.com/danhnguyen129/harness-sync/main/install.sh | sh
```
*(Pass `REPO_URL="https://github.com/<owner>/<repo>.git"` if hosting under a different repository slug.)*

### Option 2: Native Cargo one-liner (if Rust is already installed)
```bash
cargo install --git https://github.com/danhnguyen129/harness-sync.git --locked
```

### Option 3: Local clone & install in one command
```bash
git clone https://github.com/danhnguyen129/harness-sync.git /tmp/harness-sync && /tmp/harness-sync/install.sh --from-local /tmp/harness-sync && rm -rf /tmp/harness-sync
```

---

## Official Harness Paths & Minimum Version Requirements

All paths, formats, and minimum versions are verified against each harness's official documentation:

| Harness | Min Version | Official Docs | Global Paths | Project Paths | MCP Format & Key Rules |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`claude`** | **`>= 2.1.0`** | [Claude Code Docs](https://code.claude.com/docs/en/claude-directory) | Skills: `~/.claude/skills/`<br>Agents: `~/.claude/agents/**/*.md`<br>MCP: `~/.claude.json`<br>Plugins: `~/.claude/plugins/installed_plugins.json` + `cache/` | Skills: `.claude/skills/`<br>Agents: `.claude/agents/**/*.md`<br>MCP: `.mcp.json` (Local: `~/.claude.json` `projects[<dir>]`)<br>Plugins: `installed_plugins.json` (`project`/`local` scope) + `.claude/settings.json` | JSON (`mcpServers`), `timeout` in **ms**, `${VAR}` / `${VAR:-default}` env expansion, skips `.trash/` & `synced/` (opt-in `--include-synced-skills`). Plugins support nested manifest `"skills"` arrays, wrapped/bare `.mcp.json`, and `enabledPlugins` filtering (`--include-disabled-plugins`). |
| **`agy`** | **`>= 1.5.0`** | [Antigravity Docs](https://antigravity.google/docs/customization-discovery) | Skills: `~/.gemini/config/skills/`<br>Agents: `~/.gemini/config/agents/<name>.md`<br>MCP: `~/.gemini/config/mcp_config.json`<br>Plugins: `~/.gemini/config/plugins/<name>/` | Skills: `.agents/skills/`<br>Agents: `.agents/agents/<name>.md`<br>MCP: `.agents/mcp_config.json`<br>Plugins: `.agents/plugins/<name>/` | JSON (`mcpServers`), `serverUrl`, `timeoutSeconds` (**sec**), no legacy SSE (`--bridge-sse`). Cloned plugins emit native root `plugin.json`, flattened `skills/`, `agents/`, `mcp_config.json` (`${PLUGIN_ROOT}`), and `rules/AGENTS.md` (passes `agy plugin validate --strict`). |
| **`codex`** | **`>= 0.115.0`** | [Codex Docs](https://learn.chatgpt.com/docs/customization/overview) | Skills: `~/.agents/skills/` *(also reads `~/.codex/skills/` skipping `.system/`)*<br>Agents: `~/.codex/agents/<name>.toml`<br>MCP: `~/.codex/config.toml`<br>Plugins: `~/.codex/plugins/cache/` + `[plugins.*]` | Skills: `.agents/skills/`<br>Agents: `.codex/agents/<name>.toml`<br>MCP: `.codex/config.toml`<br>Plugins: `.codex/plugins/` + `[plugins.*]` | **TOML** edited losslessly (`toml_edit`, preserving comments, `[projects.*]`, and OpenAI built-in plugins). Cloned plugins emit both `plugin.json` & `.codex-plugin/plugin.json` and register `[plugins."<name>@harness-sync"] enabled = true`. Built-in `openai-bundled` / `openai-primary-runtime` skipped unless `--include-builtin-plugins`. |
| **`pi`** | **`>= 1.0.1`** | [Pi Docs](https://pi.dev) | Skills: `~/.pi/agent/skills/`<br>Agents: `~/.pi/agent/agents/<name>.md`<br>MCP: `~/.pi/agent/mcp.json`<br>Plugins: `~/.pi/agent/packages/<name>/` + `settings.json` | Skills: `.pi/skills/`<br>Agents: `.pi/agents/<name>.md`<br>MCP: `.pi/mcp.json`<br>Plugins: `.pi/packages/<name>/` + `.pi/settings.json` | JSON (`mcpServers`), `timeout` in **sec**, `enabled: false`, server names `[A-Za-z0-9_-]`. Cloned plugins are staged as local Pi packages (`package.json` `"pi"` block) and registered in `settings.json` `"packages"` (preserving remote `npm:`/`git:` packages). |
| **`opencode`** | **V2: `>= 2.0.0`**<br>**V1: `>= 1.0.0`** | [OpenCode V2 Docs](https://opencode.ai/docs/migrate-v1/) | Skills: `~/.config/opencode/skills/`<br>Agents: `~/.config/opencode/agents/<name>.md`<br>MCP: `~/.config/opencode/opencode.json(c)`<br>Plugins: `~/.config/opencode/plugins/` | Skills: `.opencode/skills/`<br>Agents: `.opencode/agents/<name>.md`<br>MCP: `opencode.json(c)`<br>Plugins: `.opencode/plugins/` | **JSON & JSONC** supported on read (both V1 and V2). **V2** writes `mcp.servers.<name>`, `disabled: true`, `timeout: { execution: <ms> }`, `{env:VAR}`. Copies native `.opencode/plugins/*.js|ts` modules directly and clones declarative plugin bundles cleanly. |

---

## Safety & Smart Translation Guarantees

1. **Hub-and-Spoke Canonical IR**: Every harness reads into and writes from a single canonical representation (`CanonicalSkill`, `CanonicalAgent`, `CanonicalMcpServer`), enabling all **20 directed harness pairs** (`5 × 4`) plus multi-target fan-out (`--to agy,codex,pi,opencode`).
2. **Official Version Checking**:
   - Run `harness-sync versions` to audit installed binaries against official minimum versions.
   - During `sync`, if an installed binary is **outdated** (e.g., `opencode 1.4.1 < 2.0.0` when targeting V2 schema), `harness-sync` blocks the incompatible write and prints exact upgrade/schema remediation (`--opencode-schema v1`, `--opencode-schema auto`, or `--skip-version-check`).
   - Missing binaries emit a warning by default, or fail when `--strict-version` is set.
3. **Shared-Path Protection**: When source and target share the same directory (e.g. `agy <-> codex` project scope both use `.agents/skills/`), `harness-sync` detects identical canonical paths and skips destructive writes automatically.
4. **Lossless Config Merging**:
   - **Codex `config.toml`**: Edited via `toml_edit` so all comments, `[projects.*]`, `[plugins.*]`, and native `[mcp_servers.*]` tables remain intact.
   - **OpenCode `opencode.jsonc`**: Parses JSONC comments and trailing commas cleanly while preserving `model`, `provider`, `$schema`, and native MCP servers.
   - **Non-Destructive Ownership & Safe `--prune`**: Tracks managed items per `(target_harness, target_root)` in `~/.local/state/harness-sync/` (override via `HARNESS_SYNC_STATE_DIR`, zero clutter in git repos). Native items are never overwritten or deleted unless `--force` is passed.
   - **Clean-Slate Sync (`--clean` / `--force-clean`)**: Optionally force-remove all existing target configs (skills, agents, and MCP server entries for the selected categories/scopes — including unmanaged/native items) before syncing, with a detailed per-harness `[y/N]` confirmation notice before running each target harness (pass `-y` / `--yes` to auto-confirm in scripts). Shared config files (`~/.claude.json`, `~/.codex/config.toml`, `opencode.json(c)`) only clear their MCP entries while preserving unrelated settings, and shared directories (like `.agents/skills/`) are protected.
5. **Cross-Harness Env & Transport Translation**:
   - Automatically converts `${VAR}` ↔ `{env:VAR}` for OpenCode, and `Authorization: Bearer ${VAR}` ↔ `bearer_token_env_var` + `env_http_headers` for Codex.
   - Converts timeouts accurately across units: Claude/OpenCode **ms** ↔ Antigravity/Codex/Pi **seconds**.
   - Legacy `sse` servers are skipped with actionable warnings by default or wrapped via `npx -y mcp-remote` when `--bridge-sse` is passed.
   - **Claude local-scope MCPs** (`~/.claude.json` → `projects[<dir>].mcpServers`, shown as "Local MCPs" in Claude's `/mcp`) are synced automatically in **Project / Local** scope. The target file (e.g. `.agents/mcp_config.json`) is auto-added to the repo's `.git/info/exclude` (local-only, never committed) so personal tokens can't be committed by accident. **Global** scope stays opt-in via `--include-local-mcp` (for `projects[$HOME]`).

---

## Usage Examples

```bash
# Default: sync Claude Code -> Antigravity (Global scope)
harness-sync
harness-sync --dry-run

# Check all 5 installed harness versions against official docs minimums
harness-sync versions
harness-sync versions --json

# Sync Claude Code -> Codex CLI (Global or Project)
harness-sync --from claude --to codex --include-local-mcp
harness-sync --from claude --to codex --project /path/to/repo

# Sync Claude Code -> Pi Coding Agent
harness-sync --from claude --to pi --include-local-mcp

# Sync Claude Code -> OpenCode (V2 default >= 2.0.0, or auto/v1 for OpenCode 1.x)
harness-sync --from claude --to opencode
harness-sync --from claude --to opencode --opencode-schema auto
harness-sync --from claude --to opencode --opencode-schema v1

# Fan-out from Claude to ALL 4 other harnesses in one command
harness-sync --from claude --to agy,codex,pi,opencode --opencode-schema auto

# Reverse & cross-harness syncs (any harness -> any other harness)
harness-sync --from codex --to agy
harness-sync --from opencode --to claude -p /path/to/repo
harness-sync --from pi --to codex

# Filter categories (skills, agents, mcp, plugins), prune removed managed items, bridge legacy SSE
harness-sync --from claude --to agy,codex --only skills,mcp,plugins --prune --bridge-sse

# Clone ONLY installed plugins (optionally including disabled or built-in plugins)
harness-sync --from claude --to agy --only plugins
harness-sync --from claude --to agy,codex,pi --only plugins --include-disabled-plugins

# Force-remove all existing target configs before syncing (prompts [y/N] per harness)
harness-sync --from claude --to agy,codex --clean
harness-sync --from claude --to agy,codex --clean --dry-run   # preview removals & creations
harness-sync --from claude --to agy --clean -y                # auto-confirm for scripts

# Read-only status & doctor diagnostics
harness-sync status --from claude --to codex
harness-sync doctor --from claude --to opencode
```

---

## Development & Testing

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

MIT
