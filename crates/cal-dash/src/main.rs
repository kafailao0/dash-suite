//! `cal-dash` CLI entry point and terminal lifecycle.

use std::io;
use std::path::PathBuf;
use std::process;

use anyhow::Result;
use clap::Parser;
use dash_auth::run_login_flow;
use dash_ui::terminal::{
    enable_focus_change, enter_terminal, exec_self_restart, install_signal_handlers_with_restart,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use cal_dash::app::{cleanup_terminal_on_exit, exit_code_for, parse_cli_date, App, AppExit};
use cal_dash::config::{AppPaths, Config};

/// Rich Google Calendar terminal dashboard built on `dash-ui` and `dash-auth`.
#[derive(Debug, Parser)]
#[command(name = "cal-dash", version, about)]
struct Cli {
    /// Run headless OAuth 2.0 PKCE login flow (shared in ~/.config/dash-suite/google/)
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

    /// Path to a custom config.toml file
    #[arg(long)]
    config: Option<PathBuf>,

    /// Browse cached calendar offline without live API calls
    #[arg(long)]
    offline: bool,

    /// Jump directly to a Google Calendar event ID or iCalendar UID on startup
    #[arg(long)]
    event: Option<String>,

    /// Jump directly to a specific date (YYYY-MM-DD) on startup
    #[arg(long)]
    date: Option<String>,

    /// Background sync interval in seconds (0 disables periodic sync)
    #[arg(long = "poll-interval", default_value_t = 600)]
    poll_interval: u64,
}

#[tokio::main]
async fn main() {
    let code = match real_main().await {
        Ok(c) => c,
        Err(err) => {
            cleanup_terminal_on_exit(AppExit::Quit);
            eprintln!("cal-dash error: {err:#}");
            1
        }
    };
    if code != 0 {
        process::exit(code);
    }
}

async fn real_main() -> Result<i32> {
    let cli = Cli::parse();
    let startup_date = match cli.date.as_deref() {
        Some(raw) => Some(parse_cli_date(raw)?),
        None => None,
    };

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
            "cal-dash",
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

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let run_result = {
        let mut app = App::new(
            config,
            config_path,
            paths,
            cli.event,
            startup_date,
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
