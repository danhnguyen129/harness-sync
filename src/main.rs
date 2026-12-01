use std::io::IsTerminal;
use std::process::ExitCode;

use clap::Parser;

use harness_sync::cli::{Cli, Command, SyncFlags, SyncOptions};
use harness_sync::output::{
    format_doctor_report, format_status_report, format_sync_report, format_update_report,
    format_versions_report,
};
use harness_sync::status::{run_doctor, run_status, run_versions};
use harness_sync::sync::run_sync;
use harness_sync::tui::run_tui;
use harness_sync::update::{run_update, UpdateOptions};

fn main() -> ExitCode {
    let cli = Cli::parse();

    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode, harness_sync::error::SyncError> {
    match cli.command {
        None => {
            let opts = SyncOptions::from_args(&cli.common, &cli.sync_opts);
            let bare_invocation = std::env::args_os().len() == 1;
            if bare_invocation && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
            {
                run_tui(opts)?;
                return Ok(ExitCode::SUCCESS);
            }
            let report = run_sync(&opts)?;
            if !opts.quiet {
                println!("{}", format_sync_report(&report, opts.json, opts.verbose));
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Tui { common, sync_opts }) => {
            let merged_common = cli.common.merge_with(&common);
            let merged_flags = cli.sync_opts.merge_with(&sync_opts);
            let opts = SyncOptions::from_args(&merged_common, &merged_flags);
            run_tui(opts)?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Sync { common, sync_opts }) => {
            let merged_common = cli.common.merge_with(&common);
            let merged_flags = cli.sync_opts.merge_with(&sync_opts);
            let opts = SyncOptions::from_args(&merged_common, &merged_flags);
            let report = run_sync(&opts)?;
            if !opts.quiet {
                println!("{}", format_sync_report(&report, opts.json, opts.verbose));
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Status { common }) => {
            let merged_common = cli.common.merge_with(&common);
            let opts = SyncOptions::from_args(&merged_common, &SyncFlags::default());
            let report = run_status(&opts)?;
            if !opts.quiet {
                println!("{}", format_status_report(&report, opts.json));
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Doctor { common, warn_only }) => {
            let merged_common = cli.common.merge_with(&common);
            let opts = SyncOptions::from_args(&merged_common, &SyncFlags::default());
            let report = run_doctor(&opts)?;
            if !opts.quiet {
                println!("{}", format_doctor_report(&report, opts.json));
            }
            if !warn_only && report.error_count() > 0 {
                Ok(ExitCode::FAILURE)
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        Some(Command::Versions { common }) => {
            let merged_common = cli.common.merge_with(&common);
            let opts = SyncOptions::from_args(&merged_common, &SyncFlags::default());
            let report = run_versions(&opts);
            if !opts.quiet {
                println!("{}", format_versions_report(&report, opts.json));
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Update {
            check,
            force,
            repo,
            git_ref,
            latest_tag,
            install_dir,
            json,
            verbose,
            quiet,
        }) => {
            let opts = UpdateOptions {
                repo_url: repo,
                git_ref,
                latest_tag,
                install_dir,
                check_only: check || cli.sync_opts.dry_run,
                force: force || cli.sync_opts.force,
                json: json || cli.common.json,
                verbose: verbose || cli.common.verbose,
                quiet: quiet || cli.common.quiet,
            };
            let report = run_update(&opts)?;
            if !opts.quiet {
                println!("{}", format_update_report(&report, opts.json));
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}
