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

这一约束覆盖本项目管理的实例，不能阻止其他用户手动运行官方微信或在其他机器登录同账号。现已实现托管启动、固定用户校验和全机共享锁；当前支持登录管理、界面读取、草稿写入和文字发送。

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

## Linux 安装与运行

需要已安装官方微信 Linux 客户端。Ubuntu 的无桌面运行依赖：

```bash
sudo apt install xvfb xauth dbus-x11 at-spi2-core openbox libpulse0 fonts-noto-cjk locales
cargo build --release
sudo scripts/install.sh --binary target/release/wechat-ui-daemon
sudo systemctl start wechat-ui-daemon
```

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
| `GET /v1/messages/current?limit=20` | 读取已打开会话的可见消息列表项；不切换聊天 |
| `POST /v1/messages/read` | 按目标选择会话，核对标题后读取可见列表项 |
| `POST /v1/messages/draft` | 空输入框写入文字并完整回读，不发送 |
| `POST /v1/messages/send` | 空输入框准备文字，点击一次发送并观察界面结果 |

`limit` 范围为 1–100，默认 20，取当前可见列表的最后 N 项并保持 UI 顺序。没有翻页、滚动、OCR 或数据库读取。

当前消息读取根据中文“消息”或英文 `Messages` 列表、会话编辑框和同名标题定位。中文为主，英文补充回归；其他语言和客户端版本需验证。响应示意：

```json
{
  "chat": "文件传输助手",
  "scope": "visible",
  "captured_at_unix_ms": 0,
  "limited": false,
  "items": []
}
```

`items` 是界面列表项，可能包含时间分隔项或暂时无法归类的内容。每项保留显示文字、截断标记和控件矩形；发送者、方向、时间戳目前返回 `null`，不会把 `13:58` 这样的正文擅自变成时间或生成消息 ID。空的文件传输助手可以正常返回空列表；未打开会话时返回明确错误。

采集只遍历 `SHOWING`、`VISIBLE` 且未失效的分支；读取消息还检查祖先和消息区域矩形。它不保证控件没有被其他窗口遮挡，也不是原子快照。快照含控件读取错误或结构截断时，消息接口返回 `incomplete_snapshot`，不把不完整结果当作完整消息。

采集上限为 1,500 个节点、32 层深度、15 秒总预算；单次 D-Bus 方法调用约 1 秒超时。名称和 Text 正文分别最多保留 4,096 个字符，并标记截断。控件 ID 只在本次快照内有效，矩形是 AT-SPI 坐标，不是可直接跨环境使用的鼠标坐标。

同一进程只执行一个完整 UI 命令，控件采集、二维码读取、登录、目标会话读取、草稿写入及发送共用容量为 8 的有界队列；队列满时返回 `ui_busy`。健康检查独立于该队列。草稿通过 AT-SPI 文本编辑接口写入，不执行消息发送。

## 实例状态与读取更新

UI worker 持有实例级 Session，绑定微信 PID、进程启动身份、应用总线 owner 和连接代次，保留无障碍连接、关键控件定位结构与最近观察值。对象引用只在内部使用，HTTP 节点编号仍仅对本次快照有效。

`messages/current` 和目标已经打开的 `messages/read` 采用四个关键节点检查，通过后复用最近完整采集的消息行和正文：

| 节点 | 每次检查的属性 |
| --- | --- |
| 应用根 | 直接子项引用及顺序 |
| 主窗口 | 可见状态、位置和尺寸 |
| 输入框 | 可见状态、名称（当前会话名） |
| 消息列表 | 可见状态、视口矩形、直接子项引用及顺序 |

正常快路径共 8 次节点属性调用，另外保留进程身份及应用总线 owner 核对。它主动采用“关键节点及列表引用不变，消息内容也未变”的假设；不逐条重读消息正文，不读取标题标签、侧栏、搜索框或祖先链。微信原地修改/复用消息行、无通知的滚动等变化可能暂时未被发现，等待完整同步纠正。

AT-SPI 通知或 X11 几何通知使整个定位索引失效；关键检查失败、监听异常、观察期间收到通知或定位结构年龄达到 5 秒时，在请求中完整重建。没有请求时不主动刷新，也不提供新消息推送。连接失效后重新发现并增加实例代次。

消息响应增加可选 `observation`：

```json
{"instance_generation":1,"revision":2,"mode":"checked_cache","structure_captured_at_unix_ms":0,"structure_age_ms":150,"structure_max_age_ms":5000,"event_watch_healthy":true,"geometry_watch_healthy":true}
```

`mode` 为 `full_capture` 或 `checked_cache`；`revision` 是本 worker 每次返回观察递增的序号，不是微信消息版本。复用消息时，响应的 `captured_at_unix_ms` 保留原消息采集时间；`structure_age_ms` 披露完整采集的年龄，不将本次关键检查冒充为正文实时读取。5 秒限制用于允许复用的判断，完整采集仍受原有预算限制。

`ui-tree`、登录状态及登录/二维码流程继续使用完整采集，切换聊天保持完整采集；发送按钮定位和结果确认改用区域实时刷新，异常时回退完整采集。草稿使用独立定位索引与实时输入框读取，详见下文。引用不跨进程复用，不改变草稿冲突、单次点击、结果未知及不自动重试规则。

## 按目标读取会话

```bash
# 选择文件传输助手，并读取当前可见列表的最后 20 项
curl -X POST http://127.0.0.1:18700/v1/messages/read \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"limit":20}'

# 按当前可见会话列表中的名称精确匹配
curl -X POST http://127.0.0.1:18700/v1/messages/read \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"name","name":"微信团队"}}'
```

响应与 `/v1/messages/current` 相同，并带 `Cache-Control: no-store`。`limit` 默认 20，范围 1–100。`name` 必须是非空白字符串，最多 256 个字符，不含控制字符；名称按原文精确匹配，保留空格和大小写。未知字段、无效目标或格式返回 HTTP 400。

本接口只查找当前可见会话列表，不搜索联系人、不滚动列表。行名称第一行是会话标题，后续预览和时间不参与匹配；`file_transfer` 支持中文“文件传输助手”和英文 `File Transfer`。名称不是微信 ID，同名检测也只覆盖本次可见列表，不能保证整个账号没有同名联系人或群聊。

定位目标、聚焦、重新采集核对位置、点击、核对消息列表 / 编辑框 / 标题和读取结果在同一个队列命令内完成。目标已经打开时直接读取；否则点击后最多等待 5 秒观察目标会话，每次采集也受剩余预算限制。完整命令包含多次采集与 X11 操作，可能超过 5 秒。客户端切换会话本身可能改变未读状态。

| 错误码 | 含义 |
| --- | --- |
| `conversation_not_found`（404） | 当前可见列表没有精确匹配项 |
| `ambiguous_target_conversation`（409） | 列表中出现多个匹配项，无法唯一确定目标 |
| `conversation_not_fully_visible`（409） | 匹配项被截断、禁用或未完整显示在列表及祖先区域内 |
| `wechat_not_logged_in` / `login_state_unknown`（409） | 尚未登录或当前界面无法可靠识别 |
| `conversation_changed`（409） | 核对时窗口或目标位置发生变化 |
| `conversation_not_opened`（409） | 不能确认目标已经打开，可能已经发生切换；先检查当前界面再决定是否重试 |

点击前还检查绑定进程、窗口身份、实际坐标、活动窗口及遮挡。接口不会在点击结果不明时自动再次点击，也不会返回标题不匹配的消息。串行队列只协调本进程命令；用户手动操作或其他程序仍可能改变界面，控件快照不是原子快照。

点击按住 20 毫秒后释放，结束后鼠标停留在目标位置，避免立即回移产生额外的移动。按下和释放仍一起提交，由 X 服务器安排释放延迟，不在两者之间依赖 daemon 的休眠或后续请求。

当前支持主窗口内的聊天布局。独立聊天窗口及其他弹窗尚未适配，出现多个窗口或通用“输入”编辑框时会拒绝识别，不自动关闭窗口。现场已验证中文文件传输助手、微信团队，以及指定普通好友和群聊的标题匹配、重复读取与并发切换；真实好友和群聊的脱敏布局已加入回归样本。验收覆盖有限样本，英文实际客户端尚需扩展验收，英文名称规则已有离线回归。

## 草稿写入与回读

```bash
curl -X POST http://127.0.0.1:18700/v1/messages/draft \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"text":"测试草稿"}'
```

`target` 与按目标读取相同，支持 `file_transfer` 或当前可见列表中的精确 `name`。`text` 必填，长度为 1–2000 个 Unicode 标量值（按 Rust `chars` 计数）；控制字符仅允许换行 `\n` 和制表符 `\t`，不自动规范化或去掉空白。初版长度限制为实测客户端的 UTF-16 计数留出余量，以便在现有 4096 的 Text 读取上限内完整回读，不代表微信自身的输入上限。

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

已打开会话可复用最多 5 秒的写入定位索引，每次直接检查应用窗口引用、主窗口可见性/几何及输入框的角色、接口、名称、状态、位置和完整正文。索引不保存“空草稿”结论；同一命令只做一次写前输入框完整读取，随后紧邻设置再确认 CharacterCount 为 0，不重复整套属性读取。写入后只读原编辑框并核对完整正文，允许输入框自动增高。事件会使消息缓存失效，但写定位在直接核对下可保留到原期限；连接重建、窗口检查失败或过期时重新发现，需要切换聊天时仍走原完整流程。每条命令最多设置一次，结果未知不自动重复写入。回读最多观察 5 秒，整条命令还可能包含完整发现及会话切换。HTTP 断开不撤销已经开始的 UI 操作；该接口没有覆盖、清空或发送能力。人工操作、其他程序和本服务之间没有客户端级原子锁，仍可能干扰界面；串行队列只协调本服务自己的请求。

现场草稿验收使用中文文件传输助手，覆盖中文、换行、组合表情、空白草稿、2,000 个表情的边界以及并发请求；测试草稿核对后清理，消息列表未增加。英文保留离线回归，其他聊天类型的写入尚未现场验证。

## 文字发送与结果确认

```bash
curl -X POST http://127.0.0.1:18700/v1/messages/send \
  -H 'Content-Type: application/json' \
  -d '{"target":{"kind":"file_transfer"},"text":"自动化发送测试"}'
```

目标和文字限制与草稿接口相同，发送另外拒绝全空白文字。输入框必须为空；此接口自行准备并完整回读本次文字，不能用于发送之前通过草稿接口留下的内容。已有任何草稿都会返回 `draft_not_empty`，不会覆盖。

打开目标、写入回读、定位并重新核对唯一发送按钮、点击一次、只读观察结果都在同一条队列命令内完成。点击后要求输入框清空、消息列表末尾新增完整匹配文字、可见匹配项数量增加，并两次核对该消息行右侧绿色气泡及空白状态区域。只截取对应消息行用于内存检查，不保存或通过 HTTP 返回聊天截图。

```json
{"state":"confirmed_in_ui","chat":"文件传输助手","text_chars":7,"captured_at_unix_ms":0,"confirmation_source":"ui_text_and_pixels"}
```

`confirmed_in_ui` 表示客户端界面证据通过核对，不代表服务器送达、对方收到或已读，也不提供消息 ID。AT-SPI 消息行没有暴露发送者和方向，局部颜色判断仅作为本次发送的辅助证据；消息读取接口的方向仍返回 `null`。

| 错误码 | 含义 |
| --- | --- |
| `invalid_send_request`（400） | 目标、文字或 JSON 字段无效，尚未访问 UI |
| `draft_not_empty` / `draft_editor_unavailable` / `draft_outcome_unknown`（409） | 文字准备阶段失败，含义见草稿接口；没有点击发送 |
| `send_control_unavailable`（409） | 发送前无法可靠确认按钮、文字或窗口，没有执行发送点击；可能留下本次草稿 |
| `send_outcome_unknown`（409） | 点击可能已生效，无法充分确认结果；先检查当前界面，禁止盲目重试 |

初版图像判断限定于实测浅色主题的普通文字绿色气泡。深色或自定义主题、表情独占气泡、消息行过高或被裁剪、既有同文消息滚出可见区域等情况可能导致实际发送后仍返回结果未知。发送后只读观察预算为 8 秒，整个命令包含多次采集与有各自截止时间的 X11 操作，可能更久。

每条命令最多点击一次，接口没有持久化幂等记录；HTTP 超时或断开也不能撤销已经开始的动作。调用方应关闭发送请求的自动重试，结果不明时先检查界面。人工和其他程序仍可能干扰客户端，队列只协调本 daemon 的请求。现场发送验收仅向中文文件传输助手发送了一条约定文字，未向普通好友或群聊发送。

发送采集会复用本条命令的组件定位，刷新会话列表/消息列表的直接子项、输入框、标题以及必要祖先的状态和矩形；点击前还刷新发送按钮。每轮都重新取得行引用及文字，丢弃旧行并重新编号，避免旧消息混入新增次数。读取后核对子项顺序和当前聊天名称，结构异常、引用失效或超过 5 秒时只读回退完整采集。聚焦与点击使公共缓存失效，但本命令的定位上下文可继续在实时核对下使用。

单次点击、发送前相同正文计数、末尾新增匹配消息、输入框清空、两次像素/结构一致和 250ms 稳定等待保持不变。区域刷新失败不会重写草稿或重新点击。新实现尚需另行授权的真实发送验收；不点击发送的现场对照不能替代完整收发结果验证。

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
| `unknown` | 页面无法唯一识别、快照不完整或同时出现冲突标记 |

状态来自客户端 UI，不代表网络在线、服务器认证状态或消息送达。中文作为主验收语言，英文保留补充回归；客户端版本为 Linux 微信 4.1.13.29。其他版本和语言需验证。未识别的页面返回 `unknown`，不会猜测并点击。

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
