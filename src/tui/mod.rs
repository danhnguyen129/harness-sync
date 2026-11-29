pub mod app;
pub mod ui;

use std::io::{self, IsTerminal, Stdout};
use std::panic;

use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::cli::SyncOptions;
use crate::error::SyncError;
use crate::sync::overrides_from_options;
use crate::tui::app::App;

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self, SyncError> {
        enable_raw_mode().map_err(|e| SyncError::io("<terminal>", e))?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(SyncError::io("<terminal>", e));
        }
        let backend = CrosstermBackend::new(stdout);
        let terminal = match Terminal::new(backend) {
            Ok(t) => t,
            Err(e) => {
                let _ = disable_raw_mode();
                let _ = execute!(io::stdout(), LeaveAlternateScreen);
                return Err(SyncError::io("<terminal>", e));
            }
        };
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

/// Launch the interactive Ratatui TUI to pick harnesses, scope, options, and tick items to sync.
pub fn run_tui(initial_opts: SyncOptions) -> Result<(), SyncError> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(SyncError::InvalidArgument(
            "TUI requires an interactive terminal (TTY). Use `harness-sync sync ...` or pass explicit flags for non-interactive runs."
                .to_string(),
        ));
    }

    // Ensure panics always restore the terminal cleanly before printing the panic message
    let prev_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        prev_hook(info);
    }));

    let overrides = overrides_from_options(&initial_opts);
    let mut app = App::new(initial_opts, overrides);
    let mut guard = TerminalGuard::enter()?;

    loop {
        guard
            .terminal
            .draw(|frame| ui::render(frame, &app))
            .map_err(|e| SyncError::io("<terminal>", e))?;

        if app.should_quit {
            break;
        }

        match event::read().map_err(|e| SyncError::io("<terminal>", e))? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                app.handle_key(key);
            }
            _ => {}
        }
    }

    Ok(())
}
