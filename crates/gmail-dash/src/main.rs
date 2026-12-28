//! `gmail-dash` CLI entry point and terminal lifecycle.

use std::io;
use std::path::PathBuf;
use std::process;

use anyhow::Result;
use clap::Parser;
use dash_ui::terminal::{
    enable_focus_change, enter_terminal, exec_self_restart, install_signal_handlers_with_restart,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use gmail_dash::app::{cleanup_terminal_on_exit, exit_code_for, App, AppExit};
use gmail_dash::auth::run_login_flow;
use gmail_dash::config::{AppPaths, Config};

/// Fast terminal dashboard for Gmail built on `dash-ui`.
#[derive(Debug, Parser)]
#[command(name = "gmail-dash", version, about)]
struct Cli {
    /// Run headless OAuth 2.0 PKCE login flow (prints authorization URL and `ssh -L` command)
    #[arg(long)]
    login: bool,

    /// Opt-in to Google Calendar API scope (for RSVP updates)
    #[arg(long)]
    calendar: bool,

    /// Opt-in to Google Drive API scope (for Google Docs comment reply/resolve)
    #[arg(long)]
    drive: bool,

    /// Opt-in to Google People API scope (for Google Contacts autocomplete)
    #[arg(long)]
    contacts: bool,

    /// Opt-in to Gmail settings.basic scope (for creating persistent Gmail filters)
    #[arg(long)]
    filters: bool,

    /// Override OAuth loopback listener port (default from config: 8765)
    #[arg(long)]
    port: Option<u16>,

    /// Override OAuth client secret JSON path
    #[arg(long = "client-secret")]
    client_secret: Option<PathBuf>,

    /// Isolate token, cache, and UI state for a named account
    #[arg(long)]
    account: Option<String>,

    /// Open directly to a specific Gmail thread ID on startup
    #[arg(long)]
    thread: Option<String>,

    /// Path to a custom config.toml file
    #[arg(long)]
    config: Option<PathBuf>,

    /// Browse cached threads offline without OAuth login or live Gmail API calls
    #[arg(long)]
    offline: bool,

    /// Background sync polling interval in seconds while focused (0 disables periodic polling)
    #[arg(long = "poll-interval", default_value_t = 60)]
    poll_interval: u64,
}

#[tokio::main]
async fn main() {
    let code = match real_main().await {
        Ok(c) => c,
        Err(err) => {
            cleanup_terminal_on_exit(AppExit::Quit);
            eprintln!("gmail-dash error: {err:#}");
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

    if cli.calendar {
        config.enable_calendar = true;
    }
    if cli.drive {
        config.enable_drive = true;
    }
    if cli.contacts {
        config.enable_contacts = true;
    }
    if cli.filters {
        config.enable_filters = true;
    }
    if let Some(port) = cli.port {
        config.oauth_port = port;
    }
    if let Some(secret) = cli.client_secret {
        config.client_secret_path = Some(secret);
    }

    if cli.login {
        run_login_flow(&config, &paths).await?;
        return Ok(0);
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
            cli.thread,
            cli.offline,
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
