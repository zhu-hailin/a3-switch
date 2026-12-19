# A3Switch

Windows 本地转接工具，支持浅色与深色主题、访问密钥管理，以及 OpenAI / Anthropic 兼容接口的本地鉴权。

转发到 Trae 时，`POST /v1/chat/completions` 原样转发 `max_tokens`、`temperature`、`top_p` 和 `stop`。`POST /v1/messages` 同样转发前三项，并将 `stop_sequences` 映射为 `stop`。只有实际提供的非 `null` 参数才会写入上游请求。

## 界面截图

| 总览 | 云端账号 |
| --- | --- |
| ![总览](docs/screenshots/overview.png) | ![云端账号](docs/screenshots/cloud-accounts.png) |

| WorkBuddy | 管理模型 |
| --- | --- |
| ![WorkBuddy](docs/screenshots/workbuddy.png) | ![管理模型](docs/screenshots/models.png) |

## 安装

在 [GitHub Releases](https://github.com/zhu-hailin/a3-switch/releases) 下载 Windows x64 安装包。

进入「设置」后，左栏切换为「通用设置」「转接服务」「管理模型」「关于与更新」。点击左上角返回箭头回到进入设置前的页面。

在「通用设置」或「关于与更新」点击「检查更新」。A3Switch 从本项目的 GitHub 发布列表获取正式版和测试版，按版本号选择有 Windows x64 安装包的最高版本，跳过草稿。点击「下载更新」后，安装包会保存到系统下载目录的 `A3Switch` 子目录。程序会核对文件大小和 GitHub 提供的 SHA-256。

等请求结束后，点击「安装更新」或同版本的「重新安装」。A3Switch 会重新校验本次下载的安装包，以覆盖更新模式打开安装向导并自动退出。校验失败或无法启动安装程序时，应用会保持运行。也可以选择「打开下载目录」。

手动运行安装包时，如果旧版卸载文件已丢失，出现「无法卸载」，请先从托盘退出旧程序，再在安装向导中选择「请勿卸载」并安装到原目录。覆盖安装会重建卸载程序。

关闭窗口后，应用会留在系统托盘。开机自启和主题切换都在「设置」中。

WorkBuddy 供应商和「自动每日签到」都开启后，应用会在启动时和托盘常驻跨日后自动检查签到。页面会读取本机保存的签到确认，在当天显示结果。自动签到失败时可在 WorkBuddy 页点击「立即签到」再试。

## 选择转接供应商

侧栏「本地供应商」使用本机已有授权。「云端供应商 → 云端账号」目前可管理 WorkBuddy 与 Trae 账号池。

WorkBuddy 通过官方网页登录添加多个账号，点击「切换为当前」会用所选账号覆盖本机 WorkBuddy 当前登录（写入 `workbuddy-auth.json`），转接服务与客户端无需重启；当前使用中的账号不能删除。页面提供自动续期开关，开启后 token 剩余约 10 天时后台自动续期；账号列表按实际积分汇总显示剩余额度条，额度结果缓存五分钟，仅在过期、签到后、添加或删除账号、当前账号额度更新或点击「刷新」时重新请求。点击账号名称旁的「改名」可设置仅 A3 本地显示的名称，不影响官方账号昵称；「一键签到」会为账号池中的所有账号领取当日积分并在对应账号下显示结果。

Trae 账号池通过云端账号页管理：点击「添加账号」前需先完全退出本机 Trae CN 客户端，A3Switch 会备份本机 Trae 登录文件、仅清除本机 Trae 的登录项（不调用退出接口，避免旧账号被服务端注销）并打开 Trae CN；在 Trae 中登录新账号后会自动加入账号池，当前使用的 Trae 账号不会改变。「导入当前登录」可读取当前本机登录、加入账号池并切换为当前账号；「切换为当前」只切换 A3Switch 使用的 Trae 账号，不改写 Trae 客户端登录。账号池会在后台同步本机 Trae 当前登录的最新凭据并为所有账号自动续期。注意：若直接在 Trae 客户端点击退出登录，该账号的服务端会话仍会被撤销，需要重新登录后导入。Trae 暂未支持独立的扫码或验证码登录，也不支持账号密码登录。

默认地址为 `http://127.0.0.1:15722/v1`，实际地址以总览页为准。原先使用 `/wb/v1` 的客户端请改用 `/v1`，刷新模型列表并重新选择带（WorkBuddy）标记的模型。

### WorkBuddy 账号恢复

在总览或 WorkBuddy 页面点击「登录 WorkBuddy」，在打开的官方网页完成登录。程序会保存官方签发的 accessToken 与 refreshToken，验证成功后启用供应商，并开启自动续期。也可以点击「一键授权」验证当前配置或本机 A3Switch 已保存的授权；没有 refreshToken 的旧凭据需要重新登录一次才能自动续期。已登录的账号会同步到「云端账号」，切换账号后续期与自动签到都跟随新的当前登录，旧签到缓存会清空。已在 WorkBuddy 页面「手动接入」中填写完整凭据的可继续使用。建议退出旧版以免两个版本同时续期。程序不会读取 WorkBuddy 官方客户端的私有会话。

Windows 下，程序用当前 Windows 用户的 DPAPI 加密自己管理的凭据。首次启动会将应用目录中已有的有效格式明文配置升级为密文，未支持加密的旧版本无法读取密文。通过 WB_AUTH_FILE 或程序旁文件指定的外部配置沿用其原有格式。

启动后自动恢复账号。启用供应商后，后台每分钟检查一次，能识别过期时间时提前约十天尝试续期，否则在收到 401 或 403 时尝试刷新。续期成功后新凭据写回本机，轮换后的 refreshToken 会一并保留；云端账号中预登录的其他账号在自动续期开启时也会在剩余约十天时续期，失败后提示重新登录。网络恢复后可以点「一键授权」验证；授权被撤销或刷新凭据失效时需要重新点击「登录 WorkBuddy」。

### 统一接口与模型选择

所有访问密钥均使用公共地址。Harness 中请刷新模型列表，选择带有供应商标记的模型 ID，例如 `deepseek-v4-flash（WorkBuddy）`。仅修改显示名无效。未标记的模型默认使用 Trae。供应商停用或调用失败时不会自动转发给另一家。

本版不再按密钥绑定供应商。原有通用密钥继续有效。此前测试版创建的专属密钥标记为「已停用」，以免原本只允许调用一家的密钥获得另一家的访问权限。可以在总览删除已停用的密钥。

### 额度与签到

两家分别显示账号和当日签到状态。像素条表示剩余额度占比，低于或等于 15% 时变为琥珀色。WorkBuddy 读取积分汇总，只有积分包剩余之和与总余额一致且总量有效时才展示进度。余额不可用时显示「—」。WorkBuddy 优先显示当天签到回执的积分，缺少金额时查询当天签到记录。未确认的金额不显示。两家余额在本次运行中分别缓存五分钟。返回页面时先显示缓存，过期后再刷新。每家供应商在成功请求结束 3 秒后独立刷新余额，连续完成的请求合并到最后一次。切换页面不取消刷新。签到后立即刷新，刷新失败时显示上一次余额并标注「缓存」。Trae 和 WorkBuddy 都显示签到奖励，连续天数仅在接口提供时显示。

### 实时反馈

供应商页面按实际转发目标统计本次运行期间的对话和模型测速。请求通过路由校验后开始计数，客户端取消也会计入失败。并发时详情优先展示第一条正在输出的请求。来源按 User-Agent 识别，无法识别时显示协议。生成中用「≈」标出估算值，包含推理、正文和工具调用，结束后优先显示上游 completion_tokens。速度按请求开始至当前的总用时计算，含等待时间。最近错误只显示分类，重启后清空统计。

### Auto 模式

在左侧「Auto 模式」选择已启用供应商的模型。CC Switch 刷新模型列表后选用 `auto`，以后在 A3 切换即可，下一次请求生效。正在生成的回复继续使用原模型。映射在重启后保留，独立于「管理模型」中单个模型的显示设置。目标供应商停用时不会改走其他账号。

「推荐模型」单独置顶，其余列在「全部模型」。可按 Trae 或 WorkBuddy 筛选并搜索，筛选不会修改当前映射。默认映射为 `deepseek-v4.1-flash（WorkBuddy）`。推荐名单按供应商和模型 ID 匹配，仅收录[缓存实测](CACHE-TEST.md)中有读取的较新型号。旧型号仍可手动选择。刷新目录不会消耗额度重新测试。切换模型会影响前缀复用。带供应商标签的 `auto（WorkBuddy）` 仍由 WorkBuddy 自行选模。

### 轨迹

点击已完成的模型回复，在记录详情中查看缓存读取、写入和命中率。命中率为读取 Token ÷ 输入总 Token。上游报告零次命中时显示 0%，未提供数据或输入总量为零时显示「—」。旧记录没有缓存明细。WorkBuddy 上报 `usage.credit` 时，详情显示本次请求的积分消耗。账户余额按上游汇总接口刷新，可能晚于单次用量。

Claude 在工具结果后追加的系统提醒会随本轮消息按原顺序转发，顶层系统提示仍在开头。这样下一轮可以复用已有的对话前缀。更新后的第一轮可能需要重新建立缓存。连续使用同一供应商、模型和工具集时，可以在第二轮起对照[多轮工具实测](CACHE-TEST.md#多轮工具实测)查看读取量和积分。

转接时按函数名稳定排列普通工具定义，保留消息和工具执行顺序。要提高前缀复用机会，同一会话尽量固定供应商、模型、工具集和系统提示，将变化内容放在末尾。是否命中由上游决定。A3 不复用之前的回答。

点击 Trae 或 WorkBuddy 像素状态卡的「轨迹」进入轨迹页。「轨迹」按轮次展示输入、模型、工具时间总览和事件记录，支持搜索、折叠轮次与工具调用、切换时长视图；点击记录可查看内容。每家保留全部已结束请求，不设条数上限；「清空记录」会清除内存和本地历史，保留进行中的请求。

时间线从请求通过鉴权和路由开始，显示协议转换、上游发送、响应头、思考、首段正文、工具调用和两端结束原因。思考时长按收到的片段估算。工具结果通常在后续请求中回传，仅在同一供应商和客户端来源下调用 ID 唯一匹配时提供跳转。客户端来源按 User-Agent 分类。

本轮输入、回答、工具参数和结果默认折叠。单块最多 16 KiB，每条记录的内容最多 128 KiB、128 块。图片仅占位，思考仅统计时长和片段。已结束请求写入本机配置目录的 `interactions-trae.jsonl` 和 `interactions-workbuddy.jsonl`，重启后保留，清空记录会删除对应文件。常见凭据字段自动遮盖，自由文本仍可能包含隐私，复制或分享前请检查。

### 工具历史与 Claude Code 工具搜索

两个接口转发给 Trae 时，历史助手消息使用 `tool_calls[].function_call` 传递工具名和参数，工具结果通过 `tool_call_id` 关联原调用。这样模型能在下一轮读到上一步的文件名等参数。工具定义仍用 `tools[].function`，WorkBuddy 的历史调用仍用 `tool_calls[].function`。

通过 Messages 使用 Claude Code 时，A3Switch 会把 ToolSearch 返回的 `tool_reference` 转成同一条工具结果中的工具名，保留原调用 ID。Trae 和 WorkBuddy 都能读到搜索结果。可调用的工具仍由客户端本次提供的工具列表决定。

### 管理模型与测速

从「总览」或「设置」进入「管理模型」。按供应商筛选，或同时搜索模型名和供应商，例如 `deepseek trae`。表头复选框只更改当前筛选结果。原有勾选会保留，默认全部显示。取消勾选只影响客户端刷新时看到的目录，同一模型的普通和 `[1m]` 条目一起隐藏。手动填写 ID 的调用和已有会话仍可使用。要停止该供应商接收新请求，请关闭「启用供应商」。

复制按钮复制带供应商的完整模型 ID。「刷新列表」重新获取上游目录。「测速」通过正在运行的 Messages 处理程序发送一条固定短请求，消耗少量模型额度，最多请求 64 个输出 token。显示从发起请求到收到首段正文的时间，以及本次用量。心跳、推理和未完整结束的响应不会当作测速成功。

### 上下文与长会话

点击模型表头的「上下文」可按从大到小、从小到大、原顺序切换。鼠标悬停在数值上可看精确输入上限、来源和模型公布的思考档位。最大输出单独列出。

WorkBuddy 优先使用当前网关目录中的有效值。缺少的字段按原始模型 ID 从本机 `%USERPROFILE%\.workbuddy\product-snapshots` 下同区域的 WorkBuddy 产品目录补齐。国内版的部分已知模型还保留内置参考值。快照只补充资料，不引入实验模型。没有可靠数据时显示「未知」。`context_source` 对应 `catalog`（在线）、`workbuddy`（本机）或 `reference`（内置）。

例如 WorkBuddy 的 DeepSeek-V4.1-Flash 默认窗口为 300K，目录允许的最大输入为 1M，A3Switch 向客户端提供最大值。快速、均衡和极致的输入上限为 300K。原本只有 31K 的 Kimi-K2 仍按 31K 提供。两家供应商只有达到 1,000,000 的模型才会额外列出 `[1m]`。也可以在 Claude Code 中使用 `deepseek-v4.1-flash（WorkBuddy）[1m]`。标记不会改变上游硬限制。

### 思考深度

进入「设置 → 转接服务 → 思考深度」。选定后，从下一条请求起对各供应商和两种协议生效。使用 CC Switch 时可保留原有转接地址和密钥。此设置只影响经过 A3Switch 的请求，不会改写客户端配置。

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

Trae 的 Messages 入口日志中，`tool_results` 和 `tool_errors` 分别统计最近一条用户消息中的工具结果数和明确标为失败的结果数，跳过末尾的系统提醒。通过 `request_id` 可对照同一轮的结束原因。两家供应商的 Messages 转换都会在 `is_error: true` 的工具结果正文前加上 `[Tool error]`，保留原调用 ID 和错误正文。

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

DSH 使用 Anthropic Messages，Trae 和 WorkBuddy 共用 `http://127.0.0.1:15722/v1`，端口以「设置」页为准。公共接口支持 `/messages/count_tokens` 本地估算，以及客户端自动追加的第二层 `/v1`。若旧模型保留了手填窗口，请刷新模型目录或更新对应的 `contextWindow`。DSH 的 OpenAI 兼容列表读取 `context_window` / `context_length` 和 `max_output_tokens`，仅使用 Messages 的配置可按模型列表手动核对这些数值。

DSH 用最近一次请求的输入用量和模型的上下文窗口计算占用率，并根据新消息或压缩结果调整估算。OpenAI 响应的 `prompt_tokens` 包含缓存部分，`prompt_tokens_details.cached_tokens` 表示读取量。Anthropic 的 `message_delta.usage` 和非流式 `usage` 分开报告 `input_tokens`、`cache_read_input_tokens` 和 `cache_creation_input_tokens`，相加为输入总量。缓存字段保留零值，缺失时省略。升级后，旧会话在下一次收到有效用量后更新。可在输入框下方点击占用率查看明细。

验收时，对照同一轮 DSH 的输入用量与 Trae 日志的 `prompt_tokens`，再检查分片工具调用、工具结果回传和最终正文。工具 ID 先于名称到达时，后续工具结果应沿用这个 ID。

Claude Code 使用独立会话对照同一任务的原始上下文、`/compact` 后的上下文，以及只加载任务所需工具的上下文。分别记录摘要耗时、请求大小、`prompt_tokens`、首段文本时间和任务完成情况。需要试用较小的自动压缩窗口时，可在该测试进程设置 `CLAUDE_CODE_AUTO_COMPACT_WINDOW=150000`。
