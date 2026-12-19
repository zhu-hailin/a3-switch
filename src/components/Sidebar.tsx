import { ArrowLeft, ArrowLeftRight, Boxes, Cable, CircleArrowDown, Shuffle, LayoutGrid, Settings, SlidersHorizontal } from "lucide-react";
import type { ProviderConfig } from "../bindings";
import { ProviderMark, providerName } from "./icons";
import { ActivitySignal } from "./ProviderActivity";

const appIcon = new URL("../assets/a3switch-logo.svg", import.meta.url).href;

const sections = [
  { id: "settings", label: "通用设置", Icon: SlidersHorizontal },
  { id: "relay", label: "转接服务", Icon: Cable },
  { id: "models", label: "管理模型", Icon: Boxes },
  { id: "updates", label: "关于与更新", Icon: CircleArrowDown },
] as const;

export type SettingsSection = typeof sections[number]["id"];
export const isSettingsPage = (id: string): id is SettingsSection => sections.some(item => item.id === id);

type Props = {
  providers: ProviderConfig[];
  current: string;
  onSelect: (target: string) => void;
  onBack: () => void;
  demo: boolean;
};

export function Sidebar({
  providers,
  current,
  onSelect,
  onBack,
  demo,
}: Props) {
  if (isSettingsPage(current)) {
    return (
      <aside className="sidebar">
        <button type="button" className="wordmark settings-back" aria-label="返回上一个页面" title="返回" onClick={onBack}>
          <ArrowLeft size={20} aria-hidden="true" />
          设置
        </button>
        <nav className="sidebar-nav settings-nav" aria-label="设置导航">
          {sections.map(({ id, label, Icon }) => (
            <button type="button" className="nav-item" key={id}
              aria-current={current === id ? "page" : undefined} onClick={() => onSelect(id)}>
              <Icon size={16} aria-hidden="true" />
              <span>{label}</span>
            </button>
          ))}
        </nav>
      </aside>
    );
  }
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

        <button type="button" className="nav-item" onClick={() => onSelect("auto")}
          aria-current={current === "auto" ? "page" : undefined}>
          <Shuffle size={16} aria-hidden="true" />
          <span>Auto 模式</span>
        </button>

        {providers.length > 0 && (
          <div className="nav-group" role="group" aria-labelledby="local-label">
            <p className="nav-label" id="local-label">本地供应商</p>
            {providers.map((provider) => (
              <button
                key={provider.id}
                type="button"
                className="nav-item"
                onClick={() => onSelect(provider.id)}
                aria-current={current === provider.id ? "page" : undefined}
              >
                <ProviderMark id={provider.id} />
                <span>{providerName(provider)}</span>
                <ActivitySignal provider={provider.id} />
              </button>
            ))}
          </div>
        )}
        <div className="nav-group" role="group" aria-labelledby="cloud-label">
          <p className="nav-label" id="cloud-label">云端供应商</p>
          <button type="button" className="nav-item" onClick={() => onSelect("cloud")}
            aria-current={current === "cloud" ? "page" : undefined}>
            <ArrowLeftRight size={16} aria-hidden="true" />
            <span>账号切换</span>
          </button>
        </div>
      </nav>

      <div className="sidebar-footer">
        {demo && <p className="preview-label">浏览器预览</p>}
        <button
          type="button"
          className="nav-item"
          onClick={() => onSelect("settings")}
        >
          <Settings size={16} aria-hidden="true" />
          <span>设置</span>
        </button>
      </div>
    </aside>
  );
}
