#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail

fail() { printf '%s\n' "$*" >&2; exit 1; }
wechat_deb=
while (($#)); do
  case "$1" in
    --wechat-deb)
      (($# >= 2)) || fail 'Missing value for --wechat-deb.'
      wechat_deb=$2
      shift 2 ;;
    --help|-h)
      printf '%s\n' \
        'sudo scripts/install-ubuntu-deps.sh [--wechat-deb <official WeChat amd64 .deb>]' \
        'Installs Ubuntu 22.04 runtime dependencies and optionally a local WeChat package.' \
        'Does not install Rust, start services or enable boot startup.'
      exit 0 ;;
    *) fail "Unknown argument: $1" ;;
  esac
done
[[ $(uname -s) == Linux && $EUID == 0 ]] || fail 'Dependency installation requires Linux root.'
# This helper is intentionally limited to the distribution tested on a clean VM.
# Other distributions can install their corresponding packages manually.
source /etc/os-release
[[ $ID == ubuntu && $VERSION_ID == 22.04 ]] || fail 'This helper supports Ubuntu 22.04; install runtime dependencies manually on other distributions.'
[[ $(dpkg --print-architecture) == amd64 ]] || fail 'This helper supports amd64.'
extra_packages=()
if [[ -n $wechat_deb ]]; then
  [[ -f $wechat_deb ]] || fail "Missing WeChat package: $wechat_deb"
  wechat_deb=$(realpath -- "$wechat_deb")
  [[ $(dpkg-deb -f "$wechat_deb" Package) == wechat && $(dpkg-deb -f "$wechat_deb" Architecture) == amd64 ]] || fail 'Expected the official wechat amd64 Debian package.'
  if systemctl is-active --quiet wechat-ui-daemon.service; then
    fail 'Stop wechat-ui-daemon.service before installing or updating WeChat.'
  fi
  extra_packages+=("$wechat_deb")
fi
packages=(xvfb xauth dbus-x11 at-spi2-core openbox libpulse0 fonts-noto-cjk locales ca-certificates curl
  libatk1.0-0 libatk-bridge2.0-0 libxcomposite1 libxdamage1 libgbm1 libxkbcommon0 libasound2)
# A fresh cloud image may already be running unattended-upgrades. Let apt wait
# for its lock instead of removing lock files or interrupting the updater.
export DEBIAN_FRONTEND=noninteractive
export NEEDRESTART_MODE=l
apt-get -o DPkg::Lock::Timeout=180 update
apt-get -o DPkg::Lock::Timeout=180 install -y --no-install-recommends "${packages[@]}" "${extra_packages[@]}"
for executable in /opt/wechat/wechat /opt/wechat/RadiumWMPF/runtime/WeChatAppEx; do
  if [[ -f $executable ]]; then
    missing=$(ldd "$executable" | awk '/not found/ {print $1}')
    [[ -z $missing ]] || fail "Missing shared libraries for $executable: $missing"
  fi
done
printf '%s\n' 'Runtime dependencies installed. Run scripts/install.sh with the Linux daemon binary next.'
