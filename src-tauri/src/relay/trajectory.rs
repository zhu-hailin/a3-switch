//! Turn-aware trajectory projection over the locally stored relay history.
//!
//! The desktop client renders this as a DeepSeek-Harness-style ledger and
//! timeline. Records stay compact here; full request details remain available
//! through `interaction_detail`.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use super::history::{Detail, History};

const PREVIEW_CHARS: usize = 260;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryCell {
    pub index: u32,
    /// `user`, `context`, `message` or `tool`.
    pub kind: &'static str,
    /// Single-line preview text shown in the ledger.
    pub text: String,
    /// Tool name for `tool` records.
    pub title: Option<String>,
    pub call_id: Option<String>,
    pub request: u64,
    /// Index inside the originating request's `parts`.
    pub part: Option<usize>,
    pub result_request: Option<u64>,
    pub result_part: Option<usize>,
    pub started_at: i64,
    pub duration_ms: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub exact: bool,
    pub first_ms: Option<u64>,
    pub thought_ms: Option<u64>,
    pub is_error: bool,
    pub running: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryTurn {
    pub turn: u32,
    pub started_at: i64,
    pub cells: Vec<TrajectoryCell>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryView {
    pub provider: String,
    pub total_requests: usize,
    pub total_cells: usize,
    pub turns: Vec<TrajectoryTurn>,
}

struct ResultHit<'a> {
    request: u64,
    part: usize,
    request_started: i64,
    at: u64,
    failed: bool,
    text: &'a str,
}

/// Collapse whitespace and clip a preview to `max` characters.
fn preview(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            if count >= max {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }
    if truncated {
        out.push('…');
    }
    out
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(preview(trimmed, PREVIEW_CHARS))
    }
}

fn push_cell(turn: &mut TrajectoryTurn, index: &mut u32, cell: TrajectoryCell) {
    if turn.cells.is_empty() {
        turn.started_at = cell.started_at;
    }
    turn.cells.push(TrajectoryCell { index: *index, ..cell });
    *index += 1;
}

fn message_cell(detail: &Detail) -> TrajectoryCell {
    let row = &detail.row;
    let mut message_text = String::new();
    for part in detail.parts.iter().filter(|part| part.kind == "text") {
        let trimmed = part.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !message_text.is_empty() {
            message_text.push('\n');
        }
        message_text.push_str(trimmed);
    }
    let has_calls = detail.parts.iter().any(|part| part.kind == "call");
    let running = !row.done && row.error.is_none();
    let error = row
        .error
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let text = if !message_text.is_empty() {
        preview(&message_text, PREVIEW_CHARS)
    } else if let Some(error) = error {
        preview(error, PREVIEW_CHARS)
    } else if running {
        String::new()
    } else if has_calls {
        "仅调用工具".to_string()
    } else {
        "（无输出）".to_string()
    };
    TrajectoryCell {
        index: 0,
        kind: "message",
        text,
        title: None,
        call_id: None,
        request: row.id,
        part: None,
        result_request: None,
        result_part: None,
        started_at: row.started,
        duration_ms: if row.done { Some(row.elapsed) } else { None },
        input_tokens: detail.input,
        output_tokens: if row.done { Some(row.tokens) } else { None },
        exact: row.exact,
        first_ms: detail.first,
        thought_ms: if detail.thinking.is_some() {
            Some(detail.thought_ms)
        } else {
            None
        },
        is_error: error.is_some(),
        running,
    }
}

fn derive(provider: &str, details: &[&Detail]) -> TrajectoryView {
    let mut results: HashMap<&str, Vec<ResultHit<'_>>> = HashMap::new();
    let mut known_calls: HashSet<&str> = HashSet::new();
    for detail in details {
        for (part_index, part) in detail.parts.iter().enumerate() {
            if part.kind == "result" && !part.id.is_empty() {
                results
                    .entry(part.id.as_str())
                    .or_default()
                    .push(ResultHit {
                        request: detail.row.id,
                        part: part_index,
                        request_started: detail.row.started,
                        at: part.at,
                        failed: part.failed,
                        text: part.text.as_str(),
                    });
            } else if part.kind == "call" && !part.id.is_empty() {
                known_calls.insert(part.id.as_str());
            }
        }
    }

    let mut turns: Vec<TrajectoryTurn> = Vec::new();
    let mut index = 1u32;
    let mut previous_model: Option<String> = None;

    for detail in details {
        let row = &detail.row;
        let has_input = detail.parts.iter().any(|part| part.kind == "input");
        let has_result = detail.parts.iter().any(|part| part.kind == "result");
        let starts_turn = turns.is_empty() || (has_input && !has_result);
        if starts_turn {
            let turn = turns.len() as u32 + 1;
            turns.push(TrajectoryTurn {
                turn,
                started_at: row.started,
                cells: Vec::new(),
            });
        }
        let turn = turns.last_mut().expect("trajectory always has a turn");

        // User input and any orphaned tool results arrive in part order.
        for (part_index, part) in detail.parts.iter().enumerate() {
            if part.kind == "input" {
                let text = non_empty(&part.text).unwrap_or_else(|| "（空消息）".to_string());
                push_cell(
                    turn,
                    &mut index,
                    TrajectoryCell {
                        index: 0,
                        kind: "user",
                        text,
                        title: None,
                        call_id: None,
                        request: row.id,
                        part: Some(part_index),
                        result_request: None,
                        result_part: None,
                        started_at: row.started + part.at as i64,
                        duration_ms: None,
                        input_tokens: None,
                        output_tokens: None,
                        exact: false,
                        first_ms: None,
                        thought_ms: None,
                        is_error: false,
                        running: false,
                    },
                );
            } else if part.kind == "result" {
                let linked = !part.id.is_empty() && known_calls.contains(part.id.as_str());
                if linked {
                    continue;
                }
                let text = non_empty(&part.text).unwrap_or_else(|| "（无输出）".to_string());
                push_cell(
                    turn,
                    &mut index,
                    TrajectoryCell {
                        index: 0,
                        kind: "tool",
                        text,
                        title: Some("工具结果".to_string()),
                        call_id: if part.id.is_empty() {
                            None
                        } else {
                            Some(part.id.clone())
                        },
                        request: row.id,
                        part: None,
                        result_request: Some(row.id),
                        result_part: Some(part_index),
                        started_at: row.started + part.at as i64,
                        duration_ms: None,
                        input_tokens: None,
                        output_tokens: None,
                        exact: false,
                        first_ms: None,
                        thought_ms: None,
                        is_error: part.failed,
                        running: false,
                    },
                );
            }
        }

        if let Some(previous) = previous_model.as_deref() {
            if !row.model.trim().is_empty() && previous != row.model {
                push_cell(
                    turn,
                    &mut index,
                    TrajectoryCell {
                        index: 0,
                        kind: "context",
                        text: format!("模型切换：{previous} → {}", row.model),
                        title: None,
                        call_id: None,
                        request: row.id,
                        part: None,
                        result_request: None,
                        result_part: None,
                        started_at: row.started,
                        duration_ms: None,
                        input_tokens: None,
                        output_tokens: None,
                        exact: false,
                        first_ms: None,
                        thought_ms: None,
                        is_error: false,
                        running: false,
                    },
                );
            }
        }
        previous_model = Some(row.model.clone());

        push_cell(turn, &mut index, message_cell(detail));

        for (part_index, part) in detail
            .parts
            .iter()
            .enumerate()
            .filter(|(_, part)| part.kind == "call")
        {
            let name = if part.name.trim().is_empty() {
                "未知工具".to_string()
            } else {
                preview(&part.name, 80)
            };
            let args = preview(&part.text, 190);
            let started_at = row.started + part.at as i64;
            let hit = if part.id.is_empty() {
                None
            } else {
                results.get(part.id.as_str()).and_then(|hits| {
                    hits.iter()
                        .find(|hit| hit.request > row.id)
                        .or_else(|| hits.iter().find(|hit| hit.request_started > row.started))
                })
            };
            let (text, duration_ms, result_request, result_part, is_error, running) =
                if let Some(hit) = hit {
                    let result_text =
                        non_empty(hit.text).unwrap_or_else(|| "（无输出）".to_string());
                    let result_preview: String = result_text.chars().take(140).collect();
                    let combined = if args.is_empty() {
                        format!("→ {result_preview}")
                    } else {
                        format!("{args} → {result_preview}")
                    };
                    let result_at = hit.request_started + hit.at as i64;
                    let duration = (result_at - started_at).max(0) as u64;
                    (
                        combined,
                        Some(duration),
                        Some(hit.request),
                        Some(hit.part),
                        hit.failed,
                        false,
                    )
                } else {
                    (args.clone(), None, None, None, false, true)
                };
            push_cell(
                turn,
                &mut index,
                TrajectoryCell {
                    index: 0,
                    kind: "tool",
                    text,
                    title: Some(name),
                    call_id: if part.id.is_empty() {
                        None
                    } else {
                        Some(part.id.clone())
                    },
                    request: row.id,
                    part: Some(part_index),
                    result_request,
                    result_part,
                    started_at,
                    duration_ms,
                    input_tokens: None,
                    output_tokens: None,
                    exact: false,
                    first_ms: None,
                    thought_ms: None,
                    is_error,
                    running,
                },
            );
        }
    }

    let total_cells = turns.iter().map(|turn| turn.cells.len()).sum();
    TrajectoryView {
        provider: provider.to_string(),
        total_requests: details.len(),
        total_cells,
        turns,
    }
}

/// Build the compact trajectory view for one provider.
pub fn build(history: &History, provider: &str) -> TrajectoryView {
    history.with_details(provider, |details| derive(provider, details))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::convert::ToolFragment;
    use crate::relay::history::Trace;
    use serde_json::json;

    #[test]
    fn trajectory_groups_turns_and_links_tool_results() {
        let h = History::default();
        let mut first = Trace::new(1, "trae", "m1", "cc");
        first.request(
            &json!({"messages":[{"role":"user","content":"hello"}]}),
            10,
            "m1",
            true,
        );
        first.tool(&ToolFragment {
            id: "c1".into(),
            name: "Read".into(),
            index: 0,
            arguments: "{}".into(),
        });
        first.finish(None, Some(5));
        h.publish(&first);

        let mut second = Trace::new(2, "trae", "m1", "cc");
        second.request(
            &json!({"messages":[{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"c1","content":"done"},
                {"type":"text","text":"continue"}
            ]}]}),
            10,
            "m1",
            true,
        );
        second.text("ok");
        second.finish(None, Some(2));
        h.publish(&second);

        let mut third = Trace::new(3, "trae", "m2", "cc");
        third.request(
            &json!({"messages":[{"role":"user","content":"next"}]}),
            10,
            "m2",
            true,
        );
        third.finish(None, Some(1));
        h.publish(&third);

        let view = build(&h, "trae");
        assert_eq!(view.turns.len(), 2);
        assert_eq!(view.turns[0].cells[0].kind, "user");
        assert!(view.turns[0].cells.iter().any(|cell| {
            cell.kind == "tool"
                && cell.call_id.as_deref() == Some("c1")
                && cell.result_request == Some(2)
        }));
        assert!(view.turns[1]
            .cells
            .iter()
            .any(|cell| cell.kind == "context" && cell.text.contains("模型切换")));
    }
}
