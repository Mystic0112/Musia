use super::{
    Call, Conversation, Error, Event, Image, Replies, api_error, emit_text, use_frame_error,
};
use serde_json::{Value, json};

pub(super) struct OpenAi {
    model: String,
    instructions: String,
    input: Vec<Value>,
    tools: Vec<Value>,
    output: Vec<Value>,
    streamed_text: bool,
}

impl OpenAi {
    pub(super) fn new(model: &str, system: &str, definitions: &[Value]) -> Self {
        let tools = definitions
            .iter()
            .map(|tool| {
                json!({
                    "type": "function", "name": tool["name"], "description": tool["description"],
                    "parameters": tool["inputSchema"], "strict": false
                })
            })
            .collect();
        Self {
            model: model.into(),
            instructions: system.into(),
            input: Vec::new(),
            tools,
            output: Vec::new(),
            streamed_text: false,
        }
    }
}

impl Conversation for OpenAi {
    fn path(&self) -> &str {
        "/v1/responses"
    }

    fn body(&self) -> Value {
        json!({
            "model": self.model, "store": false, "instructions": self.instructions, "input": self.input,
            "tools": self.tools, "stream": true, "include": ["reasoning.encrypted_content"]
        })
    }

    fn history(&mut self) -> &mut Vec<Value> {
        &mut self.input
    }

    fn ask(&mut self, prompt: &str, images: &[Image]) {
        let mut content = vec![json!({"type": "input_text", "text": prompt})];
        content.extend(images.iter().map(|image| json!({
            "type": "input_image", "image_url": format!("data:{};base64,{}", image.mime, image.data), "detail": "auto"
        })));
        self.input.push(json!({"role": "user", "content": content}));
    }

    fn discard(&mut self) {
        self.output.clear();
        self.streamed_text = false;
    }

    fn frame(&mut self, frame: Value, emit: &dyn Fn(Event)) -> Result<bool, Error> {
        use_frame_error(&frame)?;
        match frame["type"].as_str() {
            Some("response.output_text.delta" | "response.refusal.delta") => {
                emit_text(&frame["delta"], emit);
                self.streamed_text |= frame["delta"].as_str().is_some_and(|text| !text.is_empty());
            }
            Some("response.output_item.done") => self.output.push(frame["item"].clone()),
            Some("response.completed") => {
                if let Some(output) = frame["response"]["output"].as_array() {
                    self.output.clone_from(output);
                }
                if !self.streamed_text {
                    for item in &self.output {
                        for piece in item["content"].as_array().into_iter().flatten() {
                            match piece["type"].as_str() {
                                Some("output_text") => emit_text(&piece["text"], emit),
                                Some("refusal") => emit_text(&piece["refusal"], emit),
                                _ => {}
                            }
                        }
                    }
                }
                return Ok(true);
            }
            Some("response.incomplete") => return Err(Error::Incomplete),
            Some("response.failed") => return Err(api_error(&frame["response"]["error"])),
            _ => {}
        }
        Ok(false)
    }

    fn finish(&mut self) -> Result<Vec<Call>, Error> {
        if self.output.is_empty() {
            return Err(Error::Protocol);
        }
        let mut calls = Vec::new();
        for item in self.output.drain(..) {
            if item["type"] == "function_call" {
                let args = item["arguments"]
                    .as_str()
                    .and_then(|args| serde_json::from_str::<Value>(args).ok());
                let call = Call::new(&item["call_id"], &item["name"], args)?;
                if call.id.is_none() {
                    return Err(Error::Protocol);
                }
                calls.push(call);
            }
            self.input.push(item);
        }
        self.streamed_text = false;
        Ok(calls)
    }

    fn reply(&mut self, replies: Replies) {
        self.input.extend(replies.into_iter().map(|(call, result)| {
            json!({
                "type": "function_call_output", "call_id": call.id, "output": result.to_string()
            })
        }));
    }
}
