import { useEffect, useState } from "react";
import { Moon, Sun } from "lucide-react";
import type { AppInfo, RelayPrefs } from "../bindings";
import { startupSet, startupStatus } from "../bindings";

export type Theme = "light" | "dark";

type Props = {
  demo: boolean;
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  themeDisabled: boolean;
  silentStart: boolean;
  onSilentStartChange: (enabled: boolean) => void;
  silentBusy: boolean;
  relay: RelayPrefs | null;
  onPrefsChange: (patch: Partial<RelayPrefs>) => void;
  relayBusy: boolean;
  appInfo: AppInfo | null;
};

export function SettingsPage({
  demo,
  theme,
  onThemeChange,
  themeDisabled,
  silentStart,
  onSilentStartChange,
  silentBusy,
  relay,
  onPrefsChange,
  relayBusy,
  appInfo,
}: Props) {
  const [enabled, setEnabled] = useState<boolean | null>(demo ? false : null);
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState("");
  const [port, setPort] = useState(String(relay?.port ?? 15722));

  useEffect(() => {
    if (demo) return;
    let active = true;
    void startupStatus()
      .then((value) => {
        if (active) setEnabled(value);
      })
      .catch((error: unknown) => {
        if (active) setFailure("读取开机自启状态失败。" + String(error));
      });
    return () => {
      active = false;
    };
  }, [demo]);

  useEffect(() => {
    setPort(String(relay?.port ?? 15722));
  }, [relay?.port]);

  async function update(value: boolean) {
    setSaving(true);
    setFailure("");
    try {
      setEnabled(demo ? value : await startupSet(value));
    } catch (error) {
      setFailure("保存开机自启设置失败。" + String(error));
    } finally {
      setSaving(false);
    }
  }

  function commitPort() {
    const next = Number(port);
    if (!Number.isInteger(next) || next < 1 || next > 65535) {
      setPort(String(relay?.port ?? 15722));
      return;
    }
    if (next !== relay?.port) onPrefsChange({ port: next });
  }

  const bind = relay?.bind ?? "127.0.0.1";

  return (
    <div className="page-content">
      <header className="page-heading">
        <h1>设置</h1>
      </header>

      <section className="section" aria-labelledby="general-title">
        <div className="section-heading">
          <h2 id="general-title">通用</h2>
        </div>
        <div className="settings-list">
          <label className="settings-row settings-control-row">
            <span>开机自启</span>
            <input
              type="checkbox"
              className="switch"
              role="switch"
              checked={enabled ?? false}
              disabled={enabled === null || saving}
              onChange={(event) => void update(event.target.checked)}
            />
          </label>

          <label className="settings-row settings-control-row">
            <span>
              静默启动
              <small className="settings-hint">
                开机自启后直接进入托盘，不弹出窗口
              </small>
            </span>
            <input
              type="checkbox"
              className="switch"
              role="switch"
              checked={silentStart}
              disabled={silentBusy}
              onChange={(event) => onSilentStartChange(event.target.checked)}
            />
          </label>

          <div className="settings-row settings-control-row">
            <span>主题</span>
            <div className="choice-group" role="group" aria-label="界面主题">
              <button
                type="button"
                className="button"
                aria-pressed={theme === "light"}
                disabled={themeDisabled}
                onClick={() => onThemeChange("light")}
              >
                <Sun size={14} aria-hidden="true" />
                浅色
              </button>
              <button
                type="button"
                className="button"
                aria-pressed={theme === "dark"}
                disabled={themeDisabled}
                onClick={() => onThemeChange("dark")}
              >
                <Moon size={14} aria-hidden="true" />
                深色
              </button>
            </div>
          </div>
        </div>
      </section>

      <section className="section" aria-labelledby="relay-title">
        <div className="section-heading">
          <h2 id="relay-title">转接服务</h2>
        </div>
        <div className="settings-list">
          <label className="settings-row settings-control-row">
            <span>
              端口
              <small className="settings-hint">改动在重启服务后生效</small>
            </span>
            <input
              className="settings-input"
              type="number"
              min={1}
              max={65535}
              value={port}
              disabled={relayBusy}
              aria-label="转接服务端口"
              onChange={(event) => setPort(event.target.value)}
              onBlur={commitPort}
              onKeyDown={(event) => {
                if (event.key === "Enter") commitPort();
              }}
            />
          </label>

          <div className="settings-row settings-control-row">
            <span>
              监听地址
              <small className="settings-hint">
                局域网模式下同一网络内的其它设备也能访问
              </small>
            </span>
            <div className="choice-group" role="group" aria-label="监听地址">
              <button
                type="button"
                className="button"
                aria-pressed={bind === "127.0.0.1"}
                disabled={relayBusy}
                onClick={() => {
                  if (bind !== "127.0.0.1") onPrefsChange({ bind: "127.0.0.1" });
                }}
              >
                仅本机
              </button>
              <button
                type="button"
                className="button"
                aria-pressed={bind === "0.0.0.0"}
                disabled={relayBusy}
                onClick={() => {
                  if (bind !== "0.0.0.0") onPrefsChange({ bind: "0.0.0.0" });
                }}
              >
                局域网
              </button>
            </div>
          </div>

          <div className="settings-row settings-control-row">
            <span>接口地址</span>
            <code>
              http://{(bind === "0.0.0.0" ? "127.0.0.1" : bind)}:
              {relay?.port ?? 15722}/v1
            </code>
          </div>
        </div>
      </section>

      <section className="section" aria-labelledby="about-title">
        <div className="section-heading">
          <h2 id="about-title">关于</h2>
        </div>
        <div className="settings-list">
          <div className="settings-row settings-control-row">
            <span>版本</span>
            <code>{appInfo ? `${appInfo.name} ${appInfo.version}` : "—"}</code>
          </div>
          <div className="settings-row settings-control-row">
            <span>平台</span>
            <code>{appInfo?.platform ?? "—"}</code>
          </div>
          <div className="settings-row settings-control-row">
            <span>
              配置文件
              <small className="settings-hint">修改后重启应用生效</small>
            </span>
            <code>%APPDATA%\com.a3switch.desktop.local\config.json</code>
          </div>
        </div>
      </section>

      {failure && (
        <p className="notice" role="alert">
          {failure}
        </p>
      )}
    </div>
  );
}
