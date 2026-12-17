use super::{Agent, AgentError, Event, Process, Provider, Turn, cli, tool_label};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const CANCEL_TIME: Duration = Duration::from_secs(5);

pub(super) struct Acp {
    process: Process,
    id: String,
    first_prompt: Option<String>,
    next_id: u64,
    model: Option<String>,
    images: bool,
    audio: bool,
    schema: Option<PathBuf>,
    /// A última chamada ficou sem resposta, então não dá para continuar a conversa.
    broken: bool,
}

#[derive(Default)]
struct Progress {
    completed: bool,
    text: bool,
    tools: HashSet<String>,
}

impl Acp {
    pub(super) fn start(
        agent: &Agent,
        model: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<Self, AgentError> {
        let mut instructions = agent.instructions()?;
        instructions.push_str("\n\nVocê é o agente final. Nunca use invoke_subagent. Chame diretamente as ferramentas do servidor musia.");
        let process = Process::spawn(
            Command::new("agy").args(["acp", "--sandbox"]),
            &agent.folder,
            Provider::Agy,
        )?;
        let mut acp = Self {
            process,
            id: String::new(),
            first_prompt: None,
            next_id: 1,
            model: model.map(str::to_owned),
            images: false,
            audio: false,
            schema: dirs::home_dir().map(|p| p.join(".gemini/antigravity-cli/mcp/musia")),
            broken: false,
        };
        let reply = acp
            .request(
                "initialize",
                json!({"protocolVersion":1, "clientCapabilities":{},
            "clientInfo":{"name":"musia","version":env!("CARGO_PKG_VERSION")}}),
                cancel,
                &|_| {},
            )?
            .0;
        let capabilities = &reply["agentCapabilities"];
        acp.images = capabilities["promptCapabilities"]["image"] == true;
        acp.audio = capabilities["promptCapabilities"]["audio"] == true;
        let mut params = json!({"cwd":agent.folder,"mcpServers":[
            {"name":"musia","command":agent.exe,"args":agent.mcp_args(),"env":[]}
        ]});
        if capabilities["_meta"]["antigravity"]["systemPrompt"]["append"] == true {
            params["_meta"] = json!({"antigravity":{"systemPrompt":{"append":instructions}}});
        } else {
            acp.first_prompt = Some(instructions);
        }
        let session = acp.request("session/new", params, cancel, &|_| {})?.0;
        acp.id = session["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| acp.process.failure("O ACP não retornou o ID da sessão."))?
            .into();
        if let Some(model_id) = model {
            acp.request(
                "session/set_model",
                json!({"sessionId":acp.id,"modelId":model_id}),
                cancel,
                &|_| {},
            )?;
        }
        Ok(acp)
    }

    pub(super) fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub(super) fn usable(&self) -> bool {
        !self.broken
    }

    /// Pede ao agente que pare e espera a confirmação, para a conversa poder continuar.
    fn cancel_prompt(&mut self) {
        let expired = Arc::new(AtomicBool::new(false));
        let alarm = expired.clone();
        std::thread::spawn(move || {
            std::thread::sleep(CANCEL_TIME);
            alarm.store(true, Ordering::Release);
        });
        let id = self.next_id - 1;
        let notice =
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.id}});
        if self.process.rpc(&notice, &expired).is_ok() {
            let _ = self.reply(id, &expired, &|_| {}, true);
        }
    }

    pub(super) fn prompt(
        &mut self,
        turn: &Turn,
        cancel: &AtomicBool,
        emit: &dyn Fn(Event),
    ) -> Result<(), AgentError> {
        let mut content = Vec::new();
        if let Some(instructions) = self.first_prompt.take() {
            content.push(json!({"type":"text","text":instructions}));
        }
        content.push(json!({"type":"text","text":turn.text(self.audio)}));
        for item in &turn.attachments {
            if self.images {
                for image in &item.media {
                    content.push(json!({"type":"image","mimeType":image.mime,"data":cli::encode(&image.path)?}));
                }
            }
            if self.audio
                && let Some(audio) = &item.audio
            {
                content.push(
                    json!({"type":"audio","mimeType":audio.mime,"data":cli::encode(&audio.path)?}),
                );
            }
        }
        let outcome = self.request(
            "session/prompt",
            json!({"sessionId":self.id,"prompt":content}),
            cancel,
            emit,
        );
        if matches!(outcome, Err(AgentError::Stopped)) {
            self.cancel_prompt();
        }
        let (result, progress) = outcome?;
        match result["stopReason"].as_str() {
            Some("cancelled") => Err(AgentError::Stopped),
            Some("max_tokens" | "max_turn_requests") => Err(self.process.failure("A resposta atingiu o limite desta conversa.")),
            _ if !progress.text && !progress.completed => {
                Err(self.process.failure("A resposta terminou sem texto e sem concluir uma ferramenta do Musia. Tente novamente."))
            }
            _ => Ok(()),
        }
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        cancel: &AtomicBool,
        emit: &dyn Fn(Event),
    ) -> Result<(Value, Progress), AgentError> {
        let id = self.next_id;
        self.next_id += 1;
        self.broken = true;
        self.process.rpc(
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            cancel,
        )?;
        self.reply(id, cancel, emit, false)
    }

    fn reply(
        &mut self,
        id: u64,
        cancel: &AtomicBool,
        emit: &dyn Fn(Event),
        stopping: bool,
    ) -> Result<(Value, Progress), AgentError> {
        let mut progress = Progress::default();
        while let Some(line) = self.process.next_line(cancel)? {
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let params = &message["params"];
            let same_session = !self.id.is_empty() && params["sessionId"] == self.id;
            match message["method"].as_str() {
                Some("session/update") if same_session => progress.update(&params["update"], emit),
                Some("session/request_permission") => {
                    let call = &params["toolCall"];
                    let allowed = !stopping
                        && same_session
                        && permission_allowed(call, self.schema.as_deref());
                    let kind = if allowed { "allow_once" } else { "reject_once" };
                    let option = params["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|option| option["kind"] == kind && option["optionId"].is_string());
                    let outcome = option.map_or_else(
                        || json!({"outcome":"cancelled"}),
                        |option| json!({"outcome":"selected","optionId":option["optionId"]}),
                    );
                    self.process.rpc(
                        &json!({"jsonrpc":"2.0","id":message["id"],"result":{"outcome":outcome}}),
                        cancel,
                    )?;
                }
                Some(_) if !message["id"].is_null() => {
                    self.process.rpc(
                        &json!({"jsonrpc":"2.0","id":message["id"],
                        "error":{"code":-32601,"message":"Method not available"}}),
                        cancel,
                    )?;
                }
                None if message["id"] == id => {
                    self.broken = false;
                    return match message.get("result") {
                        Some(result) => Ok((result.clone(), progress)),
                        None => Err(self.process.failure(&message["error"].to_string())),
                    };
                }
                _ => {}
            }
        }
        self.process.wait(cancel)?;
        Err(self.process.failure(""))
    }
}

impl Progress {
    fn update(&mut self, update: &Value, emit: &dyn Fn(Event)) {
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                if let Some(text) = update["content"]["text"].as_str() {
                    self.text |= !text.trim().is_empty();
                    emit(Event::Text(text.into()));
                }
            }
            Some("tool_call" | "tool_call_update") => {
                let tool = mcp_tool(update);
                let id = update["toolCallId"].as_str();
                let known = id.is_some_and(|id| self.tools.contains(id));
                if let Some(tool) = tool
                    && !known
                {
                    if let Some(id) = id {
                        self.tools.insert(id.into());
                    }
                    emit(Event::Tool(tool_label(&Value::String(tool.into()))));
                }
                if update["status"] == "completed" && (known || tool.is_some()) {
                    self.completed = true;
                }
            }
            _ => {}
        }
    }
}

fn mcp_tool(call: &Value) -> Option<&str> {
    let args = &call["args"];
    let tool = args["ToolName"].as_str()?;
    (call["name"] == "call_mcp_tool"
        && args["ServerName"] == "musia"
        && soundcraft_automation::mcp::tool_definitions()
            .iter()
            .any(|t| t["name"] == tool))
    .then_some(tool)
}

fn permission_allowed(call: &Value, schema: Option<&Path>) -> bool {
    if mcp_tool(call).is_some() {
        return true;
    }
    if !matches!(
        call["name"].as_str(),
        Some("read_file" | "view_file" | "read_text_file")
    ) {
        return false;
    }
    let args = &call["args"];
    let mut paths = ["AbsolutePath", "FilePath", "Path", "path"]
        .iter()
        .filter_map(|key| args[*key].as_str())
        .map(Path::new);
    let Some(requested) = paths.next() else {
        return false;
    };
    if paths.next().is_some() || !requested.is_absolute() {
        return false;
    }
    let (Some(root), Ok(path)) = (
        schema.and_then(|root| root.canonicalize().ok()),
        requested.canonicalize(),
    ) else {
        return false;
    };
    path.is_file() && path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_permissions_use_the_traced_tool_shape() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("musia");
        std::fs::create_dir(&root).unwrap();
        let inside = root.join("inspect_session.json");
        let outside = temp.path().join("other.json");
        std::fs::write(&inside, "{}").unwrap();
        std::fs::write(&outside, "{}").unwrap();
        let allowed = |call: Value| permission_allowed(&call, Some(&root));
        assert!(allowed(
            json!({"name":"call_mcp_tool","args":{"ServerName":"musia","ToolName":"inspect_session"}})
        ));
        assert!(!allowed(
            json!({"name":"call_mcp_tool","args":{"ServerName":"other","ToolName":"inspect_session"}})
        ));
        assert!(!allowed(
            json!({"name":"call_mcp_tool","args":{"ServerName":"musia","ToolName":"unknown"}})
        ));
        assert!(!allowed(
            json!({"name":"invoke_subagent","args":{"Prompt":"Call musia"}})
        ));
        assert!(allowed(
            json!({"name":"read_file","args":{"AbsolutePath":inside}})
        ));
        assert!(!allowed(
            json!({"name":"read_file","args":{"AbsolutePath":outside}})
        ));
        assert!(!allowed(
            json!({"name":"edit_file","args":{"AbsolutePath":inside}})
        ));
    }
}
