//! `keep-dash` CLI entry point and terminal lifecycle.

use std::io;
use std::path::PathBuf;
use std::process;

use anyhow::Result;
use clap::Parser;
use dash_ui::terminal::{enter_terminal, install_signal_handlers};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use keep_dash::app::{cleanup_terminal_on_exit, exit_code_for, App, AppExit};
use keep_dash::config::{AppPaths, Config};

/// Fast terminal notes and checklist dashboard built on `dash-ui`.
#[derive(Debug, Parser)]
#[command(name = "keep-dash", version, about)]
struct Cli {
    /// Focus and open a specific note ID on startup (unfolding it if folded)
    #[arg(long)]
    note: Option<String>,

    /// Path to a custom config.toml file
    #[arg(long)]
    config: Option<PathBuf>,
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

    let should_exit = install_signal_handlers()?;
    enter_terminal()?;

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let run_result = {
        let mut app = App::new(config, config_path, paths, cli.note)?;
        app.run(&mut terminal, should_exit).await
    };

    match run_result {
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
