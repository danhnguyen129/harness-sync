<p align="center">
  <img src="assets/logo.png" alt="harness-sync logo" width="180" />
</p>

<h1 align="center">harness-sync</h1>

<p align="center">
  <a href="https://github.com/danhnguyen129/harness-sync/actions/workflows/ci.yml">
    <img src="https://github.com/danhnguyen129/harness-sync/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI" />
  </a>
</p>

<p align="center">
  Fast, non-destructive Rust TUI &amp; CLI to sync <strong>skills</strong>, <strong>custom agents</strong>, <strong>MCP configs</strong>, <strong>installed plugins</strong>, and <strong>instruction files (<code>CLAUDE.md</code> / <code>AGENTS.md</code>)</strong> across <strong>Claude Code</strong>, <strong>Antigravity</strong>, <strong>Codex</strong>, <strong>Pi</strong>, and <strong>OpenCode</strong>.
</p>

---

**`harness-sync`** syncs **skills**, **custom agents (subagents)**, **MCP server configurations**, **installed plugins**, and **instruction files (`CLAUDE.md` / `AGENTS.md` / `GEMINI.md`)** across **five coding-agent harnesses** in **any direction** (`--from <src> --to <dst1,dst2,...>`):

- **Claude Code CLI** (`claude`)
- **Google Antigravity** (`agy` — App / CLI / IDE)
- **OpenAI Codex CLI** (`codex`)
- **Pi Coding Agent** (`pi` — `@earendil-works/pi-coding-agent`)
- **OpenCode** (`opencode` — V2 native schema default, V1 compatibility mode supported)

Running `harness-sync` with no arguments in an interactive terminal launches the **Interactive TUI** (or run `harness-sync tui`), letting you choose source/target harnesses, scope, options, and tick individual skills, agents, MCP servers, plugins, and instructions. Passing CLI flags or subcommands (`sync`, `--from`, `--to`, `status`, `doctor`, `versions`, `update`) runs automation-safe syncs, diagnostics, and self-updates. Whenever duplicates/conflicts exist on targets across any category, `harness-sync` requires explicit user review and confirmation before overwriting unless `--force` is passed. Every harness enforces **minimum version requirements from the official documentation**, protecting you from silently writing incompatible configs (e.g., OpenCode V2 schema onto OpenCode 1.x).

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
2. **`[2] Items`**: Tick individual **Skills**, **Agents**, **MCP Servers**, **Plugins**, and **Instructions** across 5 tabs (`Space` tick, `a`/`x` all/none, `A` all tabs, `/` live search filter, `L` quick-toggle `--include-local-mcp`, `D` quick-toggle `--include-disabled-plugins`).
   - Live target conflict badges highlight duplicates before sync (`[DUP: ...]` unmanaged conflict, `[UPDATE: ...]` modified managed item, `[EXISTS: ...]` already up-to-date).
   - Harness-specific plugins (such as Claude LSP plugins like Go/TypeScript language servers, hooks/UI-only bundles, or OpenCode-only `.js`/`.ts` modules when targeting other harnesses) are automatically marked `[-] [ignored]` and cannot be ticked.
3. **`[3] Options`**: Toggle `--dry-run`, `--clean`, `--prune`, `--force`, `--include-local-mcp`, `--include-disabled-plugins`, `--include-builtin-plugins`, `--bridge-sse`, `--opencode-schema` (`v2`/`auto`/`v1`), and more.
4. **`[4] Review`**: Review ticked items across all 5 categories, incompatible-plugin / duplicate warnings, and active flags, then press **`d`** for an instant Dry-Run Preview or **`Enter`/`r`** to run sync:
   - Whenever duplicate/existing target items would be modified (and `--force` / `--clean` is not active), an in-TUI **Duplicate Review & Confirmation** modal opens with a live **Source vs Existing** diff preview so you can selectively tick which items to overwrite (`Space`, `a`, `x`).
   - When `--clean` is ticked, a per-harness `[y/N]` Clean Confirmation modal appears before wiping target state.

### Screenshots

#### 1. Pick Source Harness, Target Harness(es) & Scope
![Select Source, Targets, and Scope](assets/screenshots/tui-harnesses.png)

#### 2. Tick Individual Items Across 5 Tabs
![Tick Individual Items to Sync](assets/screenshots/tui-items.png)

#### 3. Live Duplicate Badges (`[DUP]` / `[UPDATE]`)
![Tick Individual Items with Duplicate Badges](assets/screenshots/tui-items-duplicates.png)

#### 4. Instructions Tab (`CLAUDE.md` ↔ `AGENTS.md` / `GEMINI.md`)
![Instructions Tab](assets/screenshots/tui-instructions-tab.png)

#### 5. Project & Local Plugins Synced to `.agents/plugins/`
![Project Plugins Discovery](assets/screenshots/tui-project-plugins.png)

#### 6. Plugin Compatibility Filtering (`[-] [ignored]` Non-Tickable Rows)
![Plugin Compatibility Filtering](assets/screenshots/tui-plugins-compat.png)

#### 7. Review Ticked Items, Ignored Plugins & Duplicate Notices
![Review and Run Sync](assets/screenshots/tui-review.png)

#### 8. Interactive Duplicate Review & Confirmation Modal (All Categories + Diff Preview)
![Duplicate Review & Confirmation Modal](assets/screenshots/tui-duplicate-confirm.png)

#### 9. Selective Duplicate Apply Result
![Selective Duplicate Apply Result](assets/screenshots/tui-duplicate-result.png)

#### 10. CLI Interactive `[REVIEW DUPLICATES]` Prompt (`[y=all / n=skip all / i=inspect]`)
![CLI Interactive Duplicate Review](assets/screenshots/cli-duplicate-review.png)

#### 11. Per-Harness `[y/N]` Force-Clean Confirmation Modal
![Per-Harness Force-Clean Confirmation](assets/screenshots/tui-clean-confirm.png)

#### 12. Self-Update from Git (`harness-sync update`)
![Self-Update from Git](assets/screenshots/cli-update.png)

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

### Self-Update (`harness-sync update`)
Once installed, fetch and atomically replace `harness-sync` with the latest commit (or tagged release) directly from Git:
```bash
# Check whether a newer commit or release tag is available (read-only)
harness-sync update --check

# Update in-place from the repository default branch
harness-sync update

# Install the highest stable semver tag (e.g. vX.Y.Z) or a specific branch/tag
harness-sync update --latest-tag
harness-sync update --ref main --force
```
`harness-sync update` embeds the compiled Git commit SHA into `--version` (`harness-sync <version> (<sha>)`), queries `git ls-remote --symref`, skips rebuilding when the installed commit matches `--force`-free, clones shallowly into a temporary directory, compiles with `cargo build --release`, and atomically swaps the installed binary after running `--version` verification.

---

## Official Harness Paths & Minimum Version Requirements

All paths, formats, and minimum versions are verified against each harness's official documentation:

| Harness | Min Version | Official Docs | Global Paths | Project Paths | Format, Plugins & Key Rules |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`claude`** | **`>= 2.1.0`** | [Claude Code Docs](https://code.claude.com/docs/en/claude-directory) | Skills: `~/.claude/skills/`<br>Agents: `~/.claude/agents/**/*.md`<br>MCP: `~/.claude.json`<br>Plugins: `~/.claude/plugins/installed_plugins.json` + `cache/`<br>Instructions: `~/.claude/CLAUDE.md` | Skills: `.claude/skills/`<br>Agents: `.claude/agents/**/*.md`<br>MCP: `.mcp.json` (Local: `~/.claude.json` `projects[<dir>]`)<br>Plugins: `installed_plugins.json` (`project`/`local`), `.claude/settings(.local).json` (`enabledPlugins`), and `.claude/plugins/`<br>Instructions: `CLAUDE.md` (Local: `CLAUDE.local.md`) | JSON (`mcpServers`), `timeout` in **ms**, `${VAR}` / `${VAR:-default}` env expansion, skips `.trash/` & `synced/` (opt-in `--include-synced-skills`). Resolves project/local plugins across registry, `.claude/settings(.local).json`, marketplaces, cache, and `.claude/plugins/`; inspects `marketplaces/` metadata for `strict: false` LSP plugins. |
| **`agy`** | **`>= 1.5.0`** | [Antigravity Docs](https://antigravity.google/docs/customization-discovery) | Skills: `~/.gemini/config/skills/`<br>Agents: `~/.gemini/config/agents/<name>.md`<br>MCP: `~/.gemini/config/mcp_config.json`<br>Plugins: `~/.gemini/config/plugins/<name>/`<br>Instructions: `~/.gemini/config/AGENTS.md` *(reads `GEMINI.md` fallback)* | Skills: `.agents/skills/`<br>Agents: `.agents/agents/<name>.md`<br>MCP: `.agents/mcp_config.json`<br>Plugins: `.agents/plugins/<name>/`<br>Instructions: `AGENTS.md` *(reads `GEMINI.md` fallback)* | JSON (`mcpServers`), `serverUrl`, `timeoutSeconds` (**sec**), no legacy SSE (`--bridge-sse`). Cloned plugins emit native root `plugin.json`, flattened `skills/`, `agents/`, `mcp_config.json`, and `rules/AGENTS.md`. `doctor` warns when `AGENTS.md` > 24,000 bytes. |
| **`codex`** | **`>= 0.115.0`** | [Codex Docs](https://learn.chatgpt.com/docs/customization/overview) | Skills: `~/.agents/skills/` *(also reads `~/.codex/skills/` skipping `.system/`)*<br>Agents: `~/.codex/agents/<name>.toml`<br>MCP: `~/.codex/config.toml`<br>Plugins: `~/.codex/plugins/cache/` + `[plugins.*]`<br>Instructions: `~/.codex/AGENTS.md` *(fallback `AGENTS.override.md`)* | Skills: `.agents/skills/`<br>Agents: `.codex/agents/<name>.toml`<br>MCP: `.codex/config.toml`<br>Plugins: `.codex/plugins/` + `[plugins.*]`<br>Instructions: `AGENTS.md` *(fallback `AGENTS.override.md`)* | **TOML** edited losslessly (`toml_edit`, preserving comments, `[projects.*]`, and OpenAI built-in plugins). Cloned plugins emit both `plugin.json` & `.codex-plugin/plugin.json` and register `[plugins."<name>@harness-sync"] enabled = true`. Built-in `openai-bundled` / `openai-primary-runtime` skipped unless `--include-builtin-plugins`. |
| **`pi`** | **`>= 1.0.1`** | [Pi Docs](https://pi.dev) | Skills: `~/.pi/agent/skills/`<br>Agents: `~/.pi/agent/agents/<name>.md`<br>MCP: `~/.pi/agent/mcp.json`<br>Plugins: `~/.pi/agent/packages/<name>/` + `settings.json`<br>Instructions: `~/.pi/agent/AGENTS.md` | Skills: `.pi/skills/`<br>Agents: `.pi/agents/<name>.md`<br>MCP: `.pi/mcp.json`<br>Plugins: `.pi/packages/<name>/` + `.pi/settings.json`<br>Instructions: `AGENTS.md` | JSON (`mcpServers`), `timeout` in **sec**, `enabled: false`, server names `[A-Za-z0-9_-]`. Cloned plugins are staged as local Pi packages (`package.json` `"pi"` block) and registered in `settings.json` `"packages"` (preserving remote `npm:`/`git:` packages). |
| **`opencode`** | **V2: `>= 2.0.0`**<br>**V1: `>= 1.0.0`** | [OpenCode V2 Docs](https://opencode.ai/docs/migrate-v1/) | Skills: `~/.config/opencode/skills/`<br>Agents: `~/.config/opencode/agents/<name>.md`<br>MCP: `~/.config/opencode/opencode.json(c)`<br>Plugins: `~/.config/opencode/plugins/`<br>Instructions: `~/.config/opencode/AGENTS.md` | Skills: `.opencode/skills/`<br>Agents: `.opencode/agents/<name>.md`<br>MCP: `opencode.json(c)`<br>Plugins: `.opencode/plugins/`<br>Instructions: `AGENTS.md` | **JSON & JSONC** supported on read (both V1 and V2). **V2** writes `mcp.servers.<name>`, `disabled: true`, `timeout: { execution: <ms> }`, `{env:VAR}`. Copies native `.opencode/plugins/*.js\|ts` modules directly and clones declarative plugin bundles cleanly. |

---

## Safety & Smart Translation Guarantees

1. **Hub-and-Spoke Canonical IR**: Every harness reads into and writes from canonical representations (`CanonicalSkill`, `CanonicalAgent`, `CanonicalMcpServer`, `CanonicalPlugin`, `CanonicalInstruction`), enabling all **20 directed harness pairs** (`5 × 4`) plus multi-target fan-out (`--to agy,codex,pi,opencode`).
2. **Duplicate Detection & Mandatory Confirmation Across All Categories**:
   - Inspects target skills, agents, MCP servers, plugins, and instructions before syncing.
   - When unmanaged target items exist (or managed items differ in TUI), **`harness-sync` requires explicit confirmation before overwriting**: the CLI shows `[REVIEW DUPLICATES]` with `[y=all / n=skip all / i=inspect per-item]` (safely defaulting to skip on EOF unless `--force`), and the TUI opens the `DuplicateConfirm` modal with a live Source vs Existing diff preview.
   - `status --json` reports unmanaged collisions as `conflict_native` and incompatible plugins as `unsupported`.
3. **Plugin Compatibility Filtering (LSP Plugins, Hooks/UI, Harness Extensions)**:
   - Detects LSP plugins (`.lsp.json`, `lsp.json`, manifest `lspServers`, and Claude `strict: false` `marketplace.json` language-server definitions), hooks/UI-only plugins, OpenCode-only `.js`/`.ts` plugins, and Pi-only extensions.
   - Automatically ignores incompatible plugins on unsupported targets (`! skipped` in CLI with clear reason, `[-] [ignored]` non-tickable in the TUI `Plugins` tab). For example, Claude LSP plugins are ignored when targeting `agy`, `codex`, `pi`, or `opencode` (where OpenCode configures built-in LSP natively in `opencode.json`), while OpenCode `.js`/`.ts` plugins are ignored on `agy`/`codex` but synced to `opencode`.
4. **Official Version Checking**:
   - Run `harness-sync versions` to audit installed binaries against official minimum versions.
   - During `sync`, if an installed binary is **outdated** (e.g., `opencode 1.4.1 < 2.0.0` when targeting V2 schema), `harness-sync` blocks the incompatible write and prints exact upgrade/schema remediation (`--opencode-schema v1`, `--opencode-schema auto`, or `--skip-version-check`).
   - Missing binaries emit a warning by default, or fail when `--strict-version` is set.
5. **Shared-Path & Symlink Protection**: When source and target share the same directory or file (e.g. `agy <-> codex` project scope both use `.agents/skills/` and `AGENTS.md`, or symlinked instruction files), `harness-sync` detects identical canonical paths and skips destructive writes automatically.
6. **Lossless Config Merging**:
   - **Codex `config.toml`**: Edited via `toml_edit` so all comments, `[projects.*]`, `[plugins.*]`, and native `[mcp_servers.*]` tables remain intact.
   - **OpenCode `opencode.jsonc`**: Parses JSONC comments and trailing commas cleanly while preserving `model`, `provider`, `$schema`, and native MCP servers.
   - **Non-Destructive Ownership & Safe `--prune`**: Tracks managed items per `(target_harness, target_root)` in `~/.local/state/harness-sync/` (override via `HARNESS_SYNC_STATE_DIR`, zero clutter in git repos). Native items require confirmation before overwrite unless `--force` is passed.
   - **Clean-Slate Sync (`--clean` / `--force-clean`)**: Optionally force-remove all existing target configs (skills, agents, MCP server entries, plugins, and instructions for the selected categories/scopes — including unmanaged/native items) before syncing, with a detailed per-harness `[y/N]` confirmation notice before running each target harness (pass `-y` / `--yes` to auto-confirm in scripts). Shared config files (`~/.claude.json`, `~/.codex/config.toml`, `opencode.json(c)`) only clear their MCP entries while preserving unrelated settings, and shared directories/files (like `.agents/skills/` or shared `AGENTS.md`) are protected.
7. **Cross-Harness Env & Transport Translation**:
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

# Filter categories (skills, agents, mcp, plugins, instructions), prune removed managed items, bridge legacy SSE
harness-sync --from claude --to agy,codex --only skills,mcp,plugins,instructions --prune --bridge-sse

# Sync ONLY instruction files (`CLAUDE.md` <-> `AGENTS.md` / `GEMINI.md` / `CLAUDE.local.md`)
# Aliases accepted: `instructions`, `rules`, `agents-md`, `claude-md`
harness-sync --from claude --to agy,codex,pi,opencode --only instructions
harness-sync --from codex --to claude --only rules --scope local -p /path/to/repo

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

# Self-update harness-sync from Git
harness-sync update --check
harness-sync update
harness-sync update --latest-tag
```

---

## Development & Testing

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## CI, Branching & Releases

- **Continuous Integration ([`.github/workflows/ci.yml`](.github/workflows/ci.yml))**:
  Runs free GitHub Actions checks targeting `main` without competing for macOS runners:
  - `lint` (`ubuntu-latest`): `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `python3 scripts/version_bump.py --self-test` on pushes and PRs.
  - `test-linux` (`ubuntu-latest`): full unit and E2E test suite (`cargo test --locked --all-targets`) on pushes and PRs.
  - `test-macos` (`macos-latest`): full unit and E2E test suite (`cargo test --locked --all-targets`) on pull requests (while pushes to `main` verify and build macOS once inside `release.yml`).
- **Automated Releases & Hotfixes ([`.github/workflows/release.yml`](.github/workflows/release.yml))**:
  Merging a PR into `main` automatically resolves the baseline version as `max(Cargo.toml version, highest stable semver Git tag)` and detects the source branch (or PR label) via [`scripts/version_bump.py`](scripts/version_bump.py):
  - **Minor release (`1.x.0`)**: merge a PR from `release` or `release/*` (or apply label `release`). Bumps `0.1.0 -> 1.0.0`, then `1.0.0 -> 1.1.0`, `1.1.2 -> 1.2.0`, etc. (or uses an explicit `X.Y.0` suffix like `release/initial-1.0.0`).
  - **Hotfix patch (`1.x.y`)**: merge a PR from `hotfix` or `hotfix/*` (or apply label `hotfix`). Bumps `1.1.0 -> 1.1.1`, `1.1.1 -> 1.1.2`, etc. (or uses an explicit `X.Y.Z` suffix).
  - **Major release (`X.0.0`)**: apply PR label `major` or run **Actions → Release → Run workflow** (`workflow_dispatch`) with `bump` (`release` / `hotfix` / `major`), optional `version`, and `dry_run`.
- **Published Artifacts & Self-Update**:
  Every release runs single-pass verification & release builds on Linux (`ubuntu-latest`) and macOS (`macos-latest`, building both `aarch64-apple-darwin` and `x86_64-apple-darwin`), pushes an annotated Git tag `vX.Y.Z` on the verified `main` commit once all tests & builds pass (respecting `main` branch PR rules without direct branch pushes), injects the release version into `--version` at build time (`HARNESS_SYNC_RELEASE_VERSION` / `git tag --points-at HEAD`), and publishes a GitHub Release with tarballs + `SHA256SUMS.txt`. You can upgrade any installed CLI via `harness-sync update` or `harness-sync update --latest-tag`.

## License

MIT
