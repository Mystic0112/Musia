mod anthropic;
mod gemini;
mod http;
mod openai;

#[cfg(test)]
mod tests;

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};
use soundcraft_automation::mcp::{Server, tool_definitions};

use crate::agent::{Event, Provider};
use crate::attachments::Media;
use crate::bridge::StudioBackend;
use crate::studio::Studio;

use self::http::Client;

const TOOL_ROUNDS: usize = 40;
const MAX_IMAGE: u64 = 5 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Salve uma chave de API válida nas configurações do provedor.")]
    Credentials,
    #[error("A chave foi recusada. Revise ou substitua a chave nas configurações.")]
    Unauthorized,
    #[error("A API está sem crédito. Confira o faturamento na sua conta do provedor.")]
    Billing,
    #[error("A API atingiu o limite de uso. Aguarde e verifique a cota no provedor.")]
    RateLimit,
    #[error("A conexão com a API caiu. Confira a internet e tente de novo.")]
    Network,
    #[error("O provedor recusou o pedido (HTTP {0}). Confira o modelo, a chave e os anexos.")]
    Http(u16),
    #[error("O provedor tentou redirecionar o pedido. Confira se o serviço está disponível.")]
    Redirect,
    #[error("A API devolveu uma resposta incompleta ou fora do formato esperado. Tente de novo.")]
    Protocol,
    #[error("O provedor encerrou a resposta antes de concluir. Tente um pedido mais curto.")]
    Incomplete,
    #[error(
        "O provedor não aceitou esta conversa, que pode ter ficado grande demais. Comece uma nova no botão +."
    )]
    TooLong,
    #[error("O provedor recusou esse pedido. Tente escrever de outro jeito.")]
    Refused,
    #[error("A resposta chegou ao limite de 40 rodadas de ferramentas sem concluir.")]
    ToolLimit,
    #[error("A conversa foi interrompida.")]
    Cancelled,
    #[error("Um anexo não pôde ser lido ou excede o limite de 5 MiB por imagem.")]
    Attachment,
    #[error("Selecione um modelo válido nas configurações.")]
    Model,
}

pub struct Request<'a> {
    pub provider: Provider,
    pub key: &'a str,
    pub model: Option<&'a str>,
    pub system: &'a str,
    pub prompt: &'a str,
    pub images: &'a [Media],
    pub studio: &'a Studio,
    pub cancel: &'a AtomicBool,
    pub emit: &'a dyn Fn(Event),
}

/// Conversa em andamento. As APIs não guardam histórico: ele vai inteiro a cada pedido.
pub struct Chat {
    provider: Provider,
    model: String,
    conversation: Box<dyn Conversation + Send>,
}

impl Chat {
    /// Se o próximo pedido continua esta conversa.
    pub fn continues(&self, provider: Provider, model: Option<&str>) -> bool {
        self.provider == provider && self.model == model.unwrap_or_else(|| default_model(provider))
    }

    fn new(provider: Provider, model: &str, system: &str) -> Result<Self, Error> {
        let tools = tool_definitions();
        Ok(Self {
            provider,
            model: model.into(),
            conversation: match provider {
                Provider::Claude => Box::new(anthropic::Anthropic::new(model, system, &tools)),
                Provider::Codex => Box::new(openai::OpenAi::new(model, system, &tools)),
                Provider::Agy => Box::new(gemini::Gemini::new(model, system, &tools)?),
            },
        })
    }
}

/// Responde a um pedido. Continua `chat` se for do mesmo provedor e modelo.
pub fn run(request: Request<'_>, chat: &mut Option<Chat>) -> Result<(), Error> {
    let client = Client::new(request.provider, request.key)?;
    drive(&client, request, chat)
}

fn drive(client: &Client, request: Request<'_>, chat: &mut Option<Chat>) -> Result<(), Error> {
    let cancel = request.cancel;
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    let images = request
        .images
        .iter()
        .filter(|image| image.mime.starts_with("image/"))
        .map(Image::read)
        .collect::<Result<Vec<_>, _>>()?;
    let model = request
        .model
        .unwrap_or_else(|| default_model(request.provider));
    let chat = match chat {
        Some(saved) if saved.provider == request.provider && saved.model == model => saved,
        _ => chat.insert(Chat::new(request.provider, model, request.system)?),
    };
    let conversation = chat.conversation.as_mut();
    let before = conversation.history().len();
    // Até onde o histórico está completo. O que as ferramentas já fizeram na música fica nele;
    // uma resposta pela metade sai, porque deixaria o próximo pedido inválido.
    let mut complete = before;
    conversation.ask(request.prompt, &images);
    let result = answer(client, &request, conversation, &mut complete);
    if result.is_err() {
        conversation.history().truncate(complete);
        conversation.discard();
    }
    match result {
        Err(Error::Http(400 | 413)) if before > 0 => Err(Error::TooLong),
        result => result,
    }
}

fn answer(
    client: &Client,
    request: &Request<'_>,
    conversation: &mut dyn Conversation,
    complete: &mut usize,
) -> Result<(), Error> {
    let cancel = request.cancel;
    let path = conversation.path().to_owned();
    let mut server = Server::new(StudioBackend::new(request.studio.clone()));
    std::thread::scope(|scope| {
        let (finished, watch) = mpsc::channel();
        let agent = client.agent.clone();
        scope.spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                watch.recv_timeout(Duration::from_millis(30))
            {
                if cancel.load(Ordering::Acquire) {
                    agent.shutdown();
                    return;
                }
            }
        });

        // Mesmo em caso de erro, encerra a espera da thread que supervisiona a conexão.
        let result = (|| {
            for round in 0..=TOOL_ROUNDS {
                check_cancel(cancel)?;
                client.stream(&path, &conversation.body(), |frame| {
                    check_cancel(cancel)?;
                    conversation.frame(frame, request.emit)
                })?;
                let calls = conversation.finish()?;
                if calls.is_empty() {
                    return Ok(());
                }
                if round == TOOL_ROUNDS {
                    return Err(Error::ToolLimit);
                }

                let mut replies = Vec::with_capacity(calls.len());
                for call in calls {
                    if cancel.load(Ordering::Acquire) {
                        replies.push((
                            call,
                            json!({"isError": true, "content": [
                                {"type": "text", "text": "A pessoa parou antes desta ação."}
                            ]}),
                        ));
                        continue;
                    }
                    (request.emit)(Event::Tool(tool_label(&call.name)));
                    let result = if let Some(args) = &call.args {
                        server.call_tool(&call.name, args)
                    } else {
                        json!({"isError": true, "content": [
                            {"type": "text", "text": "Os argumentos da ferramenta precisam ser um objeto JSON."}
                        ]})
                    };
                    replies.push((call, result));
                }
                conversation.reply(replies);
                *complete = conversation.history().len();
            }
            Err(Error::ToolLimit)
        })();
        let _ = finished.send(());
        check_cancel(cancel)?;
        result
    })
}

pub fn models(provider: Provider, key: &str) -> Result<Vec<String>, Error> {
    let client = Client::new(provider, key)?;
    models_from(&client, provider)
}

fn models_from(client: &Client, provider: Provider) -> Result<Vec<String>, Error> {
    let mut result = Vec::new();
    let mut after = None;
    for _ in 0..30 {
        let (path, query, collection) = match provider {
            Provider::Claude => ("/v1/models", "after_id", "data"),
            Provider::Codex => ("/v1/models", "", "data"),
            Provider::Agy => ("/v1beta/models", "pageToken", "models"),
        };
        let page = client.get(path, after.as_deref().map(|value| (query, value)))?;
        let entries = page[collection].as_array().ok_or(Error::Protocol)?;
        result.extend(entries.iter().filter_map(|entry| {
            if provider == Provider::Agy {
                let methods = entry["supportedGenerationMethods"].as_array()?;
                if !methods.iter().any(|method| method == "generateContent") {
                    return None;
                }
                Some(entry["name"].as_str()?.strip_prefix("models/")?.to_owned())
            } else {
                Some(entry["id"].as_str()?.to_owned())
            }
        }));
        after = match provider {
            Provider::Claude if page["has_more"] == true => {
                page["last_id"].as_str().map(str::to_owned)
            }
            Provider::Agy => page["nextPageToken"].as_str().map(str::to_owned),
            _ => None,
        };
        if after.as_ref().is_none_or(String::is_empty) {
            break;
        }
    }
    result.sort_unstable();
    result.dedup();
    Ok(result)
}

pub fn test(provider: Provider, key: &str, model: Option<&str>) -> Result<(), Error> {
    let client = Client::new(provider, key)?;
    let model = model.unwrap_or_else(|| default_model(provider));
    let (path, body) = match provider {
        Provider::Claude => (
            "/v1/messages".into(),
            json!({
                "model": model, "max_tokens": 16, "messages": [
                    {"role":"user","content":"OK"}
                ]
            }),
        ),
        Provider::Codex => (
            "/v1/responses".into(),
            json!({
                "model": model, "input": "OK", "max_output_tokens": 16, "store": false
            }),
        ),
        Provider::Agy => (
            gemini::path(model, false)?,
            json!({
                "contents": [{"role":"user","parts":[{"text":"OK"}]}],
                "generationConfig": {"maxOutputTokens": 16}
            }),
        ),
    };
    client.post(&path, &body).map(|_| ())
}

fn default_model(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "claude-opus-5-5",
        Provider::Codex => "gpt-6.1-terra",
        Provider::Agy => "gemini-flash-latest",
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), Error> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn tool_label(name: &str) -> &'static str {
    match name {
        "list_commands" | "inspect_session" | "agent_folders" | "parity" => "Olhando a música",
        "save_session" => "Salvando a música",
        "bounce_mix" => "Exportando a música",
        _ => "Mexendo na música",
    }
}

struct Image {
    mime: &'static str,
    data: String,
}

impl Image {
    fn read(media: &Media) -> Result<Self, Error> {
        let mut buffer = Vec::new();
        std::fs::File::open(&media.path)
            .and_then(|file| file.take(MAX_IMAGE + 1).read_to_end(&mut buffer))
            .map_err(|_| Error::Attachment)?;
        if buffer.is_empty() || buffer.len() as u64 > MAX_IMAGE {
            return Err(Error::Attachment);
        }
        let data = base64::engine::general_purpose::STANDARD.encode(buffer);
        Ok(Self {
            mime: media.mime,
            data,
        })
    }
}

struct Call {
    id: Option<String>,
    name: String,
    args: Option<Value>,
}

impl Call {
    fn new(id: &Value, name: &Value, args: Option<Value>) -> Result<Self, Error> {
        let name = name
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or(Error::Protocol)?
            .into();
        let id = id.as_str().filter(|id| !id.is_empty()).map(str::to_owned);
        let args = args.filter(Value::is_object);
        Ok(Self { id, name, args })
    }
}

type Replies = Vec<(Call, Value)>;

trait Conversation {
    fn path(&self) -> &str;
    fn body(&self) -> Value;
    fn history(&mut self) -> &mut Vec<Value>;
    fn ask(&mut self, prompt: &str, images: &[Image]);
    /// Esquece a resposta recebida pela metade.
    fn discard(&mut self);
    fn frame(&mut self, frame: Value, emit: &dyn Fn(Event)) -> Result<bool, Error>;
    fn finish(&mut self) -> Result<Vec<Call>, Error>;
    fn reply(&mut self, calls: Replies);
}

fn emit_text(text: &Value, emit: &dyn Fn(Event)) {
    if let Some(text) = text.as_str().filter(|text| !text.is_empty()) {
        emit(Event::Text(text.into()));
    }
}

fn api_error(details: &Value) -> Error {
    match details["status"]
        .as_u64()
        .or_else(|| details["code"].as_u64())
    {
        Some(401 | 403) => return Error::Unauthorized,
        Some(402) => return Error::Billing,
        Some(429) => return Error::RateLimit,
        _ => {}
    }
    let code = details["code"]
        .as_str()
        .or_else(|| details["type"].as_str())
        .or_else(|| details["status"].as_str());
    match code {
        Some(
            "authentication_error"
            | "invalid_api_key"
            | "UNAUTHENTICATED"
            | "permission_error"
            | "PERMISSION_DENIED",
        ) => Error::Unauthorized,
        Some("billing_error" | "insufficient_quota" | "credit_balance_too_low") => Error::Billing,
        Some(
            "rate_limit_error" | "rate_limit_exceeded" | "RESOURCE_EXHAUSTED" | "overloaded_error",
        ) => Error::RateLimit,
        _ => Error::Protocol,
    }
}

fn use_frame_error(frame: &Value) -> Result<(), Error> {
    if frame["type"] == "error" || frame.get("error").is_some_and(|value| !value.is_null()) {
        Err(api_error(
            frame
                .get("error")
                .filter(|value| !value.is_null())
                .unwrap_or(frame),
        ))
    } else {
        Ok(())
    }
}
