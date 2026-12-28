import { useCallback, useEffect, useRef, useState } from "react";
import { CircleArrowUp, Download, RefreshCw, X } from "lucide-react";
import {
  checkUpdate,
  downloadUpdate,
  installUpdate,
  type Release,
} from "../bindings";
import "./update-prompt.css";

const IGNORED_TAG_KEY = "a3switch.update.ignoredTag";
const INITIAL_CHECK_DELAY_MS = 2500;
const RECHECK_INTERVAL_MS = 30 * 60 * 1000;

function readIgnoredTag(): string {
  try {
    return window.localStorage.getItem(IGNORED_TAG_KEY) ?? "";
  } catch {
    return "";
  }
}

function rememberIgnoredTag(tag: string) {
  try {
    window.localStorage.setItem(IGNORED_TAG_KEY, tag);
  } catch {
    // If storage is unavailable, the ignored tag still applies in memory below.
  }
}

function demoRelease(): Release {
  return {
    tag: "v0.1.21",
    prerelease: false,
    publishedAt: new Date().toISOString(),
    notes: "",
    comparison: "newer",
    asset: {
      id: 905541299,
      name: "A3Switch_0.1.21_x64-setup.exe",
      size: 6111375,
      digest: "sha256:preview",
    },
  };
}

type Props = {
  demo: boolean;
  currentVersion?: string;
  onOpenDetails?: () => void;
};

/**
 * Bottom-right non-modal update card.
 * - 更新: download (SHA-256 verified) then install using existing commands.
 * - 忽略本次更新: remembers only this tag in localStorage; newer versions still prompt.
 * - × 关闭: hides only for now (in-memory dismissal), next check or app restart prompts again.
 */
export function UpdatePrompt({ demo, currentVersion, onOpenDetails }: Props) {
  const [release, setRelease] = useState<Release | null>(null);
  const [visible, setVisible] = useState(false);
  const [busy, setBusy] = useState<"download" | "install" | null>(null);
  const [error, setError] = useState("");
  const [note, setNote] = useState("");

  const busyRef = useRef<"download" | "install" | null>(null);
  const dismissedRef = useRef(false);
  const ignoredInMemoryRef = useRef("");

  const runCheck = useCallback(async (recheck: boolean) => {
    if (busyRef.current) return;
    let candidate: Release | null = null;
    if (demo) {
      candidate = demoRelease();
    } else {
      try {
        candidate = await checkUpdate();
      } catch {
        // Silent background checks must never interrupt with error banners.
        return;
      }
    }
    if (busyRef.current || !candidate) return;
    const ignored = ignoredInMemoryRef.current || readIgnoredTag();
    if (candidate.comparison !== "newer" || candidate.tag === ignored) {
      setVisible(false);
      setRelease(null);
      return;
    }
    if (!recheck && dismissedRef.current) return;
    // A periodic/explicit recheck re-shows a prompt that was only closed with ×.
    dismissedRef.current = false;
    setError("");
    setNote("");
    setRelease(candidate);
    setVisible(true);
  }, [demo]);

  useEffect(() => {
    const first = window.setTimeout(() => void runCheck(false), demo ? 400 : INITIAL_CHECK_DELAY_MS);
    const timer = window.setInterval(() => void runCheck(true), RECHECK_INTERVAL_MS);
    const onRecheck = () => void runCheck(true);
    window.addEventListener("a3switch:check-update", onRecheck);
    return () => {
      window.clearTimeout(first);
      window.clearInterval(timer);
      window.removeEventListener("a3switch:check-update", onRecheck);
    };
  }, [demo, runCheck]);

  function closePrompt() {
    dismissedRef.current = true;
    setVisible(false);
  }

  function ignoreCurrent() {
    if (busy || !release) return;
    ignoredInMemoryRef.current = release.tag;
    rememberIgnoredTag(release.tag);
    setVisible(false);
    setRelease(null);
    setError("");
  }

  function openDetails() {
    onOpenDetails?.();
    closePrompt();
  }

  async function startUpdate() {
    if (busy || !release) return;
    setError("");
    setNote("");
    if (demo) {
      busyRef.current = "download";
      setBusy("download");
      await new Promise((resolve) => setTimeout(resolve, 600));
      busyRef.current = "install";
      setBusy("install");
      await new Promise((resolve) => setTimeout(resolve, 600));
      busyRef.current = null;
      setBusy(null);
      setNote("浏览器预览不会执行安装。");
      return;
    }
    const id = release.asset.id;
    try {
      busyRef.current = "download";
      setBusy("download");
      await downloadUpdate(id);
      busyRef.current = "install";
      setBusy("install");
      await installUpdate(id);
    } catch (err) {
      setError(String(err));
    } finally {
      busyRef.current = null;
      setBusy(null);
    }
  }

  if (!visible || !release) return null;

  return (
    <aside
      className="update-prompt"
      role="dialog"
      aria-label="发现新版本"
      data-state={busy ?? "idle"}
    >
      <div className="update-prompt-head">
        <span className="update-prompt-icon" aria-hidden="true">
          <CircleArrowUp size={17} />
        </span>
        <strong>发现新版本</strong>
        <code className="update-prompt-tag">{release.tag}</code>
        <span className="release-channel">{release.prerelease ? "测试版" : "正式版"}</span>
        <button
          type="button"
          className="update-prompt-close"
          aria-label="关闭更新提示"
          title="关闭（下次还会提醒）"
          onClick={closePrompt}
        >
          <X size={14} aria-hidden="true" />
        </button>
      </div>

      <div className="update-prompt-body">
        {busy === "download" ? (
          <p className="update-prompt-status" role="status">正在下载并校验安装包…</p>
        ) : busy === "install" ? (
          <p className="update-prompt-status" role="status">校验通过，正在启动安装程序…</p>
        ) : (
          <>
            <p className="update-prompt-question">是否下载并安装此更新？</p>
            <p className="update-prompt-meta">
              {currentVersion ? `当前 v${currentVersion} · ` : ""}
              共 {(release.asset.size / 1048576).toFixed(2)} MB · 安装后自动退出
            </p>
          </>
        )}
        {note && !busy && <p className="update-prompt-note" role="status">{note}</p>}
        {error && <p className="update-prompt-error" role="alert">{error}</p>}
      </div>

      <div className="update-prompt-foot">
        <button
          type="button"
          className="button button-quiet update-prompt-detail"
          onClick={openDetails}
          disabled={busy !== null}
        >
          查看详情
        </button>
        <div className="update-prompt-actions">
          <button
            type="button"
            className="button button-quiet"
            onClick={ignoreCurrent}
            disabled={busy !== null}
            title="不再提示此版本；出现更新版本时仍会提醒"
          >
            忽略本次更新
          </button>
          <button
            type="button"
            className="button button-primary"
            onClick={() => void startUpdate()}
            disabled={busy !== null}
          >
            {busy ? (
              <RefreshCw size={14} className="spin" aria-hidden="true" />
            ) : (
              <Download size={14} aria-hidden="true" />
            )}
            {busy === "download"
              ? "下载中…"
              : busy === "install"
                ? "安装中…"
                : error
                  ? "重试更新"
                  : "更新"}
          </button>
        </div>
      </div>
    </aside>
  );
}
