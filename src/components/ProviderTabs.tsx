import { useCallback, useLayoutEffect, useRef, useState } from "react";

export type ProviderTabOption<T extends string> = {
  id: T;
  label: string;
};

export function useStoredTab<T extends string>(
  key: string,
  fallback: T,
  options: readonly T[],
) {
  const [value, setValue] = useState<T>(() => {
    try {
      const saved = window.localStorage.getItem(key);
      if (saved !== null && options.includes(saved as T)) return saved as T;
    } catch {
      // Storage may be unavailable; fall back to the default tab.
    }
    return fallback;
  });
  const choose = useCallback((next: T) => {
    setValue(next);
    try {
      window.localStorage.setItem(key, next);
    } catch {
      // Keep the in-memory selection when storage is unavailable.
    }
  }, [key]);
  return [value, choose] as const;
}

type Props<T extends string> = {
  label: string;
  panelId: string;
  value: T;
  options: readonly ProviderTabOption<T>[];
  onChange: (value: T) => void;
};

/** One moving underline, with only the selected provider's content mounted. */
export function ProviderTabs<T extends string>({ label, panelId, value, options, onChange }: Props<T>) {
  const list = useRef<HTMLDivElement>(null);
  const indicator = useRef<HTMLSpanElement>(null);
  const index = options.findIndex(option => option.id === value);
  const previous = useRef(index);

  useLayoutEffect(() => {
    const bar = list.current!;
    const line = indicator.current!;
    const active = bar.querySelector<HTMLElement>('[aria-selected="true"]');
    if (!active) return;
    const direction = Math.sign(index - previous.current);
    previous.current = index;
    if (direction) line.dataset.moving = "true";
    const align = () => {
      line.style.transform = "translateX(" + active.offsetLeft + "px) scaleX(" + active.offsetWidth / line.offsetWidth + ")";
    };
    align();
    const observer = new ResizeObserver(align);
    bar.querySelectorAll('[role="tab"]').forEach(tab => observer.observe(tab));

    const panel = document.getElementById(panelId);
    const animation = direction && panel && !window.matchMedia("(prefers-reduced-motion: reduce)").matches
      ? panel.animate([
          { opacity: 0.65, transform: "translateX(" + direction * 10 + "px)" },
          { opacity: 1, transform: "translateX(0)" },
        ], { duration: 180, easing: "cubic-bezier(.2,.72,.24,1)" })
      : null;
    return () => {
      observer.disconnect();
      animation?.cancel();
    };
  }, [index, panelId, value]);

  return (
    <div ref={list} className="provider-tabs" role="tablist" aria-label={label}>
      {options.map((option, i) => (
        <span
          key={option.id}
          role="tab"
          id={i === index ? panelId + "-active" : undefined}
          aria-selected={i === index}
          aria-controls={panelId}
          tabIndex={i === index ? 0 : -1}
          onClick={() => { if (value !== option.id) onChange(option.id); }}
          onKeyDown={event => {
            const count = options.length;
            const next = event.key === "ArrowRight" ? (i + 1) % count
              : event.key === "ArrowLeft" ? (i + count - 1) % count
              : event.key === "Home" ? 0
              : event.key === "End" ? count - 1
              : event.key === "Enter" || event.key === " " ? i : -1;
            if (next < 0) return;
            event.preventDefault();
            list.current?.querySelectorAll<HTMLElement>('[role="tab"]')[next]?.focus();
            if (next !== index) onChange(options[next].id);
          }}
        >
          {option.label}
        </span>
      ))}
      <span className="provider-indicator" ref={indicator} aria-hidden="true" />
    </div>
  );
}
