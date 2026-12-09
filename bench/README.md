# HTTP 与 UI 性能诊断

这里的工具用于请求 RTT、排队、D-Bus 调用和 UI 阶段耗时分析，不是正式业务 API。现场研究数据保存在本地忽略的 `doc/` 中；尚未覆盖完整主题、语言和长期稳定性矩阵。

## 入口与环境

诊断程序连接已运行的微信，不启动或重启微信，不使用正式 daemon 的全机锁。需在微信所属的 Linux 用户下运行，并暂停其他调用方，避免两个 worker 同时操作同一界面。下文 `12345` 应替换为目标微信 PID。

| 程序 | 默认端口 | 暴露能力 |
| --- | --- | --- |
| `bench_server` | 18701 | health、current、按目标读取、登录状态 |
| `bench_server` + `WECHAT_BENCH_DRAFT=1` | 18701 | 以上接口加草稿写入，不含发送和登录动作 |
| `mixed_server` | 18708 | 只允许 manifest 中精确匹配且通过白名单检查的请求 |
| `send_once_server` | 18702 | 固定单条文字发送验收，持久标记防止重复提交 |

所有入口只监听 loopback。正式 daemon 不提供 `/v1/messages/current`、`/v1/messages/draft` 或 `/v1/wechat/ui-tree`；控件树仅混合诊断路由提供，且受 manifest 守卫限制。

```bash
cargo build --locked --release --example bench_server
WECHAT_UI_PID=12345 target/release/examples/bench_server
```

`WECHAT_BENCH_PORT` 可修改 `bench_server` 端口。`WECHAT_BENCH_FULL_CAPTURE=1` 关闭默认的正文缓存及写入定位快路径，用作采集对照；它是诊断 example 的选项，不是正式配置。健康检查不读取 UI。

## 只读 k6 场景

测试前登录微信并打开文件传输助手。`read_same` 可能切换会话或改变未读状态，“只读”指不写草稿、不发送消息。

```bash
RUN_ID=pilot CASE=current MODE=steady CONCURRENCY=4 DURATION=20s \
  SUMMARY_PATH=/tmp/pilot-native.json \
  k6 run --console-output /tmp/pilot-client.jsonl --log-format raw \
  --out json=/tmp/pilot-metrics.json.gz bench/http.js
```

| 参数 | 默认值 / 说明 |
| --- | --- |
| `BASE_URL` | `http://127.0.0.1:18701`，仅 loopback + 显式端口；远端可用 SSH 转发 |
| `CASE` | `current`；另支持 `health`、`read_same`、`login_status` |
| `MODE` | `steady` 固定并发；`burst` 每个 VU 一次；`arrival` 固定到达率 |
| `CONCURRENCY` | 1，范围 1–64；arrival 时为 VU 池大小 |
| `DURATION` | `20s`，burst 不使用此持续时间 |
| `THINK_MS` | 20，steady 请求间隔；允许 0，arrival 不 sleep |
| `RATE` / `TIME_UNIT` | arrival 默认每秒 1 次，需关注 dropped_iterations |
| `TIMEOUT` | `120s`，客户端超时，不等于 UI 命令的总预算 |
| `RUN_ID` / `CASE_ID` | 关联 ID；默认 `manual` / 按场景生成 |
| `SUMMARY_PATH` | 可选的 k6 汇总 JSON 输出路径 |

脚本验证文件传输助手、`scope: "loaded"`、截断标记和响应请求 ID，429 单列为 busy。其他错误使阈值失败，不自动重试。

### 有限初测与报告

`run.py` 使用 Python 标准库组织 k6 场景和资源采样，要求已登录的中文客户端。默认 `--suite pilot` 包含 health、current/read_same 的 C=1/4/16、突发和固定到达率；`--suite current` 仅运行 current 的三个并发档位。稳态组默认各 20 秒，`--duration` 可调整。

```bash
python3 bench/run.py --k6 /absolute/path/k6 \
  --output /absolute/path/new-output --run-id pilot \
  --commit SOURCE_COMMIT --binary-sha256 BINARY_SHA256 \
  --source-archive-sha256 SOURCE_ARCHIVE_SHA256
```

填写实际源码和二进制标识；输出目录必须不存在。保存诊断程序日志为输出目录的 `server-events.jsonl`，然后生成报告：

```bash
python3 bench/report.py /absolute/path/new-output
```

成功与拒绝延迟分开统计。QPS 按整个 case 启动至排空的成功数除以墙钟时长计算，不是精确稳态容量；样本不足 1000 的 p99 标为探索性。

## 日志和请求时间线

诊断 example 默认 JSON 日志与 debug 计时。正式 daemon 可配置：

```bash
WECHAT_UI_LOG_FORMAT=json \
  RUST_LOG=info,wechat_ui_daemon::telemetry=debug wechat-ui-daemon run
```

每个响应都有服务端生成的 `X-Request-Id`。关联请求头为 `X-Bench-Run-Id`、`X-Bench-Case-Id`、`X-Client-Request-Id`，只接受 1–64 个 ASCII 字母、数字、点、下划线和连字符；其他值忽略。日志不记录消息正文、会话名或原始 query。

逐调用时间线还需开启 `wechat_ui_daemon::telemetry::dbus=trace`，日志会增加测量开销：

```bash
python3 bench/timeline.py server-events.jsonl \
  --client-log client.jsonl --run-id RUN_ID > timeline.json
```

`--request-id` 可重复使用。阶段与调用时间均相对于该请求的单调时钟起点；父子阶段不能相加，墙钟耗时不等于 CPU 时间。`dbus_call_count` 与仅计部分节点调用的 `node_dbus_call_count` 口径不同，超时或被取消的在途方法也可能不进入完成调用统计。

## 混合读写场景 MX02

`mixed.py --plan` 只生成离线计划；`--execute --allow-send` 才实际执行。计划包含文字、PNG/JPEG、小文件、草稿冲突、切会话和并发读取。发送与草稿目标限定文件传输助手。默认没有其他会话目标；需要跨会话读取时，用 `--targets` 显式提供 JSON 配置，支持可选的 `team`、`friend`、`group` 别名。配置只扩大读取范围，不允许向这些会话写草稿或发送。

可从 `bench/targets.example.json` 复制到已忽略的 `bench/targets.local.json`，填入自己的测试名称。实际配置和 manifest 都包含目标名称，应保存在本地。使用配置时，生成计划和执行须传同一个文件：

```bash
python3 bench/mixed.py --run-id mixed-demo-01 --targets bench/targets.local.json --plan /absolute/path/manifest.json
cargo build --locked --release --example mixed_server
WECHAT_UI_PID=12345 \
  WECHAT_MIXED_MANIFEST=/absolute/path/manifest.json \
  WECHAT_MIXED_MARKERS=/absolute/path/private-markers \
  target/release/examples/mixed_server
```

确认计划中的实际消息与目标后，在同一 Linux 用户下执行。需要系统 Python 的 Gio，正式服务用于提供运行信息和初始目标读取：

```bash
python3 bench/mixed.py --run-id mixed-demo-01 --targets bench/targets.local.json \
  --execute --allow-send --output /absolute/path/new-output
# 将诊断服务器日志保存为 new-output/server.jsonl，再生成汇总和网页。
python3 bench/mixed_report.py /absolute/path/new-output \
  --html /absolute/path/new-output/timeline.html
```

省略 `--targets` 时，只运行文件传输助手相关读取；对应的外部会话读取场景不会加入计划。`--run-id` 必填。

manifest 的只读目标、run ID、case ID、路径、方法和原始字节逐项核对，每项持久标记只接受一次。服务端计划与客户端执行需使用相同 run ID；新一轮需新 run ID、计划、标记和输出目录；不要删除旧标记来重发同一轮。异常不自动重试，已提交的并发请求先排空。

默认 HTML 模板已包含在 `bench/templates/mixed-timeline.html`；可用 `--template` 替换。`mixed_report.py` 同时生成 `summary.json` 和 `requests.md`。模板和数据合并不自动删除敏感内容，应使用已脱敏记录。

`atspi_editor.py` 提供输入框探测和精确草稿清理：只清理完整匹配本轮合成文本的草稿，陌生内容保留。初始化与清理发生在 HTTP 计时外，不计入 daemon 的单请求 D-Bus 次数。

## 历史专项入口

- `draft.py` 是旧草稿验收脚本，仍向 `--runtime-url` 请求 `/v1/messages/current`。该路径已从正式服务移除，因此它目前不能按默认参数对本版正式服务直接运行，需先适配；混合场景已覆盖草稿冲突。
- `send_once_server` 是固定文字、固定文件传输助手的手动单次发送入口。它不是重复跑发送性能分布的通用工具；单次结果也不能推导 p95 或异常率。

## 消息缓存失效归因

开启 `wechat_ui_daemon::telemetry::invalidation=trace` 可记录失效原因，不增加 UI 查询。`message_invalidation` 包含 `watch_id`、版本、来源、区域和对象指纹；`message_cache_revision` 将读取与对应版本关联。不同监听实例的版本不能直接比较，日志缺口不能用猜测的事件补齐。

`object_id` 由现有总线目的地和路径计算，仅用于诊断，不是业务控件 ID。相同用途标签可能对应不同对象；相同指纹与方法的重复调用只是优化候选，不能据此直接删除跨动作复核。关闭 TRACE 后，区域分类和失效规则照常生效。

## 离线回归

```bash
python3 -m unittest discover -s bench -p 'test_*.py'
```
