/**
 * Platform marks for virtual devices (Apple / Windows). The SVGs are inlined
 * as CSS masks so they follow `currentColor` in light and dark themes.
 */
import "./PlatformGlyph.css";
export type DevicePlatform = "windows" | "macos";

export function normalizePlatform(value: string | null | undefined): DevicePlatform {
  const text = (value ?? "").toLowerCase();
  return text.includes("mac") || text.includes("darwin") || text.includes("apple")
    ? "macos"
    : "windows";
}

export function platformLabel(value: string | null | undefined): string {
  return normalizePlatform(value) === "macos" ? "macOS" : "Windows";
}

export function PlatformGlyph({
  platform,
  size = 18,
  className,
}: {
  platform: string | null | undefined;
  size?: number;
  className?: string;
}) {
  const kind = normalizePlatform(platform);
  return (
    <span
      className={`platform-glyph${className ? ` ${className}` : ""}`}
      data-platform={kind}
      role="img"
      aria-label={kind === "macos" ? "macOS" : "Windows"}
      style={{ width: size, height: size }}
    />
  );
}
