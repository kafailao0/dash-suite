//! `keep-dash` CLI entry point and terminal lifecycle.

use std::io;
use std::path::PathBuf;
use std::process;

use anyhow::{bail, Result};
use clap::Parser;
use dash_ui::terminal::{
    enable_focus_change, enter_terminal, exec_self_restart, install_signal_handlers_with_restart,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use keep_dash::app::{cleanup_terminal_on_exit, exit_code_for, App, AppExit};
use keep_dash::backend::{CliBackend, NoteBackend};
use keep_dash::config::{AppPaths, Config};
use keep_dash::diff::{import_markdown_file, parse_note_id_or_url};

/// Fast terminal notes and checklist dashboard built on `dash-ui`.
#[derive(Debug, Parser)]
#[command(name = "keep-dash", version, about)]
struct Cli {
    /// Focus and open a specific note ID or Google Keep URL on startup (unfolding it if folded)
    #[arg(long)]
    note: Option<String>,

    /// Path to a custom config.toml file
    #[arg(long)]
    config: Option<PathBuf>,

    /// Background sync polling interval in seconds while focused & active (0 disables periodic polling)
    #[arg(long = "poll-interval", default_value_t = 60)]
    poll_interval: u64,

    /// Import a local Markdown file as a new note/checklist via the configured backend and exit
    #[arg(long)]
    import: Option<PathBuf>,
}

#[tokio::main]
async fn main() {
    let code = match real_main().await {
        Ok(c) => c,
        Err(err) => {
            cleanup_terminal_on_exit(AppExit::Quit);
            eprintln!("keep-dash error: {err:#}");
            1
        }
    };
    if code != 0 {
        process::exit(code);
    }
}

async fn real_main() -> Result<i32> {
    let cli = Cli::parse();
    let paths = AppPaths::resolve()?;
    let config_path = cli.config.unwrap_or_else(|| paths.config_file.clone());
    let config = Config::load(&config_path)?;

    let parsed_note_id = cli.note.as_deref().map(parse_note_id_or_url);

    if let Some(import_path) = cli.import {
        if config.cli.is_unconfigured() {
            bail!(
                "Cannot import {}: configure [cli] command in {}",
                import_path.display(),
                config_path.display()
            );
        }
        let req = import_markdown_file(&import_path)?;
        let backend = CliBackend::new(config.cli.clone());
        let created = backend.create(req).await?;
        let display_title = if created.title.trim().is_empty() {
            "(untitled)"
        } else {
            created.title.trim()
        };
        println!("Imported note {}: {}", created.id, display_title);
        if parsed_note_id.is_none() {
            return Ok(0);
        }
    }

    let signals = install_signal_handlers_with_restart()?;
    enter_terminal()?;
    let _ = enable_focus_change(&mut io::stdout());

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let run_result = {
        let mut app = App::new(
            config,
            config_path,
            paths,
            parsed_note_id,
            cli.poll_interval,
        )?;
        app.run(&mut terminal, signals.should_exit, signals.should_restart)
            .await
    };

    match run_result {
        Ok(AppExit::Restart) => {
            cleanup_terminal_on_exit(AppExit::Restart);
            let _ = exec_self_restart();
            Ok(exit_code_for(AppExit::Restart))
        }
        Ok(exit) => {
            cleanup_terminal_on_exit(exit);
            Ok(exit_code_for(exit))
        }
        Err(err) => {
            cleanup_terminal_on_exit(AppExit::Quit);
            Err(err)
        }
    }
}
