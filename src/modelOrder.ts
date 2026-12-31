import type { ModelInfo } from "./bindings";

// Compare version components numerically. A short suffix like K3-1 is a
// minor version, while a build stamp like Flash-1214 stays part of the ID.
function versionKey(id: string) {
  const name = id.toLowerCase().replace(/\[1m\]$/, "");
  const match = /^([^\d]*?)[-_. ]?[vkm]?(\d+(?:\.\d+)*)(?:-(\d{1,2})(?!\d))?/.exec(name);
  if (!match) return { family: name, parts: [] };
  const parts = match[2].split(".").map(Number);
  if (match[3]) parts.push(Number(match[3]));
  return { family: match[1], parts };
}

export function sortModels(models: ModelInfo[]) {
  return models.map(model => ({ model, ...versionKey(model.id) }))
    .sort((a, b) => {
      const group = Number(b.model.cacheRecommended) - Number(a.model.cacheRecommended)
        || a.family.localeCompare(b.family);
      if (group) return group;
      for (let i = 0; i < Math.max(a.parts.length, b.parts.length); i++) {
        const diff = (b.parts[i] ?? 0) - (a.parts[i] ?? 0);
        if (diff) return diff;
      }
      return a.model.id.localeCompare(b.model.id) || a.model.provider.localeCompare(b.model.provider);
    })
    .map(row => row.model);
}
