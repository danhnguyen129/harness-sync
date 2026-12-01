use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::Frame;

use crate::cli::{Category, Scope};
use crate::model::Harness;
use crate::output::format_clean_confirm_notice;
use crate::sync::DuplicateKind;
use crate::tui::app::{App, HarnessFocus, ItemTab, Screen, ALL_SCOPES};
use crate::versions::VersionCheckStatus;

pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(2),
        ])
        .split(area);

    render_header(frame, app, chunks[0]);

    match app.screen {
        Screen::Harnesses => render_harnesses_screen(frame, app, chunks[1]),
        Screen::Items => render_items_screen(frame, app, chunks[1]),
        Screen::Options => render_options_screen(frame, app, chunks[1]),
        Screen::Review => render_review_screen(frame, app, chunks[1]),
        Screen::CleanConfirm => {
            render_review_screen(frame, app, chunks[1]);
            render_clean_confirm_modal(frame, app, area);
        }
        Screen::DuplicateConfirm => {
            render_review_screen(frame, app, chunks[1]);
            render_duplicate_confirm_modal(frame, app, area);
        }
        Screen::Result => render_result_screen(frame, app, chunks[1]),
    }

    render_footer(frame, app, chunks[2]);
}

fn render_header(frame: &mut Frame, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(30), Constraint::Length(62)])
        .split(area);

    let targets_str = if app.targets.is_empty() {
        "(none)".to_string()
    } else {
        app.targets
            .iter()
            .map(|h| h.id())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let scope_str = match app.scope {
        Scope::Global => "global",
        Scope::Project => "project",
        Scope::Local => "local",
        Scope::All => "all",
    };

    let title_line = Line::from(vec![
        Span::styled(
            " harness-sync ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            app.source.id(),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" -> ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            targets_str,
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  |  scope: {scope_str}  |  {} ticked",
                app.total_ticked_items()
            ),
            Style::default().fg(Color::Gray),
        ),
    ]);

    let summary = Paragraph::new(title_line).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    frame.render_widget(summary, cols[0]);

    let titles = ["[1] Harnesses", "[2] Items", "[3] Options", "[4] Review"];
    let selected = app.screen.step_index().unwrap_or(3);
    let tabs = Tabs::new(titles)
        .select(selected)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .style(Style::default().fg(Color::Gray))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
        .divider(" | ");
    frame.render_widget(tabs, cols[1]);
}

fn version_badge(app: &App, harness: Harness) -> Span<'static> {
    let Some(v) = app.version_for(harness) else {
        return Span::raw("");
    };
    let installed = v
        .detected_version
        .map(|s| s.to_string())
        .unwrap_or_else(|| "?".to_string());
    match v.status {
        VersionCheckStatus::Satisfied => {
            Span::styled(format!(" ({installed})"), Style::default().fg(Color::Green))
        }
        VersionCheckStatus::Outdated => Span::styled(
            format!(" ({installed} < {})", v.required_version),
            Style::default().fg(Color::Red),
        ),
        VersionCheckStatus::NotFound => {
            Span::styled(" (not found)", Style::default().fg(Color::DarkGray))
        }
        VersionCheckStatus::Unparseable => {
            Span::styled(" (ver ?)", Style::default().fg(Color::Yellow))
        }
    }
}

fn render_harnesses_screen(frame: &mut Frame, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(33),
            Constraint::Percentage(34),
            Constraint::Percentage(33),
        ])
        .split(area);

    // 1. Source harness panel
    let src_focused = app.harness_focus == HarnessFocus::Source;
    let src_items: Vec<ListItem> = Harness::ALL
        .iter()
        .map(|&h| {
            let radio = if h == app.source { "(*) " } else { "( ) " };
            let style = if h == app.source {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            ListItem::new(Line::from(vec![
                Span::styled(radio, style),
                Span::styled(format!("{:<9}", h.id()), style),
                Span::styled(h.display_name(), Style::default().fg(Color::Gray)),
                version_badge(app, h),
            ]))
        })
        .collect();
    let mut src_state = ListState::default();
    src_state.select(Some(app.source_cursor));
    let src_list = List::new(src_items)
        .block(panel_block("Source Harness (Space to select)", src_focused))
        .highlight_style(highlight_style(src_focused))
        .highlight_symbol("> ");
    frame.render_stateful_widget(src_list, cols[0], &mut src_state);

    // 2. Target harnesses panel
    let tgt_focused = app.harness_focus == HarnessFocus::Targets;
    let cands = app.candidate_targets();
    let tgt_items: Vec<ListItem> = cands
        .iter()
        .map(|&h| {
            let checked = app.targets.contains(&h);
            let box_str = if checked { "[x] " } else { "[ ] " };
            let box_style = if checked {
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            ListItem::new(Line::from(vec![
                Span::styled(box_str, box_style),
                Span::styled(format!("{:<9}", h.id()), Style::default().fg(Color::White)),
                Span::styled(h.display_name(), Style::default().fg(Color::Gray)),
                version_badge(app, h),
            ]))
        })
        .collect();
    let mut tgt_state = ListState::default();
    tgt_state.select(Some(app.target_cursor));
    let tgt_list = List::new(tgt_items)
        .block(panel_block(
            "Target Harness(es) (Space / a:all / x:none)",
            tgt_focused,
        ))
        .highlight_style(highlight_style(tgt_focused))
        .highlight_symbol("> ");
    frame.render_stateful_widget(tgt_list, cols[1], &mut tgt_state);

    // 3. Scope & Workspace panel
    let scope_focused = app.harness_focus == HarnessFocus::Scope;
    let scope_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(7), Constraint::Length(5)])
        .split(cols[2]);

    let scope_items: Vec<ListItem> = ALL_SCOPES
        .iter()
        .map(|&s| {
            let radio = if s == app.scope { "(*) " } else { "( ) " };
            let (label, desc) = match s {
                Scope::Global => ("global", "User-wide configs"),
                Scope::Project => ("project", "Workspace configs"),
                Scope::Local => ("local", "Workspace + Claude local MCP"),
                Scope::All => ("all", "Both global + project"),
            };
            let style = if s == app.scope {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            ListItem::new(Line::from(vec![
                Span::styled(radio, style),
                Span::styled(format!("{label:<8}"), style),
                Span::styled(desc, Style::default().fg(Color::Gray)),
            ]))
        })
        .collect();
    let mut scope_state = ListState::default();
    scope_state.select(Some(app.scope_cursor));
    let scope_list = List::new(scope_items)
        .block(panel_block("Scope (Space to select)", scope_focused))
        .highlight_style(highlight_style(scope_focused))
        .highlight_symbol("> ");
    frame.render_stateful_widget(scope_list, scope_rows[0], &mut scope_state);

    let ws_title = if app.editing_project_dir {
        "Workspace Path [EDITING — Enter to save, Esc to cancel]"
    } else {
        "Workspace Path (press 'e' when Scope focused)"
    };
    let ws_border = if app.editing_project_dir {
        Color::Yellow
    } else if app.scope == Scope::Global {
        Color::DarkGray
    } else {
        Color::Cyan
    };
    let ws_text = if app.editing_project_dir {
        format!("{}_", app.project_dir_input)
    } else if app.scope == Scope::Global {
        format!("(unused in global scope)\n{}", app.project_dir_input)
    } else {
        app.project_dir_input.clone()
    };
    let ws_box = Paragraph::new(ws_text)
        .style(if app.scope == Scope::Global && !app.editing_project_dir {
            Style::default().fg(Color::DarkGray)
        } else {
            Style::default().fg(Color::White)
        })
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(ws_title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(ws_border)),
        );
    frame.render_widget(ws_box, scope_rows[1]);
}

fn render_items_screen(frame: &mut Frame, app: &App, area: Rect) {
    let has_search = app.searching || !app.search_query.is_empty();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(if has_search { 3 } else { 0 }),
            Constraint::Min(6),
            Constraint::Length(3),
        ])
        .split(area);

    // Sub-tabs for the 4 categories
    let tab_titles: Vec<String> = ItemTab::ALL
        .iter()
        .map(|&t| {
            let (ticked, total) = app.checked_counts(t);
            format!("{} ({ticked}/{total})", t.label())
        })
        .collect();
    let active_idx = ItemTab::ALL
        .iter()
        .position(|&t| t == app.item_tab)
        .unwrap_or(0);
    let subtabs = Tabs::new(tab_titles)
        .select(active_idx)
        .block(
            Block::default()
                .title(format!(
                    "Select Items from {} ({}) — Tab/←/→ switch category",
                    app.source.display_name(),
                    abbreviate_home(&app.inventory_root, &app.overrides)
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        )
        .style(Style::default().fg(Color::Gray))
        .highlight_style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
        .divider(" | ");
    frame.render_widget(subtabs, rows[0]);

    // Optional Search bar
    if has_search {
        let search_text = if app.searching {
            format!("/{}_", app.search_query)
        } else {
            format!("/{}  (Esc to clear)", app.search_query)
        };
        let search = Paragraph::new(search_text).block(
            Block::default()
                .title("Filter")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if app.searching {
                    Color::Yellow
                } else {
                    Color::DarkGray
                })),
        );
        frame.render_widget(search, rows[1]);
    }

    // Main item checklist
    if let Some(ref err) = app.inventory_error {
        let err_box = Paragraph::new(format!("Could not read source configs:\n{err}"))
            .style(Style::default().fg(Color::Red))
            .wrap(Wrap { trim: false })
            .block(
                Block::default()
                    .title("Source Read Error")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Red)),
            );
        frame.render_widget(err_box, rows[2]);
    } else {
        let visible = app.visible_item_indices();
        let all_items = app.items_for_tab(app.item_tab);
        if visible.is_empty() {
            let empty_msg = if all_items.is_empty() {
                format!(
                    "No {} found in {} for current scope/options.",
                    app.item_tab.label().to_lowercase(),
                    app.source.display_name()
                )
            } else {
                format!("No items match filter '{}'.", app.search_query)
            };
            let p = Paragraph::new(empty_msg)
                .style(Style::default().fg(Color::DarkGray))
                .block(
                    Block::default()
                        .title(app.item_tab.label())
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(Color::DarkGray)),
                );
            frame.render_widget(p, rows[2]);
        } else {
            let list_items: Vec<ListItem> = visible
                .iter()
                .map(|&idx| {
                    let it = &all_items[idx];
                    if !it.selectable {
                        let reason = it
                            .unsupported_reason
                            .as_deref()
                            .unwrap_or("not supported by target harness(es)");
                        return ListItem::new(Line::from(vec![
                            Span::styled("[-] ", Style::default().fg(Color::DarkGray)),
                            Span::styled(
                                format!("{:<26} ", it.name),
                                Style::default().fg(Color::DarkGray),
                            ),
                            Span::styled("[ignored] ", Style::default().fg(Color::Yellow)),
                            Span::styled(reason.to_string(), Style::default().fg(Color::DarkGray)),
                        ]));
                    }
                    let (check_sym, check_style) = if it.checked {
                        (
                            "[x] ",
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        )
                    } else {
                        ("[ ] ", Style::default().fg(Color::DarkGray))
                    };
                    let name_style = if it.checked {
                        Style::default().fg(Color::White)
                    } else {
                        Style::default().fg(Color::DarkGray)
                    };
                    let mut spans = vec![
                        Span::styled(check_sym, check_style),
                        Span::styled(format!("{:<26} ", it.name), name_style),
                    ];
                    if let Some(ref dup) = it.duplicate_badge {
                        let dup_color = if dup.starts_with("[DUP:") {
                            Color::Red
                        } else if dup.starts_with("[UPDATE:") {
                            Color::Yellow
                        } else {
                            Color::Cyan
                        };
                        spans.push(Span::styled(
                            format!("{dup} "),
                            Style::default().fg(dup_color).add_modifier(Modifier::BOLD),
                        ));
                    }
                    spans.push(Span::styled(
                        it.detail.clone(),
                        Style::default().fg(Color::Gray),
                    ));
                    ListItem::new(Line::from(spans))
                })
                .collect();

            let mut state = ListState::default();
            state.select(Some(app.item_cursor));
            let list = List::new(list_items)
                .block(
                    Block::default()
                        .title(format!(
                            "{} — Space:tick  a:all  x:none  /:filter",
                            app.item_tab.label()
                        ))
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(Color::Cyan)),
                )
                .highlight_style(highlight_style(true))
                .highlight_symbol("> ");
            frame.render_stateful_widget(list, rows[2], &mut state);
        }
    }

    // Hint / notice bar
    let hint_text = if app.item_tab == ItemTab::Plugins && app.incompatible_plugins_count > 0 {
        format!(
            "Ignored {} harness-specific plugin(s) ([-] cannot be ticked — unsupported by target harness(es))",
            app.incompatible_plugins_count
        )
    } else if let Some(ref hint) = app.home_local_mcp_hint {
        format!("Hint: {hint}")
    } else if app.duplicate_conflict_count > 0 {
        format!(
            "Detected {} duplicate/existing item(s) ([DUP]/[UPDATE]) — review & confirm modal will open before overwriting",
            app.duplicate_conflict_count
        )
    } else if !app.inventory_warnings.is_empty() {
        format!(
            "Notice ({}): {}",
            app.inventory_warnings.len(),
            app.inventory_warnings[0]
        )
    } else {
        format!(
            "Quick toggles: [L] include-local-mcp ({})  [D] include-disabled-plugins ({})  [A] select all  [R] reload",
            if app.include_local_mcp { "ON" } else { "OFF" },
            if app.include_disabled_plugins { "ON" } else { "OFF" }
        )
    };
    let hint_color = if app.home_local_mcp_hint.is_some()
        || (app.item_tab == ItemTab::Plugins && app.incompatible_plugins_count > 0)
        || app.duplicate_conflict_count > 0
    {
        Color::Yellow
    } else {
        Color::Gray
    };
    let hint_box = Paragraph::new(hint_text)
        .style(Style::default().fg(hint_color))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
    frame.render_widget(hint_box, rows[3]);
}

fn render_options_screen(frame: &mut Frame, app: &App, area: Rect) {
    let rows = app.option_rows();
    let list_items: Vec<ListItem> = rows
        .iter()
        .map(|row| {
            let prefix = match (row.checked, &row.value_badge) {
                (Some(true), _) => Span::styled(
                    "[x] ",
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                (Some(false), _) => Span::styled("[ ] ", Style::default().fg(Color::DarkGray)),
                (None, Some(val)) => Span::styled(
                    format!("[{val:^4}] "),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                (None, None) => Span::raw("    "),
            };
            ListItem::new(Line::from(vec![
                prefix,
                Span::styled(
                    format!("{:<50} ", row.label),
                    Style::default().fg(Color::White),
                ),
                Span::styled(row.description, Style::default().fg(Color::Gray)),
            ]))
        })
        .collect();

    let mut state = ListState::default();
    state.select(Some(app.options_cursor));
    let list = List::new(list_items)
        .block(panel_block(
            "Sync Options — Space to toggle/cycle, Enter to Review",
            true,
        ))
        .highlight_style(highlight_style(true))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, area, &mut state);
}

fn render_review_screen(frame: &mut Frame, app: &App, area: Rect) {
    let mut lines: Vec<Line> = Vec::new();

    let targets_list = if app.targets.is_empty() {
        "(NONE SELECTED — go back to [1] Harnesses)".to_string()
    } else {
        app.targets
            .iter()
            .map(|h| format!("{} ({})", h.display_name(), h.id()))
            .collect::<Vec<_>>()
            .join(", ")
    };

    lines.push(Line::from(vec![
        Span::styled("  Source  : ", Style::default().fg(Color::Gray)),
        Span::styled(
            format!("{} ({})", app.source.display_name(), app.source.id()),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  Targets : ", Style::default().fg(Color::Gray)),
        Span::styled(
            targets_list,
            Style::default()
                .fg(if app.targets.is_empty() {
                    Color::Red
                } else {
                    Color::Green
                })
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    let scope_desc = match app.scope {
        Scope::Global => "global".to_string(),
        Scope::Project => format!("project ({})", app.project_dir_input),
        Scope::Local => format!("local ({})", app.project_dir_input),
        Scope::All => format!("all (global + {})", app.project_dir_input),
    };
    lines.push(Line::from(vec![
        Span::styled("  Scope   : ", Style::default().fg(Color::Gray)),
        Span::styled(scope_desc, Style::default().fg(Color::Cyan)),
    ]));
    lines.push(Line::raw(""));

    lines.push(Line::from(Span::styled(
        "  Ticked Items to Sync:",
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    )));
    for tab in ItemTab::ALL {
        let items = app.items_for_tab(tab);
        let ticked: Vec<&str> = items
            .iter()
            .filter(|i| i.checked && i.selectable)
            .map(|i| i.name.as_str())
            .collect();
        let selectable_total = items.iter().filter(|i| i.selectable).count();
        let ignored_count = items.len().saturating_sub(selectable_total);
        let mut preview = if ticked.is_empty() {
            "(none)".to_string()
        } else if ticked.len() <= 6 {
            ticked.join(", ")
        } else {
            format!(
                "{}, ... (+{} more)",
                ticked[..6].join(", "),
                ticked.len() - 6
            )
        };
        if ignored_count > 0 {
            preview.push_str(&format!("  [{ignored_count} incompatible ignored]"));
        }
        lines.push(Line::from(vec![
            Span::styled(
                format!("    - {:<13}: ", tab.label()),
                Style::default().fg(Color::Gray),
            ),
            Span::styled(
                format!("{}/{}  ", ticked.len(), items.len()),
                Style::default()
                    .fg(if ticked.is_empty() {
                        Color::DarkGray
                    } else {
                        Color::Green
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(preview, Style::default().fg(Color::White)),
        ]));
    }
    lines.push(Line::raw(""));

    // Active option badges
    let mut flags: Vec<Span> = Vec::new();
    if app.dry_run {
        flags.push(badge("DRY RUN", Color::Cyan));
    }
    if app.clean {
        flags.push(badge("CLEAN BEFORE SYNC (y/N per harness)", Color::Red));
    }
    if app.prune {
        flags.push(badge("PRUNE", Color::Yellow));
    }
    if app.force {
        flags.push(badge("FORCE", Color::Yellow));
    }
    if app.include_local_mcp {
        flags.push(badge("LOCAL MCP", Color::Blue));
    }
    if app.include_disabled_plugins {
        flags.push(badge("DISABLED PLUGINS", Color::Blue));
    }
    if app.include_builtin_plugins {
        flags.push(badge("BUILTIN PLUGINS", Color::Blue));
    }
    if app.bridge_sse {
        flags.push(badge("BRIDGE SSE", Color::Magenta));
    }
    if app.skip_version_check {
        flags.push(badge("SKIP VERSION CHECK", Color::DarkGray));
    }
    if app.targets.contains(&Harness::Opencode) {
        flags.push(badge(
            &format!("OPENCODE: {}", app.opencode_schema),
            Color::Magenta,
        ));
    }

    let mut flag_line = vec![Span::styled(
        "  Flags   : ",
        Style::default().fg(Color::Gray),
    )];
    if flags.is_empty() {
        flag_line.push(Span::styled(
            "(non-destructive defaults)",
            Style::default().fg(Color::DarkGray),
        ));
    } else {
        for (i, b) in flags.into_iter().enumerate() {
            if i > 0 {
                flag_line.push(Span::raw(" "));
            }
            flag_line.push(b);
        }
    }
    lines.push(Line::from(flag_line));
    lines.push(Line::raw(""));

    // Outdated target version warning
    if !app.skip_version_check {
        for &t in &app.targets {
            if let Some(v) = app.version_for(t) {
                if v.status == VersionCheckStatus::Outdated {
                    let installed = v
                        .detected_version
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "?".to_string());
                    lines.push(Line::from(Span::styled(
                        format!(
                            "  ! Version warning: {} {} < required {} (fix in [3] Options: switch OpenCode Schema or Skip Version Check)",
                            t.id(),
                            installed,
                            v.required_version
                        ),
                        Style::default().fg(Color::Red),
                    )));
                }
            }
        }
    }

    if app.incompatible_plugins_count > 0 {
        lines.push(Line::from(Span::styled(
            format!(
                "  i {} incompatible plugin(s) (e.g. LSP/hooks-only) are ignored and non-tickable for selected target(s).",
                app.incompatible_plugins_count
            ),
            Style::default().fg(Color::Cyan),
        )));
    }
    if !app.force && !app.clean && app.duplicate_conflict_count > 0 {
        lines.push(Line::from(Span::styled(
            format!(
                "  ! {} duplicate/existing item(s) detected in target(s) — confirmation modal will open before overwriting.",
                app.duplicate_conflict_count
            ),
            Style::default().fg(Color::Yellow),
        )));
    }

    if app.total_ticked_items() == 0 && !app.clean && !app.prune {
        lines.push(Line::from(Span::styled(
            "  ! 0 items are ticked. Press [2] to tick items to sync.",
            Style::default().fg(Color::Yellow),
        )));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(
            " [Enter / r] Run Sync ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled(
            " [d] Dry-Run Preview ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    let p = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .title("Review & Sync")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Green)),
    );
    frame.render_widget(p, area);
}

fn render_clean_confirm_modal(frame: &mut Frame, app: &App, full_area: Rect) {
    let Some(plan) = app.clean_plans.get(app.clean_plan_index) else {
        return;
    };

    let popup_area = centered_rect(86, 78, full_area);
    frame.render_widget(Clear, popup_area);

    let raw_notice = format_clean_confirm_notice(plan);
    let mut lines: Vec<Line> = raw_notice
        .lines()
        .filter(|l| !l.starts_with("Proceed for "))
        .map(|l| {
            if l.starts_with("WARNING:") {
                Line::from(Span::styled(
                    l.to_string(),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ))
            } else if l.starts_with("[CONFIRM]") {
                Line::from(Span::styled(
                    l.to_string(),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Line::from(Span::raw(l.to_string()))
            }
        })
        .collect();

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(
            format!(" [y] Yes, wipe & sync {} ", plan.harness.id()),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled(
            format!(" [n / Enter] No, skip {} ", plan.harness.id()),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled(" [Esc] Cancel ", Style::default().fg(Color::Gray)),
    ]));

    let title = format!(
        " Confirm Force-Clean ({}/{}) — {} ({}) ",
        app.clean_plan_index + 1,
        app.clean_plans.len(),
        plan.harness.display_name(),
        plan.harness.id()
    );
    let modal = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Red)),
    );
    frame.render_widget(modal, popup_area);
}

fn render_duplicate_confirm_modal(frame: &mut Frame, app: &App, full_area: Rect) {
    let popup_area = centered_rect(92, 86, full_area);
    frame.render_widget(Clear, popup_area);

    let approved = app
        .duplicate_entries
        .iter()
        .filter(|e| e.approve_overwrite)
        .count();
    let total = app.duplicate_entries.len();

    let outer = Block::default()
        .title(format!(
            " Review Duplicate / Existing Items ({approved}/{total} confirmed to overwrite) "
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));
    let inner = outer.inner(popup_area);
    frame.render_widget(outer, popup_area);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(7),
            Constraint::Length(2),
        ])
        .split(inner);

    let banner = Paragraph::new(Line::from(vec![
        Span::styled(
            " Existing target items differ from source. ",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "Tick [x] to overwrite, leave [ ] to skip and preserve existing target.",
            Style::default().fg(Color::Gray),
        ),
    ]));
    frame.render_widget(banner, sections[0]);

    let list_items: Vec<ListItem> = app
        .duplicate_entries
        .iter()
        .map(|entry| {
            let (check_sym, check_style) = if entry.approve_overwrite {
                (
                    "[x] ",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )
            } else {
                ("[ ] ", Style::default().fg(Color::DarkGray))
            };
            let cat_str = match entry.item.category {
                Category::Skills => "skill",
                Category::Agents => "agent",
                Category::Mcp => "mcp",
                Category::Plugins => "plugin",
                Category::Instructions => "instr",
            };
            let (kind_tag, kind_color) = match entry.item.kind {
                DuplicateKind::UnmanagedConflict => ("CONFLICT", Color::Red),
                DuplicateKind::ManagedModified => ("MODIFIED", Color::Yellow),
                DuplicateKind::Identical => ("IDENTICAL", Color::Cyan),
            };
            ListItem::new(Line::from(vec![
                Span::styled(check_sym, check_style),
                Span::styled(
                    format!("[{:<8}] ", entry.item.target.id()),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(
                    format!("[{cat_str:<6}] "),
                    Style::default().fg(Color::Magenta),
                ),
                Span::styled(
                    format!("{:<24} ", entry.item.display_name),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{kind_tag:<9} "),
                    Style::default().fg(kind_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    abbreviate_home(&entry.item.target_path, &app.overrides),
                    Style::default().fg(Color::DarkGray),
                ),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    if !app.duplicate_entries.is_empty() {
        list_state.select(Some(app.duplicate_cursor));
    }
    let list = List::new(list_items)
        .block(
            Block::default()
                .title(" Colliding Items (Space: toggle  a: all  x: skip all) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        )
        .highlight_style(highlight_style(true))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, sections[1], &mut list_state);

    let detail_lines = if let Some(entry) = app.duplicate_entries.get(app.duplicate_cursor) {
        let action_span = if entry.approve_overwrite {
            Span::styled(
                "OVERWRITE existing target with source",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                "SKIP (preserve existing target file/config)",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            )
        };
        vec![
            Line::from(vec![
                Span::styled("  Target  : ", Style::default().fg(Color::Gray)),
                Span::styled(
                    format!(
                        "{} ({}) — {}",
                        entry.item.target.display_name(),
                        entry.item.scope,
                        abbreviate_home(&entry.item.target_path, &app.overrides)
                    ),
                    Style::default().fg(Color::White),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Source  : ", Style::default().fg(Color::Gray)),
                Span::styled(
                    entry.item.source_summary.clone(),
                    Style::default().fg(Color::Yellow),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Existing: ", Style::default().fg(Color::Gray)),
                Span::styled(
                    entry.item.target_summary.clone(),
                    Style::default().fg(Color::Cyan),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Action  : ", Style::default().fg(Color::Gray)),
                action_span,
            ]),
        ]
    } else {
        vec![Line::raw("  (no duplicate items)")]
    };
    let preview = Paragraph::new(detail_lines)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(" Selected Item Diff Preview ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
    frame.render_widget(preview, sections[2]);

    let actions = Paragraph::new(Line::from(vec![
        Span::raw(" "),
        Span::styled(
            " [Space] Toggle ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            " [a] Overwrite All ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            " [x] Skip All ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            " [Enter / y] Apply & Sync ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(" [Esc] Back ", Style::default().fg(Color::Gray)),
    ]));
    frame.render_widget(actions, sections[3]);
}

fn render_result_screen(frame: &mut Frame, app: &App, area: Rect) {
    let border_color = if app.result_is_error {
        Color::Red
    } else {
        Color::Green
    };
    let title = format!(
        " {} (scroll: line {} — ↑/↓/PgUp/PgDn, Enter/b: back, q/Esc: quit) ",
        app.result_title, app.result_scroll
    );
    let p = Paragraph::new(app.result_text.as_str())
        .scroll((app.result_scroll, 0))
        .wrap(Wrap { trim: false })
        .style(if app.result_is_error {
            Style::default().fg(Color::Red)
        } else {
            Style::default().fg(Color::White)
        })
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_color)),
        );
    frame.render_widget(p, area);
}

fn render_footer(frame: &mut Frame, app: &App, area: Rect) {
    let help = match app.screen {
        Screen::Harnesses => {
            "Tab/←/→: switch panel  ↑/↓: move  Space: select/tick  a/x: all/none targets  e: edit path  Enter: next  1-4: jump  q: quit"
        }
        Screen::Items => {
            "Tab/←/→: tab  ↑/↓: move  Space: tick  a/x: all/none  A: all tabs  /: filter  L: local-mcp  D: disabled-plugins  Enter: next  q: quit"
        }
        Screen::Options => {
            "↑/↓: move  Space: toggle/cycle  Enter: review  Backspace: back  1-4: jump  q: quit"
        }
        Screen::Review => {
            "Enter/r: run sync  d: dry-run preview  Backspace: back  1-4: jump  q: quit"
        }
        Screen::CleanConfirm => {
            "y: confirm wipe & sync for this harness  n/Enter: skip this harness (default No)  Esc: cancel"
        }
        Screen::DuplicateConfirm => {
            "↑/↓: move  Space: toggle overwrite  a: overwrite all  x: skip all  Enter/y: apply & sync  Esc: back"
        }
        Screen::Result => {
            "↑/↓/PgUp/PgDn/Home/End: scroll  Enter/b: back to review  q/Esc: quit"
        }
    };

    let mut lines = Vec::new();
    if let Some(ref msg) = app.status_message {
        lines.push(Line::from(Span::styled(
            format!(" {msg}"),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::from(Span::styled(
        format!(" {help}"),
        Style::default().fg(Color::DarkGray),
    )));

    let footer = Paragraph::new(lines);
    frame.render_widget(footer, area);
}

fn panel_block(title: &str, focused: bool) -> Block<'_> {
    Block::default()
        .title(format!(" {title} "))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused {
            Color::Cyan
        } else {
            Color::DarkGray
        }))
}

fn highlight_style(focused: bool) -> Style {
    if focused {
        Style::default()
            .bg(Color::DarkGray)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

fn badge(text: &str, color: Color) -> Span<'static> {
    Span::styled(
        format!(" {text} "),
        Style::default()
            .fg(Color::Black)
            .bg(color)
            .add_modifier(Modifier::BOLD),
    )
}

fn abbreviate_home(path: &std::path::Path, overrides: &crate::paths::PathOverrides) -> String {
    let raw = path.to_string_lossy().to_string();
    let home_opt = overrides.home_dir.clone().or_else(dirs::home_dir);
    if let Some(home) = home_opt {
        let h = home.to_string_lossy().to_string();
        if let Some(rest) = raw.strip_prefix(&h) {
            return if rest.is_empty() {
                "~".to_string()
            } else {
                format!("~{rest}")
            };
        }
        if let Ok(canon) = std::fs::canonicalize(&home) {
            let c = canon.to_string_lossy().to_string();
            if let Some(rest) = raw.strip_prefix(&c) {
                return if rest.is_empty() {
                    "~".to_string()
                } else {
                    format!("~{rest}")
                };
            }
        }
    }
    raw
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use tempfile::TempDir;

    use super::*;
    use crate::cli::{CommonArgs, SyncFlags, SyncOptions};
    use crate::paths::PathOverrides;

    fn render_to_string(app: &App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..height {
            for x in 0..width {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    #[test]
    fn renders_all_six_screens_cleanly_at_standard_and_compact_sizes() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let claude_home = home.join(".claude");
        fs::create_dir_all(claude_home.join("skills/demo-skill")).unwrap();
        fs::write(
            claude_home.join("skills/demo-skill/SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo skill\n---\nHello\n",
        )
        .unwrap();
        fs::write(
            claude_home.join("CLAUDE.md"),
            "# Claude Global Instructions\nKeep code modular.\n",
        )
        .unwrap();
        // Add an LSP plugin (`gopls-lsp`) that is unsupported in AGY
        let gopls_dir = claude_home.join("plugins/cache/claude-plugins-official/gopls-lsp/1.0.0");
        fs::create_dir_all(&gopls_dir).unwrap();
        fs::write(
            gopls_dir.join("README.md"),
            "# gopls-lsp\nGo language server.\n",
        )
        .unwrap();
        fs::create_dir_all(claude_home.join("plugins")).unwrap();
        fs::write(
            claude_home.join("plugins/installed_plugins.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "version": 2,
                "plugins": {
                    "gopls-lsp@claude-plugins-official": [{
                        "scope": "user",
                        "installPath": gopls_dir.to_string_lossy(),
                        "version": "1.0.0"
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let agy_global = home.join(".gemini/config");
        fs::create_dir_all(&agy_global).unwrap();
        fs::write(agy_global.join("AGENTS.md"), "# Existing AGY Rules\n").unwrap();

        let overrides = PathOverrides {
            home_dir: Some(home.clone()),
            claude_home: Some(claude_home),
            claude_json: Some(home.join(".claude.json")),
            agy_global_dir: Some(agy_global),
            agy_cli_dir: Some(home.join(".gemini/antigravity-cli")),
            codex_home: Some(home.join(".codex")),
            codex_skills_dir: Some(home.join(".agents/skills")),
            pi_agent_dir: Some(home.join(".pi/agent")),
            opencode_config_dir: Some(home.join(".config/opencode")),
            state_dir: Some(home.join("state")),
        };
        let opts = SyncOptions::from_args(
            &CommonArgs {
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags {
                clean: true,
                ..Default::default()
            },
        );
        let mut app = App::new(opts, overrides);

        // 1. Harnesses
        let s1 = render_to_string(&app, 136, 30);
        assert!(s1.contains("Source Harness"));
        assert!(s1.contains("Target Harness"));

        // 2. Items (compact 80x24 too, plus Plugins & Instructions tabs!)
        app.screen = Screen::Items;
        let s2 = render_to_string(&app, 80, 24);
        assert!(s2.contains("demo-skill"));
        app.item_tab = ItemTab::Plugins;
        let s2_plug = render_to_string(&app, 136, 30);
        assert!(s2_plug.contains("gopls-lsp"));
        assert!(s2_plug.contains("[ignored]"));
        app.item_tab = ItemTab::Instructions;
        let s2_instr = render_to_string(&app, 136, 30);
        assert!(s2_instr.contains("CLAUDE.md"));
        assert!(s2_instr.contains("[DUP: agy]"));

        // 3. Options
        app.screen = Screen::Options;
        let s3 = render_to_string(&app, 100, 30);
        assert!(s3.contains("Force-Clean Before Sync"));

        // 4. Review
        app.screen = Screen::Review;
        let s4 = render_to_string(&app, 136, 30);
        assert!(s4.contains("Review & Sync"));
        assert!(s4.contains("Instructions"));

        // 5. DuplicateConfirm modal (when clean is disabled and duplicate exists)
        app.clean = false;
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.screen, Screen::DuplicateConfirm);
        let s_dup = render_to_string(&app, 136, 30);
        assert!(s_dup.contains("Review Duplicate / Existing Items"));
        assert!(s_dup.contains("CLAUDE.md -> AGENTS.md"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.screen, Screen::Review);

        // 6. CleanConfirm modal
        app.clean = true;
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.screen, Screen::CleanConfirm);
        let s5 = render_to_string(&app, 100, 30);
        assert!(s5.contains("Confirm Force-Clean"));

        // 7. Result (skip clean -> cancelled result)
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(app.screen, Screen::Result);
        let s6 = render_to_string(&app, 100, 30);
        assert!(s6.contains("CANCELLED"));
    }
}
