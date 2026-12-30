# A3Switch × Trae 官方：服务器交互流程对照（2026-12-30）

本文件基于三份实测：
1. 本目录 `official-v5-*.sse`：真实 A3 账号对 `api5-normal.mchost.guru/api/agent/v5/generate` 的受控 200 原始流（`solo_agent_remote`、`chat_v3`）。
2. `.a3-investigation/release-after-fix3.log`、`live-history-reminder-after-fix.log`、`live-history-paired-after-fix.log`：A3Switch 候选构建的真实端到端回归日志（Anthropic/OpenAI 兼容接口 → 上游）。
3. `../.a3-investigation/trae-zip-20261230/`（社区资料包）：官方 Trae CN 3.4.46 的 282 条 v3 网络遥测、官方 3.4.44 抓取的 `v5template.json`、`04-trae-protocol.md` 静态逆向；以及 `magpie-ref/v5bridge.mjs` 社区参考实现。

## 1. 两个协议族

| | 官方桌面客户端 3.4.46 今日实际对话 | A3 当前主通道 |
|---|---|---|
| 协议族 | **v3 任务协议** `/api/agent/v3/*`（`create_agent_task`、`commit_toolcall_result`、`workflow/start`、`sync_history_state`、`query_history_state`、`resume_agent_task`、`generate_summary`、`llm_utils_chat`） | **v5 生成协议** `/api/agent/v5/generate` |
| 传输 | QUIC(HTTP/3) 直连 `trae-api-cn.mchost.guru`（调度到 `api5-normal`），282 条全 200、同连接复用、`via_proxy=false` | HTTPS TCP reqwest 直连 `api5-normal.mchost.guru` |
| 请求形态 | 任务级：明文/AES-GCM 封包 body 较大（create 201–210KB，commit 中位 4.3KB） | 单次生成：AES-256-GCM 封包 JSON，模板 5.7KB |
| 响应 | SSE 任务事件流 | SSE 生成事件流（`context_config`…`request_completion`） |
| 缓存计量 | 样本 3 条 `cache_read=0` `cache_creation=0`；官方账单 `get_session_usage` 同样 0 | 流内 `token_usage` 0，账单 `cache_read_token` 0；积分按折扣实扣 |

两者都由同一个网关（`api5-normal`）承接，同一账号并存可用（见 §4 实测对照）。

## 2. v5 单次生成交互（A3 与官方同款）

### 2.1 请求

```
POST https://api5-normal.mchost.guru/api/agent/v5/generate   HTTP/1.1
Content-Type: application/json
Accept: */*
User-Agent: TraeClient/TTNet
Authorization: Cloud-IDE-JWT <token>
x-ide-token: <token>
app-version: 3.4.44        x-app-version: 3.4.44      x-app-version-code: 20261222
package-type: stable_cn    x-plugin-channel: stable_cn (仅 A3 带上；v5 网关不要求)
x-app-id: 6eefa01c-1036-4c7e-9ca5-d891f63bfcd8
x-ide-version: <TRAE_IDE_VERSION or 1.107.1>   x-ide-version-code: 20261222   x-ide-version-type: stable
x-device-id: <15 位/16 位绑定设备号>  x-machine-id: <绑定 machine id>
x-device-brand / x-device-cpu / x-device-type / x-os-version / x-user-region: CN
x-harness: 1  x-bridge-transport: aha  x-agent-host-type: 0  x-lgw-req-sdk-type: 3
x-trae-exec-review-capability: exec_review_v1
x-custom-trace-id / traceparent / x-flow-traceparent / x-tt-trace-id
x-request-id: req_<uuid>   x-trae-request-id: req_<24hex>
x-lscbd-aid / x-ss-dp: 787976   x-lscbd-platform: windows   x-ahanet-timeout: 86400
referer: https://trae-api-cn.mchost.guru/api/agent/v5/generate
x-request-pin: <8 字节 salt 的 hex>
x-requested-at: <unix 秒>     x-requested-at-ms: <unix 毫秒>
```

body = `base64(nonce[12] || AES-256-GCM(key = root[0..8] ^= salt, aad = x-requested-at 十进制 ASCII, plaintext = JSON 模板))`，其中 `root = 6195f24ca4d430f8a4833de7db8dac37d148a084e7464a351ffa68585c16b955`（A3 `ROOT_KEY_MASKED` 解 XOR 后与之逐字节相同）。V5 不校验 `X-Helios` / `X-Medusa`（magpie 记录；v3 网关才要求）。版本头 3.4.44/20261222 与 A3 `V5_VERSION/V5_VERSION_CODE` 一致（magpie 记录版本对不上时网关回 `500 5900000`）。

### 2.2 请求 JSON 顶层（A3 模板 = 官方 3.4.44 抓包 `v5template.json`，87 字段完全一致）

`run_context`（`agent`: agent_type/agent_id/agent_name/model_name/config_name/function/is_custom_model/provider/mode_type/config_source/access_type；`capabilities`: available_tool_list/mcp_tool_names/mcp_tools/…；`base_render_context.render_context.variables` 是一段 JSON 字符串；`extra_config`；`observation.session_type`；`history_message_limit`）
`history_id_list`（空数组=首轮；A3 跨轮引用时列出历史 id）
`input`（首轮 `user_message{messages,materials,…}`；同轮工具续传 `tool_results{results,materials}`）
`turn_context`、`options.reasoning_effort_level`、`render_state`、`turn{user_message_id,conversation_id,agent_run_id}`、`biz_context`、`compaction_capabilities`、`output_length_recovery_supported`、`trustlayer_context`

A3 每请求改写：`agent.model_name/config_name`、`agent.*` 身份、`options.reasoning_effort_level`、`turn`、`variables` 中的 `input/raw_input/date/current_time/unique_user_id/external_memory_context.requestId`、`capabilities.available_tool_list/mcp_tool_names/mcp_tools`（有工具时 `["ToolSearch","DeferExecuteTool"]` + `mcp_tools[0].server_name="client"`）。

社区参考（magpie `v5Request`）与之同形；企业内置模型另有 `config_source:2` 走租户 console，与本处无关。

### 2.3 响应 SSE 事件序列（实测 200）

`solo_agent_remote` + 工具（27 事件）：
`context_config` → `tool_schema_snapshot` → `history` → `context_config` → `tool_schema_snapshot` → `metadata` → `context_usage` → `timing_cost` → `reasoning_delta`×13 → `reasoning_done` → `tool_call_delta`（`ToolSearch`，args 完整、`execution_target:"cloud"`）→ `token_usage` → `tool_call_done{status:"completed"}` → `history` → `request_completion{status:"completed",finish_reason:"tool_calls"}`

纯文本（`chat_v3` 或 `solo_agent_remote` 无工具时）：`context_config`×2 → `tool_schema_snapshot`×2 → `history` → `metadata` → `context_usage` → `timing_cost` → `reasoning_delta`… → `reasoning_done` → `output_text_delta` → `token_usage` → `output_text_done` → `history` → `request_completion{finish_reason:"stop"}`

关键字段：
- `context_config.context_id`：本轮 run 的上下文句柄，工具续传时回传；`agent` 段回显网关认定的身份。
- `history.history_id`：每轮新增历史 id（实测一条工具轮得到 2 个 history id）；`replaces_history_ids` 表示替换。
- `metadata`：`{model:"<config>__dev", allowed_tool_names:["DeferExecuteTool","ToolSearch"], allowed_deferred_tool_names:["update_plan",…]}` —— 网关承认了哪些客户端工具。
- `tool_call_delta`：`{index, tool_call_id, tool_name, arguments_delta, execution_target}`；`tool_call_done`：`{index, tool_call_id, status}`。
- `token_usage`：`prompt_tokens/completion_tokens/total_tokens/reasoning_tokens/cache_creation_input_tokens/cache_read_input_tokens` 及 `_total` 系列；实测 cache 两项常为 0。
- `request_completion`：`{status, finish_reason}`；status `completed` 才继续；`finish_reason` 可为 `tool_calls` 或 `stop`。

### 2.4 工具调用流程（A3 实测通过，2026-12-30 21:54:34–39）

1. 客户端（Claude Code / OpenAI 客户端）向 A3 `/v1/messages` 发 `tools:[update_plan]` + 用户消息。
2. A3 `route=native_v5 function=solo_agent_remote input=user_message refs=0` → 200；模型发起 `ToolSearch{"tool_names":["update_plan"]}`（`finish_reason:"tool_calls"`，usage 6533/310，credits 0.0652）。
3. A3 在进程内回答 ToolSearch（内部工具发现，不下发给客户端），以 `context_id` + `history_id_list`（4 个 id）+ `input.tool_results{results:[{tool_call_id,tool_name:"ToolSearch",status:"success",content:<schema 文本>}],materials}` 续传 → 200；模型发起 `DeferExecuteTool{"toolName":"update_plan","params":{...}}`。
4. A3 解包为客户端工具调用 `update_plan(items)` 下发给客户端（`finish=tool_calls tools=1`，reasoning 53 tokens）。
5. 客户端执行并回 `tool_result`（同一 user 消息里带 `[Tool error]` 规则的转换）。A3 以 `tool_results`（`refs=4`, `history=hit`, `input=tool_results`）续传 → 200，模型回复回执（stop，usage 3572/22，credits 0.0108）。

说明：`execution_target:"cloud"` 是网关给的路由标签，不是执行归属证明；A3 已改为不据此拒绝，客户端工具是否可执行由 `declared_tools`（声明集合）与 `DeferExecuteTool` 解包决定。若模型直接以裸工具名调用（不经 ToolSearch/DeferExecuteTool），`solo_agent_remote` 网关会在下一轮 history 里给出 `not available in given tool list`（magpie 记录其重试策略），A3 的 `read_one_round` 已有相应 `resolve_declared` 校验。

### 2.5 历史延续（A3 实现与官方语义）

- 官方 v5：`history_id_list` + 服务端 `history`；`context_id` 只在同一 run 的工具续传复用；新用户轮新建 `run_context` + 新 `turn` + 累计 `history_id_list` + 只发增量 `input`。
- A3（`v5_history.rs` + `gateway.rs::prepare_native_v5`）：按账号/会话/模型/工具/历史的摘要匹配命中后，`history_id_list = resume.ids`，只发新增消息（`user_message`）或 `tool_results`；`context_id` 仅同一次运行内工具续传使用。实测：
  - `reminder` 模式：turn1 refs=0；turn2 `input=tool_results refs=4`；turn3 `input=user_message refs=6`，3/3 通过。
  - `paired` 模式：turn2 slot0 refs=2、slot1 全量；turn3 slot2 全量、turn0 refs=4；工具轮 refs=4 续传；7/7 通过。
  - 跨轮 `history` 里带 `replaces_history_ids` 时按位置替换；`missing_history` 事件触发全量重发（仅在未输出任何内容前）。

### 2.6 结算（官方客户端同款接口）

`POST https://api5-normal.mchost.guru/api/v1/commercial/get_session_usage`，`Authorization: Cloud-IDE-JWT <token>`，body `{"session_id": "<turn.user_message_id>"}` → `user_usage_group_by_session.extra_info.{input_token,output_token,cache_read_token,cache_write_token}` 与 `usage_group_details[].credits_by_source.trae`。A3 在流结束后最多等约 3.5s 轮询，实测 1 次轮询即 settled（credits 0.0652 / 0.0108；9ms–122ms）。

## 3. 官方 v3 任务协议与 v5 的差别（社区资料包 + 今日遥测）

| 维度 | 官方 v3 任务（`03-v3-network.csv` 282 条） | A3 v5 |
|---|---|---|
| 首轮 | `create_agent_task`（201,964–209,780 B）返回任务流 | `v5/generate`（封包 ~9KB） |
| 工具轮 | 每次 `commit_toolcall_result`（262 次，中位 4,302 B） | 在同一个流内 `tool_results` 续传，或模型直接 `tool_call_delta` |
| 工作流 | `workflow/start` 9 次 | 无（v5 在流内 `ToolSearch`/`DeferExecuteTool`） |
| 历史 | `sync_history_state` 3 / `query_history_state` 2 / `resume_agent_task` 1 | `history_id_list` + `history` 事件 |
| 摘要 | `generate_summary` 1 次（相邻轮输入下降） | `compaction`/`compact`（A3 暂未用） |
| 传输 | QUIC 直连，同连接复用，全 200 | HTTPS，TLS 到 `api5-normal` |
| 结算缓存 | 3 条样本 `cache_read=0 cache_creation=0` | 流内 0，账单 `cache_read_token=0`，积分折扣实扣 |

官方 3.4.46 的普通档长任务（MAX 关闭、DeepSeek V4.1 Flash）以 v3 任务协议完成 67/36/100 步；A3 走 v5 生成协议也能完成同样的文本/图片/工具/多轮场景（本次回归全过），说明 v5 仍被接受，两条通道并存。

## 4. 403 根因的交互视角

- v5 请求 `run_context.agent` 是路由身份：`agent_type`/`agent_id`/`function` 三个字段。网关准入层按身份校验（源站快速拒绝，约 250–380ms，`application/json` 48 字节，`4011 access_rejected [U002]`），与 `Authorization`、设备、版本头、`x-request-pin`/`x-requested-at` 封包、模型名均无关（这些任一错误会得到 401/1001 或 400/4023/500 等其他错误）。
- `solo_agent` 身份在本账号被拒；`solo_agent_remote` 通过且承认延迟客户端工具；`chat_v3` 通过但忽略工具；`solo_coder`/`solo_work_lite` 不列 deepseek 模型（4023）。因此 A3 `resolve_model` 把 `solo_agent` 模型映射到 `solo_agent_remote`，把网关回显的 `agent.agent_name` 写为 `SOLO Remote`。
- 官方 3.4.46 `harness.dll` 仍保留 `solo_agent_remote`（字符串表 `directory_mapping.agentTypes["solo_agent_remote"]="trae"`、`generate_image` 允许函数列表含 `solo_agent_remote`），说明它是官方真实存在的 agent 类型，不是自造字段。

## 5. A3 侧映射总表（A3 入站 ↔ v5 上游）

| A3 入站（OpenAI/Anthropic） | v5 上游 |
|---|---|
| `messages`（system/user/assistant/tool_calls/tool_result，含图片） | 拍平为 `input.user_message.messages[{type:text,text_content}]` + 图片 `{type:image,image_id}`；历史有命中时只发增量 |
| `tools`（function schema） | `run_context.capabilities.mcp_tools[0]`（`server_name:"client"`）+ `mcp_tool_names{"client":[...]}` + `available_tool_list:["ToolSearch","DeferExecuteTool"]` |
| `tool_choice` | `declared_tools` 过滤声明集合 |
| `reasoning_effort` | `options.reasoning_effort_level`（low→low/high→high/max→max，目录无该档时就近降档） |
| `stream` | 始终走 v5 SSE；A3 再转成 OpenAI chunk 或 Anthropic 事件 |
| 模型名 | 目录 `config_name` → `agent.model_name/config_name`；`wire_name` 仅用于 A3 轨迹/日志（`deepseek-v4.1-flash-1214__max`） |
| 返回 usage | 流内 `token_usage` 累加 + 账单 `get_session_usage` 回填 `credit` 与 cache 字段 |

## 6. 仍未覆盖 / 下一步可做

- 长工具链（多轮 DeferExecuteTool、并行多工具、图片工具结果）：`live_trae_history` 已覆盖单工具 + 预算提醒；更长的多工具回归要另写脚本，成本为真实积分。
- `compaction`/`compact` 事件、`output_length_continuation`：A3 未实现；v5 在 ~190k 输入会要求压缩（4026），A3 目前用 150k 预算裁剪提示规避。
- v3 任务协议：A3 只保留了 `agent_native.rs` 的 builder 与测试，未接线；若 v5 未来同样被收紧，可考虑切 v3（资料包提供 282 条遥测与社区实现）。
- 其他模型在 `solo_agent_remote` 下的工具流：仅 deepseek-v4.1-flash-1214 做了真实工具回归；`glm-5.3-flash`、`kimi-k3.2-flash` 等仅文本探针通过。
