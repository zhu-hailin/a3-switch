# A3Switch

Windows 本地转接工具：在本机提供 OpenAI / Anthropic 兼容接口，把请求转发到 Trae 或 WorkBuddy，并记录额度、签到与调用轨迹。

## 界面

| 总览 | 账号切换 |
| --- | --- |
| ![总览](docs/screenshots/overview.png) | ![账号切换](docs/screenshots/cloud-accounts.png) |

| WorkBuddy | 管理模型 |
| --- | --- |
| ![WorkBuddy](docs/screenshots/workbuddy.png) | ![管理模型](docs/screenshots/models.png) |

## 安装

到 [GitHub Releases](https://github.com/zhu-hailin/a3-switch/releases) 下载 Windows x64 安装包（`A3Switch_<版本>_x64-setup.exe`）。

- 关闭窗口后程序留在系统托盘。左侧栏可拖动调宽，点击顶部按钮或把分隔线向左拖过最小宽度可收起为图标栏，状态会记住。
- 开机自启、主题切换在「设置」中。
- 覆盖安装会重建卸载程序。手动安装时若提示「无法卸载」，先从托盘退出旧程序，再选择「请勿卸载」装回原目录。

## 更新

在「设置 → 关于与更新」点击「检查更新」。A3Switch 从 GitHub Releases 取版本号最高的 Windows x64 安装包（跳过草稿、正式版和测试版都包含），下载到系统「下载」目录的 `A3Switch` 子目录并核对大小与 SHA-256。请求结束后点击「安装更新」或「重新安装」，程序会重新校验安装包、以覆盖模式启动安装向导并自动退出。校验失败时保持运行。

## 使用

### 服务与密钥

- 默认地址 `http://127.0.0.1:15722/v1`，实际地址以「总览」页为准。
- 密钥在「访问密钥」中管理，可添加、删除、复制；界面中的「访问密钥」处也能看到默认密钥。
- 客户端填写 `http://127.0.0.1:15722/v1`，API Key 使用 A3Switch 的密钥即可。之前使用 `/wb/v1` 的客户端请改用 `/v1`，刷新模型列表后选择带（WorkBuddy）标记的模型。
- 所有密钥都可用于两家供应商。旧测试版创建的专属密钥会标记为「已停用」，可在总览删除。

### 供应商

- **本地供应商**（Trae、WorkBuddy）：使用本机已有授权，分别显示账号、额度、实时请求和限流冷却状态；签到集中在「账号签到」页。
- **账号管理 → 账号切换**：管理 WorkBuddy 与 Trae 的云端账号池。
- **供应商分页**：云端账号页按 WorkBuddy / Trae 分页管理；账号签到页按 WorkBuddy / Trae / 豆包分页；Auto 模式按 全部 / Trae / WorkBuddy 筛选。三处分页选择分别记住。

#### 账号检测与自动切号

- 「一键检测」按供应商检查登录和额度，每次最多并发检测 4 个账号。登录与额度检查通过后，还会实际发送一条「你好」短对话确认会话可用；每个账号会消耗少量积分。授权待确认、网络异常、限流和「会话被拒」会单独显示，避免出现检测显示可用但真实会话被拒的情况。
- 「清理失效账号」只列出已确认登录失效的非当前账号。确认后逐个复检，只删除仍然失效的本机凭据。额度为零、请求超时、单次 401/403、限流或会话被拒均不会触发清理；清理复检不发送对话测活。
- Trae 和 WorkBuddy 的「自动切号」分别保存，默认关闭。开启后，已启用的供应商在有多个账号时约每分钟检查一次当前账号。明确失效、余额为零或被限流时，按列表顺序检查同供应商的候选账号；候选账号需通过额度检查并用「你好」验证真实会话后才切换，转接空闲时生效。没有可用账号就保持原选择。切换影响后续请求，已发出的请求不会重放。
- 自动切号与手动切换使用相同的账号存储。WorkBuddy 会更新 A3 当前使用的登录文件。Trae 正在运行时由客户端管理的登录，若暂时无法核实授权，会保留并提示确认。
- 请求遇到 429 或上游限流时，会为失败账号记录按模型生效的冷却时间并显示在账号行；开启自动切号后，会验证并切换到同一供应商的可用备用账号，并重试当前请求一次。未开启自动切号或没有可用备用账号时直接返回错误，不删除账号，也不会无限重试。

#### WorkBuddy

- 账号行的剩余天数来自访问凭据。续期授权独立显示，刷新额度、切号或重启不会清除已确认的续期失效状态。明确被撤销的续期凭据会停止重试，仍可访问的账号保留。自动切号会优先选择具备续期凭据、检测正常且余额大于零的备用账号。
- 点击「重新授权」并在官方浏览器登录流程中使用原账号。账号不匹配时保留原登录。收到新的刷新凭据后恢复续期。旧版保留的明确撤销错误会在加载时迁移，已经被旧版清除的错误须等上游再次返回才能识别。

- 「登录 WorkBuddy」在官方网页完成登录，程序保存 accessToken 与 refreshToken；「一键授权」验证当前配置或已保存的授权；「手动接入」可填写完整凭据。
- 无 refreshToken 的旧凭据需重新登录一次才能自动续期。
- 凭据用当前 Windows 用户的 DPAPI 加密保存。`WB_AUTH_FILE` 或程序旁文件指定的外部配置沿用原格式。
- 自动续期开启后，后台每分钟检查一次，约提前 10 天续期，收到 401/403 时也会尝试刷新；轮换后的 refreshToken 一并保留。云端账号池中的其他账号同样按剩余约 10 天续期。

#### Trae

- 账号池通过「账号管理 → 账号切换」管理。
- 「添加账号」：先完全退出本机 Trae CN 客户端。A3Switch 会备份本机 Trae 登录文件、清除本机 Trae 的登录项（不调用退出接口，避免服务端注销旧账号），再打开 Trae CN；在 Trae 中登录新账号后自动加入账号池，当前使用的账号不变。
- 「导入当前登录」：读取当前本机登录、加入账号池并切换为当前账号。
- 「切换为当前」只切换 A3Switch 使用的账号，不改写 Trae 客户端登录。「切换为当前」与后台自动续期会在后台同步本机 Trae 最新凭据。
- 注意：直接在 Trae 客户端退出登录会撤销该账号的服务端会话，需要重新登录后导入。Trae 暂不支持独立的扫码或密码登录。

#### 模型选择

- 刷新模型列表后选择带供应商标记的模型 ID（如 `deepseek-v4.1-flash（WorkBuddy）`）；未标记的模型默认使用 Trae，仅修改显示名无效。
- 供应商停用或调用失败时不会自动转给另一家。

### Trae 原生 v5 通道

- A3Switch 默认把目录中已识别的文本模型请求送到 Trae 官方客户端的原生生成接口 `/api/agent/v5/generate`。它不再只是 Raw Chat 的字段转发：请求用原生 AES-GCM 封包，按模型实际目录函数（`solo_agent` / `solo_coder`）路由，历史压成与原生一致的单条会话输入，客户端工具走原生 MCP 的 `ToolSearch` / `DeferExecuteTool` 轮次后再还原成 OpenAI / Anthropic 工具调用。
- 同一客户端会话在原生请求里保持固定的 `conversation_id`；A3 的会话账号绑定（内存级、最多 2048 条）让后续请求优先回到首轮实际成功的账号，不修改全局当前账号设置；账号失效或模型被限流时回退原选择。自动切号仍按原规则，最多重试一次。
- 显式设置请求体 `"trae_channel":"raw"`、使用图片消息、使用未映射的新模型，或设置环境变量 `TRAE_NATIVE_CHANNEL=raw`，继续使用原 Raw Chat 通道。原生 v5 失败会直接返回错误，不会静默重复发送同一轮导致重复扣费。可用 `TRAE_NATIVE_GATEWAY` 覆盖 v5 主机（默认 `https://api5-normal.mchost.guru`）。
- **原生积分与缓存回填**：v5 的 SSE `token_usage` 只提供流内 token，积分来自本机 Trae CN 客户端同款的 `POST /api/v1/commercial/get_session_usage` 接口，按本轮原生请求的 `turn.user_message_id`（而不是会话的 `conversation_id`、`context_id` 或 `agent_run_id`）查询。原生回合结束时 A3 等待该账单最多约 3.5 秒：取 `usage_group_details[].credits_by_source` 的精确来源金额（如 `trae`）合计，同时保留 `credits_float`；按账单的 `input_token` / `output_token` / `cache_read_token` / `cache_write_token` 回填精确计数。OpenAI 兼容 `usage` 增加 `credit`（精确来源合计）、`credits_float`、`credits_by_source` 与 `credit_source:"trae_native_billing"`；Anthropic 兼容响应同样附上这些积分字段，`input_tokens` 继续为未缓存的输入。轨迹的「本次消耗」取同一精确来源合计（例如 `0.4312`）；兼容响应同时返回与 Trae 客户端两位小数显示一致的 `credits_float`（例如 `0.43`）及 `credits_by_source` 细分。若账单未结算、被拒或查询失败，积分和缓存保持未知，不填 0；已结算且账单明确为 0 时才显示 0。
- 旧 `create_agent_task` 协议自 2026-12-26 起被该服务的网关以 `4011 access_rejected [U002]` 拒绝，相关参考实现已改为 v5；A3 的默认真实通道随之改为 v5。

### Auto 模式

- 侧栏「Auto 模式」中选择已启用供应商的模型。CC Switch 刷新模型列表后选用 `auto`，之后在 A3Switch 切换模型，下一次请求生效。模型列表同样显示官方积分倍率。
- 正在生成的回复继续使用原模型。映射在重启后保留，独立于「管理模型」的显示设置。目标供应商停用时不会改走其他账号。
- 「推荐模型」置顶，其余在「全部模型」；可按供应商筛选、按模型名或供应商搜索。推荐名单来自 [缓存实测](CACHE-TEST.md) 中经原生 v5 实测有缓存读取的较新型号；WorkBuddy 保留各自的实测名单，Trae 当前 18 个有缓存读取的模型列入推荐，调用失败、过时或未测的模型不列入。

### 模型会员锁

- **Trae**：会员等级来自官方 `POST /trae/api/v2/pay/ide_user_pay_status` 的 `user_pay_identity` 与 `user_pay_identity_str`（0=Free、1=Pro、2=Pro+、3=Ultra、4=Pro 试用、5=Lite、100=Express）。每个模型再读取官方目录 `display_contact_config.access.data.identity_list`；列表非空且不含当前账号身份时，该模型标为「需要会员」并显示锁图标。免费账号当前实测锁定 `glm-5.4`、`minimax-m4-highspeed`、`kimi-k3.1-pro`、`kimi-k3.1-pro-highspeed`、`qwen4-max`（含各自 `[1m]` 变体）；其余目录模型可访问。此规则与 Trae CN 客户端 `ModelFeatureRestriction` 的 `identity-not-allowed` 分支一致（`!(user_pay_identity in identity_list)`），不是按模型名称或价格硬编码。
- **WorkBuddy**：付费/免费状态来自当前账号的官方 `POST /billing/meter/get-user-resource-summary`：`IsPaidUser` 为假且 `SubscriptionPackageCode` 为空/免费码时显示为免费；付费码按客户端公开枚举映射到 Pro、Youth、Advanced、Flagship、BuddyOne VIP。模型限制来自 WorkBuddy 产品配置的 `modelTiers`；只有 `accessMode:"paywall"` 的会员层级才锁定不满足该层级的账号（等级顺序 free/youth < standard < advanced < flagship）。普通 `requiredUserType` 而无 `paywall` 的条目仅是「订阅优先」调度提示，不应当作完全不可用。截至 2026-12-27，本机 WorkBuddy 账号摘要为 `IsPaidUser=false`、套餐码空，当前正式产品目录的 `modelTiers` 只有上述「订阅优先」层级且各模型无 `accessMode:"paywall"`，因此当前目录不硬锁任何 WorkBuddy 模型；如果账号或官方目录以后声明付费墙，A3 会按同一规则上锁。
- **锁标与拦截**：模型管理列表和 Auto 模式都会在不可用模型上显示锁图标和「需要会员」原因；不可用模型不能勾选、不能选作 Auto 映射、不能点测速。即使绕过界面直接请求 OpenAI/Anthropic 接口，`route_chat` 也会在发送任何上游请求前返回 HTTP 403（例如 `需要 Trae 会员（当前：Free）`），不会消耗积分。会员状态或目录无法获取时沿用上次已验证值；从未验证时为未知，不把未知误判为免费而未经依据封锁模型。
- `/v1/models` 中 `auto` 的 `owned_by` 为「自动选择」，客户端会将其单独分组。带供应商标签的 `auto（WorkBuddy）` 仍由 WorkBuddy 自行选模。

### 管理模型与测速

- 从「总览」或「设置」进入「管理模型」。可按供应商筛选，或同时搜索模型名和供应商（如 `deepseek trae`）。表头复选框只改动当前筛选结果，默认全部显示；取消勾选只让客户端刷新时看不到该模型，已有会话和手填 ID 的调用不受影响。
- 普通条目与 `[1m]` 条目一起隐藏。要停止某供应商接收新请求，关闭「启用供应商」。
- 模型行显示官方积分倍率徽标（如 `0.06×`），悬停可看说明：Trae 读取官方模型目录 `display_contact_config` 中的 `consumption_rate`；WorkBuddy 读取官方产品配置中的 `credits`（远端配置提供时优先）。未知倍率不显示徽标。`/v1/models` 同时通过 `credit_multiplier` 字段返回该倍率。
- 「复制」复制带供应商的完整模型 ID；「刷新列表」重新获取上游目录；「测速」通过正在运行的 Messages 处理程序发送一条固定短请求（最多 64 个输出 token），显示首段正文时间与本次用量，消耗少量额度。

### 额度

- 剩余额度统一以 2,000 为满额刻度计算占比，不超过 15% 时变为琥珀色；超过 2,000 的部分标为「溢出」并保持满格。供应商返回的总额度仅保留作缓存数据，不参与占比计算；账号额度排序同样按量化后的剩余额度（含溢出）比较。没有可靠数据时显示「—」。
- 余额在本次运行中分别缓存 5 分钟：返回页面先显示缓存，过期再刷新。成功请求结束 3 秒后独立刷新，连续完成的请求合并到最后一次；签到后立即刷新。
- 签到奖励、连续天数仅在接口提供时显示。
- 「账号切换」页的 WorkBuddy 与 Trae 账号列表可按默认顺序、额度从高到低、额度从低到高、名称 A→Z、名称 Z→A 排序，排序选择按供应商分别保存。

### 账号签到

从侧栏「账号签到」集中管理 WorkBuddy、Trae 与豆包；「一键签到」和自动签到开关只在该页操作。

- 「一键签到」同时检查三家：WorkBuddy 覆盖账号池全部账号并按账号显示结果；Trae 仅签当前使用的账号（单设备签到限制）；豆包使用本机已登录的豆包桌面端凭据，通过系统 Edge / Chrome 打开官方活动页提交一次，不自动重复重试。
- 自动签到开关按供应商独立保存；每家按本地日期每天最多尝试一次，并记录当日是否已尝试。已确认完成（`已领取` / `今日已签到`）的供应商在当天不会重复提交。
- 后台调度在本地时间凌晨 0 点触发自动签到；程序启动约 3 秒后检测当日未完成或失败的供应商并补签，白天每 60 秒兜底检查一次。断网、账号未登录或浏览器不可用等不可抗力会保留失败结果，便于下次启动重试。
- 豆包自动签到依赖系统 Edge 或 Chrome 与本机豆包桌面端登录态；未登录时会提示先在本机豆包客户端登录。

### 实时反馈

- 供应商页顶部统计本次运行期间的对话、模型测速、成功与失败数；请求通过路由校验即开始计数，客户端取消计入失败。并发时优先展示第一条正在输出的请求。
- 来源按 User-Agent 识别，无法识别时显示协议。生成中用「≈」标出估算值（含推理、正文、工具调用），结束后优先使用上游 `completion_tokens`；速度按请求开始至当前的总用时计算。
- 顶部像素终端在等待响应时向机器人发送方块，开始接收正文、推理或工具片段后切换方向；侧栏同步标记正在工作的供应商，并显示请求数。开启系统「减少动态效果」后保留状态提示并停止动画。实时状态只保存在内存中。最近错误只显示分类，重启后清空。

### 轨迹

点击 Trae 或 WorkBuddy 像素状态卡的「轨迹」进入轨迹页。

- 按轮次展示输入、模型切换、工具调用、工具结果和助手回复（一次请求里的多个输入块合并为一条用户记录）；顶部时间线按时间排列各条记录（可按真实时长或等宽显示），支持搜索、折叠轮次与工具调用，点击记录或时间线方块查看详情。
- 本地历史不限制条数（`interactions-trae.jsonl`、`interactions-workbuddy.jsonl`，位于本机配置目录），重启后保留；「清空记录」删除该供应商的本地历史，保留进行中的请求。
- 轨迹页只加载最新一页（约 300 条记录），滚动到顶部、点击「加载更早记录（还有 N 轮）」或时间线左缘的「…」继续向前翻页；列表只渲染可见行，时间线只渲染已加载的记录。
- 记录详情包含缓存读取、写入和命中率（读取 Token ÷ 输入总 Token；上游报告零次命中显示 0%，缺数据或输入为零显示「—」）、首段延迟、思考时长与 `usage.credit` 积分消耗。
- 时间线从请求通过鉴权开始，显示协议转换、上游发送、响应头、思考、首段正文、工具调用与两端结束原因；工具结果在同一供应商、同一客户端来源且调用 ID 唯一时提供跳转。
- 单块内容最多 16 KiB，单条记录最多 128 KiB、128 块；图片仅占位，思考仅统计时长与片段。常见凭据字段会自动遮盖，自由文本仍可能含隐私，复制或分享前请检查。

### 思考深度

在「设置 → 转接服务 → 思考深度」中选择，从下一条请求起对两家供应商、两种协议生效。

- **跟随客户端**：读取 Claude Code 的 `output_config.effort`、OpenAI 的 `reasoning_effort` 或 `reasoning.effort`；未指定时用模型默认值。旧版 Messages 的 `thinking.type=enabled` 按 `budget_tokens` 估算档位（1024、2048、8192、16384、32768 及以上依次为极低到最大）。关闭思考优先于同一请求的档位。
- **固定档位**：关闭、极低、低、中、高、超高、最大，优先于客户端设置。Trae 发送 `reasoning_effort_level`（中档优先用高）；WorkBuddy 发送 `reasoning_effort`，缺档时取不超过所选深度的可用档位，低于最低档时用最低档，只在允许关闭的模型上关闭；仅公布默认值的模型按请求发送。
- 此设置只影响经过 A3Switch 的请求，不改写客户端配置。供应商页会显示请求期间实际发送的档位，`relay.log` 中可搜索 `effort` 比较 `requested` 与 `sent`。调档不会增加 `max_tokens`。

### 上下文与长会话

- 模型表头的「上下文」可按从大到小、从小到大、原顺序切换；悬停可看精确输入上限、来源和思考档位；最大输出单独列出。
- WorkBuddy 优先使用当前网关目录的有效值，缺失字段按原始模型 ID 从本机 `%USERPROFILE%\.workbuddy\product-snapshots` 同区域产品目录补齐，国内版部分已知模型保留内置参考值。无可靠数据时显示「未知」。
- 两家供应商只有达到 1,000,000 的模型才额外列出 `[1m]`，例如 `deepseek-v4.1-flash（WorkBuddy）[1m]`；标记不改变上游硬限制。也可按模型列表核对手填的 `contextWindow`。

### 兼容性与转发细节

- Trae：`/v1/chat/completions` 原样转发 `max_tokens`、`temperature`、`top_p`、`stop`；`/v1/messages` 同样转发前三项，并把 `stop_sequences` 映射为 `stop`。只发送实际提供的非 `null` 参数。
- 两个接口转发给 Trae 时，历史助手消息用 `tool_calls[].function_call` 传递工具名和参数，工具结果通过 `tool_call_id` 关联原调用；WorkBuddy 的历史调用使用 `tool_calls[].function`。工具定义均用 `tools[].function`。
- Claude Code 经 Messages 使用 ToolSearch 时，A3Switch 把返回的 `tool_reference` 转成同一条工具结果中的工具名并保留原调用 ID。
- 工具定义按函数名稳定排列，消息和工具执行顺序保持不变；是否命中缓存由上游决定，A3 不复用历史回答。
- 两个接口的 Messages 转换都会在 `is_error: true` 的工具结果正文前加上 `[Tool error]`。
- 公共接口支持 `/messages/count_tokens` 本地估算，以及客户端自动追加的第二层 `/v1`。OpenAI 的 `prompt_tokens` 包含缓存部分，`cached_tokens` 为读取量；Anthropic 的 `usage` 分开报告 `input_tokens`、`cache_read_input_tokens`、`cache_creation_input_tokens`，缓存字段保留零值，缺失时省略。
- 桌面端与转接服务共用模型目录：Trae 目录缓存 5 分钟，同时到来的查询共用一次刷新；内置 Trae 网关对至少 64 KiB 的请求尝试 gzip（体积不减则发普通 JSON），自定义网关和 WorkBuddy 始终发普通 JSON。

## 构建与验收

需要 Node.js、Rust、Visual Studio C++ 构建工具。

```powershell
npm ci
npm run tauri -- build --bundles nsis
```

Rust 检查与测试（Windows 上把 `CARGO_TARGET_DIR` 指到短路径，避免 `ring` 编译报 `cl.exe D8050`）：

```powershell
$env:CARGO_TARGET_DIR = "D:\a3target"
cargo check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
```

冒烟验证（密钥位于本机配置目录 `config.json` 的 `relay.key`，或从界面「访问密钥」复制）：

```powershell
$key = "<访问密钥>"
Invoke-RestMethod http://127.0.0.1:15722/v1/models -Headers @{Authorization="Bearer $key"}
```

`relay.log` 记录回合与耗时，可用于排查：`tool_results` / `tool_errors` 统计最近一条用户消息中的工具结果数与失败数；回合结束行为 `stream done`（流式）或 `response done`；`finish` 是转接层映射值，`raw_finish` 是上游 `done` 原值；`text` / `reasoning` / `tools` 为收到的片段数，`delta_sent` / `stop_sent` 表示 Anthropic 收尾事件是否入队。`timing` 行按 `request_id` 给出 `read_body_ms`、`local_prepare_ms`、`catalog_ms`、`credentials_ms`、`gzip_ms`、`upstream_headers_ms`、`headers_ms`、`first_content_ms`、`first_text_ms`、`wire`、`input_bytes`、`upstream_json_bytes`、`upstream_bytes`。
