# WeChat UI Python Client

WeChat UI Daemon 的同步 HTTP 客户端，要求 Python 3.10+，采用 MIT 协议。daemon 的安装和 HTTP 契约见[主 README](../README.md)。

在仓库根目录安装：

```bash
python -m pip install ./python
```

## 登录、读取与发送

先连接已启动的 daemon，默认地址为 `http://127.0.0.1:18700`。远程客户端可以使用 SSH 转发，或者导入[启用 HTTPS](../README.md#启用远程-https)时生成的连接文件：

```python
from wechat_ui_client import WeChatClient

with WeChatClient.from_config("client-connection.json") as client:
    print(client.health())  # 使用管理员 Key 验证连接
```

连接文件包含 HTTPS 地址、CA 证书和 API Key。客户端使用文件中的 CA 验证服务器证书和地址，无需导入系统证书库。

```python
from pathlib import Path
from wechat_ui_client import Target, WeChatClient

with WeChatClient() as client:
    client.login()  # 已登录直接返回，否则提示扫码或手机确认并等待
    target = Target.file_transfer()
    messages = client.read_messages(target, limit=20)
    for item in messages["items"]:
        print(item["text"])

    # 以下调用会真实发送。
    receipt = client.send_message(target, "你好")
    client.send_image(target, Path("sample.png"))
    client.send_file(target, Path("report.txt"))
```

用 `with` 或 `close()` 释放连接。每次读取或发送都必须指定目标：

| 目标 | 匹配范围 |
| --- | --- |
| `Target.file_transfer()` | 文件传输助手 |
| `Target.contact("好友名")` | 联系人 |
| `Target.group("群名")` | 群聊 |
| `Target.named("名称")` | 联系人和群聊，同名时由服务端拒绝 |

名称按完整文字匹配，不是微信 ID；名称和文件名由客户端编码。读取的是微信已加载的列表项，默认最后 20 项，`limit` 范围 1–100，不保证完整历史记录。

JSON 响应保留为字典。`accepted_by_ui` 只表示界面受理，不表示消息送达。已有草稿时服务端拒绝发送，客户端不会清空或覆盖，也不会自动重发。

图片接受路径或 `bytes`，由 daemon 检查 PNG/JPEG 格式。文件也接受路径或 `bytes`，字节上传需要提供文件名：

```python
client.send_file(target, b"synthetic file", filename="sample.txt")
```

路径上传按 256 KiB 分块读取，不把大文件整体载入内存；两类上传均使用原始字节，受 daemon 的 100 MiB 上限约束。

## 统一登录

```python
with WeChatClient() as client:
    status = client.login(timeout=180, poll_interval=1)
    print(status["state"])  # 成功返回时一定为 logged_in
```

`method="auto"` 为默认值：在记住账号的登录页发起手机确认，在扫码页提示扫码。需要二维码流程可传 `method="qr"`；已经登录时仍直接返回，不切换账号。

默认打印中文提示，需要扫码时保存临时 PNG 并显示路径，供用户打开。临时二维码在登录结束、异常或超时后清理。状态不变时不重复提示，也不每轮重新获取二维码。

可以传 `on_prompt` 在自己的界面展示提示和 PNG：

```python
from pathlib import Path
from wechat_ui_client import LoginPrompt, WeChatClient


def show_prompt(prompt: LoginPrompt):
    print(prompt.message)
    if prompt.qr_png is not None:
        Path("login-qr.png").write_bytes(prompt.qr_png)  # 此文件由调用方管理


with WeChatClient() as client:
    client.login(on_prompt=show_prompt)
```

回调接收 `state`、中文 `message` 和可选 `qr_png`。设置回调后不再默认打印或保存二维码；回调同步执行，应快速返回，抛出异常会终止等待。

- `login()` 每隔 `poll_interval` 查询状态，默认 1 秒。明确过期且可刷新时，每次过期阶段只提交一次刷新；尚未反映到 UI 的过期无法由客户端判断。
- `unknown` 或 `blocked_by_popup` 会提示并等待。进入扫码或手机确认阶段后又返回登录页，会抛出 `LoginError`，不反复发起登录。
- 默认等待预算为 180 秒，超时抛出 `LoginTimeoutError`，通过 `state` 和 `status` 查看最后状态。结束等待不会取消手机上的登录请求。
- 登录等待中的 HTTP 超时取客户端设置和剩余预算的较小值。同步 HTTP 请求和回调只能在返回后检查预算，实际耗时可能超过配置值。

收发消息不会隐式调用登录。`health()` 只表示 daemon 健康；`runtime()` 返回托管模式和微信 PID，不表示账号已登录。

## 错误与超时

| 异常 | 可用信息 |
| --- | --- |
| `APIError` | `status_code`、`code`、`message`、`request_id`、`outcome_unknown` |
| `TransportError` | `outcome_unknown`；底层超时或连接异常保留在 `__cause__` |
| `ProtocolError` | `status_code`、`request_id`、`outcome_unknown`，例如成功响应不是 JSON 对象 |
| `LoginError` | `state`、`status`、`outcome_unknown`，登录流程未完成 |
| `LoginTimeoutError` | `LoginError` 的子类，表示等待预算已用完 |

非结构化的 HTTP 错误页使用 `APIError.code="http_error"`。服务端新错误码原样保留。登录流程遇到 `login_action_outcome_unknown` 时只查询后续状态，不重复提交登录；其他 API 和网络错误照常抛出。

`outcome_unknown=True` 表示不能据此断定动作未发生，需先检查状态。发送超时、断线或服务端结果未知时，不要盲目重发。上述客户端异常均可通过 `WeChatError` 捕获；参数错误、文件读写和回调异常保留原异常类型。

构造函数 `WeChatClient(timeout=120)` 配置连接、读、写和连接池等待的阶段超时，单位秒；可用 `httpx.Timeout(...)` 分别设置，或传 `None` 关闭阶段超时。它与 `login(timeout=180)` 的等待预算是两个设置。

底层使用 [HTTPX Client](https://www.python-httpx.org/advanced/clients/) 复用连接，不自动重试或跟随重定向，默认忽略代理等环境配置。传入自定义 `transport` 时，由客户端负责关闭，该 transport 也不应自动重试写操作。

## 开发

在仓库根目录执行：

```bash
python -m venv python/.venv
python/.venv/bin/python -m pip install -e ./python build
python/.venv/bin/python -m unittest discover -s python/tests -v
python/.venv/bin/python -m build python
```

测试只使用合成响应和本机假 HTTP 服务，不连接真实微信。CI 在 Python 3.10 和 3.14 上构建 wheel、安装后运行这些测试。源码包和 wheel 输出到 `python/dist/`。
