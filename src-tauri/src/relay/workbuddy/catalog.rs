//! WorkBuddy catalog parsing.
//!
//! The account's live personal-model directory (`/v2/enterprises/personal/models`)
//! is the source of every advertised model and its current credit multiplier.
//! The legacy `/v3/config` catalog and the desktop product snapshot remain as
//! fallbacks for installs or accounts where that directory is unavailable.

use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, TimeZone, Utc};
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
            // Official forms include "x0.15", "0.5x", "x0.29 credits" and
            // promotion discounts such as "0x".
            let token = text
                .trim()
                .trim_start_matches(|ch: char| matches!(ch, 'x' | 'X' | '×' | '*'))
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches(|ch: char| matches!(ch, 'x' | 'X' | '×'));
            if token.is_empty() {
                return None;
            }
            token.parse::<f64>().ok()?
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

/// Result of reading one live personal-model directory payload.
#[derive(Clone, Debug)]
pub(super) struct LiveCatalog {
    pub models: Vec<ModelInfo>,
    /// First future instant at which a promotion starts or ends. The payload
    /// does not change at that instant but the effective multipliers do, so a
    /// cache built now must expire no later than this.
    pub next_change: Option<DateTime<Utc>>,
}

/// Switches a chat request can carry that change which `fieldOverrides` apply.
/// A3 never continues past the free quota and never forces paid quota, so the
/// defaults below describe every request the relay sends.
#[derive(Clone, Copy, Debug, Default)]
struct RequestContext {
    quota_continue: bool,
}

/// Promotion schedules and `date_range` matchers only carry Beijing dates or
/// an explicit `+08:00` offset; promotions are a CN feature.
fn cn_timezone() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("UTC+8 is a valid fixed offset")
}

fn instant(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let text = value?.as_str()?.trim();
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

/// `date_range` names whole days: `start` is inclusive from 00:00 and `end`
/// is inclusive through the end of that day.
fn date_range(spec: &Value, tz: FixedOffset) -> Option<[DateTime<Utc>; 2]> {
    let day_start = |text: &str| -> Option<DateTime<Utc>> {
        let date = chrono::NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok()?;
        tz.from_local_datetime(&date.and_hms_opt(0, 0, 0)?)
            .single()
            .map(|local| local.with_timezone(&Utc))
    };
    let from = day_start(spec.get("start")?.as_str()?)?;
    let until = day_start(spec.get("end")?.as_str()?)? + ChronoDuration::days(1);
    Some([from, until])
}

/// One matcher object is a conjunction of its keys. An unknown key cannot be
/// proven true, so the matcher does not match.
fn matcher_matches(
    matcher: &Value,
    now: DateTime<Utc>,
    tz: FixedOffset,
    context: &RequestContext,
) -> bool {
    let Some(map) = matcher.as_object() else {
        return false;
    };
    map.iter().all(|(key, value)| match key.as_str() {
        "quota_continue" => value.as_bool() == Some(context.quota_continue),
        // `limit_authorized: false` is the state A3 runs in: no paid-quota
        // limit override was granted for this request.
        "limit_authorized" => value.as_bool() == Some(false),
        "date_range" => date_range(value, tz).is_some_and(|[from, until]| now >= from && now < until),
        _ => false,
    })
}

/// The matcher array is a conjunction; an absent or empty list always holds.
fn matchers_match(
    matchers: Option<&Value>,
    now: DateTime<Utc>,
    tz: FixedOffset,
    context: &RequestContext,
) -> bool {
    match matchers {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => items
            .iter()
            .all(|matcher| matcher_matches(matcher, now, tz, context)),
        Some(_) => false,
    }
}

/// Override entries carry an ordered list of rules; the first rule whose
/// matchers hold replaces the row's published credits.
fn overridden_credits(row: &Value, base: Option<f64>, now: DateTime<Utc>) -> Option<f64> {
    let Some(entries) = row
        .pointer("/fieldOverrides/credits")
        .and_then(Value::as_array)
    else {
        return base;
    };
    let context = RequestContext::default();
    for entry in entries {
        if matchers_match(entry.get("matchers"), now, cn_timezone(), &context) {
            if let Some(value) = entry.get("value").and_then(multiplier_value) {
                return Some(value);
            }
        }
    }
    base
}

/// A promotion applies only while enabled, inside its schedule and with every
/// matcher satisfied. Its discount then rewrites the row's multiplier.
fn promotion_active(promo: &Value, now: DateTime<Utc>) -> bool {
    if promo.get("enabled").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    let schedule = promo.get("schedule").cloned().unwrap_or(Value::Null);
    if let Some(from) = instant(schedule.get("validFrom")) {
        if now < from {
            return false;
        }
    }
    if let Some(until) = instant(schedule.get("validUntil")) {
        if now >= until {
            return false;
        }
    }
    matchers_match(
        promo.get("matchers"),
        now,
        cn_timezone(),
        &RequestContext::default(),
    )
}

fn apply_discount(base: Option<f64>, discount: &Value) -> Option<f64> {
    let discounted = discount.get("discountedCredits").and_then(multiplier_value);
    let mode = discount
        .get("displayMode")
        .and_then(Value::as_str)
        .unwrap_or("");
    if mode.eq_ignore_ascii_case("replace") {
        if let Some(value) = discounted {
            return Some(value);
        }
    }
    let factor = discount
        .get("factor")
        .and_then(Value::as_f64)
        .filter(|factor| factor.is_finite() && *factor >= 0.0);
    match (base, factor) {
        (Some(base), Some(factor)) => Some(base * factor),
        (None, _) => discounted,
        (Some(base), None) => Some(discounted.unwrap_or(base)),
    }
}

/// Effective multiplier for one row at `now`: published credits, then any
/// matching `fieldOverrides` rule, then the highest-priority active promotion
/// that names the row.
fn effective_credit_multiplier(
    id: &str,
    row: &Value,
    promotions: &[Value],
    now: DateTime<Utc>,
) -> Option<f64> {
    let base = overridden_credits(row, credit_multiplier(row), now);
    let mut chosen: Option<(i64, &Value)> = None;
    for promo in promotions {
        if !promotion_active(promo, now) {
            continue;
        }
        let covers = promo
            .get("modelIds")
            .and_then(Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .any(|model| model.trim().eq_ignore_ascii_case(id))
            });
        if !covers {
            continue;
        }
        let Some(discount) = promo.get("discount").filter(|value| value.is_object()) else {
            continue;
        };
        let priority = promo.get("priority").and_then(Value::as_i64).unwrap_or(0);
        if chosen.map_or(true, |(best, _)| priority > best) {
            chosen = Some((priority, discount));
        }
    }
    match chosen {
        Some((_, discount)) => apply_discount(base, discount),
        None => base,
    }
}

/// Both schedule timestamps and whole-day conditions can change a rate.
fn next_promotion_change(
    promotions: &[Value],
    models: &[Value],
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let enabled = promotions.iter().filter(|p| p["enabled"] == true);
    let schedules = enabled.clone().flat_map(|promo| {
        let schedule = &promo["schedule"];
        [instant(schedule.get("validFrom")), instant(schedule.get("validUntil"))]
    }).flatten();
    let overrides = models.iter()
        .filter_map(|row| row.pointer("/fieldOverrides/credits")?.as_array())
        .flatten();
    let dates = enabled.chain(overrides)
        .filter_map(|rule| rule["matchers"].as_array())
        .flatten()
        .filter_map(|matcher| date_range(&matcher["date_range"], cn_timezone()))
        .flatten();
    schedules.chain(dates).filter(|at| *at > now).min()
}

/// Parse the account's live personal-model directory. The endpoint reports
/// failures as HTTP 200 with a non-zero `code` and no usable `data`.
pub(super) fn checked_live_catalog(
    payload: &Value,
    now: DateTime<Utc>,
    cn: bool,
) -> Result<LiveCatalog, WorkBuddyError> {
    if let Some(code) = payload.get("code").and_then(Value::as_i64) {
        if code != 0 {
            return Err(WorkBuddyError::Catalog(format!(
                "上游返回错误码 {code}。"
            )));
        }
    }
    let data = payload
        .get("data")
        .filter(|data| data.is_object())
        .unwrap_or(payload);
    let list = data
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let promotions: Vec<Value> = data
        .get("modelPromotions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut rows: HashMap<&str, &Value> = HashMap::new();
    let mut ids = BTreeSet::new();
    for row in list {
        let Some(id) = row
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if row.get("supportsToolCall").and_then(Value::as_bool) != Some(true) || auxiliary(id) {
            continue;
        }
        ids.insert(id.to_string());
        rows.entry(id).or_insert(row);
    }
    if ids.is_empty() {
        return Err(WorkBuddyError::Catalog(
            "上游没有返回可用模型目录，请检查账号状态。".into(),
        ));
    }
    let models = ids
        .into_iter()
        .map(|id| {
            let row = rows.get(id.as_str()).copied().unwrap_or(&Value::Null);
            let display = row["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&id);
            ModelInfo {
                config_name: id.clone(),
                display: display.into(),
                wire: id.clone(),
                context: context(row),
                max_output: positive(&row["maxOutputTokens"]),
                context_source: "catalog",
                efforts: efforts(row).or_else(|| {
                    if cn {
                        known_efforts(&id).map(|values| values.to_vec())
                    } else {
                        None
                    }
                }),
                credit_multiplier: effective_credit_multiplier(&id, row, &promotions, now),
                allowed_identities: Vec::new(),
            }
        })
        .collect();
    Ok(LiveCatalog {
        models,
        next_change: next_promotion_change(&promotions, list, now),
    })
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
    // Seed rows only supply metadata (limits, effort levels) for IDs the
    // upstream actually returned; they never add models on their own.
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
        assert_eq!(credit_multiplier(&json!({"credits":"x0.29 credits"})), Some(0.29));
        assert_eq!(credit_multiplier(&json!({"credits":"0x"})), Some(0.0));
    }

    fn live_payload() -> Value {
        json!({"code":0,"msg":"ok","data":{
            "models":[
                {"id":"freebie","name":"Freebie","supportsToolCall":true,"credits":"x0.00",
                 "fieldOverrides":{"credits":[{"matchers":[{"quota_continue":true}],"value":"x0.11"}]},
                 "maxInputTokens":1000000,"maxOutputTokens":128000,
                 "reasoning":{"canDisableThinking":true,"defaultEffort":"high","supportedEfforts":["low","high","max"]}},
                {"id":"freebie-paid","name":"Freebie Paid","supportsToolCall":true,"credits":"x0.11",
                 "reasoning":{"supportedEfforts":["low","high","max"]}},
                {"id":"steady","name":"Steady","supportsToolCall":true,"credits":"x0.29 credits",
                 "reasoning":{"supportedEfforts":["high"]}},
                {"id":"night","name":"Night","supportsToolCall":true,"credits":"x0.79 credits"},
                {"id":"no-tools","name":"No Tools","supportsToolCall":false,"credits":"x0.01"},
                {"id":"kling-video-v3","name":"Video"},
                {"id":"auto","name":"Auto","supportsToolCall":true,"supportsReasoning":true}
            ],
            "modelPromotions":[
                {"id":"freebie-free","enabled":true,"kind":"discount","modelIds":["freebie"],"priority":200,
                 "discount":{"discountedCredits":"0x","displayMode":"replace","factor":0},
                 "schedule":{"timezone":"Asia/Shanghai","validFrom":"2026-12-31T08:00:00+08:00","validUntil":"2027-01-15T00:00:00+08:00"},
                 "matchers":[{"date_range":{"end":"2027-01-14","start":"2026-12-31"}},{"limit_authorized":false}]},
                {"id":"night-off","enabled":true,"kind":"discount","modelIds":["night"],"priority":50,
                 "discount":{"factor":0.5},
                 "schedule":{"validFrom":"2026-12-01T00:00:00+08:00","validUntil":"2027-02-01T00:00:00+08:00"},
                 "matchers":[{"limit_authorized":false}]},
                {"id":"disabled-promo","enabled":false,"kind":"discount","modelIds":["steady"],
                 "discount":{"discountedCredits":"0x","displayMode":"replace","factor":0},
                 "schedule":{"validFrom":"2026-01-01T00:00:00+08:00","validUntil":"2028-01-01T00:00:00+08:00"}}
            ]
        }})
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    fn multiplier(rows: &[ModelInfo], id: &str) -> Option<f64> {
        rows.iter().find(|row| row.config_name == id).unwrap().credit_multiplier
    }

    #[test]
    fn live_catalog_reads_credits_overrides_and_running_promotions() {
        let now = at("2026-12-31T08:00:00+08:00");
        let live = checked_live_catalog(&live_payload(), now, true).unwrap();
        let ids: Vec<&str> = live.models.iter().map(|m| m.config_name.as_str()).collect();
        assert!(ids.contains(&"freebie") && ids.contains(&"freebie-paid"));
        assert!(!ids.contains(&"no-tools"), "models without tool calls are not chat models");
        assert!(!ids.contains(&"kling-video-v3"), "auxiliary models stay hidden");
        // Running "replace" promotion: 0x wins over both the row and the override.
        assert_eq!(multiplier(&live.models, "freebie"), Some(0.0));
        assert_eq!(multiplier(&live.models, "freebie-paid"), Some(0.11));
        assert_eq!(multiplier(&live.models, "steady"), Some(0.29));
        // Factor discounts apply to the published credits when they are not replace mode.
        assert!((multiplier(&live.models, "night").unwrap() - 0.395).abs() < 1e-9);
        assert_eq!(multiplier(&live.models, "auto"), None);
        let freebie = live.models.iter().find(|m| m.config_name == "freebie").unwrap();
        assert_eq!(freebie.display, "Freebie");
        assert_eq!(freebie.context, Some(1_000_000));
        assert_eq!(freebie.max_output, Some(128_000));
        assert_eq!(freebie.efforts.as_deref(), Some(SWITCHABLE));
        assert_eq!(live.next_change, Some(at("2027-01-15T00:00:00+08:00")));
    }

    #[test]
    fn live_catalog_multiplier_follows_promotion_schedule_and_overrides() {
        // Before 08:00 the replace promotion is not active yet: the row's own
        // published credits apply and the advertised free tier is not there.
        let mut payload = live_payload();
        payload["data"]["models"][0]["fieldOverrides"] = Value::Null;
        payload["data"]["models"][0]["credits"] = json!("x0.11");
        let before = checked_live_catalog(&payload, at("2026-12-31T07:59:59+08:00"), true).unwrap();
        assert_eq!(multiplier(&before.models, "freebie"), Some(0.11));
        assert_eq!(before.next_change, Some(at("2026-12-31T08:00:00+08:00")));
        // At 08:00 the replace promotion starts and the row reads x0.00.
        let running = checked_live_catalog(&live_payload(), at("2026-12-31T08:00:00+08:00"), true).unwrap();
        assert_eq!(multiplier(&running.models, "freebie"), Some(0.0));
        // At the boundary the promotion ends; the next catalog decides again.
        for promo in payload["data"]["modelPromotions"].as_array_mut().unwrap() {
            promo["enabled"] = json!(false);
        }
        let after = checked_live_catalog(&payload, at("2027-01-15T00:00:00+08:00"), true).unwrap();
        assert_eq!(multiplier(&after.models, "freebie"), Some(0.11));
        // Disabled promotions never extend the cache lifetime.
        assert_eq!(after.next_change, None);

        // fieldOverrides only rewrite credits when their matchers hold: the
        // CN free row's quota_continue rule is not hit by A3's plain requests.
        // (A3's override value equals the row's base x0.00 here, so prove the
        // matcher semantics through a rule whose value differs from the base.)
        let row = &live_payload()["data"]["models"][0];
        let now = at("2026-12-31T10:00:00+08:00");
        assert_eq!(overridden_credits(row, Some(0.02), now), Some(0.02));
        let mut rule = row.clone();
        rule["fieldOverrides"]["credits"][0]["matchers"] = json!([]);
        assert_eq!(overridden_credits(&rule, Some(0.02), now), Some(0.11));

        // Global accounts have no CN seed metadata and no override rows.
        let global = checked_live_catalog(
            &json!({"code":0,"data":{"models":[
                {"id":"x","name":"X","supportsToolCall":true,"credits":"x0.15"},
                {"id":"minimax-m4","name":"M","supportsToolCall":true,"credits":"x0.35"}
            ]}}),
            at("2026-12-31T10:00:00+08:00"),
            false,
        )
        .unwrap();
        assert_eq!(multiplier(&global.models, "x"), Some(0.15));
        assert!(global.models.iter().find(|m| m.config_name == "x").unwrap().efforts.is_none());
        assert!(global.models.iter().find(|m| m.config_name == "minimax-m4").unwrap().efforts.is_none());
        let seeded = checked_live_catalog(
            &json!({"code":0,"data":{"models":[
                {"id":"minimax-m4","name":"MiniMax-M4","supportsToolCall":true,"credits":"x0.35"}
            ]}}),
            now,
            true,
        )
        .unwrap();
        assert_eq!(seeded.models[0].efforts.as_deref(), Some(ALL));
    }

    #[test]
    fn rates_expire_at_midnight_for_overrides_and_promotion_matchers() {
        let mut payload = live_payload();
        let day = json!([{"date_range":{"start":"2027-01-02","end":"2027-01-02"}}]);
        payload["data"]["models"][0]["fieldOverrides"]["credits"][0]["matchers"] = day.clone();
        payload["data"]["modelPromotions"][0]["enabled"] = json!(false);
        payload["data"]["modelPromotions"][1]["matchers"] = day;
        let start = at("2027-01-02T00:00:00+08:00");
        let end = at("2027-01-03T00:00:00+08:00");
        let before = checked_live_catalog(&payload, start - ChronoDuration::seconds(1), true).unwrap();
        assert_eq!(before.next_change, Some(start));
        assert_eq!(multiplier(&before.models, "freebie"), Some(0.0));
        let active = checked_live_catalog(&payload, start, true).unwrap();
        assert_eq!(active.next_change, Some(end));
        assert_eq!(multiplier(&active.models, "freebie"), Some(0.11));
        assert_eq!(multiplier(&active.models, "night"), Some(0.395));
        let after = checked_live_catalog(&payload, end, true).unwrap();
        assert_eq!(multiplier(&after.models, "night"), Some(0.79));
        payload["data"]["modelPromotions"] = json!([]);
        assert_eq!(checked_live_catalog(&payload, start, true).unwrap().next_change, Some(end));
    }

    #[test]
    fn live_catalog_rejects_error_envelopes_and_empty_directories() {
        for payload in [
            json!({"code":401,"msg":"token expired","data":null}),
            json!({"code":0,"data":{"models":[]}}),
            json!({"code":0,"data":{"models":[{"id":"codewise-jump","supportsToolCall":true,"credits":"x1"},
                                              {"id":"no-tools","supportsToolCall":false}]}}),
            json!({"error":"denied"}),
        ] {
            assert!(checked_live_catalog(&payload, at("2026-12-31T10:00:00+08:00"), true).is_err());
        }
    }
}
