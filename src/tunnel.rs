//! Tunnel lifecycle on top of an OpenSSH ControlMaster. The control socket
//! is the only state: no PID files, no daemon, and only the ssh master that
//! DevProxy started is ever told to exit.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::config::{Config, Host, BIND_ADDR};
use crate::error::{Error, Result};
use crate::{paths, ssh};

/// sun_path size: 104 on macOS, 108 on Linux.
#[cfg(target_os = "linux")]
const SUN_PATH_LEN: usize = 108;
#[cfg(not(target_os = "linux"))]
const SUN_PATH_LEN: usize = 104;
/// OpenSSH first binds `<path>.XXXXXXXXXXXXXXXX`, then renames it.
const SSH_TEMP_SUFFIX_LEN: usize = 17;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Running {
        pid: Option<u32>,
    },
    Stopped,
    /// A control socket exists but no master answers on it.
    Stale,
}

#[derive(Debug)]
pub struct TunnelStatus {
    pub name: String,
    pub ssh_host: String,
    pub port: u16,
    pub state: State,
}

pub enum StartOutcome {
    Started,
    AlreadyRunning,
}

pub enum StopOutcome {
    Stopped,
    NotRunning,
    CleanedStale,
}

pub enum Check {
    Ok(String),
    Warn(String),
    Fail(String),
}

pub fn socket_path(name: &str) -> Result<PathBuf> {
    let path = paths::run_dir()?.join(format!("{name}.sock"));
    if path.as_os_str().len() + SSH_TEMP_SUFFIX_LEN >= SUN_PATH_LEN {
        return Err(Error::new(format!(
            "control socket path is too long for a Unix socket: {}",
            path.display()
        )));
    }
    Ok(path)
}

pub fn state(socket: &Path, ssh_host: &str) -> Result<State> {
    if fs::symlink_metadata(socket).is_err() {
        return Ok(State::Stopped);
    }
    let out = ssh::run_captured(&ssh::control_args(socket, "check", ssh_host))?;
    if out.status.success() {
        let pid = ssh::parse_check_pid(&String::from_utf8_lossy(&out.stderr));
        Ok(State::Running { pid })
    } else {
        Ok(State::Stale)
    }
}

/// Removes a leftover control socket, but never a file of another type.
fn remove_stale(socket: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(socket) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    if !meta.file_type().is_socket() {
        return Err(Error::new(format!(
            "{} exists but is not a socket; remove it yourself",
            socket.display()
        )));
    }
    match fs::remove_file(socket) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::new(format!(
            "cannot remove {}: {e}",
            socket.display()
        ))),
    }
}

/// Friendly early error only; ExitOnForwardFailure is the real guard.
fn check_port_free(port: u16) -> Result<()> {
    match TcpListener::bind((BIND_ADDR, port)) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => Err(Error::new(format!(
            "port {port} on {BIND_ADDR} is already in use by another program"
        ))),
        Err(e) => Err(Error::new(format!("cannot bind {BIND_ADDR}:{port}: {e}"))),
    }
}

pub fn start(name: &str, host: &Host) -> Result<StartOutcome> {
    paths::ensure_run_dir()?;
    let socket = socket_path(name)?;
    match state(&socket, &host.ssh_host)? {
        State::Running { .. } => return Ok(StartOutcome::AlreadyRunning),
        State::Stale => remove_stale(&socket)?,
        State::Stopped => {}
    }
    check_port_free(host.socks_port)?;

    let status = ssh::run_interactive(&ssh::start_args(&socket, host.socks_port, &host.ssh_host))?;
    if !status.success() {
        return Err(Error::new(format!(
            "ssh failed ({status}); tunnel '{name}' was not started"
        )));
    }
    // ssh opens the control socket before it backgrounds, so this normally
    // succeeds at once; the short retry covers slow filesystems.
    for _ in 0..10 {
        if let State::Running { .. } = state(&socket, &host.ssh_host)? {
            return Ok(StartOutcome::Started);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(Error::new(format!(
        "ssh started but its control socket does not answer: {}",
        socket.display()
    )))
}

pub fn stop(name: &str, host: &Host) -> Result<StopOutcome> {
    let socket = socket_path(name)?;
    match state(&socket, &host.ssh_host)? {
        State::Stopped => Ok(StopOutcome::NotRunning),
        State::Stale => {
            remove_stale(&socket)?;
            Ok(StopOutcome::CleanedStale)
        }
        State::Running { .. } => {
            let out = ssh::run_captured(&ssh::control_args(&socket, "exit", &host.ssh_host))?;
            if out.status.success() {
                Ok(StopOutcome::Stopped)
            } else {
                Err(Error::new(format!(
                    "ssh -O exit failed: {}",
                    ssh::last_line(&out.stderr)
                )))
            }
        }
    }
}

pub fn status_all(config: &Config) -> Result<Vec<TunnelStatus>> {
    let mut list = Vec::with_capacity(config.hosts.len());
    for (name, host) in &config.hosts {
        let socket = socket_path(name)?;
        list.push(TunnelStatus {
            name: name.clone(),
            ssh_host: host.ssh_host.clone(),
            port: host.socks_port,
            state: state(&socket, &host.ssh_host)?,
        });
    }
    Ok(list)
}

/// Read-only diagnostics: resolved ssh config, then either a SOCKS5
/// greeting (tunnel running) or a non-interactive login (not running).
pub fn test(name: &str, host: &Host) -> Result<Vec<Check>> {
    let mut checks = Vec::new();

    let out = ssh::run_captured(&ssh::resolve_args(&host.ssh_host))?;
    if !out.status.success() {
        checks.push(Check::Fail(format!(
            "ssh -G failed: {}",
            ssh::last_line(&out.stderr)
        )));
        return Ok(checks);
    }
    checks.extend(describe_resolved(&String::from_utf8_lossy(&out.stdout)));

    let socket = socket_path(name)?;
    match state(&socket, &host.ssh_host)? {
        State::Running { .. } => match socks5_greeting(host.socks_port) {
            Ok(true) => checks.push(Check::Ok(format!(
                "SOCKS5 proxy answers on {BIND_ADDR}:{}",
                host.socks_port
            ))),
            Ok(false) => checks.push(Check::Fail(format!(
                "{BIND_ADDR}:{} answered, but not as a SOCKS5 proxy without auth",
                host.socks_port
            ))),
            Err(e) => checks.push(Check::Fail(format!(
                "cannot reach {BIND_ADDR}:{}: {e}",
                host.socks_port
            ))),
        },
        state => {
            if state == State::Stale {
                checks.push(Check::Warn(
                    "stale control socket found; 'start' or 'stop' will clean it up".into(),
                ));
            }
            let out = ssh::run_captured(&ssh::probe_args(&host.ssh_host))?;
            if out.status.success() {
                checks.push(Check::Ok("ssh login works (non-interactive)".into()));
            } else {
                checks.push(Check::Fail(format!(
                    "ssh login failed in batch mode: {}\n  (password or passphrase prompts are not allowed here; 'start' can still ask for them)",
                    ssh::last_line(&out.stderr)
                )));
            }
        }
    }
    Ok(checks)
}

/// Summarises `ssh -G` output and warns about forwards from ~/.ssh/config,
/// which ssh would also open whenever the tunnel starts.
fn describe_resolved(text: &str) -> Vec<Check> {
    let mut checks = Vec::new();
    let (mut user, mut hostname, mut port, mut jump) = ("", "", "", "");
    for line in text.lines() {
        let (key, value) = match line.split_once(' ') {
            Some(kv) => kv,
            None => continue,
        };
        match key {
            "user" => user = value,
            "hostname" => hostname = value,
            "port" => port = value,
            "proxyjump" => jump = value,
            "dynamicforward" | "localforward" | "remoteforward" => checks.push(Check::Warn(
                format!("ssh config also sets {key} {value}; it opens with the tunnel"),
            )),
            _ => {}
        }
    }
    let via = if jump.is_empty() || jump == "none" {
        String::new()
    } else {
        format!(" via {jump}")
    };
    checks.insert(
        0,
        Check::Ok(format!("resolves to {user}@{hostname}:{port}{via}")),
    );
    checks
}

/// Sends a SOCKS5 greeting offering "no auth" and expects it accepted.
fn socks5_greeting(port: u16) -> io::Result<bool> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_secs(3);
    let mut s = TcpStream::connect_timeout(&addr, timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    s.write_all(&[5, 1, 0])?;
    let mut reply = [0u8; 2];
    s.read_exact(&mut reply)?;
    Ok(reply == [5, 0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_resolved_warns_about_forwards() {
        let checks = describe_resolved(
            "user me\nhostname 10.0.0.5\nport 22\nproxyjump jump1\nlocalforward 8080 [x]:80\n",
        );
        match &checks[0] {
            Check::Ok(m) => assert_eq!(m, "resolves to me@10.0.0.5:22 via jump1"),
            _ => panic!("first check should be Ok"),
        }
        assert!(matches!(&checks[1], Check::Warn(m) if m.contains("localforward")));
    }

    #[test]
    fn remove_stale_refuses_regular_files() {
        let dir = std::env::temp_dir().join(format!("devproxy-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.sock");
        fs::write(&f, b"").unwrap();
        assert!(remove_stale(&f).is_err());
        assert!(f.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn port_precheck_detects_busy_port() {
        let l = TcpListener::bind((BIND_ADDR, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(check_port_free(port).is_err());
        drop(l);
        assert!(check_port_free(port).is_ok());
    }

    #[test]
    fn socks5_greeting_against_fake_server() {
        let l = TcpListener::bind((BIND_ADDR, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let h = thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut buf = [0u8; 3];
            c.read_exact(&mut buf).unwrap();
            assert_eq!(buf, [5, 1, 0]);
            c.write_all(&[5, 0]).unwrap();
        });
        assert!(socks5_greeting(port).unwrap());
        h.join().unwrap();
    }
}
