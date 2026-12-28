#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail

project_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
binary="$project_root/target/release/wechat-ui-daemon"
run_user=wechat-ui
wechat_path=/opt/wechat/wechat
fail() { printf '%s\n' "$*" >&2; exit 1; }
while (($#)); do
  case "$1" in
    --binary|--user|--wechat)
      (($# >= 2)) || fail "Missing value for $1"
      case "$1" in
        --binary) binary=$2 ;;
        --user) run_user=$2 ;;
        --wechat) wechat_path=$2 ;;
      esac
      shift 2 ;;
    --help|-h)
      printf '%s\n' 'sudo scripts/install.sh [--binary <Linux binary>] [--user <fixed user>] [--wechat <client path>]' 'Installs configuration, a systemd unit and a machine-wide lock. Does not start or enable the service.'
      exit 0 ;;
    *) fail "Unknown argument: $1" ;;
  esac
done
[[ $(uname -s) == Linux && $EUID == 0 ]] || fail 'Installation requires Linux root.'
[[ $run_user =~ ^[a-zA-Z_][a-zA-Z0-9_.-]*$ ]] || fail 'Invalid runtime username.'
[[ -f $binary && -x $binary ]] || fail "Missing executable: $binary"
"$binary" --version >/dev/null || fail 'The daemon binary cannot run on this host; check the Linux architecture and shared libraries.'
[[ $wechat_path == /* && -f $wechat_path && -x $wechat_path && $wechat_path != *$'\n'* ]] || fail 'WeChat must be an existing executable at an absolute path.'
for dependency in systemctl systemd-tmpfiles flock getent install sed locale localedef Xvfb xauth dbus-daemon openbox; do
  command -v "$dependency" >/dev/null || fail "Missing dependency: $dependency. On Ubuntu 22.04 amd64, run scripts/install-ubuntu-deps.sh first."
done
if systemctl is-active --quiet wechat-ui-daemon.service; then
  fail 'Stop wechat-ui-daemon.service before installing an update; an attached external WeChat is not stopped by the daemon.'
fi
config=/etc/wechat-ui-daemon/config
configured_locale=zh_CN.UTF-8
saved_locale=
if [[ -e $config ]]; then
  [[ ! -L $config && -f $config ]] || fail 'Existing configuration must be a regular file.'
  configured_user=$(sed -n 's/^[[:space:]]*run_user[[:space:]]*=[[:space:]]*\([^[:space:]]*\)[[:space:]]*$/\1/p' "$config")
  [[ $configured_user == "$run_user" ]] || fail "Existing configuration uses a different fixed user; pass --user $configured_user."
  saved_locale=$(sed -n 's/^[[:space:]]*locale[[:space:]]*=[[:space:]]*\([^[:space:]]*\)[[:space:]]*$/\1/p' "$config")
  [[ -z $saved_locale ]] || configured_locale=$saved_locale
fi
case "$configured_locale" in
  zh_CN.UTF-8|en_US.UTF-8|C.UTF-8) ;;
  *) fail 'Supported locales: zh_CN.UTF-8, en_US.UTF-8, C.UTF-8.' ;;
esac
wanted_locale=$(printf '%s' "$configured_locale" | tr '[:upper:]' '[:lower:]' | tr -d '.-')
if ! locale -a | tr '[:upper:]' '[:lower:]' | tr -d '.-' | awk -v wanted="$wanted_locale" '$0 == wanted {found=1} END {exit !found}'; then
  localedef -i "${configured_locale%%.*}" -f UTF-8 "$configured_locale" || fail 'Cannot generate locale; install the Ubuntu locales package first.'
fi
if ! getent passwd "$run_user" >/dev/null; then
  useradd --system --create-home --home-dir /var/lib/wechat-ui-daemon --shell /usr/sbin/nologin "$run_user"
fi
[[ $(id -u "$run_user") != 0 && $(id -g "$run_user") != 0 ]] || fail 'The runtime user and primary group must not be root.'
run_group=$(id -gn "$run_user")
[[ $run_group =~ ^[a-zA-Z_][a-zA-Z0-9_.-]*$ ]] || fail 'Invalid primary group name.'
run_home=$(getent passwd "$run_user" | cut -d: -f6)
[[ $run_home == /* && -d $run_home ]] || fail 'Runtime user needs an existing absolute home directory.'
install -d -o root -g root -m 0755 /etc/wechat-ui-daemon
# Root owns this file in the sticky /run/lock directory; the runtime user can
# lock it but cannot unlink it. tmpfiles never replaces the existing inode.
tmp_rule=$(mktemp)
trap 'rm -f -- "$tmp_rule"' EXIT
printf 'f /run/lock/wechat-ui-daemon.lock 0660 root %s -\n' "$run_group" > "$tmp_rule"
systemd-tmpfiles --create "$tmp_rule"
exec 9<>/run/lock/wechat-ui-daemon.lock
flock --nonblock 9 || fail 'Another daemon holds the machine-wide lock; stop it before installation.'
if [[ ! -e $config ]]; then
  printf 'run_user=%s\nwechat_path=%s\nlisten=127.0.0.1:18700\nlocale=%s\n' "$run_user" "$wechat_path" "$configured_locale" > "$config"
elif [[ -z $saved_locale ]]; then
  printf '\nlocale=%s\n' "$configured_locale" >> "$config"
fi
chown root:root "$config"
chmod 0644 "$config"
install -m 0755 -o root -g root "$binary" /usr/local/bin/wechat-ui-daemon
sed -e "s/@RUN_USER@/$run_user/g" -e "s/@RUN_GROUP@/$run_group/g" "$project_root/deploy/wechat-ui-daemon.service.in" > /etc/systemd/system/wechat-ui-daemon.service
chown root:root /etc/systemd/system/wechat-ui-daemon.service
chmod 0644 /etc/systemd/system/wechat-ui-daemon.service
printf 'f /run/lock/wechat-ui-daemon.lock 0660 root %s -\nd /run/wechat-ui-daemon 0700 %s %s -\n' "$run_group" "$run_user" "$run_group" > /etc/tmpfiles.d/wechat-ui-daemon.conf
printf 'f /run/lock/wechat-ui-manual.lock 0640 root %s -\n' "$run_group" >> /etc/tmpfiles.d/wechat-ui-daemon.conf
systemd-tmpfiles --create /etc/tmpfiles.d/wechat-ui-daemon.conf
systemctl daemon-reload
printf '%s\n' "Installed for fixed user: $run_user" 'Start: sudo systemctl start wechat-ui-daemon' 'Status: sudo journalctl -u wechat-ui-daemon -n 50' 'Optional boot startup: sudo systemctl enable wechat-ui-daemon'
