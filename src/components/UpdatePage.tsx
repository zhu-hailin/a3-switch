import { useState } from "react";
import { Check, Download, ExternalLink, FolderOpen, PackageOpen, RefreshCw } from "lucide-react";
import { checkUpdate, downloadUpdate, installUpdate, openReleases, openUpdateFolder, type AppInfo, type Release } from "../bindings";

// Keep a manual check or download alive when the user visits another tab.
export function useUpdates() {
  const [release, setRelease] = useState<Release | null>(null);
  const [saving, setSaving] = useState<"check" | "download" | "install" | null>(null);
  const [saved, setSaved] = useState("");
  const [failure, setFailure] = useState("");

  async function check() {
    if (saving) return;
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
    if (saving || !release) return;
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
    if (saving || !saved || !release) return;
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

export function UpdatePage({ appInfo, demo, updates }: Props) {
  const { release, saving, saved, failure, busy } = updates;
  const status = { newer: "发现新版本", same: "已是最新版本", older: "本机版本较新" };
  return (
    <div className="page-content">
      <header className="page-heading">
        <h1>关于与更新</h1>
        <button type="button" className="button" onClick={updates.check} disabled={demo || busy}>
          <RefreshCw size={14} aria-hidden="true" />
          {saving === "check" ? "检查中…" : "检查更新"}
        </button>
      </header>
      <section className="section" aria-label="软件更新" aria-busy={busy}>
        <div className="settings-list">
          <div className="settings-row settings-control-row">
            <span>
              当前版本
              <small className="settings-hint">检查正式版和测试版</small>
            </span>
            <code>{appInfo ? `${appInfo.name} ${appInfo.version}` : demo ? "浏览器预览" : "—"}</code>
          </div>
          {release && (
            <div className="settings-row settings-control-row release-asset">
              <div role="status">
                <div className="release-line">
                  <strong>{status[release.comparison]}</strong>
                  <code>{release.tag}</code>
                  <span className="release-channel">{release.prerelease ? "测试版" : "正式版"}</span>
                </div>
                <small className="settings-hint" title={release.asset.name}>
                  {new Date(release.publishedAt).toLocaleDateString("zh-CN")} · Windows x64 · {(release.asset.size / 1048576).toFixed(2)} MB
                </small>
              </div>
              {saved ? (
                <button type="button" className="button button-primary" disabled={busy} onClick={updates.install}>
                  <PackageOpen size={14} aria-hidden="true" />
                  {saving === "install" ? "正在启动安装程序…" : release.comparison === "same" ? "重新安装" : "安装更新"}
                </button>
              ) : release.comparison !== "older" && (
                <button type="button" className={release.comparison === "newer" ? "button button-primary" : "button"}
                  disabled={busy} onClick={updates.download}>
                  <Download size={14} aria-hidden="true" />
                  {saving === "download" ? "下载并校验中…" : release.comparison === "newer" ? "下载更新" : "下载安装包"}
                </button>
              )}
            </div>
          )}
          {release && saved && (
            <div className="settings-row release-saved" role="status">
              <span className="release-line" title={release.asset.digest ?? ""}>
                <Check size={15} aria-hidden="true" /> 校验通过。点击安装后将自动退出 A3Switch。
              </span>
              <button type="button" className="button button-quiet" title={saved} disabled={busy}
                onClick={() => updates.open(openUpdateFolder)}>
                <FolderOpen size={14} aria-hidden="true" />打开下载目录
              </button>
            </div>
          )}
        </div>
        {failure && <p className="notice" role="alert">{failure}</p>}
        {release?.notes && (
          <details className="release-notes" open={release.comparison === "newer"}>
            <summary>更新说明</summary>
            <p>{release.notes}</p>
          </details>
        )}
      </section>
      <section className="section" aria-label="应用信息">
        <div className="settings-list">
          <div className="settings-row settings-control-row">
            <span>发布资源</span>
            <button type="button" className="button button-quiet" disabled={demo}
              onClick={() => updates.open(openReleases)}>
              GitHub 发布页 <ExternalLink size={13} aria-hidden="true" />
            </button>
          </div>
          <div className="settings-row settings-control-row">
            <span>平台</span>
            <code>{appInfo?.platform ?? "—"}</code>
          </div>
          <div className="settings-row settings-control-row">
            <span>配置文件</span>
            <code>%APPDATA%\com.a3switch.desktop.local\config.json</code>
          </div>
        </div>
      </section>
    </div>
  );
}
