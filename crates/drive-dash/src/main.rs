//! `drive-dash` CLI entry point and terminal lifecycle.

use std::io;
use std::path::PathBuf;
use std::process;

use anyhow::Result;
use clap::Parser;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use dash_auth::run_login_flow;
use dash_ui::terminal::{
    enable_focus_change, enter_terminal, exec_self_restart, install_signal_handlers_with_restart,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use drive_dash::app::{cleanup_terminal_on_exit, exit_code_for, App, AppExit};
use drive_dash::config::{AppPaths, Config};

/// Yazi-style Google Drive TUI file manager built on `dash-ui` and `dash-auth`.
#[derive(Debug, Parser)]
#[command(name = "drive-dash", version, about)]
struct Cli {
    /// Run headless OAuth 2.0 PKCE login flow (shared with gmail-dash in ~/.config/dash-suite/google/)
    #[arg(long)]
    login: bool,

    /// Override OAuth loopback listener port (default from config: 8765)
    #[arg(long)]
    port: Option<u16>,

    /// Override OAuth client secret JSON path
    #[arg(long = "client-secret")]
    client_secret: Option<PathBuf>,

    /// Isolate Google credentials, cache, and UI state for a named account
    #[arg(long)]
    account: Option<String>,

    /// Open directly to a Google Drive file/folder ID or URL on startup
    #[arg(long)]
    open: Option<String>,

    /// Path to a custom config.toml file
    #[arg(long)]
    config: Option<PathBuf>,

    /// Browse cached Drive listings offline without live API calls
    #[arg(long)]
    offline: bool,

    /// Background refresh interval in seconds while focused (0 disables periodic refresh)
    #[arg(long = "poll-interval", default_value_t = 60)]
    poll_interval: u64,
}

#[tokio::main]
async fn main() {
    let code = match real_main().await {
        Ok(c) => c,
        Err(err) => {
            let _ = execute!(io::stdout(), DisableMouseCapture);
            cleanup_terminal_on_exit(AppExit::Quit);
            eprintln!("drive-dash error: {err:#}");
            1
        }
    };
    if code != 0 {
        process::exit(code);
    }
}

async fn real_main() -> Result<i32> {
    let cli = Cli::parse();
    let paths = AppPaths::resolve(cli.account.as_deref())?;
    let config_path = cli.config.unwrap_or_else(|| paths.config_file.clone());
    let mut config = Config::load(&config_path)?;

    if let Some(port) = cli.port {
        config.oauth_port = port;
    }
    if let Some(secret) = cli.client_secret {
        config.client_secret_path = Some(secret);
    }

    if cli.login {
        paths.ensure_dirs()?;
        let secret_path = config.resolved_client_secret_path(&paths);
        let scopes = config.required_scopes();
        run_login_flow(
            "drive-dash",
            &secret_path,
            &paths.token_file,
            config.oauth_port,
            &scopes,
        )
        .await?;
        return Ok(0);
    }

    let signals = install_signal_handlers_with_restart()?;
    enter_terminal()?;
    let _ = enable_focus_change(&mut io::stdout());
    let _ = execute!(io::stdout(), EnableMouseCapture);

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let run_result = {
        let mut app = App::new(
            config,
            config_path,
            paths,
            cli.open,
            cli.offline,
            cli.poll_interval,
        )?;
        app.run(&mut terminal, signals.should_exit, signals.should_restart)
            .await
    };

    let _ = execute!(io::stdout(), DisableMouseCapture);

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
