//! Turn-aware trajectory projection over the locally stored relay history.
//!
//! The desktop client renders this as a DeepSeek-Harness-style ledger and
//! timeline. Records stay compact here; full request details remain available
//! through `interaction_detail`.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use super::history::{Detail, History};

const PREVIEW_CHARS: usize = 260;
/// Default ledger window size in cells. Long histories open on the newest
/// page and load earlier pages on demand, so the client never receives or
/// renders the whole history at once.
const DEFAULT_WINDOW_CELLS: usize = 30;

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
    pub total_turns: usize,
    /// More turns exist before the returned window.
    pub has_older: bool,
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

/// One request often carries several input blocks (a prompt plus client
/// wrappers, or a replayed transcript). They form a single user message, so
/// the ledger shows one cell that previews the first meaningful block.
fn input_text(inputs: &[(usize, &str)]) -> (String, usize) {
    let wrapper = |text: &str| {
        let trimmed = text.trim();
        trimmed.is_empty()
            || matches!(
                trimmed,
                "<transcript>" | "</transcript>" | "[已隐藏]" | "[图片]"
            )
            || (trimmed.starts_with("<tools-used-before-summary>")
                && trimmed.ends_with("</tools-used-before-summary>"))
    };
    let (picked, raw) = inputs
        .iter()
        .find(|(_, text)| !wrapper(text))
        .or_else(|| inputs.first())
        .copied()
        .unwrap_or((0, ""));
    let text = non_empty(raw).unwrap_or_else(|| "（空消息）".to_string());
    if inputs.len() > 1 {
        (format!("{text}（共 {} 段）", inputs.len()), picked)
    } else {
        (text, picked)
    }
}

fn push_cell(turn: &mut TrajectoryTurn, index: &mut u32, cell: TrajectoryCell) {
    if turn.cells.is_empty() {
        turn.started_at = cell.started_at;
    }
    turn.cells.push(TrajectoryCell {
        index: *index,
        ..cell
    });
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
        if detail.queue_since_ms.is_some() {
            detail.queue_position.map_or_else(
                || "上游排队中…".to_string(),
                |pos| format!("上游排队中 · 当前第 {pos} 位"),
            )
        } else {
            String::new()
        }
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

fn derive(
    provider: &str,
    details: &[&Detail],
    before: Option<u32>,
    limit: Option<usize>,
) -> TrajectoryView {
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

    // First pass: turn membership and cell counts only, so the page boundary
    // is known before any preview text is built.
    let mut turn_starts: Vec<usize> = Vec::new();
    let mut turn_counts: Vec<usize> = Vec::new();
    let mut previous_model: Option<&str> = None;
    for (request_index, detail) in details.iter().enumerate() {
        let row = &detail.row;
        let has_input = detail.parts.iter().any(|part| part.kind == "input");
        let has_result = detail.parts.iter().any(|part| part.kind == "result");
        if turn_counts.is_empty() || (has_input && !has_result) {
            turn_starts.push(request_index);
            turn_counts.push(0);
        }
        let mut cells = 1usize; // the assistant message cell
        if has_input {
            cells += 1; // all input blocks of a request merge into one user cell
        }
        for part in &detail.parts {
            match part.kind.as_str() {
                "input" => {}
                "result" if part.id.is_empty() || !known_calls.contains(part.id.as_str()) => {
                    cells += 1
                }
                "call" => cells += 1,
                _ => {}
            }
        }
        if let Some(previous) = previous_model {
            if !row.model.trim().is_empty() && previous != row.model {
                cells += 1;
            }
        }
        previous_model = Some(row.model.as_str());
        *turn_counts.last_mut().expect("a turn exists") += cells;
    }

    let total_cells: usize = turn_counts.iter().sum();
    let total_turns = turn_counts.len();
    let end_turn = match before {
        Some(turn) => {
            let target = (turn as usize).saturating_sub(1).min(total_turns);
            target
        }
        None => total_turns,
    };
    let end_request = turn_starts.get(end_turn).copied().unwrap_or(details.len());
    let budget = limit.unwrap_or(DEFAULT_WINDOW_CELLS).max(1);
    let mut start_turn = end_turn;
    let mut cells = 0usize;
    while start_turn > 0 {
        let next = turn_counts[start_turn - 1];
        // Always keep at least the newest turn of the requested page.
        if cells > 0 && cells + next > budget {
            break;
        }
        cells += next;
        start_turn -= 1;
    }
    let start_request = turn_starts.get(start_turn).copied().unwrap_or(0);
    let has_older = start_turn > 0;

    // Second pass: build cells only for the requests inside the page.
    let mut turns: Vec<TrajectoryTurn> = Vec::with_capacity(end_turn - start_turn);
    let mut index = turn_counts[..start_turn].iter().sum::<usize>() as u32 + 1;
    let mut previous_model: Option<String> = None;
    if start_request > 0 {
        let preceding = &details[start_request - 1];
        previous_model = Some(preceding.row.model.clone());
    }
    for detail in &details[start_request..end_request] {
        let row = &detail.row;
        let has_input = detail.parts.iter().any(|part| part.kind == "input");
        let has_result = detail.parts.iter().any(|part| part.kind == "result");
        let starts_turn = turns.is_empty() || (has_input && !has_result);
        if starts_turn {
            let turn = (start_turn + turns.len() + 1) as u32;
            turns.push(TrajectoryTurn {
                turn,
                started_at: row.started,
                cells: Vec::new(),
            });
        }
        let turn = turns.last_mut().expect("trajectory always has a turn");

        // User input (all blocks merged into one cell) and any orphaned tool
        // results arrive in part order.
        let inputs: Vec<(usize, &str)> = detail
            .parts
            .iter()
            .enumerate()
            .filter(|(_, part)| part.kind == "input")
            .map(|(part_index, part)| (part_index, part.text.as_str()))
            .collect();
        if !inputs.is_empty() {
            let (text, picked) = input_text(&inputs);
            let started_at = row.started + detail.parts[picked].at as i64;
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
                    part: Some(picked),
                    result_request: None,
                    result_part: None,
                    started_at,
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
        for (part_index, part) in detail.parts.iter().enumerate() {
            if part.kind == "result" {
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

    TrajectoryView {
        provider: provider.to_string(),
        total_requests: details.len(),
        total_cells,
        total_turns,
        has_older,
        turns,
    }
}

/// Build one page of the compact trajectory view for a provider.
///
/// `before` is an exclusive upper bound on the turn number: the page covers
/// the turns immediately older than it. Without `before` the page ends at the
/// newest turn. The page holds whole turns up to roughly `limit` cells (always
/// at least one turn).
pub fn build(
    history: &History,
    provider: &str,
    before: Option<u32>,
    limit: Option<usize>,
) -> TrajectoryView {
    history.with_details(provider, |details| derive(provider, details, before, limit))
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

        let view = build(&h, "trae", None, None);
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
        assert_eq!(view.total_turns, 2);
        assert_eq!(view.total_cells, 8);
        assert!(!view.has_older);
    }

    #[test]
    fn pages_walk_older_turns_from_the_tail() {
        let h = History::default();
        for turn in 1..=5u64 {
            for step in 0..2u64 {
                let id = (turn - 1) * 2 + step + 1;
                let mut trace = Trace::new(id, "trae", "m1", "cc");
                trace.request(
                    &json!({"messages":[{"role":"user","content":format!("u{turn}-{step}")}]}),
                    10,
                    "m1",
                    true,
                );
                trace.text("ok");
                trace.finish(None, Some(1));
                h.publish(&trace);
            }
        }
        let newest = build(&h, "trae", None, Some(6));
        assert_eq!(newest.total_turns, 10);
        assert_eq!(newest.turns.len(), 3);
        assert_eq!(newest.turns.last().unwrap().turn, 10);
        assert!(newest.has_older);

        let mut collected = newest.turns.clone();
        let mut cursor = newest.turns[0].turn;
        let mut guard = 0;
        loop {
            let page = build(&h, "trae", Some(cursor), Some(6));
            guard += 1;
            assert!(guard < 20, "pagination did not terminate");
            if page.turns.is_empty() {
                assert!(!page.has_older);
                break;
            }
            assert!(page.turns.last().unwrap().turn < cursor);
            cursor = page.turns[0].turn;
            collected.splice(
                0..0,
                page.turns
                    .into_iter()
                    .filter(|t| t.turn < newest.turns[0].turn),
            );
            if !page.has_older {
                break;
            }
        }
        let numbered: Vec<u32> = collected.iter().map(|turn| turn.turn).collect();
        assert_eq!(numbered, (1..=10).collect::<Vec<_>>());
        assert!(collected.iter().all(|turn| turn.cells.len() == 2));
    }

    #[test]
    fn default_page_holds_thirty_cells_and_walks_older() {
        let h = History::default();
        for turn in 1..=20u64 {
            let mut trace = Trace::new(turn, "trae", "m1", "cc");
            trace.request(
                &json!({"messages":[{"role":"user","content":format!("u{turn}")}]}),
                10,
                "m1",
                true,
            );
            trace.text("ok");
            trace.finish(None, Some(1));
            h.publish(&trace);
        }
        let newest = build(&h, "trae", None, None);
        assert_eq!(newest.total_turns, 20);
        assert_eq!(newest.turns.len(), 15);
        let loaded_cells: usize = newest.turns.iter().map(|turn| turn.cells.len()).sum();
        assert_eq!(loaded_cells, 30);
        assert_eq!(newest.turns.first().unwrap().turn, 6);
        assert_eq!(newest.turns.last().unwrap().turn, 20);
        assert!(newest.has_older);

        let older = build(&h, "trae", Some(6), None);
        assert_eq!(older.turns.len(), 5);
        assert_eq!(older.turns.first().unwrap().turn, 1);
        assert_eq!(older.turns.last().unwrap().turn, 5);
        assert!(!older.has_older);
    }

    #[test]
    fn multiple_input_blocks_merge_into_one_user_cell() {
        let h = History::default();
        let mut big = Trace::new(1, "trae", "m1", "cc");
        big.request(
            &json!({"messages":[{"role":"user","content":[
                {"type":"text","text":"<transcript>"},
                {"type":"text","text":"a"},{"type":"text","text":"b"},
                {"type":"text","text":"c"},{"type":"text","text":"d"},
                {"type":"text","text":"e"},{"type":"text","text":"</transcript>"}
            ]}]}),
            10,
            "m1",
            true,
        );
        big.finish(None, Some(1));
        h.publish(&big);
        let page = build(&h, "trae", None, Some(2));
        let cells = &page.turns[0].cells;
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0].kind, "user");
        assert!(cells[0].text.starts_with('a'));
        assert!(cells[0].text.contains("共 7 段"));
        assert_eq!(page.total_cells, 2);
    }

    #[test]
    fn oversized_turn_is_kept_whole_even_when_it_exceeds_the_limit() {
        let h = History::default();
        let mut big = Trace::new(1, "trae", "m1", "cc");
        let input: Vec<_> = (0..5)
            .map(|i| json!({"type":"text","text":format!("x{i}")}))
            .collect();
        big.request(
            &json!({"messages":[{"role":"user","content":input}]}),
            10,
            "m1",
            true,
        );
        // Many separate calls make the turn exceed the page limit on its own.
        for index in 0..4u32 {
            big.tool(&ToolFragment {
                id: format!("c{index}"),
                name: "Read".into(),
                index,
                arguments: "{}".into(),
            });
        }
        big.finish(None, Some(1));
        h.publish(&big);
        let mut second = Trace::new(2, "trae", "m1", "cc");
        second.request(
            &json!({"messages":[{"role":"user","content":"next"}]}),
            10,
            "m1",
            true,
        );
        second.finish(None, Some(1));
        h.publish(&second);
        let page = build(&h, "trae", None, Some(2));
        assert_eq!(page.turns.len(), 1);
        assert_eq!(page.turns[0].turn, 2);
        assert_eq!(page.turns[0].cells.len(), 2);
        assert!(page.has_older);
        let older = build(&h, "trae", Some(2), Some(2));
        assert_eq!(older.turns.len(), 1);
        assert_eq!(older.turns[0].cells.len(), 6);
        assert!(!older.has_older);
    }

    #[test]
    fn running_queue_notice_is_shown_and_cleared_by_model_text() {
        use crate::relay::gateway::QueueEvent;
        let h = History::default();
        let mut trace = Trace::new(1, "trae", "kimi", "cc");
        trace.request(
            &json!({"messages":[{"role":"user","content":"hi"}]}),
            10,
            "kimi",
            true,
        );
        trace.headers(100, std::time::Instant::now());
        trace.queue(QueueEvent::Update(Some(150)));
        assert_eq!(trace.row.phase, "上游排队");
        h.publish(&trace);

        let view = build(&h, "trae", None, None);
        let cell = view.turns[0]
            .cells
            .iter()
            .find(|c| c.kind == "message")
            .expect("assistant cell");
        assert!(cell.running);
        assert!(!cell.is_error);
        assert!(cell.text.contains("150") && cell.text.contains("排队"));

        trace.text("OK");
        h.publish(&trace);
        let view = build(&h, "trae", None, None);
        let cell = view.turns[0]
            .cells
            .iter()
            .find(|c| c.kind == "message")
            .expect("assistant cell");
        assert_eq!(cell.text, "OK");
        let detail = h.detail("trae", 1).unwrap();
        assert_eq!(detail.queue_position, None);
        assert_eq!(detail.queue_since_ms, None);
        assert_eq!(detail.queue_start_position, Some(150));
    }

    #[test]
    fn queue_interrupted_by_finish_restores_phase_and_closes_timer() {
        use crate::relay::gateway::QueueEvent;
        let mut trace = Trace::new(9, "trae", "kimi", "cc");
        trace.queue(QueueEvent::Start);
        trace.queue(QueueEvent::Update(Some(150)));
        let since = trace.queue_state().0;
        std::thread::sleep(std::time::Duration::from_millis(15));
        trace.queue(QueueEvent::Start);
        assert_eq!(trace.queue_state().0, since, "repeat queue_begin must not reset timer");
        assert!(trace.current_queue_session_ms() >= 15);
        trace.finish(Some("测速超时或已停止"), None);
        assert!(trace.row.done);
        assert_eq!(trace.row.phase, "排队中断");
        assert_ne!(trace.row.phase, "上游排队");
        let detail = trace.detail_for_test();
        assert!(detail.queue_ms >= 15);
        assert_eq!(detail.queue_position, None);
        assert_eq!(detail.queue_since_ms, None);
    }
}
