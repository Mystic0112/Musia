use super::{Call, Conversation, Error, Event, Image, Replies, emit_text, use_frame_error};
use serde_json::{Value, json};

pub(super) struct Gemini {
    path: String,
    system: String,
    contents: Vec<Value>,
    tools: Vec<Value>,
    parts: Vec<Value>,
}

pub(super) fn path(model: &str, stream: bool) -> Result<String, Error> {
    let id = model.strip_prefix("models/").unwrap_or(model);
    if id.is_empty()
        || id == "."
        || id == ".."
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(Error::Model);
    }
    let operation = if stream {
        "streamGenerateContent?alt=sse"
    } else {
        "generateContent"
    };
    Ok(format!("/v1beta/models/{id}:{operation}"))
}

impl Gemini {
    pub(super) fn new(model: &str, system: &str, definitions: &[Value]) -> Result<Self, Error> {
        let declarations: Vec<_> = definitions.iter().map(|tool| json!({
            "name": tool["name"], "description": tool["description"], "parametersJsonSchema": tool["inputSchema"]
        })).collect();
        Ok(Self {
            path: path(model, true)?,
            system: system.into(),
            contents: Vec::new(),
            tools: vec![json!({"functionDeclarations": declarations})],
            parts: Vec::new(),
        })
    }
}

impl Conversation for Gemini {
    fn path(&self) -> &str {
        &self.path
    }

    fn body(&self) -> Value {
        json!({
            "systemInstruction": {"parts": [{"text": self.system}]}, "contents": self.contents,
            "tools": self.tools
        })
    }

    fn history(&mut self) -> &mut Vec<Value> {
        &mut self.contents
    }

    fn ask(&mut self, prompt: &str, images: &[Image]) {
        let mut parts = vec![json!({"text": prompt})];
        parts.extend(images.iter().map(|image| {
            json!({
                "inlineData": {"mimeType": image.mime, "data": image.data}
            })
        }));
        self.contents.push(json!({"role": "user", "parts": parts}));
    }

    fn discard(&mut self) {
        self.parts.clear();
    }

    fn frame(&mut self, frame: Value, emit: &dyn Fn(Event)) -> Result<bool, Error> {
        use_frame_error(&frame)?;
        if frame["promptFeedback"]["blockReason"].as_str().is_some() {
            return Err(Error::Incomplete);
        }
        let candidate = &frame["candidates"][0];
        if let Some(parts) = candidate["content"]["parts"].as_array() {
            for part in parts {
                if part["thought"] != true {
                    emit_text(&part["text"], emit);
                }
                // A assinatura fica junto da parte que o Gemini enviou, inclusive em chamadas.
                self.parts.push(part.clone());
            }
        }
        match candidate["finishReason"].as_str() {
            Some("STOP") => Ok(true),
            None | Some("FINISH_REASON_UNSPECIFIED") => Ok(false),
            _ => Err(Error::Incomplete),
        }
    }

    fn finish(&mut self) -> Result<Vec<Call>, Error> {
        if self.parts.is_empty() {
            return Err(Error::Protocol);
        }
        let mut calls = Vec::new();
        for part in &self.parts {
            if let Some(function) = part.get("functionCall") {
                let args = function.get("args").cloned().or_else(|| Some(json!({})));
                calls.push(Call::new(&function["id"], &function["name"], args)?);
            }
        }
        self.contents
            .push(json!({"role": "model", "parts": std::mem::take(&mut self.parts)}));
        Ok(calls)
    }

    fn reply(&mut self, replies: Replies) {
        let parts: Vec<_> = replies
            .into_iter()
            .map(|(call, result)| {
                let mut response = json!({"name": call.name, "response": result});
                if let Some(id) = call.id {
                    response["id"] = Value::String(id);
                }
                json!({"functionResponse": response})
            })
            .collect();
        self.contents.push(json!({"role": "user", "parts": parts}));
    }
}
