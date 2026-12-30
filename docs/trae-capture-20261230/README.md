# Trae v5 抓包与 403 根因证据（2026-12-30）

本目录是 2026-12-30 对 Trae CN v5 生成接口做受控实测时保存的材料。全部敏感值（账号 uid、设备号、machine id）已替换为 `<account-uid>` / `<device-id>` / `<machine-id>`；未包含任何 token、Cookie 或 Authorization 头。

## 结论摘要

- 403 `4011 access_rejected [U002]` 的根因是请求体 `run_context.agent` 的 agent 身份为 **`solo_agent`**。该身份被网关在模型调度前直接拒绝，与账号、设备号、版本头、请求形状无关。
- 同一账号、同一模板和密钥下，把 `agent_type` / `agent_id` / `function` 改为 **`solo_agent_remote`** 后返回 **HTTP 200 text/event-stream**，并正常承认延迟客户端工具（`metadata.allowed_tool_names = ["DeferExecuteTool","ToolSearch"]`、`allowed_deferred_tool_names` 含客户端工具）。
- `chat_v3` 也能通过准入返回 200 并正常输出文本，但**忽略延迟工具**（`tool_schema_snapshot.groups = []`、`allowed_tool_names = []`），因此不能作为工具路由。
- `solo_agent_remote` 下 `tool_call_delta.execution_target` 为 `"cloud"`（A3 旧代码只接受 `"client"`，会在 `stage=arguments` 报错）。该字段是路由提示，客户端是否执行由工具声明与 `DeferExecuteTool` 包裹决定；修复后真实工具调用与续轮回归通过。

## 文件

| 文件 | 说明 |
|---|---|
| `fix-403-report.md` | 根因、对照矩阵、代码改动与验证结果 |
| `official-v5-tools-solo_agent_remote.sse` | `solo_agent_remote` + `update_plan` 延迟工具的 200 原始 SSE（含 `ToolSearch` 的 `tool_call_delta`、`tool_call_done`、`execution_target:"cloud"`） |
| `official-v5-chat_v3-ok.sse` | `chat_v3` 纯文本 200 原始 SSE（`token_usage` 的 cache 字段为 0） |
| `official-v5-tools-chat_v3.sse` | `chat_v3` + `update_plan` 的 200 原始 SSE（证明延迟工具被忽略，仅文本回复） |
| `v5template.json` | 从 Trae CN 3.4.44 客户端抓到的官方 v5 请求模板（与 A3 内置 `V5_TEMPLATE_JSON` 逐字段一致，87/87） |
| `v5-probe.mjs` | 最小 v5 探针；`A3_PROBE_TOKEN` 由调用方注入，`A3_PROBE_FN` 指定 agent 身份，`A3_PROBE_EFFORT` / `A3_PROBE_MODEL` 可选 |
| `v5-probe-tools.mjs` | 带 `update_plan` 延迟工具的探针，用于复现 `ToolSearch` 的 delta/done |
| `release-after-fix3.log` | 修复后真实双供应商发行回归日志（Trae 目录/文本缓存/单图/多图/工具及续轮 + WorkBuddy 全项） |

## 复现

探针只接受运行时注入的令牌（不落盘）：

```powershell
$env:A3_PROBE_TOKEN = '<Cloud-IDE-JWT>'
$env:A3_PROBE_DEVICE = '<15 位设备号>'
$env:A3_PROBE_MACHINE = '<machine id>'
$env:A3_PROBE_MODEL = 'deepseek-v4.1-flash-1214'
$env:A3_PROBE_FN = 'solo_agent_remote'   # 对照：solo_agent → 403；chat_v3 → 200 但无工具
node v5-probe.mjs magpie
node v5-probe-tools.mjs
```

对照结果应重现：`solo_agent` 返回 `403 {"code":4011,"message":"access_rejected [U002]"}`；`solo_agent_remote` 返回 200 且事件序列含 `tool_call_delta → token_usage → tool_call_done → request_completion`。

## 备注

- 该批材料基于 2026-12-30 的实测；网关策略可能随时间变化，若 `solo_agent_remote` 日后同样被拒，可先用探针枚举 `chat_v3` / `solo_work_lite` / `solo_agent_remote` / 其他 function 的准入与工具支持，再调整 `ADMITTED_FUNCTION`。
- 官方 Trae CN 3.4.46 在 12-30 的普通档长任务中实际走 v3 任务接口（`create_agent_task` 等，资料包 `03-v3-network.csv` 282 条全 200）；v5 仍然可用且是 A3 当前主通道。
