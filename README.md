# A3Switch

Windows 本地转接工具，支持浅色与深色主题、访问密钥管理，以及 OpenAI / Anthropic 兼容接口的本地鉴权。

转发到 Trae 时，`POST /v1/chat/completions` 原样转发 `max_tokens`、`temperature`、`top_p` 和 `stop`。`POST /v1/messages` 同样转发前三项，并将 `stop_sequences` 映射为 `stop`。只有实际提供的非 `null` 参数才会写入上游请求。

## 安装

在 [GitHub Releases](https://github.com/zhu-hailin/a3-switch/releases/latest) 下载 Windows x64 安装包。

关闭窗口后，应用会留在系统托盘。开机自启和主题切换都在「设置」中。

WorkBuddy 供应商和「自动每日签到」都开启后，应用会在启动时和托盘常驻跨日后自动检查签到。页面会读取本机保存的签到确认，在当天显示结果。自动签到失败时可在 WorkBuddy 页点击「立即签到」再试。

## 构建

准备 Node.js、Rust 和 Visual Studio C++ 构建工具后，在项目目录执行以下命令。

```powershell
npm ci
npm run tauri -- build --bundles nsis
```

## 回合结束日志

两个 Trae 对话接口都会在 `relay.log` 记录回合摘要。流式响应使用 `stream done`，非流式响应使用 `response done`。`finish` 记录转接层用于协议映射的值，`raw_finish` 保留上游 `done` 事件的原值。`prompt_tokens` 和 `completion_tokens` 取自本轮 `token_usage`。未上报的值记为 `null`，空字符串记为 `""`，用量为零时记为 `0`。

```text
anthropic/trae stream done: delta_sent=true stop_sent=true finish=upstream_cutoff text=2 reasoning=0 tools=1 raw_finish="upstream_cutoff" prompt_tokens=240 completion_tokens=18
anthropic/trae tool_calls dropped fragments=1
```

`text`、`reasoning` 和 `tools` 统计收到的片段数。`delta_sent` 和 `stop_sent` 表示 Anthropic 的两个收尾事件是否成功入队。`tool_calls dropped` 表示回合成功收尾，收到的工具片段未能形成任何完整调用。

### 大请求延迟

按 `request_id` 对照同一轮的完成日志和 `timing` 行。`wire` 是实际选用的模型档位，`input_bytes` 和 `upstream_bytes` 是两段 HTTP 请求体的字节数。

- `read_body_ms`、`local_prepare_ms`、`catalog_ms` 和 `credentials_ms` 分别记录读包、本地转换和序列化、模型目录和凭据读取的耗时。
- `upstream_headers_ms` 从发起上游请求计到收到响应头，包含连接、上传、现有传输重试和上游响应前等待。`headers_ms` 从本地收到请求开始计时。
- `first_content_ms` 记录首个正文、推理或工具片段被 relay 读取的时间。`first_text_ms` 只统计首段非空正文。两个时间都从本地收到请求起算，缺失记为 `null`。

### 验收 DSH 与 Claude Code

DSH 使用 Anthropic Messages profile，在同一轮比较 DSH 最终输入用量和 relay 的 `prompt_tokens`，并检查分片工具调用、工具结果回传和最终正文。流式响应在 `message_delta.usage` 补发上游报告的 `input_tokens`。

Claude Code 使用独立会话对照同一任务的原始上下文、`/compact` 后的上下文，以及只加载任务所需工具的上下文。分别记录摘要耗时、请求大小、`prompt_tokens`、首段文本时间和任务完成情况。需要试用较小的自动压缩窗口时，可在该测试进程设置 `CLAUDE_CODE_AUTO_COMPACT_WINDOW=150000`。
