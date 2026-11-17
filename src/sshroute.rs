//! Routes the user's own ssh through a running tunnel.
//!
//! Setup appends a marked block to the end of ~/.ssh/config:
//!
//! ```text
//! Match exec "'<devproxy>' ssh-route"
//!     ProxyCommand '<devproxy>' ssh-connect %h %p
//! ```
//!
//! `ssh-route` succeeds only while a tunnel runs, so without one ssh behaves
//! exactly as before. Being last, the block never overrides a ProxyJump or
//! ProxyCommand the user set (ssh keeps the first value it reads). DevProxy's
//! own ssh runs with `DEVPROXY_INNER` set so the tunnel never routes itself.

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::managed::{self, read_or_empty};
use crate::{paths, tunnel};

/// Set on every ssh DevProxy runs; `ssh-route` declines when it is present.
pub const INNER_ENV: &str = "DEVPROXY_INNER";

const BEGIN: &str = "# BEGIN devproxy (managed block, remove with: devproxy ssh remove)";
const END: &str = "# END devproxy";

/// Port of the first running tunnel (by name): its control socket exists
/// and its SOCKS port accepts connections. Spawns no ssh, so it stays fast
/// enough to run on every ssh invocation.
pub fn active_port(config: &Config) -> Option<u16> {
    config.hosts.iter().find_map(|(name, host)| {
        let socket = tunnel::socket_path(name).ok()?;
        fs::symlink_metadata(&socket).ok()?;
        let addr = SocketAddr::from(([127, 0, 0, 1], host.socks_port));
        TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
        Some(host.socks_port)
    })
}

pub fn should_route(config: &Config) -> bool {
    env::var_os(INNER_ENV).is_none() && active_port(config).is_some()
}

/// ProxyCommand body: SOCKS5 CONNECT through the tunnel, then relay
/// stdin/stdout. The host name is resolved on the far side.
pub fn connect(config: &Config, host: &str, port: u16) -> Result<()> {
    let socks_port = active_port(config).ok_or_else(|| Error::new("no tunnel is running"))?;
    let addr = SocketAddr::from(([127, 0, 0, 1], socks_port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|e| Error::new(format!("cannot reach {addr}: {e}")))?;
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    socks5_connect(&mut stream, host, port)
        .map_err(|e| Error::new(format!("SOCKS5 connect to {host}:{port}: {e}")))?;
    stream.set_read_timeout(None).ok();
    relay(stream).map_err(|e| Error::new(format!("relay: {e}")))
}

fn socks5_connect<S: Read + Write>(s: &mut S, host: &str, port: u16) -> io::Result<()> {
    let bad = |m: String| io::Error::other(m);
    let name = host.as_bytes();
    if name.is_empty() || name.len() > 255 {
        return Err(bad("host name must be 1-255 bytes".into()));
    }
    s.write_all(&[5, 1, 0])?;
    let mut reply = [0u8; 2];
    s.read_exact(&mut reply)?;
    if reply != [5, 0] {
        return Err(bad("proxy refused the no-auth method".into()));
    }
    let mut req = vec![5, 1, 0, 3, name.len() as u8];
    req.extend_from_slice(name);
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req)?;

    // OpenSSH closes the connection instead of replying when the jump host
    // cannot reach the target.
    let mut head = [0u8; 4];
    s.read_exact(&mut head).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            bad("the jump host could not connect to the target".into())
        } else {
            e
        }
    })?;
    if head[0] != 5 {
        return Err(bad("not a SOCKS5 reply".into()));
    }
    if head[1] != 0 {
        return Err(bad(socks5_reply_text(head[1]).into()));
    }
    let addr_len = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut n = [0u8; 1];
            s.read_exact(&mut n)?;
            n[0] as usize
        }
        _ => return Err(bad("unknown address type in reply".into())),
    };
    let mut rest = vec![0u8; addr_len + 2];
    s.read_exact(&mut rest)
}

fn socks5_reply_text(code: u8) -> &'static str {
    match code {
        1 => "general failure (the jump host could not connect)",
        2 => "not allowed by the jump host",
        3 => "network unreachable from the jump host",
        4 => "host unreachable from the jump host",
        5 => "connection refused by the target",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unknown error",
    }
}

/// Copies stdin to the socket and the socket to stdout, unbuffered.
fn relay(stream: TcpStream) -> io::Result<()> {
    let mut up = stream.try_clone()?;
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 16 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if up.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = up.shutdown(Shutdown::Write);
    });
    let mut down = stream;
    let mut stdout = io::stdout().lock();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = down.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        stdout.write_all(&buf[..n])?;
        stdout.flush()?;
    }
}

fn ssh_config_path() -> Result<PathBuf> {
    Ok(paths::home()?.join(".ssh").join("config"))
}

/// ssh runs both lines through the shell, so the path is single-quoted and
/// must not contain a quote or `%` (ssh token) or a newline.
fn block(exe: &str) -> Result<String> {
    if exe.contains(['\'', '%', '\n', '"']) {
        return Err(Error::new(format!(
            "cannot use devproxy from this path in ssh config: {exe}"
        )));
    }
    Ok(format!(
        "{BEGIN}\n\
         Match exec \"'{exe}' ssh-route\"\n    \
         ProxyCommand '{exe}' ssh-connect %h %p\n\
         {END}\n"
    ))
}

pub fn setup() -> Result<PathBuf> {
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| Error::new(format!("cannot find the devproxy binary: {e}")))?;
    let block = block(&exe.to_string_lossy())?;
    let path = ssh_config_path()?;
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| Error::new(format!("cannot create {}: {e}", dir.display())))?;
    }
    let text = managed::with_block(&read_or_empty(&path)?, BEGIN, END, Some(&block));
    managed::write_atomic(&path, &text, 0o600)?;
    Ok(path)
}

pub fn remove() -> Result<PathBuf> {
    let path = ssh_config_path()?;
    let old = read_or_empty(&path)?;
    let text = managed::with_block(&old, BEGIN, END, None);
    if text != old {
        managed::write_atomic(&path, &text, 0o600)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Scripted peer: replies come from `input`, requests land in `output`.
    struct Fake {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.input.read(b)
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn socks5_connect_sends_domain_request() {
        let mut f = Fake {
            input: Cursor::new(vec![5, 0, 5, 0, 0, 1, 10, 0, 0, 1, 0, 22]),
            output: Vec::new(),
        };
        socks5_connect(&mut f, "db01", 22).unwrap();
        assert_eq!(
            f.output,
            [5, 1, 0, 5, 1, 0, 3, 4, b'd', b'b', b'0', b'1', 0, 22]
        );
    }

    #[test]
    fn socks5_connect_reports_failure_code() {
        let mut f = Fake {
            input: Cursor::new(vec![5, 0, 5, 4, 0, 1, 0, 0, 0, 0, 0, 0]),
            output: Vec::new(),
        };
        let e = socks5_connect(&mut f, "x", 22).unwrap_err();
        assert!(e.to_string().contains("host unreachable"));
    }

    #[test]
    fn block_quotes_path_and_rejects_unsafe_ones() {
        let b = block("/Users/me/.cargo/bin/devproxy").unwrap();
        assert!(b.contains("Match exec \"'/Users/me/.cargo/bin/devproxy' ssh-route\"\n"));
        assert!(b.contains("    ProxyCommand '/Users/me/.cargo/bin/devproxy' ssh-connect %h %p\n"));
        assert!(block("/a'b/devproxy").is_err());
        assert!(block("/a%b/devproxy").is_err());
    }
}
