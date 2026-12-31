import { memo, useEffect, useRef } from "react";
import { Gauge, Monitor } from "lucide-react";
import { ProviderMark, providerLabel } from "./icons";

type Flow = "idle" | "offline" | "queued" | "waiting" | "output";
type Props = { provider: string; source?: string; flow: Flow };

const tau = 2 * Math.PI;
// A stable distribution keeps the same particles across resizes and direction changes.
const particles = Array.from({ length: 720 }, (_, i) => ({
  x: (i * 0.618033989) % 1,
  strand: (i % 3) * tau / 3,
  scatter: Math.sin(i * 37) * Math.cos(i * 11),
  speed: 0.7 + (i % 17) / 28,
}));

function ParticleField({ flow }: { flow: Flow }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const clock = useRef({ wave: 0, travel: 0 });

  useEffect(() => {
    const el = canvas.current!;
    const ctx = el.getContext("2d");
    if (!ctx) return;
    const motion = window.matchMedia("(prefers-reduced-motion: reduce)");
    const direction = flow === "output" ? -1 : flow === "waiting" ? 1 : 0;
    let width = 0, height = 0, frame = 0, last = 0;
    let visible = false;

    const paint = () => {
      const { wave, travel } = clock.current;
      const count = Math.min(particles.length, Math.ceil(width * 2.8));
      ctx.clearRect(0, 0, width, height);
      // Batch the fine dust and the brighter cores into four draw calls.
      for (let layer = 0; layer < 4; layer++) {
        const radius = 0.5 + layer * 0.14;
        ctx.globalAlpha = 0.33 + layer * 0.19;
        ctx.beginPath();
        for (let i = layer; i < count; i += 4) {
          const p = particles[i];
          const u = p.x + travel * p.speed;
          const x = u - Math.floor(u);
          const envelope = Math.sin(Math.PI * x);
          const bend = Math.sin(x * tau * 1.35 + p.strand - wave);
          const ripple = Math.cos(x * tau * 2 + wave * 0.68);
          const y = height / 2 + envelope * (bend * 8 + ripple * 2 + p.scatter * (11 - layer * 3));
          ctx.moveTo(x * width + radius, y);
          ctx.arc(x * width, y, radius, 0, tau);
        }
        ctx.fill();
      }
    };

    function tick(now: number) {
      // Idle breathing needs fewer frames. Never catch up after a hidden window.
      if (now - last >= (direction ? 15 : 32)) {
        const dt = Math.min(now - last, 50) / 1000;
        last = now;
        clock.current.wave += dt * (direction ? direction * 2.2 : 0.8);
        clock.current.travel += dt * direction * 0.54;
        paint();
      }
      frame = requestAnimationFrame(tick);
    }

    function sync() {
      cancelAnimationFrame(frame);
      if (!visible || document.hidden || !width) return;
      paint();
      if (!motion.matches && flow !== "offline") {
        last = performance.now();
        frame = requestAnimationFrame(tick);
      }
    }

    const size = () => {
      width = el.clientWidth;
      height = el.clientHeight;
      const scale = Math.min(window.devicePixelRatio, 2);
      el.width = Math.round(width * scale);
      el.height = Math.round(height * scale);
      ctx.setTransform(scale, 0, 0, scale, 0, 0);
      const style = getComputedStyle(el);
      const ink = ctx.createLinearGradient(0, 0, width, 0);
      ink.addColorStop(0, style.getPropertyValue("--action"));
      ink.addColorStop(0.75, style.getPropertyValue("--pixel"));
      ctx.fillStyle = ink;
      sync();
    };

    const resize = new ResizeObserver(size);
    const view = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      sync();
    });
    const theme = new MutationObserver(size);
    theme.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    resize.observe(el);
    view.observe(el);
    motion.addEventListener("change", sync);
    document.addEventListener("visibilitychange", sync);
    return () => {
      cancelAnimationFrame(frame);
      resize.disconnect();
      view.disconnect();
      theme.disconnect();
      motion.removeEventListener("change", sync);
      document.removeEventListener("visibilitychange", sync);
    };
  }, [flow]);

  return <canvas ref={canvas} aria-hidden="true" />;
}

export const ParticleLink = memo(function ParticleLink({ provider, source, flow }: Props) {
  const client = source || "客户端";
  const target = providerLabel(provider);
  const description = flow === "output" ? target + " 返回给 " + client
    : flow === "waiting" ? client + " 请求 " + target : client + " 与 " + target;
  const agent = source === "Claude Code" ? "claude" : source === "Harness" ? "dsh" : null;
  return (
    <div className="transfer" data-flow={flow} role="img" aria-label={description}>
      <span className="transfer-end">
        {agent ? <span className="cc-logo" data-agent={agent} />
          : source === "模型测速" ? <Gauge size={17} /> : <Monitor size={17} />}
        {client}
      </span>
      <div className="transfer-field">
        <ParticleField key={provider} flow={flow} />
      </div>
      <span className="transfer-end">
        <ProviderMark id={provider} size={18} />
        {target}
      </span>
    </div>
  );
});
