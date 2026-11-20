#!/bin/bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
jumpr="$project_dir/target/release/jumpr"

if [[ $# -lt 1 || $# -gt 3 || ( "$1" != start && "$1" != stop ) ]]; then
    printf 'Usage: %s {start|stop} [jumpr-host] [network-service]\n' "$0" >&2
    exit 2
fi

action="$1"
host="${2:-imt}"
service="${3:-Wi-Fi}"

if [[ -z "${JUMPR_CONFIG:-}" && -f "$project_dir/config.toml" ]]; then
    export JUMPR_CONFIG="$project_dir/config.toml"
fi

if [[ ! -x "$jumpr" ]]; then
    printf 'Build Jumpr with cargo build --release first.\n' >&2
    exit 1
fi

status="$("$jumpr" status)"
port="$(awk -v host="$host" 'NR > 1 && $1 == host && $2 ~ /^[0-9]+$/ {print $2}' <<< "$status")"
if [[ -z "$port" ]]; then
    printf 'Jumpr host not found: %s\n' "$host" >&2
    exit 1
fi

proxy="$(/usr/sbin/networksetup -getsocksfirewallproxy "$service")"
if [[ "$proxy" != "Enabled: Yes"$'\n'* && "$proxy" != "Enabled: No"$'\n'* ]]; then
    printf 'Could not read SOCKS proxy settings for %s:\n%s\n' "$service" "$proxy" >&2
    exit 1
fi

enabled=false
matches=false
if [[ "$proxy" == "Enabled: Yes"$'\n'* ]]; then
    enabled=true
fi
if [[ $'\n'"$proxy"$'\n' == *$'\nServer: 127.0.0.1\n'* &&
      $'\n'"$proxy"$'\n' == *$'\nPort: '"$port"$'\n'* &&
      $'\n'"$proxy"$'\n' == *$'\nAuthenticated Proxy Enabled: 0\n'* ]]; then
    matches=true
fi

case "$action" in
    start)
        if $enabled && ! $matches; then
            printf 'An existing SOCKS proxy is enabled on %s.\n' "$service" >&2
            exit 1
        fi
        "$jumpr" start "$host"
        if ! $enabled; then
            sudo /usr/sbin/networksetup -setsocksfirewallproxy "$service" 127.0.0.1 "$port" off
        fi
        printf '%s SOCKS proxy enabled at 127.0.0.1:%s\n' "$service" "$port"
        ;;
    stop)
        if $enabled && $matches; then
            sudo /usr/sbin/networksetup -setsocksfirewallproxystate "$service" off
        fi
        "$jumpr" stop "$host"
        ;;
esac
