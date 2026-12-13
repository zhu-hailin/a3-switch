//! Common Doubao Work reply path. Only complete, validated client calls leave here.
use super::*;
use doubao::{client::Reply, convert::Prompt, Event};

pub(super) async fn respond(
    db: Arc<Doubao>,
    body: Value,
    reply_id: Option<String>,
    mut activity: Pending,
    requested: Effort,
    anthropic: bool,
) -> Response {
    let stream = match body.get("stream") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => {
            return failed(
                &mut activity,
                ApiError::bad_request("stream 必须为布尔值。"),
            )
        }
    };
    let wire = match db.resolve(body["model"].as_str().unwrap_or_default()).await {
        Ok(row) => row,
        Err(e) => return failed(&mut activity, e),
    };
    let level = wire
        .efforts
        .as_deref()
        .and_then(|options| requested.fit(options))
        .map(Effort::name);
    record_effort(&mut activity, "doubao", &wire.wire, requested, level);
    let prompt = if anthropic {
        doubao::convert::anthropic_prompt(&body)
    } else {
        doubao::convert::openai_prompt(&body)
    };
    let prompt = match prompt {
        Ok(prompt) => prompt,
        Err(e) => return failed(&mut activity, e),
    };
    let model = reply_id.unwrap_or(wire.config_name);
    let id = format!(
        "{}{}",
        if anthropic { "msg_" } else { "chatcmpl-" },
        uuid::Uuid::new_v4().simple()
    );
    activity.trace.converted();
    activity.publish();
    let turn = Turn {
        db,
        prompt,
        id,
        model,
        wire: wire.wire,
        level,
        anthropic,
    };
    if stream {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_sse(tx.clone(), async move {
            let mut messages = AnthropicStreamer::new(tx.clone());
            if anthropic {
                messages.start(&turn.id, &turn.model);
            }
            let mut first = true;
            let result=turn.collect(&mut activity, |event| {
                if anthropic{return messages.on_event(event);}
                let mut delta=match event {
                    StreamEvent::Text(text)=>json!({"content":text}),
                    StreamEvent::Reasoning(t)=>json!({"reasoning_content":t}),
                    StreamEvent::ToolCalls(parts)=>json!({"tool_calls":parts.iter().map(convert::openai_tool_delta).collect::<Vec<_>>()})
                };
                if first{delta["role"]=json!("assistant");first=false;}
                let _=tx.send(Ok(sse_bytes(&chunk(&turn.model,&turn.id,delta,None,None))));
                Ok(())
            }).await;
            match result {
                Ok(result) if anthropic => {
                    messages.finish(&result);
                }
                Ok(result) => {
                    let usage = (!result.usage.is_empty()).then(|| Value::Object(result.usage));
                    let last = chunk(
                        &turn.model,
                        &turn.id,
                        json!({}),
                        Some(&result.finish),
                        usage.as_ref(),
                    );
                    let _ = tx.send(Ok(sse_bytes(&last)));
                    let _ = tx.send(Ok(b"data: [DONE]\n\n".to_vec()));
                }
                Err(e) if anthropic => messages.error(e),
                Err(e) => {
                    let _ = tx.send(Ok(sse_bytes(
                        &json!({"error":{"type":"upstream_error","message":e.message}}),
                    )));
                }
            }
        });
        return sse_response(rx);
    }
    let result = match turn.collect(&mut activity, |_| Ok(())).await {
        Ok(result) => result,
        Err(e) => return e.into_response(),
    };
    let text = result.text_parts.concat();
    if anthropic {
        let mut content = vec![];
        if !text.is_empty() {
            content.push(json!({"type":"text","text":text}));
        }
        for call in &result.tool_parts {
            let input: Value =
                serde_json::from_str(&call.arguments).expect("validated and serialized arguments");
            content.push(json!({"type":"tool_use","id":call.id,"name":call.name,"input":input}));
        }
        let mut usage = Map::new();
        for (src, dst) in [
            ("prompt_tokens", "input_tokens"),
            ("completion_tokens", "output_tokens"),
        ] {
            if let Some(n) = result.usage.get(src) {
                usage.insert(dst.into(), n.clone());
            }
        }
        axum::Json(
            json!({"id":turn.id,"type":"message","role":"assistant","model":turn.model,
            "content":content,"stop_reason":result.finish,"stop_sequence":null,"usage":usage}),
        )
        .into_response()
    } else {
        let mut message = json!({"role":"assistant","content":text});
        if !result.tool_parts.is_empty() {
            message["tool_calls"] = Value::Array(convert::aggregate_tool_calls(&result.tool_parts));
        }
        let mut response = json!({"id":turn.id,"object":"chat.completion","model":turn.model,
            "created":chrono::Utc::now().timestamp(),"choices":[{"index":0,"message":message,"finish_reason":result.finish}]});
        if !result.usage.is_empty() {
            response["usage"] = Value::Object(result.usage);
        }
        axum::Json(response).into_response()
    }
}

struct Turn {
    db: Arc<Doubao>,
    prompt: Prompt,
    id: String,
    model: String,
    wire: String,
    level: Option<&'static str>,
    anthropic: bool,
}

impl Turn {
    async fn collect(
        &self,
        activity: &mut Pending,
        mut emit: impl FnMut(StreamEvent) -> Result<(), ApiError>,
    ) -> Result<StreamResult, ApiError> {
        let prompt = self.prompt.render_full();
        let mut result = StreamResult::new();
        let tools = &self.prompt.tools;
        let mut raw = String::new();
        let started = Instant::now();
        activity.trace.sending();
        activity.publish();
        let outcome = self
            .db
            .run(&self.wire, self.level, &prompt, |event| {
                match event {
                    Event::Ready => {
                        activity.trace.headers(prompt.len(), started);
                        activity.publish();
                    }
                    Event::Text(piece) if tools.enabled() => raw.push_str(&piece),
                    Event::Text(piece) => {
                        result.text_parts.push(piece.clone());
                        let event = StreamEvent::Text(piece);
                        event.record(activity);
                        emit(event)?;
                    }
                    Event::Usage { input, output } => {
                        if let Some(n) = input {
                            result.usage.insert("prompt_tokens".to_owned(), json!(n));
                        }
                        if let Some(n) = output {
                            result
                                .usage
                                .insert("completion_tokens".to_owned(), json!(n));
                        }
                    }
                }
                Ok(())
            })
            .await
            .and_then(|_| {
                if tools.enabled() {
                    let event = match tools.decode(&raw)? {
                        Reply::Text(text) => {
                            result.text_parts.push(text.clone());
                            StreamEvent::Text(text)
                        }
                        Reply::Tools(calls) => {
                            result.tool_parts = calls.clone();
                            StreamEvent::ToolCalls(calls)
                        }
                    };
                    event.record(activity);
                    emit(event)?;
                }
                result.raw_finish = Some("success".into());
                let finish = normalize_finish_reason("stop", !result.tool_parts.is_empty());
                let reason = if self.anthropic {
                    finish.anthropic
                } else {
                    finish.openai
                };
                result.finish = reason.into();
                activity.trace.client(reason);
                Ok(())
            });
        record_outcome(activity, &result, &outcome);
        outcome.map(|_| result)
    }
}
