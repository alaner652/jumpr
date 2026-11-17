//! Builds argv for the system `ssh` and runs it. Never goes through a shell.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Output, Stdio};

use crate::config::BIND_ADDR;
use crate::error::{Error, Result};
use crate::sshroute::INNER_ENV;

/// `$DEVPROXY_SSH` overrides the ssh binary (used for testing).
pub fn program() -> OsString {
    std::env::var_os("DEVPROXY_SSH")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ssh".into())
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// Master connection with a dynamic (SOCKS) forward on loopback.
pub fn start_args(socket: &Path, port: u16, ssh_host: &str) -> Vec<OsString> {
    let mut a = args(&["-M", "-S"]);
    a.push(socket.into());
    a.extend(args(&["-f", "-N", "-D"]));
    a.push(format!("{BIND_ADDR}:{port}").into());
    for opt in [
        "ExitOnForwardFailure=yes",
        "ControlPersist=no",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
    ] {
        a.push("-o".into());
        a.push(opt.into());
    }
    a.push("--".into());
    a.push(ssh_host.into());
    a
}

/// `ssh -S <socket> -O <op> -- <host>` for `check` and `exit`.
pub fn control_args(socket: &Path, op: &str, ssh_host: &str) -> Vec<OsString> {
    let mut a = args(&["-S"]);
    a.push(socket.into());
    a.extend(args(&["-O", op, "--", ssh_host]));
    a
}

/// Prints the effective client config for a host without connecting.
pub fn resolve_args(ssh_host: &str) -> Vec<OsString> {
    args(&["-G", "--", ssh_host])
}

/// Non-interactive login check that sets up no forwards.
pub fn probe_args(ssh_host: &str) -> Vec<OsString> {
    args(&[
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ClearAllForwardings=yes",
        "-T",
        "--",
        ssh_host,
        "true",
    ])
}

fn spawn_error(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::NotFound {
        Error::new(format!(
            "'{}' not found in PATH",
            program().to_string_lossy()
        ))
    } else {
        Error::new(format!("cannot run ssh: {e}"))
    }
}

/// Every ssh DevProxy runs is marked so the user's ssh config does not
/// route it back through a tunnel.
fn command(argv: &[OsString]) -> Command {
    let mut c = Command::new(program());
    c.args(argv).env(INNER_ENV, "1");
    c
}

/// Runs ssh attached to the terminal so it can ask for passwords or
/// passphrases. stderr is inherited rather than piped: with `-f` the
/// backgrounded ssh keeps it open, so reading a pipe would never finish.
pub fn run_interactive(argv: &[OsString]) -> Result<ExitStatus> {
    command(argv)
        .stdout(Stdio::null())
        .status()
        .map_err(spawn_error)
}

/// Runs a short-lived ssh command and captures its output.
pub fn run_captured(argv: &[OsString]) -> Result<Output> {
    command(argv)
        .stdin(Stdio::null())
        .output()
        .map_err(spawn_error)
}

/// Extracts N from `Master running (pid=N)`.
pub fn parse_check_pid(stderr: &str) -> Option<u32> {
    let rest = &stderr[stderr.find("pid=")? + 4..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Last non-empty line of ssh's stderr, for short error messages.
pub fn last_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(a: &[OsString]) -> Vec<&str> {
        a.iter().map(|s| s.to_str().unwrap()).collect()
    }

    #[test]
    fn start_args_bind_loopback_and_end_options() {
        let a = start_args(Path::new("/r/work.sock"), 1080, "work-jump");
        assert_eq!(
            strs(&a),
            [
                "-M",
                "-S",
                "/r/work.sock",
                "-f",
                "-N",
                "-D",
                "127.0.0.1:1080",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ControlPersist=no",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "--",
                "work-jump",
            ]
        );
        assert!(!strs(&a).iter().any(|s| s.contains("StrictHostKeyChecking")));
    }

    #[test]
    fn control_args_shape() {
        let a = control_args(Path::new("/r/a.sock"), "check", "h");
        assert_eq!(strs(&a), ["-S", "/r/a.sock", "-O", "check", "--", "h"]);
    }

    #[test]
    fn probe_is_batch_and_forward_free() {
        let a = strs(&probe_args("h")).join(" ");
        assert!(a.contains("BatchMode=yes"));
        assert!(a.contains("ClearAllForwardings=yes"));
        assert!(a.ends_with("-- h true"));
    }

    #[test]
    fn parses_pid() {
        assert_eq!(parse_check_pid("Master running (pid=4242)\r\n"), Some(4242));
        assert_eq!(parse_check_pid("Control socket connect: refused"), None);
    }

    #[test]
    fn last_line_skips_blanks() {
        assert_eq!(last_line(b"a\nbad thing\n\n"), "bad thing");
        assert_eq!(last_line(b""), "");
    }
}
