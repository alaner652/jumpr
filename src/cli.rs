//! Argument parsing and all terminal output.

use clap::{Parser, Subcommand};

use crate::browser::{self, Browser};
use crate::config::{Config, BIND_ADDR};
use crate::error::Result;
use crate::paths;
use crate::sshroute;
use crate::tunnel::{self, Check, StartOutcome, State, StopOutcome};

#[derive(Parser)]
#[command(
    name = "devproxy",
    version,
    about = "SOCKS5 proxies through SSH jump hosts, using the system OpenSSH"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the SOCKS5 proxy for a host
    Start { name: String },
    /// Stop the SOCKS5 proxy for a host
    Stop { name: String },
    /// Show the state of every configured proxy
    Status,
    /// Check ssh config, login and the proxy for a host
    Test { name: String },
    /// Point a browser at the proxies once (falls back to direct when none runs)
    Browser {
        #[command(subcommand)]
        action: BrowserAction,
    },
    /// Route your own ssh through a running tunnel (direct otherwise)
    Ssh {
        #[command(subcommand)]
        action: SshAction,
    },
    /// Used by ~/.ssh/config: succeeds while a tunnel runs
    #[command(hide = true)]
    SshRoute,
    /// Used by ~/.ssh/config: ProxyCommand through the running tunnel
    #[command(hide = true)]
    SshConnect { host: String, port: u16 },
}

#[derive(Subcommand)]
enum SshAction {
    /// Add the routing block to the end of ~/.ssh/config
    Setup,
    /// Remove the routing block from ~/.ssh/config
    Remove,
}

#[derive(Subcommand)]
enum BrowserAction {
    /// Configure the browser's default profile
    Setup {
        #[arg(value_enum, default_value = "zen")]
        browser: Browser,
    },
    /// Undo setup (quit the browser first)
    Remove {
        #[arg(value_enum, default_value = "zen")]
        browser: Browser,
    },
}

pub fn run() -> i32 {
    let cli = Cli::parse();
    match execute(cli.command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("devproxy: {e}");
            1
        }
    }
}

fn execute(command: Command) -> Result<i32> {
    if let Command::SshRoute = command {
        // Runs on every ssh invocation: silent, and any problem means "no".
        let route = paths::config_file()
            .and_then(|p| Config::load(&p))
            .map(|c| sshroute::should_route(&c))
            .unwrap_or(false);
        return Ok(if route { 0 } else { 1 });
    }
    let config_path = paths::config_file()?;
    let config = Config::load(&config_path)?;
    match command {
        Command::Start { name } => {
            let host = config.host(&name)?;
            let addr = format!("socks5://{BIND_ADDR}:{}", host.socks_port);
            browser::refresh_pac(&config)?;
            match tunnel::start(&name, host)? {
                StartOutcome::Started => println!("{name}: started, proxy at {addr}"),
                StartOutcome::AlreadyRunning => {
                    println!("{name}: already running, proxy at {addr}")
                }
            }
            Ok(0)
        }
        Command::Stop { name } => {
            let host = config.host(&name)?;
            match tunnel::stop(&name, host)? {
                StopOutcome::Stopped => println!("{name}: stopped"),
                StopOutcome::NotRunning => println!("{name}: not running"),
                StopOutcome::CleanedStale => {
                    println!("{name}: not running (removed stale control socket)")
                }
            }
            Ok(0)
        }
        Command::Status => {
            let list = tunnel::status_all(&config)?;
            if list.is_empty() {
                println!("no hosts configured in {}", config_path.display());
                return Ok(0);
            }
            let rows: Vec<(&str, u16, String, &str)> = list
                .iter()
                .map(|t| {
                    let state = match &t.state {
                        State::Running { pid: Some(pid) } => format!("running (pid {pid})"),
                        State::Running { pid: None } => "running".to_string(),
                        State::Stopped => "stopped".to_string(),
                        State::Stale => "stale".to_string(),
                    };
                    (t.name.as_str(), t.port, state, t.ssh_host.as_str())
                })
                .collect();
            let nw = rows.iter().map(|r| r.0.len()).max().unwrap_or(0).max(4);
            let sw = rows.iter().map(|r| r.2.len()).max().unwrap_or(0).max(5);
            println!("{:<nw$}  {:<5}  {:<sw$}  SSH HOST", "NAME", "PORT", "STATE");
            for (name, port, state, ssh_host) in &rows {
                println!("{name:<nw$}  {port:<5}  {state:<sw$}  {ssh_host}");
            }
            Ok(0)
        }
        Command::Test { name } => {
            let host = config.host(&name)?;
            let mut failed = false;
            for check in tunnel::test(&name, host)? {
                match check {
                    Check::Ok(m) => println!("ok    {m}"),
                    Check::Warn(m) => println!("warn  {m}"),
                    Check::Fail(m) => {
                        failed = true;
                        println!("FAIL  {m}");
                    }
                }
            }
            Ok(if failed { 1 } else { 0 })
        }
        Command::Browser {
            action: BrowserAction::Setup { browser: b },
        } => {
            let out = browser::setup(b, &config)?;
            println!(
                "{}: configured profile {}",
                b.label(),
                out.profile.display()
            );
            println!("  proxy while a tunnel runs, direct connection otherwise");
            if out.browser_running {
                println!("  restart {} once to apply", b.label());
            }
            Ok(0)
        }
        Command::Browser {
            action: BrowserAction::Remove { browser: b },
        } => {
            let profile = browser::remove(b)?;
            println!(
                "{}: removed devproxy settings from {}",
                b.label(),
                profile.display()
            );
            Ok(0)
        }
        Command::Ssh {
            action: SshAction::Setup,
        } => {
            let path = sshroute::setup()?;
            println!("ssh: routing block added to the end of {}", path.display());
            println!("  ssh goes through a running tunnel, directly otherwise");
            Ok(0)
        }
        Command::Ssh {
            action: SshAction::Remove,
        } => {
            let path = sshroute::remove()?;
            println!("ssh: routing block removed from {}", path.display());
            Ok(0)
        }
        Command::SshRoute => unreachable!("handled above"),
        Command::SshConnect { host, port } => {
            sshroute::connect(&config, &host, port)?;
            Ok(0)
        }
    }
}
