//! WorkBuddy's chat gateway and desktop product catalog roll out separately.
//! Only use the latter for metadata on IDs already selected by the relay.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use serde_json::Value;

use super::{ModelInfo, WorkBuddyError};
use crate::relay::effort::Effort::{self, High, Low, Max, Medium, Xhigh};

const ALL: &[Effort] = &[Low, Medium, High, Xhigh, Max];
const THREE: &[Effort] = &[Low, High, Max];
const SWITCHABLE: &[Effort] = &[Effort::None, Low, High, Max];
const HIGH_ONLY: &[Effort] = &[High];
const HIGH_PAIR: &[Effort] = &[Effort::None, High, Xhigh];

// Exact CN product metadata for the existing compatibility list. These are
// maximum input and output limits, not the default compaction threshold.
type Seed = (&'static str, i64, i64, &'static [Effort]);

pub(super) const AGENT_MODEL_SEED: &[Seed] = &[
    ("balanced-model", 300_000, 48_000, &[]),
    ("deep-model", 300_000, 48_000, &[]),
    ("deepseek-v4-pro", 1_000_000, 128_000, HIGH_PAIR),
    ("deepseek-v4.1-flash", 1_000_000, 128_000, SWITCHABLE),
    ("fast-model", 300_000, 48_000, &[]),
    ("glm-5.2", 1_000_000, 64_000, HIGH_PAIR),
    ("glm-5.3", 1_000_000, 64_000, THREE),
    ("glm-5.3-flash", 1_000_000, 131_072, THREE),
    ("glm-5.4", 1_000_000, 32_768, SWITCHABLE),
    ("hy4flash", 960_000, 64_000, HIGH_ONLY),
    ("hy4flash-free", 960_000, 64_000, HIGH_ONLY),
    ("hy4std", 960_000, 64_000, HIGH_ONLY),
    ("kimi-k2.8-preview", 1_000_000, 64_000, SWITCHABLE),
    ("kimi-k3-1", 1_000_000, 32_000, SWITCHABLE),
    ("minimax-m3.1-flash", 1_000_000, 128_000, ALL),
    ("mimo-v2.6-pro", 1_000_000, 128_000, &[]),
    ("step-5", 1_000_000, 64_000, ALL),
];

fn seed(id: &str) -> Option<&'static Seed> {
    AGENT_MODEL_SEED.iter().find(|row| row.0 == id)
}

pub(super) fn known_efforts(id: &str) -> Option<&'static [Effort]> {
    match id {
        "minimax-m4" => Some(ALL),
        "kimi-k3.1-pro" => Some(THREE),
        "deepseek-v4-flash" => Some(HIGH_PAIR),
        _ => seed(id)
            .map(|row| row.3)
            .filter(|options| !options.is_empty()),
    }
}

/// Read the newest matching product snapshot, never account or session files.
pub(super) fn product_models(dir: &Path, global: bool) -> Vec<Value> {
    let Ok(files) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut candidates = files
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.starts_with("acc-product-config-v3-") || !name.ends_with(".json") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            (meta.is_file() && meta.len() <= 4 * 1024 * 1024)
                .then_some((meta.modified().ok()?, entry.path()))
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable_by(|a, b| b.cmp(a));
    let host = if global {
        "https://www.workbuddy.ai"
    } else {
        "https://www.workbuddy.cn"
    };
    for (_, path) in candidates {
        let Ok(file) = std::fs::read(path) else {
            continue;
        };
        let Ok(mut config) = serde_json::from_slice::<Value>(&file) else {
            continue;
        };
        if config["productName"] != "WorkBuddy" || config["endpoint"] != host {
            continue;
        }
        if let Value::Array(rows) = config["models"].take() {
            if !rows.is_empty() {
                return rows;
            }
        }
    }
    Vec::new()
}

fn positive(n: &Value) -> Option<i64> {
    n.as_i64().filter(|v| *v > 0)
}

fn context(row: &Value) -> Option<i64> {
    positive(&row["maxInputTokens"]).or_else(|| {
        let window = &row["contextWindow"];
        window["supportedLengths"]
            .as_array()?
            .iter()
            .filter_map(positive)
            .max()
    })
}

fn efforts(row: &Value) -> Option<Vec<Effort>> {
    if row["supportsReasoning"] == false {
        return Some(Vec::new());
    }
    let reasoning = &row["reasoning"];
    let mut levels: Vec<_> = reasoning["supportedEfforts"]
        .as_array()?
        .iter()
        .filter_map(|v| Effort::parse(v.as_str()?))
        .collect();
    if reasoning["canDisableThinking"] == true && !levels.contains(&Effort::None) {
        levels.insert(0, Effort::None);
    }
    Some(levels)
}

fn auxiliary(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.starts_with("codewise-")
        || lower.starts_with("completion-")
        || lower.contains("-video")
        || lower.starts_with("hunyuan-image")
}

fn multiplier_value(value: &Value) -> Option<f64> {
    let raw = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => {
            let trimmed = text
                .trim()
                .trim_start_matches(|ch: char| matches!(ch, 'x' | 'X' | '×' | '*'))
                .trim_end_matches(|ch: char| matches!(ch, 'x' | 'X' | '×'))
                .trim();
            if trimmed.is_empty() {
                return None;
            }
            trimmed.parse::<f64>().ok()?
        }
        _ => return None,
    };
    (raw.is_finite() && raw >= 0.0).then_some(raw)
}

fn credit_multiplier(row: &Value) -> Option<f64> {
    row.get("credits").and_then(multiplier_value)
}

fn by_id(rows: &[Value]) -> HashMap<&str, &Value> {
    let mut map = HashMap::new();
    for row in rows {
        if let Some(id) = row["id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            map.entry(id).or_insert(row);
        }
    }
    map
}

/// The public helper lists all non-auxiliary upstream IDs without local seeds.
pub fn models_from_config(payload: &Value) -> Vec<ModelInfo> {
    assemble(payload, &[], false, false).unwrap_or_default()
}

pub(super) fn checked_catalog(
    payload: &Value,
    snapshot: &[Value],
    global: bool,
) -> Result<Vec<ModelInfo>, WorkBuddyError> {
    assemble(payload, snapshot, true, !global)
}

fn assemble(
    payload: &Value,
    snapshot: &[Value],
    chat: bool,
    cn: bool,
) -> Result<Vec<ModelInfo>, WorkBuddyError> {
    let data = payload.get("data").unwrap_or(payload);
    let list = data
        .get("models")
        .or_else(|| payload.get("models"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let remote = by_id(list);
    let local = by_id(snapshot);
    let mut ids = BTreeSet::new();
    for (&id, row) in &remote {
        if !chat || row["supportsToolCall"] == true {
            ids.insert(id);
        }
    }
    for agent in data["agents"].as_array().into_iter().flatten() {
        for model in agent["models"].as_array().into_iter().flatten() {
            if let Some(id) = model.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                ids.insert(id);
            }
        }
    }
    ids.retain(|id| !auxiliary(id));
    if ids.is_empty() {
        return Err(WorkBuddyError::Catalog(
            "上游没有返回可用模型目录，请检查账号状态。".into(),
        ));
    }
    if chat {
        ids.extend(AGENT_MODEL_SEED.iter().map(|row| row.0));
    }
    Ok(ids
        .into_iter()
        .map(|id| {
            let row = remote.get(id).copied().unwrap_or(&Value::Null);
            let product = local.get(id).copied().unwrap_or(&Value::Null);
            let reference = if cn { seed(id) } else { None };
            let (context, context_source) = if let Some(max) = context(row) {
                (Some(max), "catalog")
            } else if let Some(max) = context(product) {
                (Some(max), "workbuddy")
            } else {
                (reference.map(|r| r.1), "reference")
            };
            let max_output = positive(&row["maxOutputTokens"])
                .or_else(|| positive(&product["maxOutputTokens"]))
                .or_else(|| reference.map(|r| r.2));
            let display = [row, product]
                .iter()
                .find_map(|r| {
                    r["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                })
                .unwrap_or(id);
            let efforts = efforts(row).or_else(|| efforts(product)).or_else(|| {
                if cn {
                    known_efforts(id).map(|values| values.to_vec())
                } else {
                    None
                }
            });
            ModelInfo {
                config_name: id.into(),
                display: display.into(),
                wire: id.into(),
                context,
                max_output,
                context_source,
                efforts,
                credit_multiplier: credit_multiplier(row).or_else(|| credit_multiplier(product)),
                allowed_identities: Vec::new(),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn snapshot_fills_only_missing_fields_for_matching_models_and_region() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("product-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("acc-product-config-v3-test.json");
        let product = json!({
            "productName":"WorkBuddy","endpoint":"https://www.workbuddy.cn",
            "models":[
                {"id":"glm-5.4","credits":"x0.69","maxInputTokens":800000,"maxOutputTokens":32768,
                 "reasoning":{"canDisableThinking":true,"supportedEfforts":["low","high","max"]}},
                {"id":"future","credits":"x0.00","contextWindow":{"defaultLength":300000,"supportedLengths":[300000,960000]}},
                {"id":"local-only","maxInputTokens":1000000}
            ]
        });
        std::fs::write(&file, product.to_string()).unwrap();
        let local = product_models(&dir, false);
        let other_region = product_models(&dir, true);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
        let payload = json!({"data":{
            "models":[{"id":"glm-5.4","maxInputTokens":0,"maxOutputTokens":8192,"supportsToolCall":true}],
            "agents":[{"models":["future"]}]
        }});
        let rows = checked_catalog(&payload, &local, false).unwrap();
        assert!(other_region.is_empty());
        assert!(rows.iter().all(|m| m.config_name != "local-only"));
        let glm = rows.iter().find(|m| m.config_name == "glm-5.4").unwrap();
        assert_eq!(glm.context, Some(800_000));
        assert_eq!(glm.context_source, "workbuddy");
        assert_eq!(glm.max_output, Some(8192));
        assert_eq!(glm.efforts.as_deref(), Some(SWITCHABLE));
        assert_eq!(glm.credit_multiplier, Some(0.69));
        assert_eq!(
            rows.iter()
                .find(|m| m.config_name == "future")
                .unwrap()
                .context,
            Some(960_000)
        );
        assert_eq!(
            rows.iter()
                .find(|m| m.config_name == "future")
                .unwrap()
                .credit_multiplier,
            Some(0.0)
        );
        let other = checked_catalog(&payload, &other_region, true).unwrap();
        assert!(other.iter().all(|m| m.context.is_none()));
        assert!(checked_catalog(&json!({"error":"login"}), &local, false).is_err());
    }

    #[test]
    fn credit_multipliers_accept_official_string_and_numeric_forms() {
        assert_eq!(credit_multiplier(&json!({"credits":"x0.15"})), Some(0.15));
        assert_eq!(credit_multiplier(&json!({"credits":"0.5x"})), Some(0.5));
        assert_eq!(credit_multiplier(&json!({"credits":2})), Some(2.0));
        assert_eq!(credit_multiplier(&json!({"credits":"x0.00"})), Some(0.0));
        assert_eq!(credit_multiplier(&json!({"credits":""})), None);
        assert_eq!(credit_multiplier(&json!({"credits":"x-1"})), None);
        assert_eq!(credit_multiplier(&json!({})), None);
    }
}
