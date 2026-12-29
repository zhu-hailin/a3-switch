import { useState } from "react";
import { Check, ExternalLink, Monitor, Terminal } from "lucide-react";
import { importToCcSwitch, inTauri } from "../bindings";
import agents from "../cc-switch.json";
import { Modal } from "./DeviceDialogs";
import { useFeedback } from "./Feedback";

export function CcSwitchImport({ port }: { port: number | null }) {
  const [open, setOpen] = useState(false);
  const [agent, setAgent] = useState<typeof agents[number]>();
  const [busy, setBusy] = useState(false);
  const { notify } = useFeedback();

  async function send() {
    if (!agent || busy || !port) return;
    if (!inTauri()) {
      notify("info", "请在 A3Switch 桌面端导入");
      return;
    }
    setBusy(true);
    try {
      await importToCcSwitch(agent.id);
      setOpen(false);
      notify("info", "已发送至 CC Switch", "请在 CC Switch 中确认导入 " + agent.name);
    } catch (error) {
      notify("error", "导入 CC Switch 失败", error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <button type="button" className="button" disabled={!port || busy}
        title={!port ? "请先启动转接服务" : undefined}
        onClick={() => { setAgent(undefined); setOpen(true); }}>
        <ExternalLink size={14} aria-hidden="true" />
        导入 CC Switch
      </button>
      {open && (
        <Modal title="导入 CC Switch" subtitle="选择目标 Agent · 默认密钥 · 模型 auto"
          onClose={() => setOpen(false)}>
          <div className="dlg-form">
            <div className="cc-agents" role="radiogroup" aria-label="目标 Agent">
              {agents.map(item => (
                <label key={item.id}>
                  <input className="sr-only" type="radio" name="cc-agent" value={item.id} checked={item === agent}
                    disabled={busy} onChange={() => setAgent(item)} />
                  <span className="cc-logo" data-agent={item.id} aria-hidden="true">
                    {item.id === "claude" && <Terminal size={11} />}
                    {item.id === "claude-desktop" && <Monitor size={11} />}
                  </span>
                  {item.name}
                  {item === agent && <Check size={15} aria-hidden="true" />}
                </label>
              ))}
            </div>
            <div className="cc-preview" aria-live="polite">
              {!port ? "转接服务已停止" : agent && (
                <>
                  <code>http://127.0.0.1:{port}{agent.path}</code>
                  {agent.routing && <span>请在 CC Switch 中为 {agent.name} 开启本地路由。</span>}
                </>
              )}
            </div>
            <div className="dlg-actions">
              <button className="button" type="button" onClick={() => setOpen(false)}>取消</button>
              <button className="button button-primary" type="button" disabled={!agent || !port || busy}
                onClick={send}>{busy ? "正在打开…" : "打开 CC Switch"}</button>
            </div>
          </div>
        </Modal>
      )}
    </>
  );
}
