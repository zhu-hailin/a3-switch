# AGENTS.md

面向在本仓库工作的 AI agent 的说明。人类读者请配合 `README.md` 一起看。

## 这个项目是什么

A3Switch 是一个 Windows 本地转接台：它读取本机 Trae 客户端或云端账号池的登录态，把 Trae / WorkBuddy
的模型网关包装成 OpenAI（`/v1/chat/completions`）和 Anthropic（`/v1/messages`）兼容端点，供
Claude Code 等客户端使用。桌面端常驻系统托盘，关窗口不中断服务。

## 工作区位置与结构

本目录（`D:\Project\a3`）**就是 Git 仓库根**（远端 `https://github.com/zhu-hailin/a3-switch.git`），专门存放 A3Switch 正式工程代码。

早期 Python 版转接脚本（`trae_*.py`）、早期临时副本（`desktop/`）和早期探测脚本仍留在
`D:\Project\TraeSwitch` 下作历史参考，**不属于本工程**。不要在本工程代码中引用它们，也不要去修改或清理它们。

| 路径 | 作用 |
| --- | --- |
| `src/` | React 18 + TypeScript + Vite 前端 |
| `src/bindings.ts` | 前端调用 Tauri 的唯一入口（界面层禁止直接 `invoke`） |
| `src-tauri/src/main.rs` | Tauri 命令层与托盘/窗口生命周期 |
| `src-tauri/src/relay/` | 转接引擎：凭据、网关、消息转换、HTTP 服务、排队、测速 |
| `src-tauri/src/trae_checkin.rs` / `virtual_device.rs` / `checkin.rs` | Trae 签到、虚拟设备池与多渠道签到调度 |
| `src-tauri/tests/` | 转换层单元测试 |
| `docs/screenshots/` | README 界面截图 |
| `CACHE-TEST.md` | 缓存实测记录（Auto 推荐模型依据） |

## 构建与运行

依赖链里有 `ring`，release 编译在长路径下可能失败（`cl.exe D8050`），必须指定短 target 目录：

```powershell
$env:CARGO_TARGET_DIR='D:\a3target'
npm ci                        # 安装独立的真实 node_modules（当前目录已是独立安装）
npm run dev                   # 浏览器预览（用 src/demo.ts 的样例数据）
npm run tauri dev             # 开发窗口（vite + Rust）
npm run tauri build           # 产出 exe 与 NSIS 安装包
npx tauri build --no-bundle   # 仅编译本机部署用 exe（输出在 D:\a3target\release\a3-switch.exe）

# 测试
npm run build                 # tsc + vite build
cargo test --offline --manifest-path src-tauri/Cargo.toml
```

**本机实际安装与运行位置**（桌面快捷方式与开机自启 `A3Switch Local` 均指向它）：

`D:\APPS\a3Switch\A3Switch Local\a3-switch.exe`

本机部署约定：
- 用户要求部署时，用 `npx tauri build --no-bundle` 构建后替换上述 exe，不要用 `cargo build --release` 直接产物部署。
- 替换前先停 `a3-switch` 进程；备份配置目录文件到 `%APPDATA%\com.a3switch.desktop.local\backups\...` 并给旧 exe 留 `.bak`；复制用循环重试避免文件锁；核对 SHA-256 一致后重启并确认 `127.0.0.1:15722` 监听正常。
- 冒烟测试密钥从 `%APPDATA%\com.a3switch.desktop.local\config.json` 的 `relay.key` 读取，不要用过期的外层 `.relay_key`。

## 引擎要点

- `relay/auth.rs` 管理云端账号池、token 续签/续期与本机 Trae 凭据读取（`storage.json` 解密与设备标识）。
- `relay/gateway.rs` 打 Trae 网关：**`x-device-id` 必须来自本机真实设备号**（`aha/TinyStorage` 的 `aha.device.device_id`）；编造值会让请求返回业务码 4011。
- `relay/agent_v5.rs` / `agent_native.rs`：Trae 原生 v5 通道（默认 `/api/agent/v5/generate`，积分经 `get_session_usage` 按 `turn.user_message_id` 回填）。
- `relay/convert.rs`：OpenAI ↔ Trae 原生、Anthropic ↔ OpenAI 双向转换。
- `relay/server.rs`：axum 服务与流式下发。**推理内容作为 `thinking` 块即时下发，工具参数逐增量转成 `input_json_delta`，不要攒到流结束再发。**
- `relay/queue.rs`：排队提醒（正文一句 `【A3Switch】...` + 独立 `thinking` 块滚动详情 + `a3_queue` 元数据帧）；发往上游前必须剥除历史中的 `【A3Switch】` 行，不污染模型上下文，不修改第三方 agent 文件。
- `virtual_device.rs`：虚拟设备与账号 1:1 粘性绑定（不自动换绑、不跨账号回收、不删除；只可停用/归档并可恢复）。绑定弹窗保留「请勿擅自更换已绑定的设备（虚拟/真实）」警示。

## 界面与交互约定

- 界面文案用中文，按钮动作用动词（「启动服务」而不是「提交」）。
- 前端所有后端调用走 `src/bindings.ts`。
- 模型选择、主题、开机自启、静默启动、端口、监听地址、思考深度都在「设置」页；「账号切换」页（页面标题「云端账号」）负责账号池、检测、切号、续签/续期与模型列表入口。
- 列表数据必须稳定：用 `memo` / `useMemo`，不要在每次状态刷新时重建数组引用导致界面闪烁。
- 全局进出动画只做纯透明度淡入或淡入+轻微缩放（`backwards` 填充），**禁止任何上下左右位移**；滚动容器 `.workspace-scroll` 本身不挂动画。**左侧栏折叠/展开动画用户很满意，不要改动。**

## Git 与版本号约定

- 每次发布前必须对待发布源码执行一次双供应商真实回归。完整 Tauri 打包已通过 `beforeBundleCommand` 调用 `npm run test:release`。核对两家文本、缓存、图片和工具续轮结果，失败时先修复，缓存为零的警告单独报告。只用本次验证对应的构建产物发布。

- 本目录是 Git 仓库；**未经用户明确要求不要 `git commit`、`git push` 或发布 Release**。
- 工作区常有用户未提交的改动，不要回滚、清理或覆盖无关文件。
- 当前版本以 `src-tauri/tauri.conf.json`、`package.json` 中的 `version` 为准；**发布或写入文档前，版本号必须由 YG 确认，不得自行推断或填写。**
