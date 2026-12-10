import { useEffect, useState } from "react";
import { Moon, Sun } from "lucide-react";
import { startupSet, startupStatus } from "../bindings";

export type Theme = "light" | "dark";

type Props = {
  demo: boolean;
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  themeDisabled: boolean;
};

export function SettingsPage({ demo, theme, onThemeChange, themeDisabled }: Props) {
  const [enabled, setEnabled] = useState<boolean | null>(demo ? false : null);
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState("");
  const ThemeIcon = theme === "dark" ? Moon : Sun;

  useEffect(() => {
    if (demo) return;
    let active = true;
    void startupStatus().then((value) => {
      if (active) setEnabled(value);
    }).catch((error: unknown) => {
      if (active) setFailure("读取开机自启状态失败。" + String(error));
    });
    return () => { active = false; };
  }, [demo]);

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

  return (
    <div className="page-content">
      <header className="page-heading"><h1>设置</h1></header>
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
        <div className="settings-row settings-control-row">
          <span>主题</span>
          <button
            type="button"
            className="button theme-toggle"
            aria-label="切换主题"
            title="切换主题"
            aria-pressed={theme === "dark"}
            disabled={themeDisabled}
            onClick={() => onThemeChange(theme === "light" ? "dark" : "light")}
          >
            <ThemeIcon key={theme} size={16} aria-hidden="true" />
          </button>
        </div>
      </div>
      {failure && <p className="notice" role="alert">{failure}</p>}
    </div>
  );
}
