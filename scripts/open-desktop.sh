#!/bin/bash
# Stream only the managed desktop over stdio to the local Windows viewer.
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
if (( EUID != 0 )); then exec sudo -n -- /usr/local/bin/wechat-desktop "$@"; fi
: "${SUDO_UID:?run via sudo from the interactive WSL account}"
(( SUDO_UID > 0 ))
umask 077
[[ -k /run/lock && $(stat -c %u /run/lock) == 0 ]]
mode=()
case "$#" in
  0) [[ ! -t 0 && ! -t 1 ]]; helper=/usr/local/lib/wechat-desktop.py ;;
  1) [[ ! -t 0 && ( $1 == --trusted || $1 == --reader ) ]]
     helper=/usr/local/lib/wechat-trusted.py
     mode=("$1") ;;
  *) exit 2 ;;
esac
lock=/run/lock/wechat-ui-manual.lock
[[ -f $lock && ! -L $lock ]]
exec 9<"$lock"
[[ -f /proc/$$/fd/9 && $(stat -Lc '%u:%G:%a:%h' /proc/$$/fd/9) == 0:wechat-ui:640:1 ]]
flock -xn 9 || { echo "Desktop or automation busy"; exit 1; }
daemon=$(systemctl show wechat-ui-daemon.service -p MainPID --value)
(( daemon > 1 ))
mapfile -t clients < <(pgrep -P "$daemon" -u wechat-ui -x wechat)
(( ${#clients[@]} == 1 ))
display=$(tr '\0' '\n' <"/proc/${clients[0]}/environ" | sed -n 's/^DISPLAY=//p')
auth=$(tr '\0' '\n' <"/proc/${clients[0]}/environ" | sed -n 's/^XAUTHORITY=//p')
[[ $display == :87 && $auth =~ ^/run/wechat-ui-daemon/session-[0-9]+-[0-9a-f]+/Xauthority$ ]]
exec nsenter -t "$daemon" -m -- setpriv --reuid=wechat-ui --regid=wechat-ui --clear-groups --no-new-privs env -i HOME=/var/lib/wechat-ui-daemon PATH=/usr/bin:/bin LANG=C.UTF-8 XAUTHORITY="$auth" DISPLAY="$display" CLIENT_PID="${clients[0]}" \
    /usr/bin/python3 -IB "$helper" "${mode[@]}"
