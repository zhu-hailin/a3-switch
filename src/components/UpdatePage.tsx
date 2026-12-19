import { useEffect, useRef, useState } from "react";
import {
  Check,
  CircleArrowUp,
  CircleCheck,
  Download,
  ExternalLink,
  FolderOpen,
  Info,
  PackageOpen,
  RefreshCw,
} from "lucide-react";
import {
  checkUpdate,
  downloadUpdate,
  installUpdate,
  openExternal,
  openReleases,
  openUpdateFolder,
  type AppInfo,
  type Release,
} from "../bindings";
import { demoRelease } from "../demo";
import { CopyButton } from "./CopyButton";
import { ReleaseNotes } from "./ReleaseNotes";

const appIcon = new URL("../assets/a3switch-logo.svg", import.meta.url).href;
const configPath = "%APPDATA%\\com.a3switch.desktop.local\\config.json";
const releaseUrl = (tag: string) => `https://github.com/zhu-hailin/a3-switch/releases/tag/${encodeURIComponent(tag)}`;

// Keep a manual check or download alive when the user visits another tab.
export function useUpdates(demo: boolean) {
  const [release, setRelease] = useState<Release | null>(demo ? demoRelease : null);
  const [saving, setSaving] = useState<"check" | "download" | "install" | null>(null);
  const [saved, setSaved] = useState("");
  const [failure, setFailure] = useState("");

  async function check() {
    if (demo || saving) return;
    setSaving("check");
    setFailure("");
    setRelease(null);
    setSaved("");
    try {
      setRelease(await checkUpdate());
    } catch (err) {
      setFailure(String(err));
    } finally {
      setSaving(null);
    }
  }

  async function download() {
    if (demo || saving || !release) return;
    setSaving("download");
    setFailure("");
    try {
      setSaved(await downloadUpdate(release.asset.id));
    } catch (err) {
      setFailure(String(err));
    } finally {
      setSaving(null);
    }
  }

  async function install() {
    if (demo || saving || !saved || !release) return;
    setSaving("install");
    setFailure("");
    try {
      await installUpdate(release.asset.id);
    } catch (err) {
      setFailure(String(err));
      setSaving(null);
    }
  }

  async function open(target: () => Promise<void>) {
    setFailure("");
    try {
      await target();
    } catch (err) {
      setFailure(String(err));
    }
  }
  return { check, download, install, open, release, saving, saved, failure, busy: saving !== null };
}

type Props = { appInfo: AppInfo | null; demo: boolean; updates: ReturnType<typeof useUpdates> };

const statusText = { newer: "发现新版本", same: "已是最新版本", older: "本机版本较新" };

function relativeTime(iso: string) {
  const then = new Date(iso).getTime();
  if (Number.isNaN(then)) return "";
  const days = Math.floor((Date.now() - then) / 86400_000);
  if (days <= 0) return "今天发布";
  if (days === 1) return "昨天发布";
  if (days < 30) return `${days} 天前发布`;
  return "";
}

function platformLabel(platform?: string) {
  if (!platform) return "—";
  if (platform === "windows") return "Windows x64";
  if (platform === "macos") return "macOS";
  if (platform === "linux") return "Linux";
  return platform;
}

export function UpdatePage({ appInfo, demo, updates }: Props) {
  const { release, saving, saved, failure, busy, check } = updates;
  const checked = useRef(false);
  useEffect(() => {
    if (demo || checked.current || release) return;
    checked.current = true;
    void check();
  }, [demo, release, check]);

  const checking = saving === "check";
  const state = checking ? "checking" : release?.comparison ?? "idle";
  const StatusIcon = checking ? RefreshCw
    : !release ? Info
    : release.comparison === "newer" ? CircleArrowUp
    : release.comparison === "same" ? CircleCheck
    : Check;

  function openLink(url: string) {
    if (demo) {
      window.open(url, "_blank", "noopener,noreferrer");
      return;
    }
    void updates.open(() => openExternal(url));
  }

  const action = saved ? (
    <button type="button" className="button button-primary" disabled={busy} onClick={updates.install}>
      <PackageOpen size={14} aria-hidden="true" />
      {saving === "install" ? "正在启动安装程序…" : release?.comparison === "same" ? "重新安装" : "安装更新"}
    </button>
  ) : release && release.comparison !== "older" ? (
    <button
      type="button"
      className={release.comparison === "newer" ? "button button-primary" : "button"}
      disabled={busy || demo}
      onClick={updates.download}
    >
      {saving === "download"
        ? <RefreshCw size={14} className="spin" aria-hidden="true" />
        : <Download size={14} aria-hidden="true" />}
      {saving === "download"
        ? "下载并校验中…"
        : release.comparison === "newer" ? "下载更新" : "下载安装包"}
    </button>
  ) : null;

  return (
    <div className="page-content update-page">
      <header className="page-heading">
        <h1>关于与更新</h1>
        <button type="button" className="button" onClick={updates.check} disabled={demo || busy}>
          <RefreshCw size={14} className={checking ? "spin" : undefined} aria-hidden="true" />
          {checking ? "检查中…" : "检查更新"}
        </button>
      </header>

      <section className="section" aria-labelledby="version-title" aria-busy={busy}>
        <div className="section-heading">
          <h2 id="version-title">版本信息</h2>
        </div>
        <div className="update-card" data-state={state}>
          <div className="update-card-main">
            <img className="update-logo" src={appIcon} alt="" />
            <div className="update-info">
              <div className="update-title">
                <h3>{appInfo?.name ?? "A3Switch"}</h3>
                <code className="update-version">
                  {appInfo ? `v${appInfo.version}` : demo ? "浏览器预览" : "—"}
                </code>
              </div>
              <p className="update-status" role="status">
                <StatusIcon size={15} className={checking ? "spin" : undefined} aria-hidden="true" />
                <strong>
                  {checking ? "正在检查更新…" : release ? statusText[release.comparison] : "检查正式版和测试版更新"}
                </strong>
                {release && (
                  <>
                    {release.comparison !== "same" && <code>{release.tag}</code>}
                    <span className="release-channel">{release.prerelease ? "测试版" : "正式版"}</span>
                  </>
                )}
              </p>
              <p className="update-meta">
                {release
                  ? [
                      new Date(release.publishedAt).toLocaleDateString("zh-CN"),
                      relativeTime(release.publishedAt),
                      "Windows x64",
                      `${(release.asset.size / 1048576).toFixed(2)} MB`,
                    ].filter(Boolean).join(" · ")
                  : "核对 GitHub 发布页的最新版本，下载后自动校验 SHA-256"}
              </p>
            </div>
            {action && <div className="update-actions">{action}</div>}
          </div>
          {release && (
            <div className="update-card-foot">
              <span className="update-asset" title={release.asset.name}>
                {release.asset.name}
              </span>
              <span className="update-foot-actions">
                {release.asset.digest && (
                  <CopyButton
                    value={release.asset.digest.replace(/^sha256:/, "")}
                    label="复制安装包 SHA-256"
                    text="复制 SHA-256"
                  />
                )}
                <button type="button" className="button button-quiet" onClick={() => openLink(releaseUrl(release.tag))}>
                  <ExternalLink size={13} aria-hidden="true" />发布页
                </button>
              </span>
            </div>
          )}
          {release && saved && (
            <div className="update-card-foot update-saved" role="status">
              <span className="release-saved" title={release.asset.digest ?? ""}>
                <CircleCheck size={15} aria-hidden="true" />
                校验通过。点击安装后将自动退出 A3Switch。
              </span>
              <button type="button" className="button button-quiet" title={saved} disabled={busy}
                onClick={() => updates.open(openUpdateFolder)}>
                <FolderOpen size={14} aria-hidden="true" />打开下载目录
              </button>
            </div>
          )}
        </div>
        {failure && <p className="notice" role="alert">{failure}</p>}
      </section>

      {release?.notes && (
        <section className="section" aria-labelledby="notes-title">
          <div className="section-heading">
            <h2 id="notes-title">更新说明</h2>
          </div>
          <ReleaseNotes text={release.notes} onLink={openLink} />
        </section>
      )}

      <section className="section" aria-labelledby="about-title">
        <div className="section-heading">
          <h2 id="about-title">应用信息</h2>
        </div>
        <div className="settings-list">
          <div className="settings-row settings-control-row">
            <span>
              发布资源
              <small className="settings-hint">查看历史版本与发布记录</small>
            </span>
            <button type="button" className="button" disabled={demo}
              onClick={() => updates.open(openReleases)}>
              GitHub 发布页 <ExternalLink size={13} aria-hidden="true" />
            </button>
          </div>
          <div className="settings-row settings-control-row">
            <span>平台</span>
            <code>{platformLabel(appInfo?.platform)}</code>
          </div>
          <div className="settings-row settings-control-row">
            <span>配置文件</span>
            <span className="update-path">
              <code>{configPath}</code>
              <CopyButton value={configPath} label="复制配置文件路径" compact />
            </span>
          </div>
        </div>
      </section>
    </div>
  );
}
