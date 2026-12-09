# 只读 HTTP benchmark

第一版用于固定中文浅色环境的探索性基线：往返耗时、排队、采集阶段、并发接纳和 429。尚未执行完整主题/语言兼容性矩阵。方案与现场数据保存在本地忽略的 `doc/`。

## 运行入口

在与已有微信相同的 Linux 用户下启动诊断程序：

```bash
cargo build --locked --release --example bench_server
WECHAT_UI_PID=<已有微信PID> target/release/examples/bench_server
```

仅监听 `127.0.0.1:18701`，可通过 `WECHAT_BENCH_PORT` 改端口。此入口不会启动、关闭或重启微信，也不使用正式服务的全机锁；仅供隔离诊断。测试期间停止其他调用方的 UI 请求，保持同一用户只有一个微信。它只暴露 health、当前会话、按目标读取、登录状态四个接口；没有草稿、发送、二维码或登录动作。按目标读取可能切换会话及改变未读状态。

诊断入口支持 `WECHAT_BENCH_FULL_CAPTURE=1` 对照模式：使用同一二进制、连接、监听及业务校验，仅强制每次查询完整采集；默认 `0` 使用实例状态与四个关键节点检查。此变量只由诊断 example 读取，不是正式 daemon 配置。

日志默认 JSON，开启计时。正式 daemon 可按需配置：

```bash
WECHAT_UI_LOG_FORMAT=json RUST_LOG=info,wechat_ui_daemon::telemetry=debug wechat-ui-daemon run
```

默认 text 日志、info 级别时不输出详细计时；每个响应仍有服务端生成的 `X-Request-Id`。关联用请求头为 `X-Bench-Run-Id`、`X-Bench-Case-Id`、`X-Client-Request-Id`，仅接受 1–64 个 ASCII 字母、数字、点、下划线、连字符；其他值忽略，不改变业务请求结果。不记录原始 URL query、正文、会话名或 D-Bus 凭据。阶段墙钟计时不等于 CPU 时间。

## 运行一个场景

安装本地 k6 后运行，无需云服务。以下脚本只允许固定的查询场景和本机 HTTP 地址：

```bash
RUN_ID=pilot CASE=current MODE=steady CONCURRENCY=4 DURATION=20s \
  SUMMARY_PATH=/tmp/pilot-native.json \
  k6 run --console-output /tmp/pilot-client.jsonl --log-format raw \
  --out json=/tmp/pilot-metrics.json.gz bench/http.js
```

| 参数 | 默认值 / 说明 |
| --- | --- |
| BASE_URL | http://127.0.0.1:18701；仅允许 localhost / 127.0.0.1 和显式端口，远端可用 SSH 转发 |
| CASE | current；还支持 health、read_same、login_status |
| MODE | steady 固定并发；burst 每个 VU 一次；arrival 固定到达率 |
| CONCURRENCY | 1；范围 1–64，arrival 模式用作固定 VU 池大小 |
| DURATION | 20s；burst 只执行有限迭代，不使用此持续时间 |
| THINK_MS | 20；steady 请求间思考时间，避免 429 调用方无限忙循环；允许设为 0，报告须标明；arrival 不 sleep |
| RATE / TIME_UNIT | arrival 默认每 1s 一次迭代，一次迭代发一个请求；注意 dropped_iterations |
| TIMEOUT | 120s；显式客户端超时，不等同于完整 UI 命令预算 |
| RUN_ID / CASE_ID | 受限关联 ID；默认 manual / 根据场景生成 |
| SUMMARY_PATH | 可选本地 k6 汇总 JSON 文件；原始客户端结果通过 console-output 保存 |

测试前应已登录并打开文件传输助手；脚本不会自行登录，也不会自动修复前置状态。current / read_same 必须返回中文或英文文件传输助手、`scope: "loaded"` 和未截断项。429 单列为 busy；其他错误、login unknown、错误会话及缺失 request ID 会使阈值失败。脚本不自动重试失败请求。

## 运行有限初测与汇总

`run.py` 用 Python 标准库组织场景与资源采样，负载仍由 k6 产生。它只适用于已登录的中文客户端，先读取文件传输助手和预热，再依次执行 health、current / read_same 的 C=1/4/16、16 请求突发以及 1 request/s 到达率组，各组结束验证状态。默认每个稳态组 20 秒、1 轮；初测样本不足以证明尾延迟或长期稳定性。

`--suite current` 仅运行 current 的 C=1/4/16，适合与强制完整采集模式配对；默认 `--suite pilot` 保持上述完整初测。每请求结果保存 observation 模式、索引年龄和监听健康信息。快路径的 `observation.mode` 为 `checked_cache`，保留上次正文的采集时间。

## 请求时间线

常规压测使用 `wechat_ui_daemon::telemetry=debug`。画逐调用时间线时另开 `wechat_ui_daemon::telemetry::dbus=trace`，详细日志会增加记录开销。两种模式都记录 `capture_path`（缓存检查、局部刷新、控件扫描或全树扫描及触发原因）和发送确认阶段。 `editor_delete` 记录原输入框事件相对于 XTEST 按下提交的时间，覆盖等待超时后仍在回读的窗口。记录也会在请求结束时停止。

```bash
python3 bench/timeline.py server-events.jsonl --client-log client.jsonl --run-id RUN_ID > timeline.json
```

`--request-id` 可重复使用以筛选单条或多条请求。`start_ms`、`end_ms` 和瞬时事件的 `at_ms` 都相对于同一条请求的单调时钟起点。转换会保留重复的聚焦、点击和采集。逐调用日志只记录固定的控件用途、方法及结果；`dbus_call_count` 还包含进程归属查询、写前空框检查和写入等调用，`node_dbus_call_count` 保留原统计口径。

```bash
python3 bench/run.py --k6 /absolute/path/k6 \
  --output doc/evidence/benchmark/pilot --run-id pilot \
  --commit <源码基线提交> --binary-sha256 <诊断二进制SHA256> \
  --source-archive-sha256 <包含工作区改动的源码包SHA256>
```

输出目录必须不存在，避免覆盖或混入旧结果；源码包与工作区差异应一并归档。测试后将诊断程序 JSON 日志保存为该目录的 `server-events.jsonl`，再生成报告：

```bash
python3 bench/report.py doc/evidence/benchmark/pilot
python3 -m unittest discover -s bench -p 'test_*.py'
```

成功与拒绝的延迟分开；服务端通过 request_id 关联，客户端超时无法拿到响应 ID 时保留缺失计数。QPS 为整个 case 启动至排空的成功数 / 墙钟时长，并非精准稳态容量；原始 k6 指标另存。p99 样本少于 1000 标为探索性。父子阶段包含关系不能相加；`node_dbus_*` 仅统计 read_node 内显式属性/方法调用，包含成功/失败的已完成调用，未覆盖全部总线流量或被取消的在途方法。`capture_count` 统计返回快照的次数，超时用 capture / capture_bound 阶段事件观察。

目前没有全程 body 传输计时、自动根因分类、每个 D-Bus 方法直方图、持久化幂等或完整故障注入后端。计时事件明确记录 interrupted、原错误码和首次观察到的错误阶段；HTTP 200 不代表业务校验通过。主题/语言变化、草稿和发送的有限验收另行组织，不作为本脚本的隐式动作。

## 有限草稿写入对照

显式设置 `WECHAT_BENCH_DRAFT=1`，诊断入口额外开放 `/v1/messages/draft`，仍没有发送或登录动作。默认 `0` 保持只读。`WECHAT_BENCH_FULL_CAPTURE=1` 同时让草稿使用完整采集准备/回读，便于与默认的写入定位复用使用同一二进制对照。

`draft.py` 在 Linux、与微信同用户的环境运行，使用系统 Python Gio 读取真实输入框并清理本次精确匹配的测试草稿。需要已有正式服务的 runtime 和读取端点；默认 18700，诊断入口默认 18701。脚本仅接受 loopback URL，并在启动时要求文件传输助手没有草稿。

```bash
WECHAT_UI_PID=<已有微信PID> WECHAT_BENCH_DRAFT=1 target/release/examples/bench_server
python3 bench/draft.py --output /tmp/draft-run --run-id draft-run --samples 12
```

脚本执行有限次数的顺序写入、Unicode/空白/长度边界、已有草稿冲突、4/16 请求突发、1 写+7 读混合、过期后写入及聊天切换后写入；不触发发送动作，也不自动重试；发送路由预检仅使用空对象验证 404。每轮等待全部请求结束，再仅清空完整匹配本次已知文本的草稿，陌生文本保留并中止。清理经由脚本的 Gio 调用，daemon 没有新增覆盖/清空接口。

HTTP RTT 不包含外部清理时间，因此不据此宣称持续发送/写入吞吐。突发中的 409 草稿冲突和 429 过载拒绝分别统计，不能按同一输入框多条请求都应成功来判断。客户端日志只记录请求 ID、状态、字符数和计时，不记录正文。样本量小，尾延迟仅作本轮观察；服务日志通过 request_id 关联 queue、ui_complete 和 set_text_once，以确认最多一次设置、0 次发送。

## 单次真实发送诊断

`examples/send_once_server.rs` 是特定手动验收入口：仅允许向文件传输助手发送固定文字“发送性能测试-001”，监听 loopback 18702。服务端持久标记在转交业务流程前创建，存在时拒绝重复提交；本次标记已用，不删除重跑。它不开放任意正文或其他写入操作，默认 bench_server 仍不支持发送。

单条结果及计时见本地研究文档第 23 篇。一次成功不足以推导发送 p95 或异常率；下一条真实发送应另行明确目标与正文，不把只读/草稿压测脚本扩展为自动重试发送。

## 有限混合场景 MX02

`mixed.py` 的默认动作仅生成离线计划；`--execute --allow-send` 才执行。固定样本包括文字、PNG/JPEG、小文件、草稿冲突、无效参数、同目标读取、好友/群切换、6.2 秒空闲、4 路跨会话读写及 16 路读取突发。当前计划 60 个 HTTP 请求，正常预期七次实际发送；三个发送请求预期被非空草稿拒绝。发送和草稿只指向文件传输助手，其他三个已配置目标只读。

```bash
python3 bench/mixed.py --plan /absolute/path/manifest.json
cargo build --locked --release --example mixed_server
WECHAT_UI_PID=<已有微信PID> \
  WECHAT_MIXED_MANIFEST=/absolute/path/manifest.json \
  WECHAT_MIXED_MARKERS=/absolute/path/new-private-markers \
  target/release/examples/mixed_server
# 在微信同一 Linux 用户下执行；需 Python Gio。先明确授权本轮实际消息。
python3 bench/mixed.py --execute --allow-send --output /absolute/path/new-output
python3 bench/mixed_report.py /absolute/path/new-output
```

受限服务器只监听 127.0.0.1:18708，逐项核对 run ID、case ID、路径、方法和原始字节。每项持久标记只接受一次，不删除后重跑；新一轮需新计划和样本编号。客户端输出目录必须不存在，异常不自动重试；并发阶段会先等待所有已发请求排空。套件开始前确认没有原草稿，结束仅清理精确匹配的本轮草稿。查询使用的真实消息正文、完整控件树和聊天名不会写入结果。

`atspi_editor.py` 共用于旧草稿验收与混合测试。它的初始化和精确草稿清理在 HTTP 计时外，调用不计入 daemon 单请求 D-Bus 统计。其余 UI 请求应暂停，测试不得与另一个操作客户端交错。

逐次 TRACE 日志的 `object_id` 是已有代理 destination/path 的指纹，仅在 TRACE 下计算，没有额外 IPC。相同用途标签可以对应不同节点；汇总只将相同指纹和方法的多次读取列为重复候选，跨动作复核仍可能有必要。原始记录、触发原因和源码共同决定哪些通信可删。

`mixed_report.py` 将客户端与 `server.jsonl` 合并，输出每请求 RTT、排队、D-Bus、控件扫描、局部节点数和重复候选。可用 `--template <旧时间线HTML> --html <新HTML>` 复用本地时间线布局；传入数据必须脱敏。对象指纹只用于诊断，不参与控件校验或缓存有效性判断。

## 消息缓存失效归因

诊断时可单独开启 `wechat_ui_daemon::telemetry::invalidation=trace`。它不额外改变失效规则，不发起 UI 查询。

`message_invalidation` 记录 `watch_id`、消息版本 `version`、`invalidated`、来源 `source`、接口/信号、受限的 detail、区域及对象指纹；X11 属性通知另带数字 `window` / `atom`，不在事件处理线程查询属性名称或值。被过滤的通知也会记录，但不推进版本。未知信号名、detail 归为 `other`，不保存任意正文、属性值或原始对象路径。

`message_cache_revision` 将读请求与该版本对应：`phase=reuse` 的 `cached_version < current_version` 时，取同一 `watch_id` 中 `(cached_version, current_version]` 的所有失效记录；`phase=capture` 披露采集期间版本是否变化。不同监听实例的版本不能直接比较。后台事件没有强行挂到某条 HTTP 请求上。

区域映射用于正常失效判定，在完整定位或局部定位成功后从已有索引生成，关闭 TRACE 时同样生效；它还利用已有列表子引用标记未采样的行，不读取更多节点。已知 `other_button` / `other_known` 的 `StateChanged(showing)` 不推进消息版本；消息列表、消息行及未知来源保持保守失效。文本/名称、结构和 defunct 等变化仍失效。事件处理按 sender/path 借用查询区域表，不为每条事件分配新的路径字符串。对象指纹与逐调用 TRACE 使用同一个计算方法。版本区间若有日志缺口，应报告缺口，不猜测触发事件。
