# WeChat UI Daemon

## 本分支的 Linux 隔离试验

下文通用 API 属于上游。此分支的 Linux 服务程序专用于单账号受限文字试验，部署时应从本分支源码构建。不要使用上游预编译包替代，也不要运行公网 HTTPS 脚本。

- 必须使用独立非 root 用户、新启动的托管桌面、回环监听和 `auth=required`。管理员密钥配置格式见下文。禁止附加现有客户端。仅开放健康检查、运行状态、登录状态、登录二维码、受限文字读发。首次扫码由本人在手机上确认。本分支不开放自动登录，重启后可能需要手动切换至扫码页。
- 管理员需将预先核实的账号标识（`wxid_` 开头，去掉目录最后的下划线及四位十六进制后缀）的 UTF-8 字节计算 SHA-256，把小写十六进制摘要单独写入 `/etc/wechat-ui-daemon/trial-account`。文件由 root 持有，运行组只读。请勿将该文件、API 密钥、登录码或真实消息提交到 Git。
- 服务按微信进程打开的数据库文件核对账号，要求存在会话库，并拒绝其他账号同时出现。默认只接受 `{"kind":"file_transfer"}`，仅支持简体中文界面。简体中文 1 倍缩放下，只接受首个分组标题（32 像素）下第一条精确结果（64 像素）。文件传输助手必须在“功能”下，临时联系人必须在“联系人”下。同组重复匹配会中止，后续聊天记录及搜索建议不会被选中。未识别的客户端布局会停止操作。此限制针对正式 daemon，不覆盖上游库、示例程序和独立诊断入口。
- 登录检查与 GUI 操作无法原子完成。不要并行操作同一桌面。对发送结果有疑问时只回读，不自动重发。`accepted_by_ui` 和列表回读都不等于服务端送达证明。

### 统一读取入口

WSL 里的 `chat-reader wechat --linux` 提供 `status`、`sessions`、`messages` 和 `search`。未指定来源的 chat-reader 默认查询 Windows 数据库。Linux 后端固定调用本机 daemon 读取接口和 `wechat-desktop --reader`，不会反向调用本仓的 history 命令。侧栏结果只是候选标题，单聊正文读取需另行核验资料页。读取可能改变未读状态。按标题读取群聊时，独立桌面助手通过无障碍接口读取可见头像菜单的显示名，随后按 Esc 关闭。不会选择菜单项，不做 OCR。该功能仅用于 chat-reader 的 Linux 群聊，未改变下文 HTTP 接口的返回值。

```bash
chat-reader wechat --linux status
chat-reader wechat --linux sessions
chat-reader wechat --linux messages 文件传输助手 -n 10
chat-reader wechat --linux search 文件传输助手 测试
```

### 仓库命令行工具

在仓库根目录运行 `scripts/wechat --help`。所有示例都用文件传输助手，已绑定的单聊使用相同命令，把会话名替换成实际显示名。只有 `send` 会发送文字，正文从标准输入读取，保留尾部换行，最多 4096 个字符。

```bash
scripts/wechat check 文件传输助手
scripts/wechat history 文件传输助手 -n 10
scripts/wechat history 文件传输助手 --source chat-reader --offset 10 -n 10
printf '%s' '本机测试' | scripts/wechat send 文件传输助手
```

- `history` 返回 JSON，按新到旧排列。仓库的 history 是 chat-reader 的兼容入口，默认 `--source linux` 读取当前微信加载的最多 100 行，含时间分隔行，可能切换会话并改变未读状态。不会向上滚动。结果标明 `complete=false`。翻页时 UI 可能变化，`next_offset=null` 仅表示本次加载范围内没有更多行。
- `--source windows`（兼容旧参数 `--source chat-reader`）通过同一个只读入口查询 Windows 数据库，支持 `--since YYYY-MM-DD`、`--until YYYY-MM-DD`，保留原始覆盖范围及分页信息。仅查询已核实的账号和会话 ID。两种来源同步进度不同，命令不合并、不静默回退。每页 1 到 100 条，默认 20 条。
- 文件传输助手走本机 daemon，使用当前用户 `~/.config/wechat-ui-daemon/admin.header` 中的请求头。长期授权的单聊走独立桌面助手，与手动查看器互斥。它核对运行账号、联系人搜索分组、单人信息面板、资料页微信号，拒绝覆盖草稿。只适配已验证的简体中文 Linux 微信及 917×667 主窗口。操作中断后先检查窗口、草稿和历史，禁止盲目重发。编辑器清空不能证明对方收到了消息。
- 本机管理员需先独立核实账号和联系人。将发送账号标识、联系人精确显示名、资料页微信号分别按 UTF-8 计算 SHA-256，三个小写十六进制摘要按顺序以空格分隔，存入 `/etc/wechat-ui-daemon/trusted-contact`，root 所有、运行组只读、0640。此授权跨进程有效，删除该文件即可停用长期单聊入口。原有 HTTP 单次试验授权独立管理。
- 历史读取所需的 `/etc/wechat-ui-daemon/history.json` 由 root 持有，操作用户所属组只读，0640。字段 `reader_script` 指向本机 chat-reader Python 入口，`reader_account` 为核实过与发送账号一致的读取账号，`contact` 和 `contact_id` 为精确显示名和对应会话 ID，`pin_versions` 依次记录 trial-account 与 trusted-contact 的 `stat().st_ctime_ns` 整数。绑定文件变化须重新核实。所有运行配置和历史输出仅留本机。
- 离线测试运行 `/usr/bin/python3 -IB -m unittest discover -s tests -p 'test_*.py'`。安装桌面助手见下一节。

### Windows 手动操作 WSL 桌面

本分支在独立 Xvfb `:87` 运行。安装脚本通过 systemd-tmpfiles 创建手动锁。已有部署请先在 WSL Ubuntu 中安装桌面依赖和脚本（运行用户及组均为 wechat-ui）。

```bash
sudo apt-get install python3-pil python3-dbus xdotool x11-utils
printf 'f /run/lock/wechat-ui-manual.lock 0640 root wechat-ui -\n' | sudo tee /etc/tmpfiles.d/wechat-ui-manual.conf
sudo systemd-tmpfiles --create /etc/tmpfiles.d/wechat-ui-manual.conf
sudo install -m755 scripts/open-desktop.sh /usr/local/bin/wechat-desktop
sudo install -m644 scripts/wechat-desktop.py /usr/local/lib/wechat-desktop.py
sudo install -m644 scripts/wechat-trusted.py /usr/local/lib/wechat-trusted.py
```

在 Windows 上用 Windows PowerShell 5.1（STA）运行 `scripts/wechat-desktop.ps1`，脚本拷至 Windows 时请保留 UTF-8 BOM 以显示中文。查看器要求本机用户已有非交互 sudo 权限，发行版名称为 Ubuntu。图像和输入经本机 wsl.exe 标准流传递，不开启网络端口，不共享剪贴板。打开时恢复微信，若最小化可点顶部恢复按钮。关闭外层查看窗口后才会释放自动化锁。勿退出微信。鼠标、滚轮与基础按键可用，输入法兼容性需按系统验证。

### 一次性群聊发送

仅适用于本机已核验的一个群和一条固定正文。管理员在 `/etc/wechat-ui-daemon/group-once` 写入一行，由 root 持有、运行组只读（0640）。依次为空格分隔的发送账号摘要、群名摘要、成员列表摘要、正文摘要、人数和到期 Unix 秒。摘要使用 UTF-8 SHA-256 小写十六进制，成员以界面显示名排序后用 Python `json.dumps(sorted(names), ensure_ascii=True)` 序列化。成员显示名不能替代微信内部唯一 ID。群名、名单或缩放布局改变都应重新核验。配置和群成员信息不得提交。

`scripts/wechat check` 加群名执行预检，`send` 从标准输入接受精确正文。预检与发送均要求群聊分组的唯一结果、群标题人数和成员摘要一致。写草稿前独占创建一次性标志，失败后也不自动重发。只回读检查当前正文，不对外开放群历史。完成后移除临时配置。不要为重试清除标志。

### 临时联系人测试

仅当已独立核实联系人身份时，由管理员临时创建 `/etc/wechat-ui-daemon/trial-contact`（root 所有，运行组只读，0640）。一行用空格分隔微信 PID、精确显示名和正文各自的 UTF-8 SHA-256 小写十六进制摘要、该进程的 /proc stat 第 22 字段。目标需指定 `kind=name` 和 `chat_type=contact`。每次服务运行最多允许一次联系人发送尝试，写草稿前消耗机会。授权存在时允许读取该联系人，操作结束立即移除文件。显示名本身不能证明身份。请勿用此功能批量发送。

## 上游使用说明

通过 HTTP 控制官方微信 Linux 客户端，支持指定会话读取，以及文字、PNG/JPEG 图片和单文件发送。daemon 使用 Rust，另提供同步 Python 客户端。

微信客户端负责登录和网络通信；本项目通过 AT-SPI 读取控件，通过 X11 执行界面操作。原创代码采用 [MIT License](LICENSE)。

## 使用须知

请勿将本项目用于非法营销、垃圾消息群发、骚扰、诈骗，以及未经授权收集或传播聊天内容。遵守适用法律法规和微信平台规则，并尊重他人隐私。

## 运行要求

- 当前适配 Linux / X11，主要验收环境为 Ubuntu 22.04 amd64、微信 4.1.13.29 中文界面。英文规则有补充回归，其他版本和语言需另行验证。
- 托管模式使用 Xvfb、D-Bus 和 Openbox，无需物理显示器或已登录的桌面。
- 每台机器运行一套本项目服务，绑定固定的非 root Linux 用户。已有同用户微信时尝试连接，否则启动托管实例；多个候选实例会被拒绝。
- 目前支持主窗口聊天布局，尚未适配独立聊天窗口。暂不提供多 profile 管理。

## 安装与启动

### 使用发布包

在 [Releases](https://github.com/mrd2242/wechat-ui-daemon/releases) 下载同一版本的 Linux x86_64 压缩包和 `SHA256SUMS`，放在同一目录。发布包是在 Ubuntu 22.04 amd64 上构建的，包含预编译 daemon 和安装脚本。将下面的版本号替换为你下载的版本。

```bash
version=v0.2.0
sha256sum --check SHA256SUMS
tar -xzf "wechat-ui-daemon-${version}-linux-x86_64.tar.gz"
cd "wechat-ui-daemon-${version}-linux-x86_64"
sudo scripts/install-ubuntu-deps.sh --wechat-deb /path/to/WeChatLinux_x86_64.deb
sudo scripts/install.sh --binary ./wechat-ui-daemon
sudo systemctl start wechat-ui-daemon
```

微信安装包从[微信 Linux 官网](https://linux.weixin.qq.com/)获取。依赖脚本仅支持 Ubuntu 22.04 amd64。已经安装微信时可省略 `--wechat-deb`。

### 从源码构建

下面在目标 Linux 主机、仓库根目录执行。源码构建需要 Rust 工具链；依赖安装脚本不安装 Rust。

```bash
cargo build --locked --release
sudo scripts/install-ubuntu-deps.sh --wechat-deb ./WeChatLinux_x86_64.deb
sudo scripts/install.sh --binary ./target/release/wechat-ui-daemon
sudo systemctl start wechat-ui-daemon
```

其他发行版需自行准备运行依赖。

### 更新及运行状态

安装脚本默认创建 `wechat-ui` 用户，HOME 为 `/var/lib/wechat-ui-daemon`。首次安装可用 `--user <现有用户>` 指定运行用户，用 `--wechat /absolute/path` 指定微信程序。已有配置会保留，更新时必须使用相同的运行用户，并先停止服务：

```bash
sudo systemctl stop wechat-ui-daemon
daemon_binary=./target/release/wechat-ui-daemon  # 使用发布包时改为 ./wechat-ui-daemon
sudo scripts/install.sh --binary "$daemon_binary"
sudo systemctl start wechat-ui-daemon
# 可选：开机启动
sudo systemctl enable wechat-ui-daemon
```

依赖和安装脚本均不会自动启动或启用服务。查看运行状态：

```bash
curl http://127.0.0.1:18700/health
curl http://127.0.0.1:18700/v1/runtime
sudo journalctl -u wechat-ui-daemon -n 50
```

`/health` 报告 daemon 健康，`/v1/runtime` 报告运行模式和微信 PID；两者都不表示微信已经登录。`managed` 表示微信由服务启动，`attached` 表示连接已有微信。服务停止时清理自己启动的进程，保留外部微信；托管组件退出时服务退出，不自动重启。

### 配置

配置文件为 `/etc/wechat-ui-daemon/config`，由 root 管理：

```text
run_user=wechat-ui
wechat_path=/opt/wechat/wechat
listen=127.0.0.1:18700
locale=zh_CN.UTF-8
```

`locale` 支持 `zh_CN.UTF-8`、`en_US.UTF-8`、`C.UTF-8`，只影响本服务新启动的子进程，连接已有微信时沿用其语言。已有实例需提前启用 Qt 无障碍支持，例如 `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`。

服务使用 `/run/lock/wechat-ui-daemon.lock` 保证全机单服务，换端口不能绕过。`WECHAT_UI_LISTEN` 可覆盖监听地址，`RUST_LOG` 控制日志级别。微信 PID 和 D-Bus 地址由运行管理器发现，不作为正式程序的手工启动参数。

HTTP 默认只监听 `127.0.0.1:18700`。省略 `auth` 时不要求 API Key。客户端在其他机器时可以走 SSH 转发：

```bash
ssh -N -L 18700:127.0.0.1:18700 user@server
```

### 启用远程 HTTPS

使用包含 HTTPS 脚本的发布包，或从当前源码构建并安装 Daemon。配置时填写客户端实际访问的公网 IP 或主机名：

```bash
sudo scripts/enable-https.sh --address 203.0.113.10
```

脚本在 Ubuntu 或 Debian 上按需通过 Caddy 官方 APT 源安装 Caddy，生成管理员 Key，设置 `auth=required`，并启用两个 systemd 服务。已有 Caddy 需使用 `caddy.service`、`/etc/caddy/Caddyfile` 和本机默认管理地址 `127.0.0.1:2019`。用 IP 访问时，脚本设置 `default_sni`，使云主机经过 NAT 时也能选中对应证书。

Caddy 用 `tls internal` 提供公网 `443/tcp`，脚本使用的 Daemon 地址是 `127.0.0.1:18700`。启用鉴权后 Daemon 只允许监听回环地址。云防火墙需要允许客户端访问 `443`。脚本在本机使用实际访问地址验证证书和鉴权，再导出 `/etc/wechat-ui-daemon/client-connection.json`。

通过已经验证服务器身份的 SSH 取回连接文件。下面的 SSH 账号需要有权读取该文件，例如已经配置了非交互式 sudo：

```bash
(umask 077; ssh user@server 'sudo -n cat /etc/wechat-ui-daemon/client-connection.json' > client-connection.json)
```

连接文件含管理员 Key，应当作为凭据保存。Python 通过 `WeChatClient.from_config("client-connection.json")` 加载。更新 Daemon 仍使用原来的安装脚本和 systemd。保留 Daemon 的 `/etc/wechat-ui-daemon` 配置及 Caddy 的数据目录，升级后原 Key 和根证书继续可用。

启用鉴权后，HTTP 请求使用 `Authorization: Bearer <key>`。Daemon 从 `/etc/wechat-ui-daemon/api-keys` 加载权限，每行格式为 `名称 权限 SHA-256`。Key 为 32 字节随机数的 64 字符十六进制表示，哈希对这 64 个字符计算，不含换行。按需增加 `read` 或 `send` 条目。前者仅允许读取会话，后者仅允许发送文字、图片和文件。`admin` 可访问全部接口，包括健康、运行状态和登录。修改或删除条目后重启 Daemon。

## Python 客户端

要求 Python 3.10+。在仓库根目录安装：

```bash
python -m pip install ./python
```

```python
from wechat_ui_client import Target, WeChatClient

with WeChatClient("http://127.0.0.1:18700") as client:
    client.login()  # 已登录直接返回，需要扫码或手机确认时提示并等待
    messages = client.read_messages(Target.file_transfer(), limit=20)
    for item in messages["items"]:
        print(item["text"])

    # 此调用会真实发送。
    receipt = client.send_message(Target.file_transfer(), "你好")
```

客户端复用 HTTP 连接，JSON 响应保留为字典。统一登录、联系人/群聊目标、图片/文件发送及错误处理见 [python/README.md](python/README.md)。收发消息不会隐式重新登录，也不会自动重试发送。

## HTTP 接口

除健康和运行信息外，接口都操作或观察当前绑定的微信实例。UI 命令串行执行，最多等待 8 条；队列满时返回 HTTP 429 / `ui_busy`。

| 方法与路径 | 作用 |
| --- | --- |
| `GET /health` | daemon 健康状态 |
| `GET /v1/runtime` | 托管运行模式和绑定的微信 PID |
| `GET /v1/wechat/login/status` | 当前登录界面状态 |
| `POST /v1/wechat/login/start` | 发起已有账号登录或进入二维码流程 |
| `GET /v1/wechat/login/qr` | 当前二维码 PNG |
| `POST /v1/messages/read` | 指定会话并读取已加载列表项 |
| `POST /v1/messages/send` | 指定会话并发送文字 |
| `POST /v1/messages/send-image` | 上传并发送一张 PNG/JPEG |
| `POST /v1/messages/send-file` | 上传并发送一个文件 |

`/v1/runtime` 由正式 Linux 运行管理器提供。控件树、`current` 和独立 `draft` 接口不在正式路由中，仅在相应诊断入口保留，见 [bench/README.md](bench/README.md)。

### 会话目标

读取和发送都必须指定目标：

```json
{"kind":"name","name":"示例好友","chat_type":"contact"}
```

文件传输助手使用 `{"kind":"file_transfer"}`，群聊使用 `{"kind":"name","name":"示例群聊","chat_type":"group"}`。

`name` 必须非空白，最多 256 个字符，不含控制字符；按完整名称精确匹配，保留空格和大小写。`chat_type` 可选，省略时同时匹配联系人和群聊；`file_transfer` 不接受 `name` 或 `chat_type`。

需要定位会话时使用微信本地搜索结果，已确认的当前目标可以复用。只匹配“联系人”“群聊”和文件传输助手所属的“功能”分组，不匹配网络结果、聊天记录或“更多”，不滚动分页。未找到返回 404，同一匹配范围内重名返回 409；名称不是微信 ID，不能保证搜索范围外没有同名对象。

搜索框已有文字时返回 `search_not_empty`，保留原内容。切换会话可能改变微信的未读状态。

### 读取消息

```bash
curl -X POST http://127.0.0.1:18700/v1/messages/read \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"limit":20}'
```

`limit` 默认 20，范围 1–100，取微信已加载列表的最后 N 项，保持 UI 顺序，包括视口外仍暴露的列表项；不会主动加载全部历史记录。

```json
{"chat":"文件传输助手","scope":"loaded","captured_at_unix_ms":0,"limited":false,"items":[]}
```

`items` 可能包括时间分隔项，数量不等于业务消息数。每项提供 `text` 和 `text_truncated`；目前 `sender`、`direction`、`timestamp`、`bounds` 为 `null`，不根据控件文字猜测。

响应可能包含 `observation`，披露缓存模式、年龄和监听健康状态。消息正文缓存最长复用 5 秒；事件或关键控件检查失败会触发刷新。采集时间表示正文被读取的时间，不是请求返回时间，也不是消息发送时间。

### 发送文字

```bash
curl -X POST http://127.0.0.1:18700/v1/messages/send \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"text":"自动化发送测试"}'
```

`text` 为 1–2000 个 Unicode 标量值，允许换行和制表符，不接受其他控制字符或全空白正文。该限制不代表微信自身上限。

输入框必须为空，已有任何草稿都返回 `draft_not_empty`。daemon 内部准备并核对文字，然后点击一次发送。

```json
{"state":"accepted_by_ui","chat":"文件传输助手","text_chars":7,"captured_at_unix_ms":0,"confirmation_source":"ui_editor_cleared"}
```

`accepted_by_ui` 表示界面受理，不代表已送达。`confirmation_source` 为 `ui_editor_delete_event` 时使用输入框删除事件，为 `ui_editor_cleared` 时使用清空回读；消息随后仍可能发送失败。

### 发送图片和文件

```bash
curl -X POST 'http://127.0.0.1:18700/v1/messages/send-image?kind=file_transfer' \
  -H 'Content-Type: image/png' --data-binary @picture.png

curl -X POST 'http://127.0.0.1:18700/v1/messages/send-file?kind=file_transfer&filename=report.txt' \
  -H 'Content-Type: application/octet-stream' --upload-file ./report.txt
```

两者均接收原始字节，不使用 multipart。按名称指定目标时使用 `kind=name&name=...`，可加 `chat_type=contact` 或 `group`；中文及特殊字符需要 URL 编码。

- 图片只支持 PNG/JPEG，按实际内容检查格式和尺寸，保留原始编码，单张最大 100 MiB。
- 文件必须非空，最大 100 MiB。`filename` 是文件名而非路径，UTF-8 长度不超过 255 字节，不接受路径分隔符、控制字符、`.` 或 `..`。
- 两者都要求空输入框，成功返回 `accepted_by_ui`。图片结果另含格式、字节数和尺寸；文件结果另含文件名和字节数。

文件按流写入暂存目录，上传、排队和执行中的文件合计最多 8 份。尚未进入粘贴阶段的失败会清理源文件；已进入粘贴阶段的源文件保留 24 小时后可回收，后台每 10 分钟检查一次，避免微信尚未读取完毕时删除。Linux 默认目录为 `/tmp/wechat-ui-daemon-files-<UID>/`，可受系统临时目录环境影响。图片发送不创建该类暂存文件。

### 登录管理

Python 调用方优先使用 `client.login()`。直接使用 HTTP 时，由调用方组织以下步骤：

```bash
curl http://127.0.0.1:18700/v1/wechat/login/status
curl -X POST http://127.0.0.1:18700/v1/wechat/login/start \
  -H 'Content-Type: application/json' -d '{"method":"auto"}'
curl --fail http://127.0.0.1:18700/v1/wechat/login/qr -o login-qr.png
```

先查询状态；只有处于扫码页时才获取二维码。`start` 的 `method` 默认为 `auto`，使用记住账号的登录按钮；`qr` 在未登录账号页切换到扫码页。已登录、等待扫码或等待手机确认时返回 `action: "none"`，不切换账号。返回结构为 `{"action":"...","status":{...}}`。

| `state` | 含义 |
| --- | --- |
| `logged_in` | 已识别出主界面控件 |
| `login_required` | 记住账号的登录页，需要发起登录 |
| `waiting_for_scan` | 当前二维码可用，等待扫码 |
| `waiting_for_confirmation` | 等待手机确认 |
| `qr_expired` | UI 明确显示二维码过期 |
| `blocked_by_popup` | 主界面被额外窗口或菜单阻挡 |
| `unknown` | 页面或快照无法可靠识别 |

状态来自 UI，不保证网络在线。状态响应还包含 `can_start`、`qr_available`、`source` 和采集时间。二维码过期时，仅在可识别刷新控件的情况下尝试刷新。

登录失效即使不更换 PID，也会清除旧缓存和控件绑定；排队任务不会跨登录会话继续执行。daemon 不自动重新登录。显式 `login/start` 可关闭精确匹配的中文登录提示，包括「登录出现错误，请你重新登录。」和手机主动退出后的「你已退出微信」。正式 daemon 也会自动关闭已适配的首次功能介绍，其他弹窗保留。

### 错误与重试

业务错误结构为 `{"error":{"code":"...","message":"..."}}`。每个响应带服务端生成的 `X-Request-Id`；登录、二维码和写操作响应带 `Cache-Control: no-store`。

| HTTP / 错误码 | 处理方式 |
| --- | --- |
| 400 / `invalid_*` | 检查参数；JSON 不接受未知字段 |
| 401 / `unauthorized` | 提供有效 API Key |
| 403 / `forbidden` | 使用有该操作权限的 Key |
| 404 / `conversation_not_found` | 本地搜索未找到匹配目标 |
| 409 / `ambiguous_target_conversation` | 无法唯一匹配，必要时指定 `chat_type` |
| 409 / `wechat_not_logged_in`、`login_session_changed` | 完成登录后重新提交新任务 |
| 409 / `login_state_unknown`、`wechat_popup_blocked` | 检查当前界面或等待页面就绪 |
| 409 / `draft_not_empty`、`search_not_empty` | 保留原内容，先由调用方处理冲突 |
| 409 / `*_outcome_unknown`、`*_prepare_unknown` | 动作可能已发生，先核对界面 |
| 413 / `image_too_large`、`file_too_large` | 超过 100 MiB |
| 415 / `unsupported_image` | 使用 PNG/JPEG |
| 429 / `ui_busy` | 等队列或文件上传槽位空闲 |
| 507 / `file_storage_unavailable` | 检查暂存目录权限和空间 |

一条发送任务最多点击一次发送按钮。HTTP 超时、断线或结果未知不表示动作未发生；调用方不要盲目重发。串行队列只协调本服务的命令，人工操作或其他程序仍可能改变界面。

## 开发与诊断

采用 Rust 2024 edition，目前开发验证使用 Rust 1.100.0，尚未单独确定 MSRV。macOS 可运行纯 HTTP 和解析测试；Linux 专属后端需在 Linux 上另行验证。

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI 在 Linux 上使用 Rust 1.100.0 执行格式、Clippy、全部测试目标和 release 构建；Python 3.10 / 3.14 从 wheel 安装后运行客户端和离线压测测试。CI 不登录真实微信，现场验收用例保持手动执行。

发布时，将与 `Cargo.toml` 版本一致的 `vX.Y.Z` 标签推送到 GitHub。`Release Linux daemon` 工作流会测试、构建并发布 Linux 下载包。也可以在 Actions 中手动运行该工作流，先查看构建产物和校验文件。

`WECHAT_UI_LOG_FORMAT=json` 配合 `RUST_LOG=info,wechat_ui_daemon::telemetry=debug` 启用请求和阶段计时；默认不输出详细计时，不记录消息正文或会话名。诊断服务器、压测和时间线见 [bench/README.md](bench/README.md)，脱敏布局样本见 [tests/fixtures/README.md](tests/fixtures/README.md)。

本地研究资料在忽略的 `doc/` 中，不随仓库分发。公开接口以本 README 和 Python 客户端说明为准。
