//! `gdocs-dash` CLI entry point and terminal lifecycle.

use std::io::{self, Write};
use std::process;

use anyhow::Result;
use clap::Parser;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use dash_auth::run_login_flow;
use dash_ui::terminal::{
    enter_terminal, exec_self_restart, install_signal_handlers_with_restart, is_kitty,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use gdocs_dash::app::{cleanup_terminal_on_exit, exit_code_for, App, AppExit};
use gdocs_dash::cli::Cli;
use gdocs_dash::config::{AppPaths, Config};

#[tokio::main]
async fn main() {
    let code = match real_main().await {
        Ok(c) => c,
        Err(err) => {
            let _ = execute!(io::stdout(), DisableMouseCapture);
            cleanup_terminal_on_exit(AppExit::Quit);
            eprintln!("gdocs-dash error: {err:#}");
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
    let config_path = cli
        .config
        .clone()
        .unwrap_or_else(|| paths.config_file.clone());
    let mut config = Config::load(&config_path)?;

    if let Some(port) = cli.port {
        config.oauth_port = port;
    }
    if let Some(secret) = cli.client_secret.clone() {
        config.client_secret_path = Some(secret);
    }
    let poll_interval = cli.poll_interval.unwrap_or(config.poll_interval_secs);

    if cli.wants_auth_status() {
        let secret_path = config.resolved_client_secret_path(&paths);
        println!("gdocs-dash auth status");
        println!(
            "  Account       : {}",
            paths.account.as_deref().unwrap_or("default")
        );
        println!(
            "  Client secret : {} ({})",
            secret_path.display(),
            if secret_path.exists() {
                "present"
            } else {
                "missing"
            }
        );
        println!(
            "  Token file    : {} ({})",
            paths.token_file.display(),
            if paths.token_file.exists() {
                "present"
            } else {
                "missing"
            }
        );
        println!("  Scopes        : {}", config.required_scopes().join(", "));
        return Ok(0);
    }

    if cli.wants_login() {
        paths.ensure_dirs()?;
        let secret_path = config.resolved_client_secret_path(&paths);
        let scopes = config.required_scopes();
        run_login_flow(
            "gdocs-dash",
            &secret_path,
            &paths.token_file,
            config.oauth_port,
            &scopes,
        )
        .await?;
        return Ok(0);
    }

    let launch_target = cli.resolved_target();

    let signals = install_signal_handlers_with_restart()?;
    // Install panic hook that resets OSC 12 cursor color & cursor shape before printing panic!
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut out = io::stdout();
        let _ = out.write_all(b"\x1b[0 q\x1b]112\x07");
        let _ = out.flush();
        let _ = execute!(out, DisableMouseCapture);
        let _ = dash_ui::terminal::restore_terminal();
        default_hook(info);
    }));
    enter_terminal()?;
    let _ = execute!(io::stdout(), EnableMouseCapture);
    let kitty_kbd = is_kitty();
    if kitty_kbd {
        let _ = execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
    }

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let run_result = {
        let mut app = App::new(
            config,
            config_path,
            paths,
            launch_target,
            cli.offline,
            poll_interval,
        )?;
        app.run(&mut terminal, signals.should_exit, signals.should_restart)
            .await
    };

    if kitty_kbd {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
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
