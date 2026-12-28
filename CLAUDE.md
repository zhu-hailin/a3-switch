# CLAUDE.md

供 Claude Code / Claude 系 agent 的入口说明：通用约定与同目录的 `AGENTS.md` 一致，两者冲突时以 `AGENTS.md` 为准。

## 快速定位

- 本目录（`D:\Project\a3`）就是 A3Switch 正式工程与 Git 仓库根。
- 前端：`src/`（React + TS + Vite）；前端调后端唯一入口是 `src/bindings.ts`，不要直接 `invoke`。
- 引擎：`src-tauri/src/relay/`；Tauri 命令层：`src-tauri/src/main.rs`。
- 外层 `D:\Project\TraeSwitch` 下的早期 Python 脚本和 `desktop/` 旧副本不属于本工程，不要引用或修改。

## 改代码时注意

- 改 Rust 要跑 `cargo check` 和 `cargo test`，并设置 `CARGO_TARGET_DIR=D:\a3target`（避免 `ring` 编译报 `cl.exe D8050`）。
- 本机部署目标为 `D:\APPS\a3Switch\A3Switch Local\a3-switch.exe`（用 `npx tauri build --no-bundle` 产物，替换前备份旧 exe 与配置并校验 SHA-256，确认 15722 端口正常）。
- 列表引用保持稳定（`memo` / `useMemo`），避免每次刷新重建导致闪烁。
- 流式路径要验证推理块和工具参数增量：思考走 `thinking_delta`，工具参数走 `input_json_delta`，不能攒到结尾才发。
- 不要改动左侧栏折叠/展开动画；其他进出动画不要有上下左右位移。

## 验收方式

本机默认 `127.0.0.1:15722`，密钥在 `%APPDATA%\com.a3switch.desktop.local\config.json` 的 `relay.key`（或界面「访问密钥」复制）：

```powershell
$key = (Get-Content -Raw "$env:APPDATA\com.a3switch.desktop.local\config.json" | ConvertFrom-Json).relay.key
Invoke-RestMethod http://127.0.0.1:15722/v1/models -Headers @{ Authorization = "Bearer $key" }
```

## 版本号

版本号由 YG 确认后才能写进任何文档或版本字段，不得自行推断或填写。
