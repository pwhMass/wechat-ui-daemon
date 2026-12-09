# WeChat UI Daemon

使用 Rust 封装官方微信 Linux 客户端的 UI 自动化，通过 HTTP 提供打开会话、读取消息和发送文字、图片、文件等操作。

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

这一约束覆盖本项目管理的实例，不能阻止其他用户手动运行官方微信或在其他机器登录同账号。现已实现托管启动、固定用户校验和全机共享锁；当前支持登录管理、界面读取、草稿写入、文字、PNG/JPEG 图片和单文件发送。

## 当前状态

- 已完成官方微信在临时 Ubuntu 无桌面环境中的启动、登录和 AT-SPI 读取实验。
- 已归档安装包分析、社区源码调查和脱敏控件样本。
- 已确定 MIT、Rust daemon、HTTP、微信业务接口的方向。
- 已建立基础 Cargo 工程，提供 HTTP 健康检查、日志和优雅退出。
- 已加入 Linux AT-SPI 只读后端，提供控件树和当前会话可见列表项读取。
- 已加入固定用户部署、全机锁、Xvfb / D-Bus / Openbox / 微信子进程管理及退出清理。
- 已有同用户微信时检查并连接，不另起第二个，也不在停止服务时关闭该外部实例。
- 已加入登录状态查询、二维码 PNG 获取、已有账号登录及二维码页面切换。
- 已加入按目标打开会话并读取可见消息，支持文件传输助手及当前可见列表中的精确名称。
- 已加入草稿文字写入与逐字回读核对，已有非空草稿时拒绝覆盖。
- 已加入单次点击发送及界面结果核对；证据不足时返回结果未知，不自动重发。
- 已加入 PNG/JPEG 图片发送，单张上限 100 MiB，大图通过 X11 INCR 分块传输。
- 已加入单文件流式上传与发送，上限 100 MiB，提交后延迟清理源文件。

## Linux 安装与运行

已在 Ubuntu 22.04 amd64 无桌面环境验证。运行主机需要官方微信客户端、daemon 的 Linux 二进制和系统依赖，无需安装 Rust。当前仓库尚未提供预编译发行包，从源码构建时先执行 `cargo build --release`，再把下面的二进制路径改为 `target/release/wechat-ui-daemon`。

先从[微信 Linux 官网](https://linux.weixin.qq.com/)取得官方 amd64 Debian 安装包。以下以 daemon 二进制 `./wechat-ui-daemon` 和微信包 `./WeChatLinux_x86_64.deb` 为例，在项目或发行包目录运行：

```bash
sudo scripts/install-ubuntu-deps.sh --wechat-deb ./WeChatLinux_x86_64.deb
sudo scripts/install.sh --binary ./wechat-ui-daemon
sudo systemctl start wechat-ui-daemon
```

依赖脚本目前仅支持 Ubuntu 22.04 amd64，最多等待 apt/dpkg 安装锁 180 秒，安装客户端和其桌面、音频、字体及 Web 运行时依赖，并检查主程序和 `WeChatAppEx` 的缺失动态库。已安装官方微信时可以省略 `--wechat-deb`。脚本不安装 Rust、不启动服务；更新微信前要求先停止本项目服务。其他 Linux 发行版需手动准备对应依赖。

安装脚本默认创建固定用户 `wechat-ui`，其 HOME 为 `/var/lib/wechat-ui-daemon`，用于保存微信配置及登录数据。也可以在首次安装时通过 `--user <现有用户>` 使用该用户已有的数据；客户端路径可通过 `--wechat /absolute/path` 指定。配置已存在时保留原内容，并要求安装使用相同的运行用户；旧配置缺少 locale 时补入中文默认值。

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

没有现有实例时，Rust 直接启动 带 `-noreset` 的 Xvfb、独立 D-Bus 会话、Openbox 和微信，自动设置显示、Xauthority、会话地址及 Qt 无障碍变量。UI 后端绑定微信 PID 和进程启动时间，避免重启后误选其他实例。已有实例连接失败时提示原因，不自动重启它。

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
| `GET /v1/messages/current?limit=20` | 读取当前会话中微信已加载的消息列表项 |
| `POST /v1/messages/read` | 按目标选择会话，核对标题后读取已加载的消息列表项 |
| `POST /v1/messages/draft` | 空输入框写入文字并完整回读，不发送 |
| `POST /v1/messages/send` | 空输入框准备文字，点击一次发送并观察界面结果 |
| `POST /v1/messages/send-image` | 上传 PNG/JPEG，空输入框粘贴图片并提交一次 |
| `POST /v1/messages/send-file` | 流式上传单个文件，空输入框粘贴文件 URI 并提交一次 |

`limit` 范围为 1–100，默认 20，取已加载列表的最后 N 项并保持 UI 顺序。结果包含微信仍通过 AT-SPI 暴露的视口外列表项。历史记录的加载由微信控制。

当前消息读取根据中文“消息”或英文 `Messages` 列表、会话编辑框和同名标题定位。中文为主，英文补充回归；其他语言和客户端版本需验证。响应示意：

```json
{
  "chat": "文件传输助手",
  "scope": "loaded",
  "captured_at_unix_ms": 0,
  "limited": false,
  "items": []
}
```

`items` 是界面列表项，可能包含时间分隔项或暂时无法归类的内容。每项保留显示文字和截断标记。坐标 `bounds`、发送者、方向和时间戳返回 `null`。空的文件传输助手可以正常返回空列表；未打开会话时返回明确错误。

定位会话时检查控制区的可见性，消息行只检查角色和失效状态。正文优先读 `Name`，为空时再探测 `Text` 接口。快照含控件读取错误或结构截断时，消息接口返回 `incomplete_snapshot`。

采集上限为 1,500 个节点、32 层深度、15 秒总预算；单次 D-Bus 方法调用约 1 秒超时。名称和 Text 正文分别最多保留 4,096 个字符，并标记截断。控件 ID 只在本次快照内有效，矩形是 AT-SPI 坐标，不是可直接跨环境使用的鼠标坐标。

同一进程只执行一个完整 UI 命令，控件采集、二维码读取、登录、目标会话读取、草稿写入及发送共用容量为 8 的有界队列；队列满时返回 `ui_busy`。健康检查独立于该队列。草稿通过 AT-SPI 文本编辑接口写入，不执行消息发送。

## 图片发送

`POST /v1/messages/send-image?kind=file_transfer` 直接接收图片原始字节。按名称选择目标使用 `?kind=name&name=...`，可追加 `&chat_type=contact`（联系人）或 `&chat_type=group`（群聊）；名称需要 URL 编码。单张图片上限 100 MiB（104,857,600 字节），超限返回 HTTP 413，其他格式返回 HTTP 415。daemon 根据实际内容解析 PNG/JPEG 格式和尺寸，保留原始编码交给微信处理。

```bash
curl -X POST 'http://127.0.0.1:18700/v1/messages/send-image?kind=file_transfer' \
  -H 'Content-Type: image/png' --data-binary @picture.png
```

图片任务使用现有串行 UI 队列，已有草稿时返回 `draft_not_empty`。图片通过 X11 剪贴板粘贴，大数据采用 INCR 分块，daemon 不创建临时图片文件。正常路径等待图片插入事件，然后读取一次输入框全文核对唯一 U+FFFC，核对会话名、发送按钮状态和位置。提交后优先匹配同输入框的删除事件，缺少通知时回读空框。

成功响应的 `state` 为 `accepted_by_ui`，包含 `chat`、`media_type`、`bytes`、`width`、`height`、`captured_at_unix_ms` 和 `confirmation_source`。`image_prepare_unknown` 表示粘贴可能已生效，应检查草稿后再决定后续操作。`send_outcome_unknown` 表示发送结果未确认，应检查会话后再决定后续操作。

准备阶段因窗口或会话变化返回 409 时，也可能已留下图片草稿，应先检查输入框。首张粘贴的窗口误失效已复现并修复：Qt 会创建一个 3×3 的隐藏辅助窗口，创建通知本身不再使窗口校验失效，映射显示等变化仍使其失效。修复后，新进程首张 PNG 已使用删除事件确认受理。此前 PNG、JPEG 和大 PNG 的热路径各一次实测均为 10 次 D-Bus 调用。

## 文件发送

`POST /v1/messages/send-file?kind=file_transfer&filename=report.txt` 接收原始文件字节。按名称选择目标使用 `kind=name&name=...&filename=...`，可追加 `chat_type=contact` 或 `chat_type=group`。查询参数中的中文及特殊字符需要 URL 编码。

```bash
curl -X POST 'http://127.0.0.1:18700/v1/messages/send-file?kind=file_transfer&filename=report.txt' \
  -H 'Content-Type: application/octet-stream' --upload-file ./report.txt
```

一次只支持一个非空文件，最大 100 MiB（104,857,600 字节）。文件名为一个有效 basename，UTF-8 长度不超过 255 字节，不接受路径分隔符或控制字符。超限返回 HTTP 413 `file_too_large`；参数、空文件或上传断流返回 HTTP 400 `invalid_file`；无法暂存返回 HTTP 507 `file_storage_unavailable`。大小按实际流入字节累计，支持没有 Content-Length 的分块上传。上传和排队中的文件最多八份，容量不足返回 `ui_busy`。

文件流式写入本运行用户的专用暂存目录，目录权限 0700、文件权限 0600，整个文件不会装入 daemon 内存。文件 URI 通过现有 X11 剪贴板逻辑粘贴；准备和发送共用图片的单附件流程。正常复用路径为 10 次 D-Bus 调用，通过同输入框的插入、删除事件处理附件，不读取消息行或左侧会话行。

未进入粘贴阶段的失败或取消请求会清理暂存文件。进入粘贴阶段后，无论成功还是结果未知，源文件从命令结束起保留 24 小时，由一个后台任务每 10 分钟回收。正式 daemon 启动时也初始化清理，正在上传、排队和执行的文件不会被回收。Linux 默认目录为 `/tmp/wechat-ui-daemon-files-<UID>/`，遵循运行环境的临时目录设置。

文件发送成功返回 `accepted_by_ui`，包含 `chat`、`filename`、`bytes`、`captured_at_unix_ms`、`confirmation_source`。已有草稿时拒绝覆盖。`file_prepare_unknown` 表示粘贴可能已生效，`send_outcome_unknown` 表示提交结果未确认，两者均需要先检查界面，不自动重发。

中文微信实测 29 字节文本和恰好 100 MiB 文件各一次，均通过删除事件确认受理；每次 10 次 D-Bus、零控件树扫描。小文件 RTT 约 95 ms；大文件 RTT 约 931 ms，其中上传暂存约 858 ms，UI 操作约 60 ms。两份源文件在响应后均仍可读。这些单次样本用于功能和调用数量验证。

## 实例状态与读取更新

UI worker 持有实例级 Session，绑定微信 PID、进程启动身份、应用总线 owner 和连接代次，保留无障碍连接、关键控件定位结构与最近观察值。对象引用只在内部使用，HTTP 节点编号仍仅对本次快照有效。

消息正文缓存采用四个关键节点检查，通过后复用最近采集的消息行和正文：

| 节点 | 每次检查的属性 |
| --- | --- |
| 应用根 | 直接子项引用及顺序 |
| 主窗口 | 可见状态、位置和尺寸 |
| 输入框 | 可见状态、名称（当前会话名） |
| 消息列表 | 可见状态、视口矩形、直接子项引用及顺序 |

正常快路径共 8 次节点属性调用，另外保留进程身份及应用总线 owner 核对。复用前比较关键节点和列表引用。微信原地修改消息行或无通知的滚动可能要等下一次区域刷新才会反映。

AT-SPI 或 X11 通知、关键检查失败，或缓存满 5 秒时，下一个读请求优先从现有定位刷新右侧会话和消息行。首次发现、连接重建或无法复用现有定位时，重新扫描控件树，跳过左侧会话列表的子项。连接重建会增加实例代次。

消息响应增加可选 `observation`：

```json
{"instance_generation":1,"revision":2,"mode":"checked_cache","structure_captured_at_unix_ms":0,"structure_age_ms":150,"structure_max_age_ms":5000,"event_watch_healthy":true,"geometry_watch_healthy":true}
```

`mode` 可为 `full_capture`（扫描控件树并采集）、`regional_capture`（刷新当前会话和消息行）或 `checked_cache`（复用正文）。`revision` 是本 worker 的观察序号。复用消息时，`captured_at_unix_ms` 保留采集正文的时间，`structure_age_ms` 表示那份快照的年龄。5 秒用于限制正文缓存复用。

`ui-tree` 和登录/二维码操作使用完整采集；登录状态先核对关键引用，无法确认时采集导航控件。切换聊天统一使用搜索框和搜索结果，结果事件唤醒局部检查；不读取左侧会话行，消息读取在确认切换后展开消息行。草稿和发送可以只采集消息列表容器。发送按钮定位异常时重新发现控件，点击后直接核对原输入框。

## 按目标读取会话

```bash
# 选择文件传输助手，并读取已加载列表的最后 20 项
curl -X POST http://127.0.0.1:18700/v1/messages/read \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"limit":20}'

# 搜索联系人和群聊，按名称精确匹配
curl -X POST http://127.0.0.1:18700/v1/messages/read \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"name","name":"微信团队"}}'
```

响应与 `/v1/messages/current` 相同，并带 `Cache-Control: no-store`。`limit` 默认 20，范围 1–100。`name` 必须是非空白字符串，最多 256 个字符，不含控制字符；名称按原文精确匹配，保留空格和大小写。未知字段、无效目标或格式返回 HTTP 400。

`name` 目标可选 `chat_type`：`contact` 只匹配联系人，`group` 只匹配群聊；省略时保持同时匹配两者的行为。指定类型后，另一分组的同名项不参与歧义判断；同一分组仍有多个同名项则返回 409。类型不匹配返回 404，不会退回其他分组。该参数同样适用于草稿、文字发送、图片和文件发送，`file_transfer` 不接受此字段。

```json
{"target":{"kind":"name","name":"同名目标","chat_type":"contact"},"limit":20}
```

本接口统一通过微信搜索定位会话，精确匹配「联系人／群聊」中的完整名称；`file_transfer` 匹配「功能」中的中文“文件传输助手”或英文 `File Transfer`。网络结果、聊天记录和「更多」不参与匹配。名称不是微信 ID；同名检测覆盖本次返回的本地搜索结果，不保证整个账号没有同名对象，不展开更多或滚动分页。英文标签仅有离线回归，中文流程已现场验证。

搜索结果的名称／显示／结构事件用于唤醒检查，不作为搜索完成通知；查询和点击后的确认各有 5 秒预算，漏通知时最多每 100 ms 补查。没有固定等待结果稳定的延迟。命中后只查询目标状态和坐标，单击一次并核对右侧输入框的会话名称，最后清空自己的搜索。已有非空搜索会返回冲突，避免覆盖手动输入。文件传输助手已打开时可复用当前会话；已搜索确认的名称可用于后续草稿定位，仍实时检查输入框归属。完整命令可能超过 5 秒，切换会话可能改变未读状态。

| 错误码 | 含义 |
| --- | --- |
| `conversation_not_found`（404） | 截止时间内本地搜索结果没有精确匹配项 |
| `ambiguous_target_conversation`（409） | 本地搜索结果出现多个匹配项，无法唯一确定目标 |
| `conversation_not_fully_visible`（409） | 匹配项被截断、禁用或未完整显示在列表及祖先区域内 |
| `wechat_not_logged_in` / `login_state_unknown`（409） | 尚未登录或当前界面无法可靠识别 |
| `login_session_changed`（409） | 排队期间登录会话已更换；登录后需重新提交新请求 |
| `wechat_popup_blocked`（409） | 主界面存在，但额外窗口阻挡了当前支持的布局 |
| `search_not_empty`（409） | 搜索框已有内容，保留原内容并拒绝导航 |
| `conversation_changed`（409） | 核对时窗口或目标位置发生变化 |
| `conversation_not_opened`（409） | 不能确认目标已经打开，可能已经发生切换；先检查当前界面再决定是否重试 |

点击前还检查绑定进程、窗口身份、实际坐标、活动窗口及遮挡。接口不会在点击结果不明时自动再次点击，也不会返回标题不匹配的消息。串行队列只协调本进程命令；用户手动操作或其他程序仍可能改变界面，控件快照不是原子快照。

点击按住 20 毫秒后释放，结束后鼠标停留在目标位置，避免立即回移产生额外的移动。按下和释放仍一起提交，由 X 服务器安排释放延迟，不在两者之间依赖 daemon 的休眠或后续请求。

当前支持主窗口内的聊天布局。正式 daemon 会自动处理精确识别的首次介绍页，其他额外窗口仍需人工处理；独立聊天窗口及通用“输入”编辑框尚未适配。现场已验证中文文件传输助手、微信团队，以及指定普通好友和群聊的标题匹配、重复读取与并发切换；真实好友和群聊的脱敏布局已加入回归样本。验收覆盖有限样本，英文实际客户端尚需扩展验收，英文名称规则已有离线回归。

## 草稿写入与回读

```bash
curl -X POST http://127.0.0.1:18700/v1/messages/draft \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"text":"测试草稿"}'
```

`target` 与按目标读取相同，支持 `file_transfer` 或搜索结果中的精确 `name`。`text` 必填，长度为 1–2000 个 Unicode 标量值（按 Rust `chars` 计数）；控制字符仅允许换行 `\n` 和制表符 `\t`，不自动规范化或去掉空白。初版长度限制为实测客户端的 UTF-16 计数留出余量，以便在现有 4096 的 Text 读取上限内完整回读，不代表微信自身的输入上限。

返回示例：

```json
{"state":"draft_ready","chat":"文件传输助手","text_chars":4,"captured_at_unix_ms":0}
```

选择会话、核对编辑框、检查空草稿、写入及逐字回读在同一条队列命令内执行。使用 AT-SPI `EditableText.SetTextContents` 设置文字，不经过剪贴板、键盘回车或发送按钮。只有完整回读与请求文字一致才返回 `draft_ready`；该状态仅代表草稿已核对，不表示消息已发送。响应不回显正文，并设置 `Cache-Control: no-store`。

| 错误码 | 含义 |
| --- | --- |
| `invalid_draft_request`（400） | 目标、文字、长度或 JSON 字段无效 |
| `draft_not_empty`（409） | 已有草稿，未覆盖；空格、换行和与请求相同的文字也视为非空 |
| `draft_editor_unavailable`（409） | 无法唯一确认同一会话中可见、启用、可编辑且正文可读的输入框，或写入前目标发生变化 |
| `draft_outcome_unknown`（409） | 可能已经写入，但无法在观察预算内完整核对；先检查输入框，再决定后续操作 |

已打开会话可在同一微信进程和无障碍连接中复用写入定位索引。写前核对应用窗口引用、主窗口可见性和几何，以及输入框的角色、接口、名称、状态和位置。紧邻设置时只查一次 `CharacterCount`，等于 0 才写入。写后先直接核对原输入框的完整正文和会话名，允许输入框自动增高。回读失败或不匹配时，重新检查主窗口和输入框的详细属性，最多观察 5 秒。每条命令最多设置一次，结果未知不自动重复写入。

事件会使消息缓存失效，写入定位通过实时校验即可继续使用。连接重建或定位检查失败时重新发现，需要切换聊天时仍走原完整流程。HTTP 断开不撤销已经开始的 UI 操作；该接口没有覆盖、清空或发送能力。人工操作、其他程序和本服务之间没有客户端级原子锁，仍可能干扰界面；串行队列只协调本服务自己的请求。

现场草稿验收使用中文文件传输助手，覆盖中文、换行、组合表情、空白草稿、2,000 个表情的边界以及并发请求；测试草稿核对后清理，消息列表未增加。英文保留离线回归，其他聊天类型的写入尚未现场验证。

## 文字发送与结果确认

```bash
curl -X POST http://127.0.0.1:18700/v1/messages/send \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"text":"自动化发送测试"}'
```

目标和文字限制与草稿接口相同，发送另外拒绝全空白文字。输入框必须为空；此接口自行准备并完整回读本次文字，不能用于发送之前通过草稿接口留下的内容。已有任何草稿都会返回 `draft_not_empty`，不会覆盖。

打开目标、写入回读、核对唯一发送按钮、点击一次和观察输入框都在同一条队列命令内完成。根据观察到的输入框删除事件或清空回读，返回：

```json
{"state":"accepted_by_ui","chat":"文件传输助手","text_chars":7,"captured_at_unix_ms":0,"confirmation_source":"ui_editor_cleared"}
```

`confirmation_source` 为 `ui_editor_delete_event` 时使用了原输入框的删除事件，为 `ui_editor_cleared` 时核对了字符数和会话名。`accepted_by_ui` 表示界面受理。这个文字发送接口的结果到界面受理为止，消息随后仍可能处于发送中或失败。

| 错误码 | 含义 |
| --- | --- |
| `invalid_send_request`（400） | 目标、文字或 JSON 字段无效，尚未访问 UI |
| `draft_not_empty` / `draft_editor_unavailable` / `draft_outcome_unknown`（409） | 文字准备阶段失败，含义见草稿接口；没有点击发送 |
| `send_control_unavailable`（409） | 发送前无法可靠确认按钮、文字或窗口，没有执行发送点击；可能留下本次草稿 |
| `send_outcome_unknown`（409） | 点击可能已生效，无法充分确认结果；先检查当前界面，禁止盲目重试 |

发送用草稿阶段已核对的窗口定位，经 X11 验证并聚焦微信窗口。同一请求内，当总线、窗口引用、窗口监听状态及 X11 矩形均可确认一致时，沿用写入前的应用根和窗口核对结果。有变化时，聚焦后重新查询窗口。输入框、发送按钮及其直接父容器仍在点击前实时核对，读完正文与按钮后再检查输入框会话名。定位失效或校验异常时可回退完整采集；复用窗口时，X11 在点击前再次核对窗口 ID、实际几何及通知状态。

发送专用的聚焦和点击会使消息缓存失效并保留写入定位。下一条发送仍要实时核对窗口、会话和空输入框，再读取本次的发送按钮。切换会话、登录、窗口校验失败或发送结果未知时清除已有定位。

发送前订阅文本事件，并在按下鼠标时记录起点。文字发送按钮的按下和释放由 XTEST 成对提交，释放延迟为 0 ms，点击后鼠标停在落点。点击成功返回后，最多再等 30 ms。原输入框发出从偏移 0 开始的 `TextChanged(delete)`，且删除长度等于已回读正文的 UTF-16 长度加 1 时，使用事件确认。这个长度规则来自当前中文 Linux 微信的实发观察，适用于 daemon 独占操作的会话。

事件未命中或点击结果不明时，回读原输入框的字符数和会话名。字符数尚未归零时，删除通知可提前唤醒复查，并有 150 ms 定时读取兜底。发送后的观察预算为 8 秒。每条命令最多点击一次，HTTP 超时或断开也不能撤销已开始的动作。调用方应关闭自动重试，结果未知时先检查界面。

## 登录管理

所有示例在服务器本机执行：

```bash
# 查询账号界面的登录状态
curl http://127.0.0.1:18700/v1/wechat/login/status

# 使用已有账号的“登录 / 进入微信”按钮发起登录；首次使用时可能直接处于二维码页
curl -X POST http://127.0.0.1:18700/v1/wechat/login/start \
  -H 'Content-Type: application/json' -d '{"method":"auto"}'

# 已退出登录的账号页可点击“切换账号”，进入二维码页
curl -X POST http://127.0.0.1:18700/v1/wechat/login/start \
  -H 'Content-Type: application/json' -d '{"method":"qr"}'

# 获取当前二维码；手机扫码及确认由用户完成
curl --fail http://127.0.0.1:18700/v1/wechat/login/qr -o login-qr.png
```

| 接口 | 作用 |
| --- | --- |
| `GET /v1/wechat/login/status` | 从当前可见控件判断登录状态，不返回账号标识 |
| `GET /v1/wechat/login/qr` | 返回当前登录二维码的 `image/png`；不是桌面或聊天截图 |
| `POST /v1/wechat/login/start` | JSON method 为 `auto` 或 `qr`，默认 `auto`；未知字段和无效参数返回 400 |

状态响应示例：

```json
{"state":"waiting_for_confirmation","source":"ui","captured_at_unix_ms":0,"can_start":false,"qr_available":false}
```

| state | 含义 |
| --- | --- |
| `login_required` | 已有账号的登录页，需要点击登录 |
| `waiting_for_scan` | 扫码页及唯一二维码控件可见 |
| `waiting_for_confirmation` | 客户端提示在手机确认 |
| `logged_in` | 已出现会话列表和搜索输入框等主界面控件 |
| `qr_expired` | UI 明确显示已识别的二维码过期提示 |
| `blocked_by_popup` | 主界面存在，但另有可见顶层窗口或菜单；未必是已适配的介绍页 |
| `unknown` | 页面无法唯一识别、快照不完整或同时出现冲突标记 |

状态来自客户端 UI，不代表网络在线、服务器认证状态或消息送达。中文作为主验收语言，英文保留补充回归；客户端版本为 Linux 微信 4.1.13.29。其他版本和语言需验证。未识别的页面返回 `unknown`，不会猜测并点击。

登录生命周期独立于微信 PID 和 D-Bus 连接。同一进程退回登录页时，会撤销旧登录代次，清空消息、定位、搜索目标和编辑框事件绑定；再次登录后重新发现控件。旧队列任务不会跨登录继续执行。`unknown` 和 `blocked_by_popup` 会暂停业务操作，但不会直接认定退出登录。

正常读写只检查内存中的登录代次。主窗口变化、已知主控件失效或监听断开时，事件先暂停旧句柄，串行 worker 再识别当前页面；不定时扫描登录状态。尚未产生写入的业务请求返回明确登录错误；写入、粘贴或点击发送已经可能发生时，保留对应的 `*_outcome_unknown` / `*_prepare_unknown`，不自动重试。

客户端退回登录页时不自动重新登录。显式 `POST /v1/wechat/login/start` 可以关闭已采样的中文提示“登录出现错误，请你重新登录。”：要求同一提示区域内的唯一“我知道了”按钮和完整文案匹配，聚焦后复核再点击一次。其他提示保留；`GET` 查询保持只读。此处理不阻止用户在其他设备登录。

正式 daemon 在后台通过同一个串行 worker 处理首次介绍页。目前只接受已采样的中文“微信 4.1.13”介绍文字、窗口布局和唯一关闭按钮；其他版本或说明窗口保留。启动连接建立、应用顶层窗口变化会触发局部检查，只展开额外的小窗口，遇到输入框或列表立即退出。正常收发消息不会增加检查调用，也没有定时扫描。

关闭使用 X11 窗口关闭请求，并等待对应窗口的隐藏或销毁事件。真正发起关闭后不自动重复请求；`GET /v1/wechat/login/status` 本身只读取状态。库默认 `UiService::start` 和诊断入口不启用自动处理，正式运行管理器使用显式的 `start_with_intro_cleanup`。已验证未知设置窗口保留、原生 X11 关闭事件及回归样本，并在干净配置的真实扫码登录中完成介绍页自动收尾验收：局部读取 10 个节点，零全树采集。

登录返回 `action` 和更新后的 `status`。等待扫码、等待手机确认及已登录时，重复请求返回 `action: "none"`，不再次点击或切换账号。`qr` 仅在明确的未登录页面切到二维码，已登录时不会执行退出登录。过期状态仅在能识别刷新按钮时尝试刷新；本轮未现场覆盖所有过期提示形式。

二维码每次从绑定微信窗口的对应控件区域读取，按实际窗口尺寸换算 AT-SPI 坐标，返回前再次检查页面和控件。窗口歧义、遮挡、超出屏幕或页面变化时拒绝返回图像。登录和二维码响应带 `Cache-Control: no-store`，PNG 还附带 `X-Captured-At-Unix-Ms`；服务不保存二维码。二维码可能随时变化或失效，手机应扫描本次获取的图像。

`auto` 和 `qr` 都会先识别页面，聚焦后重新采集并核对目标，再通过 XTEST 提交成对的鼠标按下与释放。操作开始后即使 HTTP 调用方断开，worker 仍等待操作结束再处理下一条命令；不会把后台点击遗留给后续请求。单次 AT-SPI 采集预算为 15 秒，X11 握手及请求读写有 8 秒截止时间，完整登录命令包含多步检查，可能比一次读取更久。

若点击可能已生效但不能确认结果，返回 HTTP 409 / `login_action_outcome_unknown`，不自动重试。调用方应先查询状态。当前没有持久化动作幂等记录；应避免在结果不明时盲目重复提交。没有可用二维码时返回 409 / `login_qr_unavailable`，已登录时也不会截取聊天区域来代替二维码。

### 部署配置

`/etc/wechat-ui-daemon/config` 为 root 所有、普通用户不可修改的配置文件：

```text
run_user=wechat-ui
wechat_path=/opt/wechat/wechat
listen=127.0.0.1:18700
locale=zh_CN.UTF-8
```

只接受这四个键，重复键、未知键、相对客户端路径或无效监听地址会被拒绝。`locale` 默认为 `zh_CN.UTF-8`，安装时自动生成所需语言环境；英文补充测试可设为 `en_US.UTF-8`，也支持 `C.UTF-8`。该选项只设置本服务托管子进程的 LANG、LC_ALL、LANGUAGE，不更改整机默认语言；连接已有微信时沿用该实例的当前语言。锁路径及全机实例范围不接受环境变量覆盖。`WECHAT_UI_LISTEN` 可为诊断覆盖监听地址，`RUST_LOG` 调整 daemon 日志级别；两者不会绕过固定用户与共享锁。

微信 PID 和会话地址由运行管理器内部设置，旧的 `WECHAT_UI_PID` / `WECHAT_UI_SESSION_BUS_ADDRESS` 不再作为可执行程序的启动配置。微信退出时服务会退出，不自动切换到其他进程。项目不在 daemon 日志中记录控件名称、消息正文或 D-Bus 地址。

UI 接口错误使用 JSON 的 `error.code` / `error.message`，例如进程不存在、多个实例、无障碍未注册、采集超时、未识别当前会话。启动错误由进程退出状态和 systemd 日志报告。

## 开发检查

只读性能基线与计时配置见 [bench/README.md](bench/README.md)。`WECHAT_UI_LOG_FORMAT=json` 配合 `RUST_LOG=info,wechat_ui_daemon::telemetry=debug` 输出请求关联、队列、UI 命令与采集/X11 阶段计时；每个 HTTP 响应带 `X-Request-Id`。默认不输出详细计时，也不记录消息正文或会话名。

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```

主要模块为 `runtime`（配置、全机锁和 Linux 运行管理）、`http`（路由）、`ui`（有界串行操作、Linux AT-SPI、X11 及 PNG）、`model`（快照类型）、`login`（登录页面识别与操作计划）、`wechat`（目标会话选择和消息解析）、`draft`（草稿参数、空输入框判定与回读核对）、`send`（发送计划与界面证据核对）和 `error`（明确的错误结果）。作为应用程序，仓库保留 `Cargo.lock` 以固定依赖解析结果。Linux 专属代码需要在 Linux 上额外编译、测试和运行验证。

## 研究资料

本地研究资料放在 `doc/`，按项目约定不纳入 Git。公开接口及使用说明以本 README 为准。

## 开源与实现来源

本项目计划独立实现业务逻辑，使用 Rust 生态的 HTTP、D-Bus 和 X11 库。社区源码作为研究参考；当前仓库没有引入 Selkies 或 linux-wechat-agent 的实现代码。

官方微信客户端及未来引入的第三方依赖不因本项目采用 MIT 而改变其许可。依赖版本和许可清单在实际引入时记录。
