# Trae 403 `4011 access_rejected [U002]` 根因与修复（2026-12-30，deepseek 分支）

## 结论

- 403 不是账号、凭据、设备号、版本头或请求形状问题。**根因是请求体 `run_context.agent` 的 agent 身份为 `solo_agent`**。
- 同一账号（A3 活跃登录 uid <account-uid>，JWT 内 data.id 为 731628408941802，两套 id 是 Trae 账号的正常形态）、同一份 3.4.44 模板与密钥、同一套 3.4.44 / 20261222 版本头：
  - `solo_agent` → **HTTP 403** `{"code":4011,"message":"access_rejected [U002]"}`（约 250–380ms，JSON，网关准入层，未进入模型）
  - `chat_v3` → **HTTP 200 text/event-stream**，`deepseek-v4.1-flash-1214__dev` 正常输出 "OK"，但 `tool_schema_snapshot.groups=[]`、`metadata.allowed_tool_names=[]`，**忽略延迟客户端工具**（只用文本可通，不能做工具调用）。
  - `solo_agent_remote` → **HTTP 200 text/event-stream**，`metadata.allowed_tool_names=["DeferExecuteTool","ToolSearch"]`、`allowed_deferred_tool_names=["update_plan"]`，正常流 `tool_call_delta`（`ToolSearch`）→ `tool_call_done`（`completed`）→ `request_completion`（`tool_calls`）。**这是正确的替代路由。**
- 与社区逆向一致：`[U002]` 是该 agent 身份的准入拒绝（非账号/端点级）。社区记录 `solo_agent` 身份被 403 拒、`chat_v3` 等能过准入；但该记录的 `chat_v3` 在 render 阶段报错是 v3 路径的结论，v5 上 `chat_v3` 可对话但不承认延迟工具；`solo_agent_remote` 在 v5 同时满足准入 + 延迟工具。

## 实测对照（受控，真实网关 api5-normal.mchost.guru/api/agent/v5/generate）

| # | 请求体 agent 身份 | 版本头 | 设备 | 结果 |
|---|---|---|---|---|
| 1 | `solo_agent`（A3 现状） | 3.4.44/20261222 | 绑定本机设备 | 403 4011 U002 |
| 2 | `solo_agent` | 3.4.44/20261222 | 派生 15 位 deviceId | 403 |
| 3 | `solo_agent` | A3 头（x-ide-version 1.107.1 + x-plugin-channel + …） | 绑定设备 | 403 |
| 4 | `chat_v3` | A3 头 | 绑定设备 | **200 SSE**，文本正常，tools 被忽略 |
| 5 | `solo_agent_remote` | 3.4.44 | 绑定设备 | **200 SSE**，`ToolSearch` delta/done 正常 |
| 6 | `solo_coder`/`solo_work_lite` + deepseek 模型 | 3.4.44 | 绑定设备 | HTTP 400 `{"code":4023,"message":"model config not found …"}`（模型不在该 function 目录） |
| 7 | `glm-5` 用 `solo_coder` 或 `chat_v3` | 3.4.44 | 绑定设备 | 200 SSE |

版本头 3.4.44/20261222 与 A3 一致即可通过；`x-ide-version` 用 A3 默认 1.107.1 时 chat_v3/solo_agent_remote 同样 200（未做穷尽矩阵）。

## 第二处：工具事件 `execution_target: "cloud"`

`solo_agent_remote` 下真实 `tool_call_delta`：

```
{"index":0,"tool_call_id":"call_00_…","tool_name":"ToolSearch","arguments_delta":"{\"tool_names\":[\"update_plan\"]}","execution_target":"cloud"}
```

`tool_call_done` 只有 `{index, tool_call_id, status:"completed"}`。A3 旧代码在 `stage=arguments` 处因 `target != "client"` 抛「Trae 工具调用的目标不是客户端。」→ 流式错误。社区 magpie 的 `v5bridge.mjs` 只记录 `c.target`，不据此拒绝。修复：不再以 `execution_target` 拒绝；是否客户端执行由工具声明（`declared_tools` → `mcp_tools`/`mcp_tool_names`）与 `DeferExecuteTool` 包裹决定（未声明工具仍被 `resolve_declared` 拒绝）。`tool_call_delta` 的 id 与 index 同一调用一致（都是 `call_00_…` + index 0），A3 的 `native_call_slot` 按 id→index 归并可正常合并。

## 代码改动（src-tauri/src/relay/agent_v5.rs）

1. `pub const ADMITTED_FUNCTION: &str = "solo_agent_remote";` + `admitted_function()` / `admitted_cap()`：`resolve_model` 里把 `fn == "solo_agent"` 的模型改路由到 `solo_agent_remote`；`solo_coder` 保持不变。
2. `build_v5_request_inner` 填 `agent_name` 时增加 `solo_agent_remote => "SOLO Remote"`（与官方 `context_config` 里的 agent 名一致；gateway 按 `agent_type/agent_id/function` 路由）。
3. `read_one_round` 收尾 `stage=arguments`：删除 `call.target != "client"` 的拒绝（保留 target 冲突检查 `Trae 工具调用的执行目标冲突`）。
4. 单测更新：`v5_request_uses_official_template_and_base_model` 断言 `function/agent_type/agent_id == solo_agent_remote`、`agent_name == SOLO Remote`；`v5_meta_model_alias_and_function_families_are_mapped` 断言 `glm-5.3-flash → solo_agent_remote`、`glm-5 → solo_coder`。
5. 新增单测：
   - `v5_remote_agent_cloud_target_yields_declared_client_call`（mock SSE：`execution_target:"cloud"` 的 `tool_call_delta` + done → 产出已声明客户端调用）；
   - `v5_solo_agent_models_route_through_the_admitted_remote_agent`（resolve_model + build_v5_request 全链路身份字段断言）。

## 验证（真实账号，消费少量积分）

- `cargo test --offline --lib`：**280 passed; 0 failed**（原 278 + 新增 2）。
- `cargo test --offline --bin a3-switch`：**60 passed; 0 failed; 5 ignored**。
- `npx tsc --noEmit`：exit 0。`node --test scripts/live-history.test.mjs`：13/13 pass。
- `npm run test:release`（`release_regression::live_providers`，真实 Trae + WorkBuddy）：
  - `trae 目录 PASS`
  - `trae 文本和缓存 WARN 上游报告缓存读取 0`（官方流量同样报 0：账单 `cache_read_token` 全 0，但积分折扣真实；非本次回归）
  - `trae 单图 PASS`
  - `trae 多图及流式 PASS`
  - `trae 工具及续轮 PASS`（日志：`finish=tool_calls tools=1`；续轮 `route=native_v5 … function=solo_agent_remote … input=tool_results refs=4`）
  - `workbuddy 目录/文本和缓存/单图/多图及流式/工具及续轮` 全部 PASS
  - `test result: ok. 1 passed; 0 failed`（日志 `.a3-investigation/release-after-fix3.log`）

## 复现材料（.a3-investigation/，未跟踪）

- `v5-probe.mjs`：最小 v5 探针（真实网关），模式 `a3` / `magpie`，环境变量 `A3_PROBE_FN` 指定 agent 身份、`A3_PROBE_EFFORT`、`A3_PROBE_MODEL`、`A3_PROBE_DEVICE/MACHINE`。
- `v5-probe-tools.mjs`：带 `update_plan` 延迟工具的探针（输出 `tool_call_delta`/`tool_call_done`）。
- `official-v5-chat_v3-ok.sse`：`chat_v3` 200 原始流（含 text "OK"、`token_usage` cache 字段 0）。
- `official-v5-tools-solo_agent_remote.sse`：`solo_agent_remote` 带工具的 200 原始流（含 `ToolSearch` delta、`execution_target:"cloud"`）。
- `magpie-ref/`：社区参考实现（`v5bridge.mjs`、`v5template.json`、`agentv3.mjs`）；与 A3 内置 `V5_TEMPLATE_JSON` 逐字段比对 87/87 一致（SHA-256 前缀 `cbe0d009155fb539`）。
- `release-after-fix*.log`：修复迭代中的真实回归日志。
- `.probe-env.ps1` / `write-probe-env.py` / `decode-official-storage.py` 等：账号读取辅助（含凭据，**不可提交**）。

## 其他观察

- 资料包 `03-v3-network.csv`：官方 Trae CN 3.4.46 在 12-30 普通档长任务里 282 条 v3 请求（`create_agent_task` 3、`commit_toolcall_result` 262、`workflow/start` 9、…）全 200 且全走 QUIC 直连 `trae-api-cn.mchost.guru → api5-normal`；`cache_read_token` 三条样本全 0。即官方当前实际对话走 v3 task，v5 仍可用（本次实测 200）。
- 本机安装 `D:\APPS\Trae CN` 已更新为 3.4.46（product.json `appVersion 3.4.46`，harness.dll 409,285,520 字节，SHA-256 `7b05c1ec…`），与资料包里的 3.4.44 分析对象（harness.dll 379,088,272）不同；A3 模板与 3.4.44 抓取的 `v5template.json` 一致。
- 未部署新 exe：运行中的 `D:\APPS\a3Switch\A3Switch Local\a3-switch.exe`（PID 17136，0.1.23）未替换；要生效需构建并替换（先停运行中 A3）。未 git commit / push。
