import { LayoutGrid, Moon, Sun } from "lucide-react";
import type { ProviderConfig } from "../bindings";
import { ProviderMark } from "./icons";

export type Theme = "light" | "dark";

const appIcon = new URL("../../src-tauri/icons/icon.png", import.meta.url).href;

type Props = {
  providers: ProviderConfig[];
  current: string;
  onSelect: (target: string) => void;
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  themeDisabled: boolean;
  demo: boolean;
};

export function Sidebar({
  providers,
  current,
  onSelect,
  theme,
  onThemeChange,
  themeDisabled,
  demo,
}: Props) {
  return (
    <aside className="sidebar">
      <p className="wordmark">
        <img src={appIcon} alt="" />
        A3Switch
      </p>
      <nav className="sidebar-nav" aria-label="主导航">
        <button
          type="button"
          className="nav-item"
          onClick={() => onSelect("overview")}
          aria-current={current === "overview" ? "page" : undefined}
        >
          <LayoutGrid size={16} aria-hidden="true" />
          <span>总览</span>
        </button>

        {providers.length > 0 && (
          <div className="nav-group">
            <p className="nav-label">供应商</p>
            {providers.map((provider) => (
              <button
                key={provider.id}
                type="button"
                className="nav-item"
                onClick={() => onSelect(provider.id)}
                aria-current={current === provider.id ? "page" : undefined}
              >
                <ProviderMark id={provider.id} />
                <span>{provider.name}</span>
              </button>
            ))}
          </div>
        )}
      </nav>

      <div className="sidebar-footer">
        {demo && <p className="preview-label">浏览器预览</p>}
        <div className="theme-picker" role="group" aria-label="界面主题">
          <button
            type="button"
            aria-pressed={theme === "light"}
            disabled={themeDisabled}
            onClick={() => onThemeChange("light")}
          >
            <Sun size={14} aria-hidden="true" />
            浅色
          </button>
          <button
            type="button"
            aria-pressed={theme === "dark"}
            disabled={themeDisabled}
            onClick={() => onThemeChange("dark")}
          >
            <Moon size={14} aria-hidden="true" />
            深色
          </button>
        </div>
      </div>
    </aside>
  );
}
