use std::collections::BTreeMap;

use super::{Call, Conversation, Error, Event, Image, Replies, emit_text, use_frame_error};
use serde_json::{Value, json};

const MAX_TOKENS: u32 = 64_000;

pub(super) struct Anthropic {
    model: String,
    system: String,
    messages: Vec<Value>,
    tools: Vec<Value>,
    response: BTreeMap<u64, Block>,
    incomplete: bool,
}

#[derive(Default)]
struct Block {
    content: Value,
    input_json: String,
}

impl Anthropic {
    pub(super) fn new(model: &str, system: &str, definitions: &[Value]) -> Self {
        let tools = definitions.iter().map(|tool| json!({
            "name": tool["name"], "description": tool["description"], "input_schema": tool["inputSchema"]
        })).collect();
        Self {
            model: model.into(),
            system: system.into(),
            messages: Vec::new(),
            tools,
            response: BTreeMap::new(),
            incomplete: false,
        }
    }

    fn block_start(&mut self, frame: &Value, emit: &dyn Fn(Event)) -> Result<(), Error> {
        let content = frame["content_block"].clone();
        let index = frame["index"].as_u64().ok_or(Error::Protocol)?;
        if !content.is_object() || self.response.contains_key(&index) {
            return Err(Error::Protocol);
        }
        if content["type"] == "text" {
            emit_text(&content["text"], emit);
        }
        self.response.insert(
            index,
            Block {
                content,
                ..Block::default()
            },
        );
        Ok(())
    }

    fn block_delta(&mut self, frame: &Value, emit: &dyn Fn(Event)) -> Result<(), Error> {
        let index = frame["index"].as_u64().ok_or(Error::Protocol)?;
        let block = self.response.get_mut(&index).ok_or(Error::Protocol)?;
        let delta = &frame["delta"];
        match delta["type"].as_str() {
            Some("text_delta") => {
                emit_text(&delta["text"], emit);
                append(&mut block.content, "text", &delta["text"])?;
            }
            Some("thinking_delta") => append(&mut block.content, "thinking", &delta["thinking"])?,
            Some("signature_delta") => {
                append(&mut block.content, "signature", &delta["signature"])?
            }
            Some("input_json_delta") => block
                .input_json
                .push_str(delta["partial_json"].as_str().ok_or(Error::Protocol)?),
            Some("citations_delta") => {
                let citations = block
                    .content
                    .as_object_mut()
                    .ok_or(Error::Protocol)?
                    .entry("citations")
                    .or_insert(Value::Null);
                if citations.is_null() {
                    *citations = json!([]);
                }
                citations
                    .as_array_mut()
                    .ok_or(Error::Protocol)?
                    .push(delta["citation"].clone());
            }
            _ => {}
        }
        Ok(())
    }
}

impl Conversation for Anthropic {
    fn path(&self) -> &str {
        "/v1/messages"
    }

    fn body(&self) -> Value {
        json!({
            "model": self.model, "max_tokens": MAX_TOKENS, "system": self.system,
            "messages": self.messages, "tools": self.tools, "stream": true,
            "cache_control": {"type": "ephemeral"}
        })
    }

    fn history(&mut self) -> &mut Vec<Value> {
        &mut self.messages
    }

    fn ask(&mut self, prompt: &str, images: &[Image]) {
        let mut parts = vec![json!({"type": "text", "text": prompt})];
        parts.extend(images.iter().map(|image| json!({
            "type": "image", "source": {"type": "base64", "data": image.data, "media_type": image.mime}
        })));
        self.messages
            .push(json!({"role": "user", "content": parts}));
    }

    fn discard(&mut self) {
        self.response.clear();
        self.incomplete = false;
    }

    fn frame(&mut self, frame: Value, emit: &dyn Fn(Event)) -> Result<bool, Error> {
        use_frame_error(&frame)?;
        match frame["type"].as_str() {
            Some("content_block_start") => self.block_start(&frame, emit)?,
            Some("content_block_delta") => self.block_delta(&frame, emit)?,
            Some("message_delta") => match frame["delta"]["stop_reason"].as_str() {
                Some("refusal") => return Err(Error::Refused),
                Some("max_tokens" | "pause_turn" | "model_context_window_exceeded") => {
                    self.incomplete = true;
                }
                _ => {}
            },
            Some("message_stop") => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    fn finish(&mut self) -> Result<Vec<Call>, Error> {
        if self.incomplete {
            return Err(Error::Incomplete);
        }
        let mut calls = Vec::new();
        let mut content = Vec::new();
        for block in std::mem::take(&mut self.response).into_values() {
            let mut value = block.content;
            if value["type"] == "tool_use" {
                let args = if block.input_json.is_empty() {
                    value.get("input").cloned()
                } else {
                    // O bloco reconstruído no histórico precisa conter o objeto original.
                    let input = serde_json::from_str::<Value>(&block.input_json)
                        .map_err(|_| Error::Protocol)?;
                    value
                        .as_object_mut()
                        .ok_or(Error::Protocol)?
                        .insert("input".into(), input.clone());
                    Some(input)
                };
                let call = Call::new(&value["id"], &value["name"], args)?;
                if call.id.is_none() {
                    return Err(Error::Protocol);
                }
                calls.push(call);
            }
            content.push(value);
        }
        if content.is_empty() {
            return Err(Error::Protocol);
        }
        self.messages
            .push(json!({"role": "assistant", "content": content}));
        Ok(calls)
    }

    fn reply(&mut self, replies: Replies) {
        let content: Vec<_> = replies
            .into_iter()
            .map(|(call, result)| {
                json!({
                    "type": "tool_result", "tool_use_id": call.id, "content": result.to_string(),
                    "is_error": result["isError"].as_bool().unwrap_or_default()
                })
            })
            .collect();
        self.messages
            .push(json!({"role": "user", "content": content}));
    }
}

fn append(block: &mut Value, name: &str, delta: &Value) -> Result<(), Error> {
    let delta = delta.as_str().ok_or(Error::Protocol)?;
    let part = block
        .as_object_mut()
        .ok_or(Error::Protocol)?
        .entry(name)
        .or_insert_with(|| Value::String(String::new()));
    let Value::String(string) = part else {
        return Err(Error::Protocol);
    };
    string.push_str(delta);
    Ok(())
}
