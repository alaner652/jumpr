mod browser;
mod cli;
mod config;
mod error;
mod managed;
mod paths;
mod ssh;
mod sshroute;
mod tunnel;

fn main() {
    std::process::exit(cli::run());
}
