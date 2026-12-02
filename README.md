# WeChat UI Daemon

使用 Rust 封装官方微信 Linux 客户端的 UI 自动化，通过 HTTP 提供打开会话、读取消息和发送文字等操作。

项目名暂定。原创代码采用 [MIT License](LICENSE)。

## 项目定位

```text
HTTP 调用方
  → Rust daemon
  → 微信业务流程
  → AT-SPI 控件读取 / X11 界面操作
  → 官方微信 Linux 客户端
```

官方客户端负责账号登录及网络通信；daemon 负责识别当前界面、核对目标、执行动作和返回可观察的结果。

第一版面向 Linux / X11，提供微信业务接口，通用控件操作保留在内部。实现逐步推进，保持模块和依赖规模适合 Rust 学习与维护。

第一版采用全机单服务、单微信实例的部署约定：固定一个 Linux 运行用户，由 systemd 管理一套 daemon 和其托管的微信，使用全机共享锁拒绝重复启动。不同 Linux 用户通过同一个 HTTP 服务调用。暂不提供多 profile 管理或同账号多实例登录支持。

这一约束覆盖本项目管理的实例，不能阻止其他用户手动运行官方微信或在其他机器登录同账号。现已实现托管启动、固定用户校验和全机共享锁；业务操作目前仅支持读取。

## 当前状态

- 已完成官方微信在临时 Ubuntu 无桌面环境中的启动、登录和 AT-SPI 读取实验。
- 已归档安装包分析、社区源码调查和脱敏控件样本。
- 已确定 MIT、Rust daemon、HTTP、微信业务接口的方向。
- 已建立基础 Cargo 工程，提供 HTTP 健康检查、日志和优雅退出。
- 已加入 Linux AT-SPI 只读后端，提供控件树和当前会话可见列表项读取。
- 已加入固定用户部署、全机锁、Xvfb / D-Bus / Openbox / 微信子进程管理及退出清理。
- 已有同用户微信时检查并连接，不另起第二个，也不在停止服务时关闭该外部实例。
- 打开指定会话、输入与发送尚未实现。

## Linux 安装与运行

需要已安装官方微信 Linux 客户端。Ubuntu 的无桌面运行依赖：

```bash
sudo apt install xvfb xauth dbus-x11 at-spi2-core openbox libpulse0 fonts-noto-cjk
cargo build --release
sudo scripts/install.sh --binary target/release/wechat-ui-daemon
sudo systemctl start wechat-ui-daemon
```

安装脚本默认创建固定用户 `wechat-ui`，其 HOME 为 `/var/lib/wechat-ui-daemon`，用于保存微信配置及登录数据。也可以在首次安装时通过 `--user <现有用户>` 使用该用户已有的数据；客户端路径可通过 `--wechat /absolute/path` 指定。配置已存在时保留原内容，并要求安装使用相同的运行用户。

脚本安装程序、root 管理的配置、systemd 单元及 tmpfiles 规则，不自动启动或启用服务。更新前先停止本服务；停止外部连接模式的 daemon 不会关闭原微信。需要开机自启时另行执行 `sudo systemctl enable wechat-ui-daemon`。

默认只监听服务器本机的 `127.0.0.1:18700`。在服务器执行：

```bash
curl http://127.0.0.1:18700/health
curl http://127.0.0.1:18700/v1/runtime
sudo journalctl -u wechat-ui-daemon -n 50
```

运行状态示例：

```json
{"state":"running","mode":"managed","wechat_pid":1234}
```

`managed` 表示由服务启动微信及虚拟桌面；`attached` 表示连接固定用户已有的微信，保留其原始生命周期。HTTP 在确认无障碍窗口可读后开始响应，仍可能停留在扫码或手机确认页；`running` 和 `/health` 均不代表账号已经登录。

服务启动时先取得 `/run/lock/wechat-ui-daemon.lock`，再绑定端口和准备微信。锁文件由 root 创建，进程退出时释放文件锁，不删除锁文件。更换 HOME、HTTP 端口或调用用户不能获得另一套本项目服务；非配置用户直接启动会被拒绝。

没有现有实例时，Rust 直接启动 Xvfb、独立 D-Bus 会话、Openbox 和微信，自动设置显示、Xauthority、会话地址及 Qt 无障碍变量。UI 后端绑定微信 PID 和进程启动时间，避免重启后误选其他实例。已有实例连接失败时提示原因，不自动重启它。

Ctrl+C 或 SIGTERM 会先停止 HTTP，再清理自己启动的进程组；systemd 同时通过 cgroup 回收服务子进程。微信或运行组件退出、目标身份变化、同用户出现多个微信时，服务退出并报告原因，不自动重启或重新登录。直接前台进程被 SIGKILL 时不能保证完整清理所有后代，正式部署使用 systemd。私有子进程日志保存在 `/run/wechat-ui-daemon/session-*/`，systemd 停止后保留以便诊断；Xauthority 在正常清理时移除。

## 开发运行

本轮使用 Rust 1.100.0 验证，采用 Rust 2024 edition；最低支持版本尚未单独确定。锁使用标准库 `File::try_lock`，需要支持该接口的 Rust 工具链。

```bash
cargo run -- --help
cargo test
```

托管运行仅支持 Linux，需要上述安装配置及固定运行用户。可由该用户前台执行 `/usr/local/bin/wechat-ui-daemon run`，仍使用同一全机锁。macOS 可以编译、测试纯 HTTP 和消息解析逻辑，启动托管运行会明确报不支持。

## Linux 只读 UI 接口

托管模式自动启用 Qt 无障碍支持并传入已知的 D-Bus 地址。连接已有微信时，该微信需在启动前启用 `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`，系统具备 AT-SPI 服务；daemon 从目标进程读取会话地址。两种模式都使用部署配置中的固定 Linux 用户。

```bash
curl http://127.0.0.1:18700/v1/wechat/ui-tree
curl 'http://127.0.0.1:18700/v1/messages/current?limit=20'
```

| 接口 | 作用 |
| --- | --- |
| `GET /health` | daemon 本身的健康状态 |
| `GET /v1/runtime` | 运行模式和绑定的微信 PID，不代表账号已登录 |
| `GET /v1/wechat/ui-tree` | 当前微信的可见分支快照、控件属性和采集问题 |
| `GET /v1/messages/current?limit=20` | 读取已打开会话的可见消息列表项；不切换聊天 |

`limit` 范围为 1–100，默认 20，取当前可见列表的最后 N 项并保持 UI 顺序。没有翻页、滚动、OCR 或数据库读取。

当前消息读取根据已实测的英文 `Messages` 列表、会话编辑框和同名标题定位。其他语言和客户端版本需验证。响应示意：

```json
{
  "chat": "File Transfer",
  "scope": "visible",
  "captured_at_unix_ms": 0,
  "limited": false,
  "items": []
}
```

`items` 是界面列表项，可能包含时间分隔项或暂时无法归类的内容。每项保留显示文字、截断标记和控件矩形；发送者、方向、时间戳目前返回 `null`，不会把 `13:58` 这样的正文擅自变成时间或生成消息 ID。空的文件传输助手可以正常返回空列表；未打开会话时返回明确错误。

采集只遍历 `SHOWING`、`VISIBLE` 且未失效的分支；读取消息还检查祖先和消息区域矩形。它不保证控件没有被其他窗口遮挡，也不是原子快照。快照含控件读取错误或结构截断时，消息接口返回 `incomplete_snapshot`，不把不完整结果当作完整消息。

采集上限为 1,500 个节点、32 层深度、15 秒总预算；单次 D-Bus 方法调用约 1 秒超时。名称和 Text 正文分别最多保留 4,096 个字符，并标记截断。控件 ID 只在本次快照内有效，矩形是 AT-SPI 坐标，不是可直接跨环境使用的鼠标坐标。

同一进程只执行一个 UI 采集任务，等待队列容量为 8；队列满时返回 `ui_busy`。当前只读取界面，不执行写入、聚焦、点击或发送。健康检查独立于该队列。

### 部署配置

`/etc/wechat-ui-daemon/config` 为 root 所有、普通用户不可修改的配置文件：

```text
run_user=wechat-ui
wechat_path=/opt/wechat/wechat
listen=127.0.0.1:18700
```

只接受这三个键，重复键、未知键、相对客户端路径或无效监听地址会被拒绝。锁路径及全机实例范围不接受环境变量覆盖。`WECHAT_UI_LISTEN` 可为诊断覆盖监听地址，`RUST_LOG` 调整 daemon 日志级别；两者不会绕过固定用户与共享锁。

微信 PID 和会话地址由运行管理器内部设置，旧的 `WECHAT_UI_PID` / `WECHAT_UI_SESSION_BUS_ADDRESS` 不再作为可执行程序的启动配置。微信退出时服务会退出，不自动切换到其他进程。项目不在 daemon 日志中记录控件名称、消息正文或 D-Bus 地址。

UI 接口错误使用 JSON 的 `error.code` / `error.message`，例如进程不存在、多个实例、无障碍未注册、采集超时、未识别当前会话。启动错误由进程退出状态和 systemd 日志报告。

## 开发检查

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```

主要模块为 `runtime`（配置、全机锁和 Linux 运行管理）、`http`（路由）、`ui`（有界串行读取及 Linux AT-SPI）、`model`（快照类型）、`wechat`（当前会话解析）和 `error`（明确的错误结果）。作为应用程序，仓库保留 `Cargo.lock` 以固定依赖解析结果。Linux 专属代码需要在 Linux 上额外编译、测试和运行验证。

## 研究资料

本地研究资料放在 `doc/`，按项目约定不纳入 Git。公开接口及使用说明以本 README 为准。

## 开源与实现来源

本项目计划独立实现业务逻辑，使用 Rust 生态的 HTTP、D-Bus 和 X11 库。社区源码作为研究参考；当前仓库没有引入 Selkies 或 linux-wechat-agent 的实现代码。

官方微信客户端及未来引入的第三方依赖不因本项目采用 MIT 而改变其许可。依赖版本和许可清单在实际引入时记录。
