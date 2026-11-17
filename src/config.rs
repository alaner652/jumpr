use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;

use crate::error::{Error, Result};

/// Proxies only ever listen on loopback; this is not configurable.
pub const BIND_ADDR: &str = "127.0.0.1";

const MAX_NAME_LEN: usize = 32;
const MIN_PORT: u16 = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// Destination passed to `ssh`: an alias from ~/.ssh/config or `user@host`.
    pub ssh_host: String,
    pub socks_port: u16,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub hosts: BTreeMap<String, Host>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::new(format!(
                    "config file not found: {}\n\
                     create it with, for example:\n\n\
                     [hosts.work]\nssh_host = \"work-jump\"\nsocks_port = 1080",
                    path.display()
                )))
            }
            Err(e) => return Err(Error::new(format!("cannot read {}: {e}", path.display()))),
        };
        Config::parse(&text).map_err(|e| Error::new(format!("{}: {e}", path.display())))
    }

    pub fn parse(text: &str) -> Result<Config> {
        let config: Config = toml::from_str(text).map_err(|e| Error::new(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        let mut ports: BTreeMap<u16, &str> = BTreeMap::new();
        for (name, host) in &self.hosts {
            validate_name(name)?;
            validate_ssh_host(name, &host.ssh_host)?;
            if host.socks_port < MIN_PORT {
                return Err(Error::new(format!(
                    "hosts.{name}: socks_port must be {MIN_PORT}-65535 (no privileged ports)"
                )));
            }
            if let Some(other) = ports.insert(host.socks_port, name) {
                return Err(Error::new(format!(
                    "hosts.{name}: socks_port {} is already used by hosts.{other}",
                    host.socks_port
                )));
            }
        }
        Ok(())
    }

    pub fn host(&self, name: &str) -> Result<&Host> {
        validate_name(name)?;
        self.hosts
            .get(name)
            .ok_or_else(|| Error::new(format!("unknown host '{name}': not in the config file")))
    }
}

/// Names become control socket file names, so keep them short and plain.
pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(Error::new(format!(
            "invalid host name '{name}': use 1-{MAX_NAME_LEN} letters, digits, '_' or '-'"
        )))
    }
}

fn validate_ssh_host(name: &str, ssh_host: &str) -> Result<()> {
    if ssh_host.is_empty() {
        return Err(Error::new(format!("hosts.{name}: ssh_host is empty")));
    }
    if ssh_host.starts_with('-') {
        return Err(Error::new(format!(
            "hosts.{name}: ssh_host must not start with '-'"
        )));
    }
    if ssh_host
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Error::new(format!(
            "hosts.{name}: ssh_host must not contain spaces or control characters"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(text: &str) -> String {
        Config::parse(text).unwrap_err().to_string()
    }

    #[test]
    fn parses_hosts() {
        let c = Config::parse(
            "[hosts.work]\nssh_host = \"work-jump\"\nsocks_port = 1080\n\
             [hosts.lab]\nssh_host = \"me@lab.example\"\nsocks_port = 1081\n",
        )
        .unwrap();
        assert_eq!(c.hosts.len(), 2);
        assert_eq!(
            c.host("work").unwrap(),
            &Host {
                ssh_host: "work-jump".into(),
                socks_port: 1080
            }
        );
    }

    #[test]
    fn empty_file_is_empty_config() {
        assert!(Config::parse("").unwrap().hosts.is_empty());
    }

    #[test]
    fn rejects_unknown_fields() {
        assert!(
            err("[hosts.a]\nssh_host = \"h\"\nsocks_port = 1080\nbind = \"0.0.0.0\"\n")
                .contains("unknown field")
        );
        assert!(err("listen = 1\n").contains("unknown field"));
    }

    #[test]
    fn rejects_bad_names() {
        assert!(
            err("[hosts.\"a b\"]\nssh_host = \"h\"\nsocks_port = 1080\n")
                .contains("invalid host name")
        );
        assert!(err(&format!(
            "[hosts.{}]\nssh_host = \"h\"\nsocks_port = 1080\n",
            "a".repeat(33)
        ))
        .contains("invalid host name"));
        assert!(validate_name("../x").is_err());
        assert!(validate_name("ok_name-1").is_ok());
    }

    #[test]
    fn rejects_bad_ssh_host() {
        assert!(
            err("[hosts.a]\nssh_host = \"-oProxyCommand=x\"\nsocks_port = 1080\n").contains("'-'")
        );
        assert!(err("[hosts.a]\nssh_host = \"\"\nsocks_port = 1080\n").contains("empty"));
        assert!(err("[hosts.a]\nssh_host = \"a b\"\nsocks_port = 1080\n").contains("spaces"));
    }

    #[test]
    fn rejects_bad_ports() {
        assert!(err("[hosts.a]\nssh_host = \"h\"\nsocks_port = 80\n").contains("privileged"));
        assert!(err("[hosts.a]\nssh_host = \"h\"\nsocks_port = 70000\n").contains("socks_port"));
        assert!(err(
            "[hosts.a]\nssh_host = \"h\"\nsocks_port = 1080\n[hosts.b]\nssh_host = \"h\"\nsocks_port = 1080\n"
        )
        .contains("already used"));
    }

    #[test]
    fn unknown_host_lookup() {
        let c = Config::parse("").unwrap();
        assert!(c
            .host("nope")
            .unwrap_err()
            .to_string()
            .contains("unknown host"));
    }
}
