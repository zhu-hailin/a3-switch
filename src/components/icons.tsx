import { Box } from "lucide-react";

const modelBrands: [RegExp, string][] = [
  [/^(deepseek|深度求索)/i, "deepseek"],
  [/^(doubao|seed[- .]|豆包)/i, "doubao"],
  [/^(glm|chatglm|zhipu|z\.ai|智谱)/i, "zai"],
  [/^(kimi|moonshot|月之暗面)/i, "kimi"],
  [/^(minimax|海螺)/i, "minimax"],
  [/^(hy\d|hunyuan|混元|腾讯混元)/i, "hunyuan"],
  [/^(qwen|通义千问)/i, "qwen"],
  [/^(step[- .0-9]|stepfun|阶跃)/i, "stepfun"],
  [/^(mimo|xiaomi[- ]?mimo|小米)/i, "mimo"],
  [/^(gpt[- ]|openai|o[134]\b)/i, "openai"],
  [/^claude/i, "claude"],
  [/^gemini/i, "gemini"],
  [/^grok/i, "grok"],
];

export function ModelMark({ model }: { model: { id: string; display: string } }) {
  const brand = modelBrands.find(([pattern]) => pattern.test(model.id))
    ?? modelBrands.find(([pattern]) => pattern.test(model.display));
  return brand
    ? <i className="model-mark" data-brand={brand[1]} aria-hidden="true" />
    : <Box className="model-mark" size={18} aria-hidden="true" />;
}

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
