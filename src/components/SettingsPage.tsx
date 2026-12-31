import { useFeedback } from "./Feedback";
import { useEffect, useState } from "react";
import { ChevronRight, Moon, Sun } from "lucide-react";
import type { ReasoningEffort, RelayPrefs } from "../bindings";
import { effortLabels } from "./effort";
import { startupSet, startupStatus } from "../bindings";

export type Theme = "light" | "dark";

type Props = {
  page: "settings" | "relay";
  demo: boolean;
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  themeDisabled: boolean;
  silentStart: boolean;
  onSilentStartChange: (enabled: boolean) => void;
  lightweight: boolean;
  onLightweightChange: (enabled: boolean) => void;
  reasoningEffort: ReasoningEffort;
  onEffortChange: (level: ReasoningEffort) => void;
  settingsBusy: boolean;
  relay: RelayPrefs | null;
  onPrefsChange: (patch: Partial<RelayPrefs>) => void;
  onManageModels: () => void;
  relayBusy: boolean;
  version?: string;
  updateBusy: boolean;
  onCheckUpdate: () => void;
};

export function SettingsPage({
  page,
  demo,
  theme,
  onThemeChange,
  themeDisabled,
  silentStart,
  onSilentStartChange,
  lightweight,
  onLightweightChange,
  reasoningEffort,
  onEffortChange,
  settingsBusy,
  relay,
  onPrefsChange,
  onManageModels,
  relayBusy,
  version,
  updateBusy,
  onCheckUpdate,
}: Props) {
  const [enabled, setEnabled] = useState<boolean | null>(demo ? false : null);
  const [saving, setSaving] = useState(false);
  const { notify } = useFeedback();
  const [port, setPort] = useState(String(relay?.port ?? 15722));

  useEffect(() => {
    if (demo || page !== "settings") return;
    let active = true;
    void startupStatus()
      .then((value) => {
        if (active) setEnabled(value);
      })
      .catch((error: unknown) => {
        if (active) notify("error", "开机自启", "读取开机自启状态失败。" + String(error));
      });
    return () => {
      active = false;
    };
  }, [demo, page]);

  useEffect(() => {
    setPort(String(relay?.port ?? 15722));
  }, [relay?.port]);

  async function update(value: boolean) {
    setSaving(true);
    try {
      setEnabled(demo ? value : await startupSet(value));
    } catch (error) {
      notify("error", "开机自启", "保存开机自启设置失败。" + String(error));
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
        <h1>{page === "settings" ? "通用设置" : "转接服务"}</h1>
      </header>

      {page === "settings" ? (
      <section className="section" aria-labelledby="general-title">
        <div className="section-heading">
          <h2 id="general-title">启动与外观</h2>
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
              disabled={settingsBusy}
              onChange={(event) => onSilentStartChange(event.target.checked)}
            />
          </label>

          <label className="settings-row settings-control-row">
            <span>
              轻量化模式
              <small className="settings-hint">
                只保留后台服务（转接、自动签到、自动续期），关闭窗口释放界面内存；从托盘「打开 A3Switch」恢复
              </small>
            </span>
            <input
              type="checkbox"
              className="switch"
              role="switch"
              checked={lightweight}
              disabled={settingsBusy || demo}
              onChange={(event) => onLightweightChange(event.target.checked)}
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
        <div className="settings-list settings-update">
          <div className="settings-row settings-control-row">
            <span>软件更新
              <small className="settings-hint">{version ? "当前版本 " + version + " · " : ""}包含 GitHub 测试版</small>
            </span>
            <button type="button" className="button" disabled={demo || updateBusy} onClick={onCheckUpdate}>
              检查更新
            </button>
          </div>
        </div>
      </section>
      ) : (
      <section className="section" aria-labelledby="relay-title">
        <div className="section-heading">
          <h2 id="relay-title">模型与连接</h2>
        </div>
        <div className="settings-list">
          <label className="settings-row settings-control-row">
            <span>
              思考深度
              <small className="settings-hint">
                {reasoningEffort === "auto" ? "客户端未指定时，使用模型默认档位"
                  : reasoningEffort === "none" ? "不支持关闭的模型使用最低档"
                  : "覆盖客户端设置，按模型支持的档位生效"}
              </small>
            </span>
            <span className="effort-control">
              {reasoningEffort !== "auto" && (
                <span className="effort-meter" aria-hidden="true">
                  {[0, 1, 2, 3, 4, 5].map(i => (
                    <i key={i} style={{ height: 4 + 2 * i }}
                      data-lit={i < Object.keys(effortLabels).indexOf(reasoningEffort) - 1} />
                  ))}
                </span>
              )}
              <select className="settings-input" aria-label="思考深度" value={reasoningEffort}
                disabled={settingsBusy} onChange={event => onEffortChange(event.target.value as ReasoningEffort)}>
                {Object.entries(effortLabels).map(([key, label]) => (
                  <option key={key} value={key}>{key === "auto" ? label : `${label}（${key}）`}</option>
                ))}
              </select>
            </span>
          </label>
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
          <div className="settings-row settings-control-row">
            <span>客户端模型</span>
            <button type="button" className="button" onClick={onManageModels}>
              管理模型 <ChevronRight size={14} aria-hidden="true" />
            </button>
          </div>
        </div>
      </section>
      )}

    </div>
  );
}
