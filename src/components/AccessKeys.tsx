import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { Check, Copy, Plus, Trash2 } from "lucide-react";
import type { CreatedKey, KeyView } from "../bindings";

type Props = {
  entries: KeyView[];
  defaultKey?: string;
  disabled: boolean;
  onCreate: (name: string) => Promise<CreatedKey>;
  onDelete: (id: string) => Promise<void>;
};

type Dialog =
  | { kind: "create" }
  | { kind: "created"; secret: string }
  | { kind: "delete"; item: KeyView };

function CopyKeyButton({ secret, label }: { secret: string; label: string }) {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = window.setTimeout(() => setState("idle"), 1800);
    return () => window.clearTimeout(timer);
  }, [state]);

  async function copy() {
    try {
      await navigator.clipboard.writeText(secret);
      setState("copied");
    } catch {
      setState("failed");
    }
  }

  const Icon = state === "copied" ? Check : Copy;
  return (
    <button
      type="button"
      className="button button-quiet"
      data-copy-state={state}
      aria-label={label}
      onClick={() => void copy()}
    >
      <Icon size={14} aria-hidden="true" />
      <span role="status">
        {state === "copied" ? "已复制" : state === "failed" ? "复制失败" : "复制"}
      </span>
    </button>
  );
}

export function AccessKeys({ entries, defaultKey, disabled, onCreate, onDelete }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const deleted = useRef(false);
  const [view, setView] = useState<Dialog | null>(null);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const kind = view?.kind;

  useLayoutEffect(() => {
    const element = dialog.current;
    if (!element) return;
    if (kind) {
      if (!element.open) element.showModal();
      element.querySelector<HTMLElement>("[data-start-focus]")?.focus();
    } else if (element.open) {
      element.close();
      if (deleted.current) addButton.current?.focus();
      deleted.current = false;
    }
  }, [kind]);

  function open(next: Dialog) {
    setName("");
    setError("");
    setView(next);
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!view || view.kind === "created" || busy) return;
    const trimmed = name.trim();
    if (view.kind === "create" && !trimmed) return;
    setBusy(true);
    setError("");
    try {
      if (view.kind === "create") {
        const created = await onCreate(trimmed);
        setView({ kind: "created", secret: created.key });
      } else {
        await onDelete(view.item.id);
        deleted.current = true;
        setView(null);
      }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="section" aria-labelledby="access-keys-title">
      <div className="section-heading">
        <h2 id="access-keys-title">访问密钥</h2>
        <button
          ref={addButton}
          type="button"
          className="button"
          disabled={disabled}
          onClick={() => open({ kind: "create" })}
        >
          <Plus size={14} aria-hidden="true" />
          添加密钥
        </button>
      </div>

      <ul className="settings-list">
        <li className="key-row">
          <span className="key-name">默认密钥</span>
          {defaultKey
            ? <code>{defaultKey.slice(0, 6)}••••••••</code>
            : <span className="muted">启动后可查看</span>}
          {defaultKey && <CopyKeyButton secret={defaultKey} label="复制默认密钥" />}
        </li>
        {entries.map((item) => (
          <li className="key-row" key={item.id}>
            <span className="key-name" title={item.name}>{item.name}</span>
            <code>{item.masked}</code>
            <button
              type="button"
              className="button button-quiet key-remove"
              aria-label={"删除 " + item.name}
              disabled={disabled}
              onClick={() => open({ kind: "delete", item })}
            >
              <Trash2 size={14} aria-hidden="true" />
              删除
            </button>
          </li>
        ))}
      </ul>

      <dialog
        className="key-dialog"
        ref={dialog}
        aria-labelledby="key-dialog-title"
        aria-describedby={kind === "created" || kind === "delete" ? "key-dialog-note" : undefined}
        onCancel={(event) => {
          event.preventDefault();
          if (!busy) setView(null);
        }}
      >
        {view && (
          <form onSubmit={(event) => void submit(event)}>
            <h2 id="key-dialog-title">
              {view.kind === "create" ? "添加密钥" : view.kind === "delete" ? "删除密钥" : "密钥已创建"}
            </h2>
            {view.kind === "create" && (
              <label className="key-field">
                名称
                <input
                  data-start-focus
                  value={name}
                  onChange={(event) => setName(event.target.value)}
                  placeholder="例如 Claude Code"
                  autoComplete="off"
                  maxLength={60}
                  disabled={busy}
                  required
                />
              </label>
            )}
            {view.kind === "created" && (
              <>
                <p id="key-dialog-note">完整密钥只在此显示一次，请复制保存。</p>
                <div className="key-field key-secret">
                  <input
                    data-start-focus
                    aria-label="新访问密钥"
                    autoComplete="off"
                    spellCheck={false}
                    value={view.secret}
                    readOnly
                  />
                  <CopyKeyButton secret={view.secret} label="复制新密钥" />
                </div>
              </>
            )}
            {view.kind === "delete" && (
              <p id="key-dialog-note">删除后，使用「{view.item.name}」的客户端将无法继续访问。</p>
            )}
            {error && <p className="notice" role="alert">{error}</p>}
            <div className="key-dialog-actions">
              {view.kind === "created" ? (
                <button type="button" className="button button-primary" onClick={() => setView(null)}>
                  完成
                </button>
              ) : (
                <>
                  <button
                    data-start-focus={view.kind === "delete" ? "" : undefined}
                    type="button"
                    className="button"
                    disabled={busy}
                    onClick={() => setView(null)}
                  >
                    取消
                  </button>
                  <button
                    type="submit"
                    className={view.kind === "delete" ? "button button-danger" : "button button-primary"}
                    disabled={busy || (view.kind === "create" && !name.trim())}
                  >
                    {busy ? "处理中…" : view.kind === "delete" ? "删除密钥" : "创建密钥"}
                  </button>
                </>
              )}
            </div>
          </form>
        )}
      </dialog>
    </section>
  );
}
