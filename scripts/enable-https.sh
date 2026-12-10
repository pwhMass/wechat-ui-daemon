#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail
set +x
umask 077

fail() { printf '%s\n' "$*" >&2; exit 1; }
if [[ ${1:-} == --help || ${1:-} == -h ]]; then
  printf '%s\n' 'sudo scripts/enable-https.sh --address <public IP or hostname>' \
    'Enables API key authentication and a Caddy HTTPS site for the installed daemon.' \
    'Starts both services, enables boot startup and exports a root-only Python connection file.'
  exit 0
fi
[[ $# == 2 && $1 == --address ]] || fail 'Use --address <public IP or hostname>; see --help.'
[[ $(uname -s) == Linux && $EUID == 0 ]] || fail 'HTTPS setup requires Linux root.'
for dependency in python3 curl openssl sha256sum systemctl flock install runuser; do
  command -v "$dependency" >/dev/null || fail "Missing dependency: $dependency"
done

config_dir=/etc/wechat-ui-daemon
config=$config_dir/config
api_keys=$config_dir/api-keys
admin_key=$config_dir/.https-admin-key
connection=$config_dir/client-connection.json
caddyfile=/etc/caddy/Caddyfile
daemon=wechat-ui-daemon.service
backend=http://127.0.0.1:18700
[[ -f $config && ! -L $config ]] || fail 'Install the daemon before enabling HTTPS.'

host_info=$(python3 - "$2" <<'PY'
import ipaddress
import re
import sys

address = sys.argv[1].lower()
try:
    ip = ipaddress.ip_address(address)
except ValueError:
    labels = address.split(".")
    if len(address) > 253 or not all(
        re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", label) for label in labels
    ) or not any(character.isalpha() for character in labels[-1]):
        sys.exit("Expected an IP address or a DNS hostname, without scheme or port.")
    print(address, "-")
else:
    if "%" in address:
        sys.exit("Use an IP address without an interface suffix.")
    print(f"[{ip}]" if ip.version == 6 else ip, ip)
PY
)
read -r site ip <<< "$host_info"
url="https://$site"

exec 9>"$config_dir/.https.lock"
flock --nonblock 9 || fail 'Another HTTPS setup is running.'
work=$(mktemp -d)
candidate=
restore_caddy=0
cleanup() {
  local result=$?
  if ((restore_caddy)); then
    if cp -p -- "$work/original-caddyfile" "$caddyfile"; then
      if systemctl is-active --quiet caddy.service; then
        systemctl reload caddy.service ||
          printf '%s\n' 'Restored the previous Caddyfile; check caddy.service.' >&2
      fi
    else
      printf 'Could not restore the previous Caddyfile; backup retained at %s\n' "$work" >&2
      return "$result"
    fi
  fi
  if [[ -n $candidate ]]; then rm -f -- "$candidate"; fi
  rm -rf -- "$work"
  return "$result"
}
trap cleanup EXIT

atomic_install() {
  local source=$1 destination=$2 temporary
  shift 2
  temporary=$(mktemp "$(dirname -- "$destination")/.wechat-ui.XXXXXX")
  install "$@" -- "$source" "$temporary" && mv -fT -- "$temporary" "$destination" ||
    { rm -f -- "$temporary"; return 1; }
}

install_caddy() {
  if command -v caddy >/dev/null; then return; fi
  [[ -r /etc/os-release ]] || fail 'Install Caddy with its official systemd package first.'
  local ID=
  # shellcheck disable=SC1091
  source /etc/os-release
  [[ $ID == ubuntu || $ID == debian ]] || fail 'Install Caddy with its official systemd package first.'
  local -a apt=(apt-get -o DPkg::Lock::Timeout=180)
  "${apt[@]}" update
  DEBIAN_FRONTEND=noninteractive "${apt[@]}" install -y --no-install-recommends ca-certificates gnupg
  curl -q -fsSL --proto '=https' https://dl.cloudsmith.io/public/caddy/stable/gpg.key -o "$work/caddy.asc"
  gpg --no-options --homedir "$work" --batch --dearmor --output "$work/caddy.gpg" "$work/caddy.asc"
  atomic_install "$work/caddy.gpg" /usr/share/keyrings/caddy-stable-archive-keyring.gpg -m 0644
  printf '%s\n' 'deb [signed-by=/usr/share/keyrings/caddy-stable-archive-keyring.gpg] https://dl.cloudsmith.io/public/caddy/stable/deb/debian any-version main' > "$work/caddy.list"
  atomic_install "$work/caddy.list" /etc/apt/sources.list.d/caddy-stable.list -m 0644
  "${apt[@]}" update
  DEBIAN_FRONTEND=noninteractive "${apt[@]}" install -y --no-install-recommends caddy
}

# 验证监听地址后再启用鉴权。保留原配置中的微信路径、运行用户与语言。
run_user=$(python3 - "$config" "$work/config" <<'PY'
import pathlib
import sys

source, destination = map(pathlib.Path, sys.argv[1:])
text = source.read_text()
values = {}
for line in text.splitlines():
    if line.strip() and not line.lstrip().startswith("#"):
        key, value = map(str.strip, line.split("=", 1))
        if key in values:
            sys.exit(f"Duplicate daemon setting: {key}")
        values[key] = value
if values.get("listen", "127.0.0.1:18700") != "127.0.0.1:18700":
    sys.exit("HTTPS setup expects the daemon to listen on 127.0.0.1:18700.")
if not values.get("run_user") or values.get("auth", "required") != "required":
    sys.exit("Check the daemon run_user and auth settings before enabling HTTPS.")
if "auth" not in values:
    text = text.rstrip("\n") + "\nauth=required\n"
destination.write_text(text)
print(values["run_user"])
PY
)
run_group=$(id -gn -- "$run_user")
if [[ -e $admin_key || -L $admin_key ]]; then
  [[ ! -L $admin_key && -f $admin_key && $(stat -c '%u:%a' -- "$admin_key") == 0:600 ]] ||
    fail 'The saved administrator key must be a root-owned file with mode 0600.'
else
  [[ ! -e $api_keys && ! -L $api_keys ]] ||
    fail 'An API key file already exists; configure its Caddy site using the deployment guide.'
  openssl rand -hex 32 > "$work/key"
  atomic_install "$work/key" "$admin_key" -m 0600
fi
key=$(<"$admin_key")
[[ $key =~ ^[0-9a-f]{64}$ ]] || fail 'Invalid saved administrator key.'
digest=$(printf '%s' "$key" | sha256sum)
digest=${digest%% *}
if [[ ! -e $api_keys && ! -L $api_keys ]]; then
  ! grep -Eq '^[[:space:]]*auth[[:space:]]*=' "$config" ||
    fail 'Authentication is already required; restore or replace the missing API key configuration.'
  printf 'bootstrap admin %s\n' "$digest" > "$work/api-keys"
  atomic_install "$work/api-keys" "$api_keys" -o root -g "$run_group" -m 0640
fi
[[ ! -L $api_keys && -f $api_keys ]] || fail 'The API key configuration must be a regular file.'
awk -v digest="$digest" '$1 !~ /^#/ && $2 == "admin" && tolower($3) == digest {found=1} END {exit !found}' "$api_keys" ||
  fail 'The saved administrator key is absent from the daemon configuration.'
printf 'Authorization: Bearer %s\n' "$key" > "$work/auth-header"
unset key

curl_local() { curl -q --noproxy '*' --silent --max-time 2 "$@"; }
check_auth() {
  local address=$1
  shift
  [[ $(curl_local -o /dev/null -w '%{http_code}' "$@" "$address/health") == 401 ]] &&
    [[ $(curl_local -o /dev/null -w '%{http_code}' --header "@$work/auth-header" "$@" "$address/health") == 200 ]]
}
if ! cmp -s "$work/config" "$config"; then
  atomic_install "$work/config" "$config" -o root -g root -m 0644
  systemctl restart "$daemon"
elif ! check_auth "$backend"; then
  systemctl restart "$daemon"
fi
deadline=$((SECONDS + 60))
until check_auth "$backend"; do
  ((SECONDS < deadline)) || fail "Daemon did not become ready with authentication. Check journalctl -u $daemon and WECHAT_UI_LISTEN."
  systemctl is-active --quiet "$daemon" || fail "Daemon failed to start. Check journalctl -u $daemon."
  sleep 1
done

install_caddy
[[ -f $caddyfile && ! -L $caddyfile ]] ||
  fail 'Expected a regular /etc/caddy/Caddyfile managed by caddy.service.'
cp -p -- "$caddyfile" "$work/original-caddyfile"
candidate=$(mktemp /etc/caddy/.wechat-ui.XXXXXX)
python3 - "$caddyfile" "$site" "$ip" > "$candidate" <<'PY'
import pathlib
import re
import sys

path, site, ip = sys.argv[1:]
text = pathlib.Path(path).read_text()
for block in ("site", "SNI"):
    text = re.sub(
        rf"(?ms)^[ \t]*# BEGIN wechat-ui-daemon {block}\n.*?^[ \t]*# END wechat-ui-daemon {block}\n",
        "", text,
    )
if ip != "-":
    # Clients do not send SNI for IP URLs. On cloud NAT the listening address
    # may be private, so Caddy needs the external IP to select its certificate.
    default = re.search(r"(?m)^[ \t]*default_sni[ \t]+(\S+)", text)
    if default and default.group(1) != ip:
        sys.exit("Caddy already has a different default_sni; configure the HTTPS site manually.")
    if not default:
        block = f"\t# BEGIN wechat-ui-daemon SNI\n\tdefault_sni {ip}\n\t# END wechat-ui-daemon SNI\n"
        opening = re.match(r"\A(?:[ \t]*(?:#[^\n]*)?\n)*[ \t]*\{[ \t]*(?:#[^\n]*)?\n", text)
        if opening:
            text = text[:opening.end()] + block + text[opening.end():]
        else:
            text = "{\n" + block + "}\n\n" + text
print(text.rstrip())
print(f"""
# BEGIN wechat-ui-daemon site
{site} {{
    tls internal
    reverse_proxy 127.0.0.1:18700
}}
# END wechat-ui-daemon site""")
PY
chown --reference="$caddyfile" "$candidate"
chmod --reference="$caddyfile" "$candidate"
if ! cmp -s "$candidate" "$caddyfile"; then
  restore_caddy=1
  mv -fT -- "$candidate" "$caddyfile"
  candidate=
  if systemctl is-active --quiet caddy.service; then
    # Reload provisions the candidate in the running process. Caddy keeps the
    # old config active if it cannot apply the new one.
    systemctl reload caddy.service
  else
    runuser -u caddy -- caddy validate --config "$caddyfile" --adapter caddyfile
    systemctl start caddy.service
  fi
else
  systemctl start caddy.service
fi

curl_local --fail --show-error http://127.0.0.1:2019/pki/ca/local > "$work/caddy-ca.json"
python3 - "$work/caddy-ca.json" "$work/root.crt" <<'PY'
import json
import pathlib
import sys

source, destination = map(pathlib.Path, sys.argv[1:])
destination.write_text(json.loads(source.read_text())["root_certificate"])
PY
# Connect locally even when the public IP is supplied by NAT, while still
# verifying the exact IP or hostname that external clients will use.
deadline=$((SECONDS + 15))
until check_auth "$url" --connect-to '::127.0.0.1:443' --cacert "$work/root.crt"; do
  ((SECONDS < deadline)) || fail 'HTTPS verification failed. Check journalctl -u caddy.service.'
  sleep 1
done

systemctl enable "$daemon" caddy.service
python3 - "$url" "$admin_key" "$work/root.crt" > "$work/connection.json" <<'PY'
import json
import pathlib
import sys

url, key, root = sys.argv[1:]
print(json.dumps({
    "base_url": url,
    "api_key": pathlib.Path(key).read_text().strip(),
    "root_ca": pathlib.Path(root).read_text(),
}, indent=2))
PY
atomic_install "$work/connection.json" "$connection" -o root -g root -m 0600
restore_caddy=0
printf '%s\n' "HTTPS ready at $url" "Python connection file: $connection (contains the administrator API key)"
