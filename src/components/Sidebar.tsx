import { LayoutGrid, Settings } from "lucide-react";
import type { ProviderConfig } from "../bindings";
import { ProviderMark } from "./icons";

const appIcon = new URL("../assets/a3switch-logo.svg", import.meta.url).href;

type Props = {
  providers: ProviderConfig[];
  current: string;
  onSelect: (target: string) => void;
  demo: boolean;
};

export function Sidebar({
  providers,
  current,
  onSelect,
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
        <button
          type="button"
          className="nav-item"
          aria-current={current === "settings" ? "page" : undefined}
          onClick={() => onSelect("settings")}
        >
          <Settings size={16} aria-hidden="true" />
          <span>设置</span>
        </button>
      </div>
    </aside>
  );
}
