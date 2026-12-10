# A3Switch

Windows 本地转接工具，支持浅色与深色主题、访问密钥管理，以及 OpenAI / Anthropic 兼容接口的本地鉴权。当前版本暂未接入模型服务。

## 安装

在 [GitHub Releases](https://github.com/zhu-hailin/a3-switch/releases/latest) 下载 Windows x64 安装包。

关闭窗口后，应用会留在系统托盘。开机自启和主题切换都在「设置」中。

## 构建

准备 Node.js、Rust 和 Visual Studio C++ 构建工具后，在项目目录执行以下命令。

```powershell
npm ci
npm run tauri -- build --bundles nsis
```
