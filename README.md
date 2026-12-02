# jumpr

A small CLI that starts SOCKS5 proxies through SSH jump hosts using the
system OpenSSH (`ssh -D`). macOS and Linux.

## How it works

Each proxy is one OpenSSH ControlMaster connection:

```
ssh -M -S ~/.jumpr/run/<name>.sock -f -N -D 127.0.0.1:<port> \
    -o ExitOnForwardFailure=yes -o ControlPersist=no \
    -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -- <ssh_host>
```

`status` and `stop` talk to that control socket (`ssh -O check`,
`ssh -O exit`). There are no PID files and no daemon, and jumpr never
signals processes it did not start. ssh runs from an argv list, never a
shell string. Host key checking and authentication are left entirely to
ssh and `~/.ssh/config`; jumpr stores no passwords or keys.

## Install

```
cargo build --release      # the binary is target/release/jumpr
cargo install --path .     # or put it on your PATH
```

Needs a Rust toolchain (`mise.toml` pins stable) and OpenSSH.

## Usage

```
cp config.example.toml ~/.config/jumpr/config.toml   # then edit
jumpr test work      # resolved ssh config, login check or SOCKS5 check
jumpr start work     # proxy at socks5://127.0.0.1:1080
jumpr status
jumpr stop work
```

`start` runs in the foreground until ssh has authenticated, so password
and passphrase prompts work. `test` uses ssh BatchMode and cannot answer
prompts.

## Browser (Zen, Firefox)

```
jumpr browser setup        # Zen; or: jumpr browser setup firefox
jumpr browser remove       # undo (quit the browser first)
```

Run setup once and restart the browser. It writes `~/.jumpr/proxy.pac`
(`SOCKS5 127.0.0.1:<port>; ...; DIRECT`) and a marked block in the default
profile's `user.js` that selects that PAC file, resolves DNS through the
proxy and retries a refused proxy after 5 seconds. The browser then uses a
tunnel while one runs and connects directly once it stops, with no restart.
If several hosts are configured, the first running one (by name) wins.

## Safari and other apps (macOS system proxy)

Safari and most macOS apps follow the system SOCKS proxy, not a PAC file in a
browser profile:

```
scripts/safari-proxy.sh start [host] [network-service]   # network-service defaults to Wi-Fi
scripts/safari-proxy.sh stop  [host] [network-service]
```

`start` starts the tunnel and points that network service's SOCKS proxy at
it; `stop` turns the proxy off and stops the tunnel. It asks for sudo
(`networksetup`), refuses to touch a SOCKS proxy that someone else set, and
uses the release binary and `config.toml` of this checkout. While it is on,
everything on that network service goes through the tunnel.

## Your own ssh (ssh, scp, git)

```
jumpr ssh setup            # once
jumpr ssh remove           # undo
```

Setup appends a marked block to the end of `~/.ssh/config`:

```
Match exec "'<jumpr>' ssh-route"
    ProxyCommand '<jumpr>' ssh-connect %h %p
```

While a tunnel runs, `ssh user@internal-host` connects through it (the
name is resolved on the jump host); otherwise ssh behaves as before. Hosts
that already have a ProxyJump or ProxyCommand earlier in the file keep it.
jumpr's own ssh runs with `JUMPR_INNER=1`, so the tunnel never routes
itself. `ssh-route` opens no ssh connection; it checks the control socket
and the SOCKS port. The block uses the absolute path of the binary, so run
setup again after moving it.

## Configuration

`~/.config/jumpr/config.toml` (or `$XDG_CONFIG_HOME/jumpr/config.toml`,
or the path in `$JUMPR_CONFIG`):

| key          | meaning                                                  |
|--------------|----------------------------------------------------------|
| `ssh_host`   | destination for ssh; an alias from `~/.ssh/config` works |
| `socks_port` | 1024-65535, unique per host; always bound on 127.0.0.1   |

Host names: 1-32 of `A-Z a-z 0-9 _ -`.

`$JUMPR_SSH` replaces the `ssh` binary (for testing).

## Development

```
cargo test
cargo build --release
```
