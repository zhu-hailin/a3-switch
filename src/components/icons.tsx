import { Box } from "lucide-react";

const traeLogo = new URL("../assets/trae-mark.svg", import.meta.url).href;
const workbuddyLogo = new URL("../assets/workbuddy.png", import.meta.url).href;
const doubaoLogo = new URL("../assets/doubao.png", import.meta.url).href;

export function ProviderMark({ id, size = 22 }: { id: string; size?: number }) {
  if (id === "workbuddy" || id === "doubao") {
    return (
      <img
        src={id === "doubao" ? doubaoLogo : workbuddyLogo}
        width={size}
        height={size}
        alt=""
        aria-hidden="true"
        draggable={false}
        style={{ borderRadius: Math.max(3, Math.round(size * 0.22)), display: "block" }}
      />
    );
  }
  if (id === "trae") {
    return (
      <img
        src={traeLogo}
        width={size}
        height={size}
        alt=""
        aria-hidden="true"
        draggable={false}
        style={{ display: "block" }}
      />
    );
  }
  return <Box size={size} aria-hidden="true" />;
}

/** Stable labels used by the relay, independent of a display name override. */
export function providerLabel(id: string) {
  if (id === "trae") return "Trae";
  if (id === "workbuddy") return "WorkBuddy";
  if (id === "doubao") return "豆包";
  return id;
}

/** Display name, with the provider label standing in for an empty config name. */
export function providerName(provider: { id: string; name: string }) {
  return provider.name || providerLabel(provider.id);
}
