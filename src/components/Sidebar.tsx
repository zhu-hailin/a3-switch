import { ArrowLeft, ArrowLeftRight, Boxes, Cable, CalendarCheck, CircleArrowDown, Fingerprint, Shuffle, LayoutGrid, PanelLeftClose, PanelLeftOpen, Settings, SlidersHorizontal } from "lucide-react";
import type { ProviderConfig } from "../bindings";
import { ProviderMark, providerName } from "./icons";
import { ActivitySignal } from "./ProviderActivity";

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
  collapsed: boolean;
  onToggleCollapsed: () => void;
};

export function Sidebar({
  providers,
  current,
  onSelect,
  onBack,
  demo,
  collapsed,
  onToggleCollapsed,
}: Props) {
  const toggle = (
    <button
      type="button"
      className="sidebar-toggle"
      aria-label={collapsed ? "展开侧栏" : "收起侧栏"}
      aria-expanded={!collapsed}
      title={collapsed ? "展开侧栏" : "收起侧栏"}
      onClick={onToggleCollapsed}
    >
      {collapsed ? <PanelLeftOpen size={16} aria-hidden="true" /> : <PanelLeftClose size={16} aria-hidden="true" />}
    </button>
  );
  if (isSettingsPage(current)) {
    return (
      <aside className="sidebar" data-collapsed={collapsed || undefined}>
        <div className="sidebar-head">
          {!collapsed && (
            <button type="button" className="wordmark settings-back" aria-label="返回上一个页面" title="返回" onClick={onBack}>
              <ArrowLeft size={20} aria-hidden="true" />
              <span className="nav-text">设置</span>
            </button>
          )}
          {toggle}
        </div>
        <nav className="sidebar-nav settings-nav" aria-label="设置导航">
          {collapsed && (
            <button type="button" className="nav-item settings-back" aria-label="返回" title="返回" onClick={onBack}>
              <ArrowLeft size={16} aria-hidden="true" />
            </button>
          )}
          {sections.map(({ id, label, Icon }) => (
            <button type="button" className="nav-item" key={id}
              aria-current={current === id ? "page" : undefined}
              aria-label={collapsed ? label : undefined}
              title={collapsed ? label : undefined}
              onClick={() => onSelect(id)}>
              <Icon size={16} aria-hidden="true" />
              <span className="nav-text">{label}</span>
            </button>
          ))}
        </nav>
      </aside>
    );
  }
  return (
    <aside className="sidebar" data-collapsed={collapsed || undefined}>
      <div className="sidebar-head">
        <p className="wordmark">
          <span className="nav-text">A3Switch</span>
        </p>
        {toggle}
      </div>
      <nav className="sidebar-nav" aria-label="主导航">
        <button
          type="button"
          className="nav-item"
          onClick={() => onSelect("overview")}
          aria-current={current === "overview" ? "page" : undefined}
          aria-label={collapsed ? "总览" : undefined}
          title={collapsed ? "总览" : undefined}
        >
          <LayoutGrid size={16} aria-hidden="true" />
          <span className="nav-text">总览</span>
        </button>

        <button type="button" className="nav-item" onClick={() => onSelect("auto")}
          aria-current={current === "auto" ? "page" : undefined}
          aria-label={collapsed ? "Auto 模式" : undefined}
          title={collapsed ? "Auto 模式" : undefined}>
          <Shuffle size={16} aria-hidden="true" />
          <span className="nav-text">Auto 模式</span>
        </button>

        <button type="button" className="nav-item" onClick={() => onSelect("checkin")}
          aria-current={current === "checkin" ? "page" : undefined}
          aria-label={collapsed ? "账号签到" : undefined}
          title={collapsed ? "账号签到" : undefined}>
          <CalendarCheck size={16} aria-hidden="true" />
          <span className="nav-text">账号签到</span>
        </button>

        <button type="button" className="nav-item" onClick={() => onSelect("devices")}
          aria-current={current === "devices" ? "page" : undefined}
          aria-label={collapsed ? "虚拟设备" : undefined}
          title={collapsed ? "虚拟设备" : undefined}>
          <Fingerprint size={16} aria-hidden="true" />
          <span className="nav-text">虚拟设备</span>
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
                aria-label={collapsed ? providerName(provider) : undefined}
                title={collapsed ? providerName(provider) : undefined}
              >
                <ProviderMark id={provider.id} />
                <span className="nav-text">{providerName(provider)}</span>
                <ActivitySignal provider={provider.id} />
              </button>
            ))}
          </div>
        )}
        <div className="nav-group" role="group" aria-labelledby="cloud-label">
          <p className="nav-label" id="cloud-label">账号管理</p>
          <button type="button" className="nav-item" onClick={() => onSelect("cloud")}
            aria-current={current === "cloud" ? "page" : undefined}
            aria-label={collapsed ? "账号切换" : undefined}
            title={collapsed ? "账号切换" : undefined}>
            <ArrowLeftRight size={16} aria-hidden="true" />
            <span className="nav-text">账号切换</span>
          </button>
        </div>
      </nav>

      <div className="sidebar-footer">
        {demo && <p className="preview-label">浏览器预览</p>}
        <button
          type="button"
          className="nav-item"
          onClick={() => onSelect("settings")}
          aria-label={collapsed ? "设置" : undefined}
          title={collapsed ? "设置" : undefined}
        >
          <Settings size={16} aria-hidden="true" />
          <span className="nav-text">设置</span>
        </button>
      </div>
    </aside>
  );
}
