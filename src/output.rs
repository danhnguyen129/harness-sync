use crate::adapters::{HarnessCleanPlan, ScopeCleanReport};
use crate::cli::Category;
use crate::model::{CategoryReport, ItemAction};
use crate::status::{
    DiagnosticSeverity, DoctorReport, StatusEntry, StatusReport, SyncState, VersionsReport,
};
use crate::sync::{DuplicateItem, DuplicateKind, HarnessDuplicatePlan, SyncReport};
use crate::update::{UpdateReport, UpdateStatus};
use crate::versions::VersionCheckStatus;

const MAX_CONFIRM_PREVIEW_ITEMS: usize = 8;

fn format_item_preview(items: &[String], noun: &str) -> String {
    if items.is_empty() {
        return format!("0 {noun}(s)");
    }
    if items.len() <= MAX_CONFIRM_PREVIEW_ITEMS {
        format!("{} {noun}(s): {}", items.len(), items.join(", "))
    } else {
        let shown = items[..MAX_CONFIRM_PREVIEW_ITEMS].join(", ");
        let remaining = items.len() - MAX_CONFIRM_PREVIEW_ITEMS;
        format!(
            "{} {noun}(s): {shown}, ... and {remaining} more",
            items.len()
        )
    }
}

/// Format the per-harness confirmation notice shown before force-removing configs (`--clean`).
pub fn format_clean_confirm_notice(plan: &HarnessCleanPlan) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "\n[CONFIRM] Force-remove all existing configs before syncing to {} ({}):\n",
        plan.harness.display_name(),
        plan.harness.id()
    ));

    for scope in &plan.scopes {
        out.push_str(&format!(
            "  Scope: {} ({})\n",
            scope.scope,
            scope.target_root.display()
        ));

        if let Some(ref skip) = scope.skills_shared_skip {
            out.push_str(&format!("    - Skills : SKIPPED ({skip})\n"));
        } else if let Some(ref dir) = scope.skills_dir {
            out.push_str(&format!(
                "    - Skills : {} ({})\n",
                dir.display(),
                format_item_preview(&scope.skills, "item")
            ));
            if let Some(ref cli_dir) = scope.cli_skills_dir {
                out.push_str(&format!(
                    "    - CLI Skills mirror: {} ({})\n",
                    cli_dir.display(),
                    format_item_preview(&scope.cli_skills, "item")
                ));
            }
        }

        if let Some(ref skip) = scope.agents_shared_skip {
            out.push_str(&format!("    - Agents : SKIPPED ({skip})\n"));
        } else if let Some(ref dir) = scope.agents_dir {
            out.push_str(&format!(
                "    - Agents : {} ({})\n",
                dir.display(),
                format_item_preview(&scope.agents, "item")
            ));
        }

        if let Some(ref skip) = scope.mcp_shared_skip {
            out.push_str(&format!("    - MCP    : SKIPPED ({skip})\n"));
        } else if let Some(ref file) = scope.mcp_file {
            out.push_str(&format!(
                "    - MCP    : {} ({})\n",
                file.display(),
                format_item_preview(&scope.mcp_servers, "server")
            ));
            if let Some(ref note) = scope.mcp_shared_file_note {
                out.push_str(&format!("      Note: {note}\n"));
            }
        }

        if let Some(ref skip) = scope.plugins_shared_skip {
            out.push_str(&format!("    - Plugins: SKIPPED ({skip})\n"));
        } else if let Some(ref dir) = scope.plugins_dir {
            out.push_str(&format!(
                "    - Plugins: {} ({})\n",
                dir.display(),
                format_item_preview(&scope.plugins, "plugin")
            ));
            if let Some(ref note) = scope.plugins_shared_file_note {
                out.push_str(&format!("      Note: {note}\n"));
            }
        }

        if let Some(ref skip) = scope.instructions_shared_skip {
            out.push_str(&format!("    - Instructions: SKIPPED ({skip})\n"));
        } else if let Some(ref file) = scope.instructions_file {
            out.push_str(&format!(
                "    - Instructions: {} ({})\n",
                file.display(),
                format_item_preview(&scope.instructions, "file")
            ));
        }
    }

    out.push_str(
        "WARNING: This permanently removes ALL existing configs listed above (including unmanaged/native items) before syncing.\n",
    );
    out.push_str(&format!(
        "Proceed for {} ({})? [y/N]: ",
        plan.harness.display_name(),
        plan.harness.id()
    ));
    out
}

fn category_short_label(cat: Category) -> &'static str {
    match cat {
        Category::Skills => "skill",
        Category::Agents => "agent",
        Category::Mcp => "mcp",
        Category::Plugins => "plugin",
        Category::Instructions => "instructions",
    }
}

/// Format the per-harness duplicate/conflict review table printed before prompting on CLI.
pub fn format_duplicate_confirm_notice(plan: &HarnessDuplicatePlan) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "\n[REVIEW DUPLICATES] Found {} existing item(s) in {} ({}):\n",
        plan.items.len(),
        plan.harness.display_name(),
        plan.harness.id()
    ));
    for (idx, item) in plan.items.iter().enumerate() {
        let kind_label = match item.kind {
            DuplicateKind::UnmanagedConflict => "conflict",
            DuplicateKind::ManagedModified => "modified",
            DuplicateKind::Identical => "exists",
        };
        out.push_str(&format!(
            "  {}. [{}] [{}] {} ({}) -> {}\n",
            idx + 1,
            item.scope,
            category_short_label(item.category),
            item.display_name,
            kind_label,
            item.target_path.display()
        ));
        out.push_str(&format!("     Source  : {}\n", item.source_summary));
        out.push_str(&format!("     Existing: {}\n", item.target_summary));
    }
    out.push_str(&format!(
        "Overwrite existing item(s) in {} ({})? [y=all / n=skip all / i=inspect per-item] (default: n): ",
        plan.harness.display_name(),
        plan.harness.id()
    ));
    out
}

/// Format a single duplicate item prompt during CLI per-item inspection (`i`).
pub fn format_duplicate_item_prompt(idx: usize, total: usize, item: &DuplicateItem) -> String {
    let kind_label = match item.kind {
        DuplicateKind::UnmanagedConflict => "unmanaged conflict",
        DuplicateKind::ManagedModified => "managed modified",
        DuplicateKind::Identical => "identical",
    };
    format!(
        "  ({}/{}) [{} / {} / {}] {} ({})\n    Path    : {}\n    Source  : {}\n    Existing: {}\n    Overwrite? [y/N]: ",
        idx + 1,
        total,
        item.target.id(),
        item.scope,
        category_short_label(item.category),
        item.display_name,
        kind_label,
        item.target_path.display(),
        item.source_summary,
        item.target_summary
    )
}

/// Format a `SyncReport` for terminal display or JSON.
pub fn format_sync_report(report: &SyncReport, json: bool, verbose: bool) -> String {
    if json {
        return serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string());
    }

    let mut out = String::new();
    let mode_tag = if report.dry_run { " [DRY RUN]" } else { "" };

    for scope in &report.scopes {
        let status_tag = if scope.cancelled {
            " [CANCELLED]"
        } else {
            mode_tag
        };
        out.push_str(&format!(
            "=== harness-sync Sync ({} -> {}, {}){status_tag} ===\n",
            scope.from, scope.to, scope.scope
        ));
        out.push_str(&format!(
            "  Source ({:<8}): {}\n",
            scope.from.id(),
            scope.source_root.display()
        ));
        out.push_str(&format!(
            "  Target ({:<8}): {}\n",
            scope.to.id(),
            scope.target_root.display()
        ));

        if scope.cancelled {
            out.push_str(
                "  Cancelled by user at confirmation prompt; no configs were removed or synced.\n\n",
            );
            continue;
        }

        if let Some(ref cleaned) = scope.cleaned {
            format_cleaned_section(&mut out, cleaned, verbose);
        }
        if let Some(ref skills) = scope.skills {
            format_category_section(&mut out, "Skills", skills, verbose);
        }
        if let Some(ref agents) = scope.agents {
            format_category_section(&mut out, "Agents", agents, verbose);
        }
        if let Some(ref mcp) = scope.mcp {
            format_category_section(&mut out, "MCP Servers", mcp, verbose);
        }
        if let Some(ref plugins) = scope.plugins {
            format_category_section(&mut out, "Plugins", plugins, verbose);
        }
        if let Some(ref instructions) = scope.instructions {
            format_category_section(&mut out, "Instructions", instructions, verbose);
        }

        if !scope.warnings.is_empty() {
            out.push_str("  Notices:\n");
            for w in &scope.warnings {
                out.push_str(&format!("    ! {w}\n"));
            }
        }
        out.push('\n');
    }

    out.trim_end().to_string()
}

fn format_cleaned_section(out: &mut String, cleaned: &ScopeCleanReport, verbose: bool) {
    let label = if cleaned.dry_run {
        "Cleaned (would remove before sync)"
    } else {
        "Cleaned (before sync)"
    };
    let mut parts = vec![
        format!("-{} skills", cleaned.removed_skills.len()),
        format!("-{} agents", cleaned.removed_agents.len()),
        format!("-{} MCP servers", cleaned.removed_mcp_servers.len()),
        format!("-{} plugins", cleaned.removed_plugins.len()),
    ];
    if !cleaned.removed_instructions.is_empty() {
        parts.push(format!(
            "-{} instructions",
            cleaned.removed_instructions.len()
        ));
    }
    if !cleaned.removed_cli_skills.is_empty() {
        parts.push(format!("-{} CLI skills", cleaned.removed_cli_skills.len()));
    }
    out.push_str(&format!("  {label}: {}\n", parts.join(", ")));

    if verbose {
        for s in &cleaned.removed_skills {
            out.push_str(&format!("    - [skill] {s}\n"));
        }
        for s in &cleaned.removed_cli_skills {
            out.push_str(&format!("    - [cli-skill] {s}\n"));
        }
        for a in &cleaned.removed_agents {
            out.push_str(&format!("    - [agent] {a}\n"));
        }
        for m in &cleaned.removed_mcp_servers {
            out.push_str(&format!("    - [mcp] {m}\n"));
        }
        for p in &cleaned.removed_plugins {
            out.push_str(&format!("    - [plugin] {p}\n"));
        }
        for i in &cleaned.removed_instructions {
            out.push_str(&format!("    - [instructions] {i}\n"));
        }
    }
}

fn format_category_section(out: &mut String, title: &str, cat: &CategoryReport, verbose: bool) {
    let created = count_action(cat, &ItemAction::Created);
    let updated = count_action(cat, &ItemAction::Updated);
    let unchanged = count_action(cat, &ItemAction::Unchanged);
    let pruned = count_action(cat, &ItemAction::Pruned);
    let skipped = count_action(cat, &ItemAction::SkippedConflict)
        + count_action(cat, &ItemAction::SkippedUnsupported);

    out.push_str(&format!(
        "  {title}: +{created} created, ~{updated} updated, ={unchanged} unchanged, -{pruned} pruned, !{skipped} skipped\n"
    ));

    for item in &cat.items {
        if !verbose && item.action == ItemAction::Unchanged && item.detail.is_none() {
            continue;
        }
        let sym = match item.action {
            ItemAction::Created => "+",
            ItemAction::Updated => "~",
            ItemAction::Unchanged => "=",
            ItemAction::Pruned => "-",
            ItemAction::SkippedConflict | ItemAction::SkippedUnsupported => "!",
        };
        match &item.detail {
            Some(d) => out.push_str(&format!("    {sym} {} ({d})\n", item.name)),
            None => out.push_str(&format!("    {sym} {}\n", item.name)),
        }
    }

    for w in &cat.warnings {
        out.push_str(&format!("    [warn] {w}\n"));
    }
}

fn count_action(cat: &CategoryReport, action: &ItemAction) -> usize {
    cat.items.iter().filter(|i| &i.action == action).count()
}

/// Format a `StatusReport` for terminal display or JSON.
pub fn format_status_report(report: &StatusReport, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string());
    }

    let mut out = String::new();
    for scope in &report.scopes {
        out.push_str(&format!(
            "=== harness-sync Status ({} -> {}, {}) ===\n",
            scope.from, scope.to, scope.scope
        ));
        out.push_str(&format!(
            "  Source ({:<8}): {}\n",
            scope.from.id(),
            scope.source_root.display()
        ));
        out.push_str(&format!(
            "  Target ({:<8}): {}\n",
            scope.to.id(),
            scope.target_root.display()
        ));

        format_status_list(&mut out, "Skills", &scope.skills);
        format_status_list(&mut out, "Agents", &scope.agents);
        format_status_list(&mut out, "MCP Servers", &scope.mcp);
        format_status_list(&mut out, "Plugins", &scope.plugins);
        format_status_list(&mut out, "Instructions", &scope.instructions);

        if !scope.shadowed_cli_skills.is_empty() {
            out.push_str(&format!(
                "  CLI Shadowing Warnings ({}):\n",
                scope.shadowed_cli_skills.len()
            ));
            for sw in &scope.shadowed_cli_skills {
                out.push_str(&format!(
                    "    ! Skill '{}' in {} takes priority over {} in Antigravity CLI\n",
                    sw.skill_name,
                    sw.shadowing_path.display(),
                    sw.shadowed_path.display()
                ));
            }
        }

        if !scope.hints.is_empty() {
            out.push_str("  Hints:\n");
            for h in &scope.hints {
                out.push_str(&format!("    * {h}\n"));
            }
        }
        out.push('\n');
    }

    out.trim_end().to_string()
}

fn format_status_list(out: &mut String, title: &str, entries: &[StatusEntry]) {
    out.push_str(&format!("  {title} ({}):\n", entries.len()));
    if entries.is_empty() {
        out.push_str("    (none)\n");
        return;
    }
    for e in entries {
        let tag = match e.state {
            SyncState::Synced => "synced",
            SyncState::OutOfDate => "out-of-date",
            SyncState::Unsynced => "unsynced",
            SyncState::ConflictNative => "conflict (native)",
            SyncState::NativeOnly => "native-only",
            SyncState::OrphanedManaged => "orphaned (prunable)",
            SyncState::Unsupported => "unsupported",
        };
        match &e.note {
            Some(n) => out.push_str(&format!("    - {:<28} [{tag}] {n}\n", e.name)),
            None => out.push_str(&format!("    - {:<28} [{tag}]\n", e.name)),
        }
    }
}

/// Format a `DoctorReport` for terminal display or JSON.
pub fn format_doctor_report(report: &DoctorReport, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string());
    }

    let mut out = String::new();
    out.push_str(&format!(
        "=== harness-sync Doctor (scopes: {}) ===\n",
        report.scopes_checked.join(", ")
    ));
    if report.issues.is_empty() {
        out.push_str("  All checks passed! 0 errors, 0 warnings.\n");
        return out.trim_end().to_string();
    }

    for issue in &report.issues {
        let sev = match issue.severity {
            DiagnosticSeverity::Error => "ERROR",
            DiagnosticSeverity::Warning => "WARN ",
        };
        match &issue.path {
            Some(p) => out.push_str(&format!(
                "  [{sev}] ({}/{}) {}: {}\n",
                issue.scope,
                issue.category,
                p.display(),
                issue.message
            )),
            None => out.push_str(&format!(
                "  [{sev}] ({}/{}) {}\n",
                issue.scope, issue.category, issue.message
            )),
        }
    }

    out.push_str(&format!(
        "\nSummary: {} error(s), {} warning(s).\n",
        report.error_count(),
        report.warning_count()
    ));
    out.trim_end().to_string()
}

/// Format a `VersionsReport` showing installed vs official-docs required versions for all 5 harnesses.
pub fn format_versions_report(report: &VersionsReport, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string());
    }

    let mut out = String::new();
    out.push_str(&format!(
        "=== harness-sync Harness Versions (opencode-schema: {}) ===\n",
        report.opencode_schema
    ));
    out.push_str(&format!(
        "  {:<10} {:<10} {:<12} {:<12} {:<12} {}\n",
        "HARNESS", "BINARY", "INSTALLED", "REQUIRED", "STATUS", "OFFICIAL DOCS"
    ));
    for h in &report.harnesses {
        let installed = h
            .detected_version
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let status = match h.status {
            VersionCheckStatus::Satisfied => "[OK]",
            VersionCheckStatus::Outdated => "[OUTDATED]",
            VersionCheckStatus::NotFound => "[NOT FOUND]",
            VersionCheckStatus::Unparseable => "[UNKNOWN]",
        };
        out.push_str(&format!(
            "  {:<10} {:<10} {:<12} >= {:<9} {:<12} {}\n",
            h.harness.id(),
            h.binary_name,
            installed,
            h.required_version,
            status,
            h.docs_url
        ));
    }
    out.trim_end().to_string()
}

/// Format an `UpdateReport` for terminal display or JSON.
pub fn format_update_report(report: &UpdateReport, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string());
    }

    let mut out = String::new();
    out.push_str("=== harness-sync Update ===\n");
    out.push_str(&format!("  Repository : {}\n", report.repo_url));
    let tag_suffix = report
        .target_tag
        .as_deref()
        .filter(|t| *t != report.target_ref)
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    out.push_str(&format!(
        "  Target     : {} @ {}{tag_suffix}\n",
        report.target_ref, report.target_short_sha
    ));
    if let Some(ref latest) = report.latest_tag {
        if report.target_tag.as_deref() != Some(latest.as_str()) {
            out.push_str(&format!("  Latest tag : {latest}\n"));
        }
    }
    out.push_str(&format!(
        "  Install to : {}\n",
        report.install_path.display()
    ));

    let current_desc = match (&report.previous_version, &report.previous_sha) {
        (Some(ver), Some(sha)) => format!("{ver} ({})", &sha[..sha.len().min(7)]),
        (Some(ver), None) => ver.clone(),
        (None, Some(sha)) => format!("unknown ({})", &sha[..sha.len().min(7)]),
        (None, None) => "not installed".to_string(),
    };
    out.push_str(&format!("  Current    : {current_desc}\n"));

    let status_desc = match report.status {
        UpdateStatus::AlreadyUpToDate => "already up to date".to_string(),
        UpdateStatus::UpdateAvailable => {
            "update available (run `harness-sync update` to install)".to_string()
        }
        UpdateStatus::Updated => match (&report.new_version, report.forced) {
            (Some(v), true) => format!("updated to {v} (forced)"),
            (Some(v), false) => format!("updated to {v}"),
            (None, true) => "updated (forced)".to_string(),
            (None, false) => "updated".to_string(),
        },
    };
    out.push_str(&format!("  Status     : {status_desc}\n"));

    if let Some(ref verified) = report.installed_version_output {
        out.push_str(&format!("  Verified   : {verified}\n"));
    }

    if !report.notes.is_empty() {
        out.push_str("  Notes:\n");
        for note in &report.notes {
            out.push_str(&format!("    * {note}\n"));
        }
    }

    out.trim_end().to_string()
}
