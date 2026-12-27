import { useCallback, useState } from "react";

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
  value: T;
  options: readonly ProviderTabOption<T>[];
  onChange: (value: T) => void;
};

/** Shared provider paging control used by account, check-in and Auto pages. */
export function ProviderTabs<T extends string>({ label, value, options, onChange }: Props<T>) {
  return (
    <div className="choice-group provider-tabs" role="group" aria-label={label}>
      {options.map((option) => (
        <button
          key={option.id}
          type="button"
          className="button"
          aria-pressed={value === option.id}
          onClick={() => {
            if (value !== option.id) onChange(option.id);
          }}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}
