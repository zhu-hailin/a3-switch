# A3Switch

Windows 本地转接工具，支持浅色与深色主题、访问密钥管理，以及 OpenAI / Anthropic 兼容接口的本地鉴权。

转发到 Trae 时，`POST /v1/chat/completions` 原样转发 `max_tokens`、`temperature`、`top_p` 和 `stop`。`POST /v1/messages` 同样转发前三项，并将 `stop_sequences` 映射为 `stop`。只有实际提供的非 `null` 参数才会写入上游请求。

## 安装

在 [GitHub Releases](https://github.com/zhu-hailin/a3-switch/releases) 下载 Windows x64 安装包。

进入「设置」后，左栏切换为「通用设置」「转接服务」「管理模型」「关于与更新」。点击左上角返回箭头回到进入设置前的页面。

在「通用设置」或「关于与更新」点击「检查更新」。A3Switch 从本项目的 GitHub 发布列表获取正式版和测试版，按版本号选择有 Windows x64 安装包的最高版本，跳过草稿。新版本可点「下载更新」，同版本可重新获取安装包。下载到系统下载目录的 `A3Switch` 子目录，核对文件大小和 GitHub 提供的 SHA-256 后才保存。下载完成后点击「打开下载目录」，等正在进行的请求完成，退出托盘中的 A3Switch，再双击安装包。程序不会自动退出、运行安装包或降级。

关闭窗口后，应用会留在系统托盘。开机自启和主题切换都在「设置」中。

WorkBuddy 供应商和「自动每日签到」都开启后，应用会在启动时和托盘常驻跨日后自动检查签到。页面会读取本机保存的签到确认，在当天显示结果。自动签到失败时可在 WorkBuddy 页点击「立即签到」再试。

## 选择转接供应商

- 共用地址 `http://127.0.0.1:15722/v1` 和 WorkBuddy 专用地址 `http://127.0.0.1:15722/wb/v1` 的模型目录都会在 ID 和显示名末尾标注供应商。客户端可直接选用 `deepseek-v4.1-flash（Trae）`、`deepseek-v4.1-flash[1m]（Trae）` 或 `deepseek-v4.1-flash（WorkBuddy）`。若客户端缓存了旧目录，请刷新列表。
- 转接服务会在发往上游前去掉供应商标记，向客户端回传带标记的模型 ID。旧配置中的无标记 ID 仍可使用，共用地址默认走 Trae，专用地址只走 WorkBuddy。
- 两种地址都支持 Chat Completions 和 Messages，包括流式工具调用和工具结果回传。供应商开关保存后对新请求生效。所选供应商停用或请求失败时，转接服务不会将对话发送给另一家。

### 管理模型与测速

从「总览」或「设置」进入「管理模型」。按供应商筛选，或同时搜索模型名和供应商，例如 `deepseek trae`。表头复选框只更改当前筛选结果。原有勾选会保留，默认全部显示。取消勾选只影响客户端刷新时看到的目录，同一模型的普通和 `[1m]` 条目一起隐藏。手动填写 ID 的调用和已有会话仍可使用。要停止该供应商接收新请求，请关闭「启用供应商」。

复制按钮复制带供应商的完整模型 ID。「刷新列表」重新获取上游目录。「测速」通过正在运行的 Messages 处理程序发送一条固定短请求，消耗少量模型额度，最多请求 64 个输出 token。显示从发起请求到收到首段正文的时间，以及本次用量。心跳、推理和未完整结束的响应不会当作测速成功。

### 上下文与长会话

点击模型表头的「上下文」可按从大到小、从小到大、原顺序切换。鼠标悬停在数值上可看精确输入上限、来源和模型公布的思考档位。最大输出单独列出。

WorkBuddy 优先使用当前网关目录中的有效值。缺少的字段按原始模型 ID 从本机 `%USERPROFILE%\.workbuddy\product-snapshots` 下同区域的 WorkBuddy 产品目录补齐。国内版的部分已知模型还保留内置参考值。快照只补充资料，不引入实验模型。没有可靠数据时显示「未知」。`context_source` 对应 `catalog`（在线）、`workbuddy`（本机）或 `reference`（内置）。

例如 WorkBuddy 的 DeepSeek-V4.1-Flash 默认窗口为 300K，目录允许的最大输入为 1M，A3Switch 向客户端提供最大值。快速、均衡和极致的输入上限为 300K。原本只有 31K 的 Kimi-K2 仍按 31K 提供。两家供应商只有达到 1,000,000 的模型才会额外列出 `[1m]`。也可以在 Claude Code 中使用 `deepseek-v4.1-flash（WorkBuddy）[1m]`。标记不会改变上游硬限制。

### 思考深度

进入「设置 → 转接服务 → 思考深度」。选定后，从下一条请求起对两个供应商和两种协议生效。使用 CC Switch 时可保留原有转接地址和密钥。此设置只影响经过 A3Switch 的请求，不会改写客户端配置。

- 默认「跟随客户端」读取 Claude Code 的 [`output_config.effort`](https://platform.claude.com/docs/en/build-with-claude/effort)、OpenAI 的 `reasoning_effort` 或 `reasoning.effort`。未指定时保留模型默认值。旧版 Messages 的 `thinking.type=enabled` 按 `budget_tokens` 估算档位，1024、2048、8192、16384、32768 及更高预算依次对应极低到最大。关闭思考优先于同一请求中的档位。
- 固定档位可选关闭、极低、低、中、高、超高、最大，优先于客户端设置。Trae 依据实际模型的 `reasoning_effort_config` 发送 `reasoning_effort_level`。常见三档为轻量、高、超高。中档优先使用高，避免轻量模式跳过推理。未声明可调档位时由 Trae 自行决定。
- WorkBuddy 使用 `reasoning_effort`。已公布的档位可在模型目录的 `supported_reasoning_efforts` 中查看。缺档时优先取不超过所选深度的可用档位，低于最低档时用最低档。只在允许关闭的模型上保持关闭。仅公布默认值的模型按请求发送，由上游判定。
- 供应商页在请求期间显示发送的档位。可在 `relay.log` 搜索 `effort`，比较 `requested` 和 `sent`。思考深度与上下文、输出上限分别设置，调档不会增加 `max_tokens`。

### 查看实时请求

供应商页顶部的像素终端在等待响应时向机器人发送方块，开始接收正文、推理或工具片段后切换方向。侧栏同步标记正在工作的供应商。并发时会显示请求数，可悬停查看模型名。最后一个请求结束或断开后回到静止状态。开启系统的「减少动态效果」可保留状态提示并停止动画。实时状态只保存在内存中，不含对话内容或密钥。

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

桌面端与转接服务共用模型目录。Trae 目录缓存 5 分钟，同时到来的查询共用一次刷新。内置 Trae 网关会尝试用 gzip 压缩至少 64 KiB 的聊天请求，仅在体积减小时发送压缩数据。自定义网关和 WorkBuddy 继续发送普通 JSON。

按 `request_id` 对照同一轮的完成日志和 `timing` 行。`wire` 是实际选用的模型档位，`input_bytes` 为收到的请求字节数，`upstream_json_bytes` 为转换后的 JSON 字节数，`upstream_bytes` 为实际上传的请求体字节数。

- `read_body_ms`、`local_prepare_ms`、`catalog_ms` 和 `credentials_ms` 分别记录读包、本地准备、模型目录和凭据读取的耗时。本地准备包含转换、序列化和压缩，`gzip_ms` 单独列出其中的压缩耗时。
- `upstream_headers_ms` 从发起上游请求计到收到响应头，包含连接、上传、现有传输重试和上游响应前等待。`headers_ms` 从本地收到请求开始计时。
- `first_content_ms` 记录首个正文、推理或工具片段被 relay 读取的时间。`first_text_ms` 只统计首段非空正文。两个时间都从本地收到请求起算，缺失记为 `null`。

### 验收 DSH 与 Claude Code

DSH 使用 Anthropic Messages，Trae 的本机地址为 `http://127.0.0.1:15722/v1`，WorkBuddy 为 `http://127.0.0.1:15722/wb/v1`。端口以「设置」页为准。两条路径都支持 `/messages/count_tokens` 本地估算，以及客户端自动追加的第二层 `/v1`。若旧模型保留了手填窗口，请刷新模型目录或更新对应的 `contextWindow`。DSH 的 OpenAI 兼容列表读取 `context_window` / `context_length` 和 `max_output_tokens`，仅使用 Messages 的配置可按模型列表手动核对这些数值。

DSH 用最近一次请求的输入用量和模型的上下文窗口计算占用率，并根据新消息或压缩结果调整估算。流式响应在 `message_delta.usage.input_tokens` 发送上游报告的输入量，保留真实的零值，缺失时省略。升级后，旧会话在下一次收到有效用量后更新。可在输入框下方点击占用率查看明细。

验收时，对照同一轮 DSH 的输入用量与 Trae 日志的 `prompt_tokens`，再检查分片工具调用、工具结果回传和最终正文。工具 ID 先于名称到达时，后续工具结果应沿用这个 ID。

Claude Code 使用独立会话对照同一任务的原始上下文、`/compact` 后的上下文，以及只加载任务所需工具的上下文。分别记录摘要耗时、请求大小、`prompt_tokens`、首段文本时间和任务完成情况。需要试用较小的自动压缩窗口时，可在该测试进程设置 `CLAUDE_CODE_AUTO_COMPACT_WINDOW=150000`。
