use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::adapters::HarnessCleanPlan;
use crate::cli::{AgentLayout, Category, Scope, SelectedItems, SyncOptions};
use crate::model::{Harness, OpenCodeSchema};
use crate::output::format_sync_report;
use crate::paths::PathOverrides;
use crate::sync::{
    discover_source_inventory, preview_clean_plans, preview_duplicate_items,
    record_confirmed_overwrite, run_sync_with_callbacks, DiscoveredSourceItem, DuplicateItem,
    ScopeOverwriteMap,
};
use crate::versions::{probe_harness_version, VersionCheckResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Harnesses,
    Items,
    Options,
    Review,
    CleanConfirm,
    DuplicateConfirm,
    Result,
}

impl Screen {
    pub fn step_index(self) -> Option<usize> {
        match self {
            Screen::Harnesses => Some(0),
            Screen::Items => Some(1),
            Screen::Options => Some(2),
            Screen::Review => Some(3),
            Screen::CleanConfirm | Screen::DuplicateConfirm | Screen::Result => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessFocus {
    Source,
    Targets,
    Scope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemTab {
    Skills,
    Agents,
    Mcp,
    Plugins,
    Instructions,
}

impl ItemTab {
    pub const ALL: [ItemTab; 5] = [
        ItemTab::Skills,
        ItemTab::Agents,
        ItemTab::Mcp,
        ItemTab::Plugins,
        ItemTab::Instructions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ItemTab::Skills => "Skills",
            ItemTab::Agents => "Agents",
            ItemTab::Mcp => "MCP Servers",
            ItemTab::Plugins => "Plugins",
            ItemTab::Instructions => "Instructions",
        }
    }

    pub fn next(self) -> Self {
        match self {
            ItemTab::Skills => ItemTab::Agents,
            ItemTab::Agents => ItemTab::Mcp,
            ItemTab::Mcp => ItemTab::Plugins,
            ItemTab::Plugins => ItemTab::Instructions,
            ItemTab::Instructions => ItemTab::Skills,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            ItemTab::Skills => ItemTab::Instructions,
            ItemTab::Agents => ItemTab::Skills,
            ItemTab::Mcp => ItemTab::Agents,
            ItemTab::Plugins => ItemTab::Mcp,
            ItemTab::Instructions => ItemTab::Plugins,
        }
    }
}

pub const ALL_SCOPES: [Scope; 4] = [Scope::Global, Scope::Project, Scope::Local, Scope::All];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckItem {
    pub name: String,
    pub detail: String,
    pub checked: bool,
    pub selectable: bool,
    pub unsupported_reason: Option<String>,
    pub duplicate_badge: Option<String>,
    pub has_conflict: bool,
}

#[derive(Debug, Clone)]
pub struct DuplicateConfirmEntry {
    pub item: DuplicateItem,
    pub approve_overwrite: bool,
}

#[derive(Debug, Clone)]
pub struct OptionRow {
    pub label: &'static str,
    pub description: &'static str,
    pub checked: Option<bool>,
    pub value_badge: Option<String>,
}

pub const OPTION_ROW_COUNT: usize = 14;

pub struct App {
    pub screen: Screen,
    pub harness_focus: HarnessFocus,
    pub source: Harness,
    pub source_cursor: usize,
    pub targets: BTreeSet<Harness>,
    pub target_cursor: usize,
    pub scope: Scope,
    pub scope_cursor: usize,
    pub project_dir_input: String,
    pub editing_project_dir: bool,
    pub versions: Vec<VersionCheckResult>,

    pub item_tab: ItemTab,
    pub item_cursor: usize,
    pub search_query: String,
    pub searching: bool,
    pub skills: Vec<CheckItem>,
    pub agents: Vec<CheckItem>,
    pub mcp: Vec<CheckItem>,
    pub plugins: Vec<CheckItem>,
    pub instructions: Vec<CheckItem>,
    pub inventory_root: PathBuf,
    pub inventory_warnings: Vec<String>,
    pub home_local_mcp_hint: Option<String>,
    pub incompatible_plugins_count: usize,
    pub duplicate_conflict_count: usize,
    pub inventory_error: Option<String>,
    pub inventory_dirty: bool,
    initial_categories: BTreeSet<Category>,
    has_loaded_once: bool,

    pub options_cursor: usize,
    pub dry_run: bool,
    pub clean: bool,
    pub prune: bool,
    pub force: bool,
    pub include_local_mcp: bool,
    pub include_disabled_plugins: bool,
    pub include_builtin_plugins: bool,
    pub include_commands: bool,
    pub include_synced_skills: bool,
    pub bridge_sse: bool,
    pub expand_env: bool,
    pub map_tools: bool,
    pub also_cli_skills: bool,
    pub skip_version_check: bool,
    pub strict_version: bool,
    pub raw_skills: bool,
    pub agent_layout: AgentLayout,
    pub opencode_schema: OpenCodeSchema,

    pub overrides: PathOverrides,
    pub clean_plans: Vec<HarnessCleanPlan>,
    pub clean_plan_index: usize,
    pub clean_decisions: BTreeMap<Harness, bool>,
    pub duplicate_entries: Vec<DuplicateConfirmEntry>,
    pub duplicate_cursor: usize,

    pub result_text: String,
    pub result_title: String,
    pub result_is_error: bool,
    pub result_scroll: u16,
    pub status_message: Option<String>,
    pub should_quit: bool,
}

impl App {
    pub fn new(initial_opts: SyncOptions, overrides: PathOverrides) -> Self {
        let versions: Vec<VersionCheckResult> = Harness::ALL
            .iter()
            .map(|&h| probe_harness_version(h, initial_opts.opencode_schema))
            .collect();

        let source = initial_opts.from;
        let source_cursor = Harness::ALL.iter().position(|&h| h == source).unwrap_or(0);

        let mut targets: BTreeSet<Harness> = initial_opts
            .to
            .iter()
            .copied()
            .filter(|&h| h != source)
            .collect();
        if targets.is_empty() {
            let fallback = if source == Harness::Agy {
                Harness::Claude
            } else {
                Harness::Agy
            };
            targets.insert(fallback);
        }

        let scope = initial_opts.scope;
        let scope_cursor = ALL_SCOPES.iter().position(|&s| s == scope).unwrap_or(0);

        let project_dir_input = initial_opts
            .project_dir
            .as_ref()
            .and_then(|p| {
                if p.as_os_str() == "." {
                    None
                } else {
                    Some(p.to_string_lossy().to_string())
                }
            })
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| ".".to_string())
            });

        let initial_categories: BTreeSet<Category> =
            initial_opts.categories.iter().copied().collect();

        let mut app = Self {
            screen: Screen::Harnesses,
            harness_focus: HarnessFocus::Source,
            source,
            source_cursor,
            targets,
            target_cursor: 0,
            scope,
            scope_cursor,
            project_dir_input,
            editing_project_dir: false,
            versions,
            item_tab: ItemTab::Skills,
            item_cursor: 0,
            search_query: String::new(),
            searching: false,
            skills: Vec::new(),
            agents: Vec::new(),
            mcp: Vec::new(),
            plugins: Vec::new(),
            instructions: Vec::new(),
            inventory_root: PathBuf::new(),
            inventory_warnings: Vec::new(),
            home_local_mcp_hint: None,
            incompatible_plugins_count: 0,
            duplicate_conflict_count: 0,
            inventory_error: None,
            inventory_dirty: true,
            initial_categories,
            has_loaded_once: false,
            options_cursor: 0,
            dry_run: initial_opts.dry_run,
            clean: initial_opts.clean,
            prune: initial_opts.prune,
            force: initial_opts.force,
            include_local_mcp: initial_opts.include_local_mcp,
            include_disabled_plugins: initial_opts.include_disabled_plugins,
            include_builtin_plugins: initial_opts.include_builtin_plugins,
            include_commands: initial_opts.include_commands,
            include_synced_skills: initial_opts.include_synced_skills,
            bridge_sse: initial_opts.bridge_sse,
            expand_env: initial_opts.expand_env,
            map_tools: initial_opts.map_tools,
            also_cli_skills: initial_opts.also_cli_skills,
            skip_version_check: initial_opts.skip_version_check,
            strict_version: initial_opts.strict_version,
            raw_skills: initial_opts.raw_skills,
            agent_layout: initial_opts.agent_layout,
            opencode_schema: initial_opts.opencode_schema,
            overrides,
            clean_plans: Vec::new(),
            clean_plan_index: 0,
            clean_decisions: BTreeMap::new(),
            duplicate_entries: Vec::new(),
            duplicate_cursor: 0,
            result_text: String::new(),
            result_title: String::new(),
            result_is_error: false,
            result_scroll: 0,
            status_message: None,
            should_quit: false,
        };
        app.reload_inventory();
        app
    }

    pub fn candidate_targets(&self) -> Vec<Harness> {
        Harness::ALL
            .iter()
            .copied()
            .filter(|&h| h != self.source)
            .collect()
    }

    pub fn version_for(&self, harness: Harness) -> Option<&VersionCheckResult> {
        self.versions.iter().find(|v| v.harness == harness)
    }

    pub fn items_for_tab(&self, tab: ItemTab) -> &[CheckItem] {
        match tab {
            ItemTab::Skills => &self.skills,
            ItemTab::Agents => &self.agents,
            ItemTab::Mcp => &self.mcp,
            ItemTab::Plugins => &self.plugins,
            ItemTab::Instructions => &self.instructions,
        }
    }

    pub fn items_for_tab_mut(&mut self, tab: ItemTab) -> &mut Vec<CheckItem> {
        match tab {
            ItemTab::Skills => &mut self.skills,
            ItemTab::Agents => &mut self.agents,
            ItemTab::Mcp => &mut self.mcp,
            ItemTab::Plugins => &mut self.plugins,
            ItemTab::Instructions => &mut self.instructions,
        }
    }

    pub fn checked_counts(&self, tab: ItemTab) -> (usize, usize) {
        let items = self.items_for_tab(tab);
        let ticked = items.iter().filter(|i| i.checked && i.selectable).count();
        (ticked, items.len())
    }

    pub fn total_ticked_items(&self) -> usize {
        ItemTab::ALL.iter().map(|&t| self.checked_counts(t).0).sum()
    }

    pub fn visible_item_indices(&self) -> Vec<usize> {
        let items = self.items_for_tab(self.item_tab);
        let q = self.search_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            (0..items.len()).collect()
        } else {
            items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.name.to_ascii_lowercase().contains(&q)
                        || item.detail.to_ascii_lowercase().contains(&q)
                })
                .map(|(idx, _)| idx)
                .collect()
        }
    }

    pub fn option_rows(&self) -> Vec<OptionRow> {
        vec![
            OptionRow {
                label: "Dry Run (--dry-run)",
                description: "Preview planned sync actions without modifying any files",
                checked: Some(self.dry_run),
                value_badge: None,
            },
            OptionRow {
                label: "Force-Clean Before Sync (--clean)",
                description:
                    "Wipe existing target configs before syncing (prompts [y/N] per harness)",
                checked: Some(self.clean),
                value_badge: None,
            },
            OptionRow {
                label: "Prune Removed Items (--prune)",
                description: "Delete previously synced managed items not in your ticked selection",
                checked: Some(self.prune),
                value_badge: None,
            },
            OptionRow {
                label: "Force Overwrite Native (--force)",
                description: "Overwrite unmanaged target items that collide by name",
                checked: Some(self.force),
                value_badge: None,
            },
            OptionRow {
                label: "Include Claude Local MCP (--include-local-mcp)",
                description:
                    "Global: include ~/.claude.json projects[$HOME] MCPs (Project/Local always do)",
                checked: Some(self.include_local_mcp),
                value_badge: None,
            },
            OptionRow {
                label: "Include Disabled Plugins (--include-disabled-plugins)",
                description: "Clone installed plugins that are currently disabled in source",
                checked: Some(self.include_disabled_plugins),
                value_badge: None,
            },
            OptionRow {
                label: "Include Built-in Plugins (--include-builtin-plugins)",
                description:
                    "Include Codex built-in runtime plugins (openai-bundled / primary-runtime)",
                checked: Some(self.include_builtin_plugins),
                value_badge: None,
            },
            OptionRow {
                label: "Include Legacy Commands (--include-commands)",
                description: "Convert legacy commands/*.md or prompts/*.md into skills",
                checked: Some(self.include_commands),
                value_badge: None,
            },
            OptionRow {
                label: "Bridge Legacy SSE MCPs (--bridge-sse)",
                description:
                    "Wrap legacy SSE servers via `npx -y mcp-remote` for non-SSE harnesses",
                checked: Some(self.bridge_sse),
                value_badge: None,
            },
            OptionRow {
                label: "Expand Env Vars (--expand-env)",
                description: "Expand ${VAR} / ${VAR:-default} placeholders in MCP configs",
                checked: Some(self.expand_env),
                value_badge: None,
            },
            OptionRow {
                label: "Map Agent Tools (--map-tools)",
                description:
                    "Translate agent tool names (for AGY, omitted by default to prevent hangs)",
                checked: Some(self.map_tools),
                value_badge: None,
            },
            OptionRow {
                label: "Mirror AGY CLI Skills (--also-cli-skills)",
                description: "Also copy global skills into ~/.gemini/antigravity-cli/skills/",
                checked: Some(self.also_cli_skills),
                value_badge: None,
            },
            OptionRow {
                label: "Skip Version Check (--skip-version-check)",
                description: "Bypass minimum official harness version enforcement",
                checked: Some(self.skip_version_check),
                value_badge: None,
            },
            OptionRow {
                label: "OpenCode Schema (--opencode-schema)",
                description:
                    "Target OpenCode config schema: v2 (>=2.0), auto (detect), or v1 (1.x)",
                checked: None,
                value_badge: Some(self.opencode_schema.to_string()),
            },
        ]
    }

    pub fn reload_inventory(&mut self) {
        let opts = self.build_sync_options(true);
        match discover_source_inventory(&opts, &self.overrides) {
            Ok(inv) => {
                let first_load = !self.has_loaded_once;
                self.inventory_root = inv.source_root;
                self.inventory_warnings = inv.warnings;
                self.home_local_mcp_hint = inv.home_local_mcp_hint;
                self.incompatible_plugins_count = inv.incompatible_plugins_count;
                self.duplicate_conflict_count = inv.duplicate_conflict_count;
                self.inventory_error = None;

                let default_skills =
                    !first_load || self.initial_categories.contains(&Category::Skills);
                let default_agents =
                    !first_load || self.initial_categories.contains(&Category::Agents);
                let default_mcp = !first_load || self.initial_categories.contains(&Category::Mcp);
                let default_plugins =
                    !first_load || self.initial_categories.contains(&Category::Plugins);
                let default_instructions =
                    !first_load || self.initial_categories.contains(&Category::Instructions);

                self.skills = merge_check_items(&self.skills, inv.skills, default_skills);
                self.agents = merge_check_items(&self.agents, inv.agents, default_agents);
                self.mcp = merge_check_items(&self.mcp, inv.mcp, default_mcp);
                self.plugins = merge_check_items(&self.plugins, inv.plugins, default_plugins);
                self.instructions =
                    merge_check_items(&self.instructions, inv.instructions, default_instructions);
                self.has_loaded_once = true;
                self.inventory_dirty = false;
                self.clamp_item_cursor();
            }
            Err(e) => {
                self.inventory_error = Some(e.to_string());
                self.skills.clear();
                self.agents.clear();
                self.mcp.clear();
                self.plugins.clear();
                self.instructions.clear();
                self.incompatible_plugins_count = 0;
                self.duplicate_conflict_count = 0;
                self.inventory_dirty = false;
                self.item_cursor = 0;
            }
        }
    }

    fn clamp_item_cursor(&mut self) {
        let len = self.visible_item_indices().len();
        if len == 0 {
            self.item_cursor = 0;
        } else if self.item_cursor >= len {
            self.item_cursor = len - 1;
        }
    }

    pub fn build_sync_options(&self, force_dry_run: bool) -> SyncOptions {
        let to: Vec<Harness> = self.targets.iter().copied().collect();
        let project_dir = match self.scope {
            Scope::Global => None,
            Scope::Project | Scope::Local | Scope::All => {
                let trimmed = self.project_dir_input.trim();
                if trimmed.is_empty() {
                    Some(PathBuf::from("."))
                } else {
                    Some(PathBuf::from(trimmed))
                }
            }
        };

        let selected_set = |items: &[CheckItem]| -> BTreeSet<String> {
            items
                .iter()
                .filter(|i| i.checked && i.selectable)
                .map(|i| i.name.clone())
                .collect()
        };

        let categories = vec![
            Category::Skills,
            Category::Agents,
            Category::Mcp,
            Category::Plugins,
            Category::Instructions,
        ];

        SyncOptions {
            from: self.source,
            to,
            scope: self.scope,
            project_dir,
            categories,
            selected_items: SelectedItems {
                skills: Some(selected_set(&self.skills)),
                agents: Some(selected_set(&self.agents)),
                mcp: Some(selected_set(&self.mcp)),
                plugins: Some(selected_set(&self.plugins)),
                instructions: Some(selected_set(&self.instructions)),
            },
            opencode_schema: self.opencode_schema,
            skip_version_check: self.skip_version_check,
            strict_version: self.strict_version,
            dry_run: force_dry_run || self.dry_run,
            force: self.force,
            prune: self.prune,
            clean: self.clean,
            yes: false,
            include_local_mcp: self.include_local_mcp || self.scope == Scope::Local,
            include_commands: self.include_commands,
            include_synced_skills: self.include_synced_skills,
            include_disabled_plugins: self.include_disabled_plugins,
            include_builtin_plugins: self.include_builtin_plugins,
            also_cli_skills: self.also_cli_skills,
            agent_layout: self.agent_layout,
            map_tools: self.map_tools,
            bridge_sse: self.bridge_sse,
            expand_env: self.expand_env,
            raw_skills: self.raw_skills,
            json: false,
            verbose: true,
            quiet: false,
            claude_home: self.overrides.claude_home.clone(),
            claude_json: self.overrides.claude_json.clone(),
            agy_global_dir: self.overrides.agy_global_dir.clone(),
            agy_cli_dir: self.overrides.agy_cli_dir.clone(),
            codex_home: self.overrides.codex_home.clone(),
            codex_skills_dir: self.overrides.codex_skills_dir.clone(),
            pi_agent_dir: self.overrides.pi_agent_dir.clone(),
            opencode_config_dir: self.overrides.opencode_config_dir.clone(),
            state_dir: self.overrides.state_dir.clone(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        self.status_message = None;

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        // Inline text input modes
        if self.editing_project_dir {
            self.handle_project_dir_input(key);
            return;
        }
        if self.searching {
            self.handle_search_input(key);
            return;
        }

        // Global quit (on non-confirm screens)
        if key.code == KeyCode::Char('q')
            && !matches!(self.screen, Screen::CleanConfirm | Screen::DuplicateConfirm)
        {
            self.should_quit = true;
            return;
        }

        // Direct step jumping 1..4 on wizard screens
        if matches!(
            self.screen,
            Screen::Harnesses | Screen::Items | Screen::Options | Screen::Review
        ) {
            match key.code {
                KeyCode::Char('1') => {
                    self.screen = Screen::Harnesses;
                    return;
                }
                KeyCode::Char('2') => {
                    self.enter_items_screen();
                    return;
                }
                KeyCode::Char('3') => {
                    self.screen = Screen::Options;
                    return;
                }
                KeyCode::Char('4') => {
                    if self.inventory_dirty {
                        self.reload_inventory();
                    }
                    self.screen = Screen::Review;
                    return;
                }
                _ => {}
            }
        }

        match self.screen {
            Screen::Harnesses => self.handle_harnesses_key(key),
            Screen::Items => self.handle_items_key(key),
            Screen::Options => self.handle_options_key(key),
            Screen::Review => self.handle_review_key(key),
            Screen::CleanConfirm => self.handle_clean_confirm_key(key),
            Screen::DuplicateConfirm => self.handle_duplicate_confirm_key(key),
            Screen::Result => self.handle_result_key(key),
        }
    }

    fn enter_items_screen(&mut self) {
        if self.inventory_dirty {
            self.reload_inventory();
        }
        self.screen = Screen::Items;
        self.clamp_item_cursor();
    }

    fn handle_project_dir_input(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.editing_project_dir = false;
                self.inventory_dirty = true;
                if self.scope != Scope::Global {
                    self.reload_inventory();
                }
                self.status_message = Some(format!("Workspace path: {}", self.project_dir_input));
            }
            KeyCode::Esc => {
                self.editing_project_dir = false;
            }
            KeyCode::Backspace => {
                self.project_dir_input.pop();
            }
            KeyCode::Char(c) => {
                self.project_dir_input.push(c);
            }
            _ => {}
        }
    }

    fn handle_search_input(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.searching = false;
                self.clamp_item_cursor();
            }
            KeyCode::Esc => {
                self.searching = false;
                self.search_query.clear();
                self.clamp_item_cursor();
            }
            KeyCode::Backspace => {
                self.search_query.pop();
                self.item_cursor = 0;
            }
            KeyCode::Char(c) => {
                self.search_query.push(c);
                self.item_cursor = 0;
            }
            _ => {}
        }
    }

    fn handle_harnesses_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.harness_focus = match self.harness_focus {
                    HarnessFocus::Source => HarnessFocus::Targets,
                    HarnessFocus::Targets => HarnessFocus::Scope,
                    HarnessFocus::Scope => HarnessFocus::Source,
                };
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.harness_focus = match self.harness_focus {
                    HarnessFocus::Source => HarnessFocus::Scope,
                    HarnessFocus::Targets => HarnessFocus::Source,
                    HarnessFocus::Scope => HarnessFocus::Targets,
                };
            }
            KeyCode::Up | KeyCode::Char('k') => match self.harness_focus {
                HarnessFocus::Source => {
                    self.source_cursor = self.source_cursor.saturating_sub(1);
                }
                HarnessFocus::Targets => {
                    self.target_cursor = self.target_cursor.saturating_sub(1);
                }
                HarnessFocus::Scope => {
                    self.scope_cursor = self.scope_cursor.saturating_sub(1);
                }
            },
            KeyCode::Down | KeyCode::Char('j') => match self.harness_focus {
                HarnessFocus::Source => {
                    if self.source_cursor + 1 < Harness::ALL.len() {
                        self.source_cursor += 1;
                    }
                }
                HarnessFocus::Targets => {
                    let max = self.candidate_targets().len();
                    if self.target_cursor + 1 < max {
                        self.target_cursor += 1;
                    }
                }
                HarnessFocus::Scope => {
                    if self.scope_cursor + 1 < ALL_SCOPES.len() {
                        self.scope_cursor += 1;
                    }
                }
            },
            KeyCode::Char(' ') => match self.harness_focus {
                HarnessFocus::Source => {
                    let chosen = Harness::ALL[self.source_cursor];
                    if chosen != self.source {
                        self.source = chosen;
                        self.targets.remove(&chosen);
                        self.target_cursor = 0;
                        // Reset previously loaded items when source harness changes
                        self.skills.clear();
                        self.agents.clear();
                        self.mcp.clear();
                        self.plugins.clear();
                        self.instructions.clear();
                        self.has_loaded_once = false;
                        self.inventory_dirty = true;
                        self.reload_inventory();
                    }
                }
                HarnessFocus::Targets => {
                    let cands = self.candidate_targets();
                    if let Some(&h) = cands.get(self.target_cursor) {
                        if !self.targets.remove(&h) {
                            self.targets.insert(h);
                        }
                        self.inventory_dirty = true;
                        self.reload_inventory();
                    }
                }
                HarnessFocus::Scope => {
                    let chosen = ALL_SCOPES[self.scope_cursor];
                    if chosen != self.scope {
                        self.scope = chosen;
                        self.inventory_dirty = true;
                        self.reload_inventory();
                    }
                }
            },
            KeyCode::Char('a') if self.harness_focus == HarnessFocus::Targets => {
                for h in self.candidate_targets() {
                    self.targets.insert(h);
                }
                self.inventory_dirty = true;
                self.reload_inventory();
            }
            KeyCode::Char('x') if self.harness_focus == HarnessFocus::Targets => {
                self.targets.clear();
                self.inventory_dirty = true;
                self.reload_inventory();
            }
            KeyCode::Char('e') if self.harness_focus == HarnessFocus::Scope => {
                self.editing_project_dir = true;
            }
            KeyCode::Enter => {
                self.enter_items_screen();
            }
            _ => {}
        }
    }

    fn handle_items_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.item_tab = self.item_tab.next();
                self.item_cursor = 0;
                self.clamp_item_cursor();
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.item_tab = self.item_tab.prev();
                self.item_cursor = 0;
                self.clamp_item_cursor();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.item_cursor = self.item_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.visible_item_indices().len();
                if len > 0 && self.item_cursor + 1 < len {
                    self.item_cursor += 1;
                }
            }
            KeyCode::Char(' ') => {
                let vis = self.visible_item_indices();
                if let Some(&real_idx) = vis.get(self.item_cursor) {
                    let tab = self.item_tab;
                    let mut blocked_msg = None;
                    if let Some(item) = self.items_for_tab_mut(tab).get_mut(real_idx) {
                        if !item.selectable {
                            let reason = item.unsupported_reason.clone().unwrap_or_else(|| {
                                "incompatible with selected target harness(es)".to_string()
                            });
                            blocked_msg =
                                Some(format!("Ignored (cannot tick '{}'): {reason}", item.name));
                        } else {
                            item.checked = !item.checked;
                        }
                    }
                    if let Some(msg) = blocked_msg {
                        self.status_message = Some(msg);
                    }
                }
            }
            KeyCode::Char('a') => {
                let vis = self.visible_item_indices();
                let tab = self.item_tab;
                let items = self.items_for_tab_mut(tab);
                for idx in vis {
                    if let Some(it) = items.get_mut(idx) {
                        if it.selectable {
                            it.checked = true;
                        }
                    }
                }
            }
            KeyCode::Char('x') | KeyCode::Char('n') => {
                let vis = self.visible_item_indices();
                let tab = self.item_tab;
                let items = self.items_for_tab_mut(tab);
                for idx in vis {
                    if let Some(it) = items.get_mut(idx) {
                        it.checked = false;
                    }
                }
            }
            KeyCode::Char('A') => {
                for tab in ItemTab::ALL {
                    for it in self.items_for_tab_mut(tab) {
                        if it.selectable {
                            it.checked = true;
                        }
                    }
                }
                self.status_message =
                    Some("Selected all compatible items across all categories".to_string());
            }
            KeyCode::Char('/') => {
                self.searching = true;
            }
            KeyCode::Esc => {
                if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.clamp_item_cursor();
                } else {
                    self.screen = Screen::Harnesses;
                }
            }
            KeyCode::Char('L') => {
                self.include_local_mcp = !self.include_local_mcp;
                self.reload_inventory();
                self.status_message = Some(format!(
                    "--include-local-mcp {}",
                    if self.include_local_mcp { "ON" } else { "OFF" }
                ));
            }
            KeyCode::Char('D') => {
                self.include_disabled_plugins = !self.include_disabled_plugins;
                self.reload_inventory();
                self.status_message = Some(format!(
                    "--include-disabled-plugins {}",
                    if self.include_disabled_plugins {
                        "ON"
                    } else {
                        "OFF"
                    }
                ));
            }
            KeyCode::Char('R') => {
                self.reload_inventory();
                self.status_message = Some("Reloaded source items from disk".to_string());
            }
            KeyCode::Enter => {
                self.screen = Screen::Options;
            }
            _ => {}
        }
    }

    fn handle_options_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.options_cursor = self.options_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.options_cursor + 1 < OPTION_ROW_COUNT {
                    self.options_cursor += 1;
                }
            }
            KeyCode::Char(' ') => {
                self.toggle_current_option();
            }
            KeyCode::Esc | KeyCode::Backspace => {
                self.enter_items_screen();
            }
            KeyCode::Enter => {
                if self.inventory_dirty {
                    self.reload_inventory();
                }
                self.screen = Screen::Review;
            }
            _ => {}
        }
    }

    fn toggle_current_option(&mut self) {
        match self.options_cursor {
            0 => self.dry_run = !self.dry_run,
            1 => self.clean = !self.clean,
            2 => self.prune = !self.prune,
            3 => self.force = !self.force,
            4 => {
                self.include_local_mcp = !self.include_local_mcp;
                self.inventory_dirty = true;
            }
            5 => {
                self.include_disabled_plugins = !self.include_disabled_plugins;
                self.inventory_dirty = true;
            }
            6 => {
                self.include_builtin_plugins = !self.include_builtin_plugins;
                self.inventory_dirty = true;
            }
            7 => {
                self.include_commands = !self.include_commands;
                self.inventory_dirty = true;
            }
            8 => self.bridge_sse = !self.bridge_sse,
            9 => self.expand_env = !self.expand_env,
            10 => self.map_tools = !self.map_tools,
            11 => self.also_cli_skills = !self.also_cli_skills,
            12 => self.skip_version_check = !self.skip_version_check,
            13 => {
                self.opencode_schema = match self.opencode_schema {
                    OpenCodeSchema::V2 => OpenCodeSchema::Auto,
                    OpenCodeSchema::Auto => OpenCodeSchema::V1,
                    OpenCodeSchema::V1 => OpenCodeSchema::V2,
                };
                // Refresh OpenCode version check badge for the newly selected schema
                if let Some(v) = self
                    .versions
                    .iter_mut()
                    .find(|v| v.harness == Harness::Opencode)
                {
                    *v = probe_harness_version(Harness::Opencode, self.opencode_schema);
                }
            }
            _ => {}
        }
    }

    fn handle_review_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter | KeyCode::Char('r') => {
                self.trigger_sync(false);
            }
            KeyCode::Char('d') => {
                self.trigger_sync(true);
            }
            KeyCode::Esc | KeyCode::Backspace => {
                self.screen = Screen::Options;
            }
            _ => {}
        }
    }

    pub fn trigger_sync(&mut self, force_dry_run: bool) {
        if self.targets.is_empty() {
            self.status_message =
                Some("Select at least one target harness in [1] Harnesses & Scope".to_string());
            return;
        }
        if self.inventory_dirty {
            self.reload_inventory();
        }
        let sync_opts = self.build_sync_options(force_dry_run);

        if sync_opts.clean && !sync_opts.dry_run {
            match preview_clean_plans(&sync_opts, &self.overrides) {
                Ok(plans) => {
                    self.clean_plans = plans;
                    self.clean_plan_index = 0;
                    self.clean_decisions.clear();
                    self.screen = Screen::CleanConfirm;
                }
                Err(e) => {
                    self.result_title = "SYNC FAILED (BEFORE CLEAN)".to_string();
                    self.result_text = format!("error: {e}");
                    self.result_is_error = true;
                    self.result_scroll = 0;
                    self.screen = Screen::Result;
                }
            }
            return;
        }

        if !sync_opts.dry_run && !sync_opts.force {
            match preview_duplicate_items(&sync_opts, &self.overrides, true) {
                Ok(dups) if !dups.is_empty() => {
                    self.duplicate_entries = dups
                        .into_iter()
                        .map(|item| DuplicateConfirmEntry {
                            item,
                            approve_overwrite: false,
                        })
                        .collect();
                    self.duplicate_cursor = 0;
                    self.screen = Screen::DuplicateConfirm;
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    self.result_title = "SYNC FAILED (DUPLICATE CHECK)".to_string();
                    self.result_text = format!("error: {e}");
                    self.result_is_error = true;
                    self.result_scroll = 0;
                    self.screen = Screen::Result;
                    return;
                }
            }
        }

        self.execute_sync_now(&sync_opts, BTreeMap::new(), ScopeOverwriteMap::new(), true);
    }

    fn handle_clean_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.record_clean_decision(true);
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Enter => {
                self.record_clean_decision(false);
            }
            KeyCode::Esc => {
                self.clean_plans.clear();
                self.clean_decisions.clear();
                self.clean_plan_index = 0;
                self.screen = Screen::Review;
                self.status_message = Some("Clean confirmation cancelled".to_string());
            }
            _ => {}
        }
    }

    fn record_clean_decision(&mut self, confirmed: bool) {
        if let Some(plan) = self.clean_plans.get(self.clean_plan_index) {
            self.clean_decisions.insert(plan.harness, confirmed);
        }
        self.clean_plan_index += 1;
        if self.clean_plan_index >= self.clean_plans.len() {
            let sync_opts = self.build_sync_options(false);
            let decisions = std::mem::take(&mut self.clean_decisions);
            self.clean_plans.clear();
            self.clean_plan_index = 0;
            self.execute_sync_now(&sync_opts, decisions, ScopeOverwriteMap::new(), false);
        }
    }

    fn handle_duplicate_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.duplicate_cursor = self.duplicate_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.duplicate_cursor + 1 < self.duplicate_entries.len() {
                    self.duplicate_cursor += 1;
                }
            }
            KeyCode::Char(' ') => {
                if let Some(entry) = self.duplicate_entries.get_mut(self.duplicate_cursor) {
                    entry.approve_overwrite = !entry.approve_overwrite;
                }
            }
            KeyCode::Char('a') => {
                for entry in &mut self.duplicate_entries {
                    entry.approve_overwrite = true;
                }
            }
            KeyCode::Char('x') | KeyCode::Char('n') => {
                for entry in &mut self.duplicate_entries {
                    entry.approve_overwrite = false;
                }
            }
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                let mut overwrites = ScopeOverwriteMap::new();
                for entry in &self.duplicate_entries {
                    if entry.approve_overwrite {
                        record_confirmed_overwrite(&mut overwrites, &entry.item);
                    }
                }
                self.duplicate_entries.clear();
                self.duplicate_cursor = 0;
                let sync_opts = self.build_sync_options(false);
                self.execute_sync_now(&sync_opts, BTreeMap::new(), overwrites, true);
            }
            KeyCode::Esc => {
                self.duplicate_entries.clear();
                self.duplicate_cursor = 0;
                self.screen = Screen::Review;
                self.status_message = Some("Duplicate overwrite review cancelled".to_string());
            }
            _ => {}
        }
    }

    fn execute_sync_now(
        &mut self,
        sync_opts: &SyncOptions,
        decisions: BTreeMap<Harness, bool>,
        overwrites: ScopeOverwriteMap,
        require_explicit_overwrite_confirm: bool,
    ) {
        match run_sync_with_callbacks(
            sync_opts,
            &self.overrides,
            require_explicit_overwrite_confirm,
            |plan| Ok(*decisions.get(&plan.harness).unwrap_or(&false)),
            |_dup_plan| Ok(overwrites.clone()),
        ) {
            Ok(report) => {
                self.result_title = if report.dry_run {
                    "DRY RUN PREVIEW COMPLETE".to_string()
                } else {
                    "SYNC COMPLETE".to_string()
                };
                self.result_text = format_sync_report(&report, false, true);
                self.result_is_error = false;
                self.result_scroll = 0;
                self.screen = Screen::Result;
                self.inventory_dirty = true;
            }
            Err(e) => {
                self.result_title = "SYNC ERROR".to_string();
                self.result_text = format!("error: {e}");
                self.result_is_error = true;
                self.result_scroll = 0;
                self.screen = Screen::Result;
            }
        }
    }

    fn handle_result_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.result_scroll = self.result_scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.result_scroll = self.result_scroll.saturating_add(1);
            }
            KeyCode::PageUp => {
                self.result_scroll = self.result_scroll.saturating_sub(10);
            }
            KeyCode::PageDown => {
                self.result_scroll = self.result_scroll.saturating_add(10);
            }
            KeyCode::Home => {
                self.result_scroll = 0;
            }
            KeyCode::End => {
                let total = self.result_text.lines().count() as u16;
                self.result_scroll = total.saturating_sub(5);
            }
            KeyCode::Enter | KeyCode::Char('b') => {
                self.inventory_dirty = true;
                self.screen = Screen::Review;
            }
            KeyCode::Esc => {
                self.should_quit = true;
            }
            _ => {}
        }
    }
}

fn merge_check_items(
    previous: &[CheckItem],
    discovered: Vec<DiscoveredSourceItem>,
    default_checked: bool,
) -> Vec<CheckItem> {
    let prev_map: BTreeMap<&str, (bool, bool)> = previous
        .iter()
        .map(|i| (i.name.as_str(), (i.checked, i.selectable)))
        .collect();
    discovered
        .into_iter()
        .map(|d| {
            let checked = if !d.selectable {
                false
            } else {
                match prev_map.get(d.name.as_str()) {
                    Some(&(prev_checked, true)) => prev_checked,
                    _ => default_checked,
                }
            };
            CheckItem {
                name: d.name,
                detail: d.detail,
                checked,
                selectable: d.selectable,
                unsupported_reason: d.unsupported_reason,
                duplicate_badge: d.duplicate_badge,
                has_conflict: d.has_conflict,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::cli::{CommonArgs, SyncFlags};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_test_env() -> (TempDir, PathOverrides, SyncOptions) {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let claude_home = home.join(".claude");
        let claude_json = home.join(".claude.json");
        let agy_global = home.join(".gemini/config");
        let codex_home = home.join(".codex");
        let codex_skills = home.join(".agents/skills");
        let state_dir = home.join("state");

        // Claude source: 2 skills + 1 MCP + 1 plugin
        for s in ["alpha-skill", "beta-skill"] {
            fs::create_dir_all(claude_home.join(format!("skills/{s}"))).unwrap();
            fs::write(
                claude_home.join(format!("skills/{s}/SKILL.md")),
                format!("---\nname: {s}\ndescription: Desc for {s}\n---\nBody\n"),
            )
            .unwrap();
        }
        fs::write(
            &claude_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "docs-mcp": { "type": "http", "url": "https://docs.example.com/mcp" }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // Pre-existing native skills in AGY and Codex (for --clean confirm test)
        fs::create_dir_all(agy_global.join("skills/old-agy")).unwrap();
        fs::write(
            agy_global.join("skills/old-agy/SKILL.md"),
            "---\nname: old-agy\ndescription: Old AGY\n---\nOld\n",
        )
        .unwrap();
        fs::create_dir_all(codex_skills.join("old-codex")).unwrap();
        fs::write(
            codex_skills.join("old-codex/SKILL.md"),
            "---\nname: old-codex\ndescription: Old Codex\n---\nOld\n",
        )
        .unwrap();

        let overrides = PathOverrides {
            home_dir: Some(home.clone()),
            claude_home: Some(claude_home),
            claude_json: Some(claude_json),
            agy_global_dir: Some(agy_global),
            agy_cli_dir: Some(home.join(".gemini/antigravity-cli")),
            codex_home: Some(codex_home),
            codex_skills_dir: Some(codex_skills),
            pi_agent_dir: Some(home.join(".pi/agent")),
            opencode_config_dir: Some(home.join(".config/opencode")),
            state_dir: Some(state_dir),
        };

        let opts = SyncOptions::from_args(
            &CommonArgs {
                from: Some(Harness::Claude),
                to: Some(vec![Harness::Agy, Harness::Codex]),
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags::default(),
        );

        (tmp, overrides, opts)
    }

    #[test]
    fn tui_item_ticking_search_filter_and_per_harness_clean_confirm_flow() {
        let (tmp, overrides, opts) = make_test_env();
        let mut app = App::new(opts, overrides);

        assert_eq!(app.screen, Screen::Harnesses);
        assert_eq!(app.skills.len(), 2);
        assert_eq!(app.mcp.len(), 1);

        // Jump to [2] Select Items, filter by "beta", untick beta-skill, clear search
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.screen, Screen::Items);
        app.handle_key(key(KeyCode::Char('/')));
        for c in "beta".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.visible_item_indices().len(), 1);
        app.handle_key(key(KeyCode::Char(' '))); // untick beta-skill
        app.handle_key(key(KeyCode::Esc)); // clear search filter
        assert!(app.skills[0].checked); // alpha-skill ticked
        assert!(!app.skills[1].checked); // beta-skill unticked

        // Go to [3] Options, enable --clean (row 1)
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.screen, Screen::Options);
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Char(' ')));
        assert!(app.clean);

        // Go to [4] Review, first run `d` Dry-Run preview
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.screen, Screen::Review);
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.screen, Screen::Result);
        assert!(app.result_text.contains("[DRY RUN]"));
        assert!(app.result_text.contains("alpha-skill"));
        assert!(!app.result_text.contains("beta-skill"));

        // Go back to Review (`b`), trigger real sync with `--clean` -> enters CleanConfirm!
        app.handle_key(key(KeyCode::Char('b')));
        assert_eq!(app.screen, Screen::Review);
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.screen, Screen::CleanConfirm);
        assert_eq!(app.clean_plans.len(), 2);

        // Decline AGY (`n`), confirm Codex (`y`)!
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.screen, Screen::CleanConfirm);
        assert_eq!(app.clean_plan_index, 1);
        app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(app.screen, Screen::Result);
        assert!(!app.result_is_error);
        assert!(app.result_text.contains("[CANCELLED]"));

        // Verify disk: AGY untouched (old-agy preserved, alpha-skill NOT synced)
        assert!(tmp
            .path()
            .join(".gemini/config/skills/old-agy/SKILL.md")
            .is_file());
        assert!(!tmp
            .path()
            .join(".gemini/config/skills/alpha-skill")
            .exists());

        // Verify disk: Codex force-cleaned (old-codex removed), ONLY ticked alpha-skill + docs-mcp synced!
        assert!(!tmp.path().join(".agents/skills/old-codex").exists());
        assert!(tmp
            .path()
            .join(".agents/skills/alpha-skill/SKILL.md")
            .is_file());
        assert!(!tmp.path().join(".agents/skills/beta-skill").exists());
        let toml = fs::read_to_string(tmp.path().join(".codex/config.toml")).unwrap();
        assert!(toml.contains("docs-mcp"));
    }
}
