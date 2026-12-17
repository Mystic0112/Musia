mod acp;
mod cli;

use self::acp::Acp;
use crate::{api, attachments::Attachment, settings, studio::Studio};
use serde_json::{Value, json};
use std::env;
use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Claude,
    Codex,
    Agy,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Agy];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Agy => "Antigravity",
        }
    }

    pub const fn company(self) -> &'static str {
        match self {
            Self::Claude => "Anthropic",
            Self::Codex => "OpenAI",
            Self::Agy => "Google",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Claude => 0,
            Self::Codex => 1,
            Self::Agy => 2,
        }
    }
}

pub use cli::{installed, login, subscription_models};

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Text(String),
    Tool(&'static str),
    Done,
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum StreamEvent {
    Text(String),
    Tool(&'static str),
    Session(String),
    Done,
    Error(String),
}

pub fn parse_event(
    provider: Provider,
    line: &str,
) -> Result<Option<StreamEvent>, serde_json::Error> {
    use StreamEvent::*;
    let v: Value = serde_json::from_str(line)?;
    let field = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let event = match (provider, v["type"].as_str().unwrap_or_default()) {
        (Provider::Claude, "system") if v["subtype"] == "init" => {
            v["session_id"].as_str().map(|id| Session(id.into()))
        }
        (Provider::Claude, "stream_event") => {
            let e = &v["event"];
            match e["type"].as_str() {
                Some("content_block_delta") if e["delta"]["type"] == "text_delta" => {
                    e["delta"]["text"].as_str().map(|text| Text(text.into()))
                }
                Some("content_block_start") if e["content_block"]["type"] == "tool_use" => {
                    Some(Tool(tool_label(&e["content_block"]["name"])))
                }
                _ => None,
            }
        }
        (Provider::Claude, "result") if v["is_error"] == true => {
            let detail = v["result"].as_str().map(str::to_owned).unwrap_or_else(|| {
                v["errors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            });
            Some(Error(format!("{} {detail}", field(&v["subtype"]))))
        }
        (Provider::Claude, "result") => Some(Done),
        (Provider::Codex, "thread.started") => v["thread_id"].as_str().map(|id| Session(id.into())),
        (Provider::Codex, "item.started") if v["item"]["type"] == "mcp_tool_call" => {
            Some(Tool(tool_label(&v["item"]["tool"])))
        }
        (Provider::Codex, "item.completed") if v["item"]["type"] == "agent_message" => {
            v["item"]["text"].as_str().map(|text| Text(text.into()))
        }
        (Provider::Codex, "turn.completed") => Some(Done),
        (Provider::Codex, "turn.failed") => Some(Error(field(&v["error"]["message"]))),
        _ => None,
    };
    Ok(event)
}

fn tool_label(tool: &Value) -> &'static str {
    let name = tool.as_str().unwrap_or_default();
    match name.strip_prefix("mcp__musia__").unwrap_or(name) {
        "inspect_session" | "list_commands" | "agent_folders" | "parity" => "Olhando a música",
        "bounce_mix" => "Exportando a música",
        "save_session" => "Salvando a música",
        _ => "Mexendo na música",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Já há uma conversa em andamento.")]
    Busy,
    #[error("A conversa foi interrompida.")]
    Stopped,
    #[error("O {0} não foi encontrado. Instale a CLI e entre na sua conta.")]
    Missing(Provider),
    #[error("Entre na sua conta na CLI do {0} e tente novamente.")]
    Login(Provider),
    #[error(
        "A sessão do Claude expirou. Em Configurações, clique em Entrar no Claude ou rode claude auth login no terminal. Tente novamente depois de entrar."
    )]
    ClaudeExpired,
    #[error("O limite de uso do {0} foi atingido. Aguarde a renovação da cota.")]
    Quota(Provider),
    #[error("O {0} não concluiu a conversa. {1}")]
    Protocol(Provider, String),
    #[error("Falha ao iniciar ou comunicar com a CLI: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Settings(#[from] settings::Error),
    #[error(transparent)]
    Api(#[from] api::Error),
    #[error("O estúdio está indisponível para executar as ferramentas.")]
    NoStudio,
    #[error("{0}")]
    Test(String),
    #[error("O teste demorou demais. Confira o login da CLI e a conexão.")]
    TestTimeout,
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Default)]
struct Sessions {
    claude: Option<Saved>,
    codex: Option<Saved>,
    acp: Option<Acp>,
    api: Option<api::Chat>,
    /// Pedidos feitos nesta conversa, com qualquer provedor.
    turns: u32,
}

struct Saved {
    id: String,
    instructions: String,
    model: Option<String>,
}

#[derive(Default)]
struct State {
    sessions: Sessions,
    active: Option<Arc<AtomicBool>>,
    generation: u64,
}

#[derive(Clone)]
pub struct Agent {
    state: Arc<Mutex<State>>,
    idle: Arc<Condvar>,
    folder: PathBuf,
    exe: PathBuf,
    connection: PathBuf,
    prompts: Vec<PathBuf>,
}

pub struct Turn {
    pub provider: Provider,
    pub prompt: String,
    pub model: Option<String>,
    pub api: bool,
    pub attachments: Vec<Attachment>,
    pub studio: Option<Studio>,
}

impl Turn {
    fn text(&self, hears_audio: bool) -> String {
        let mut text = self.prompt.clone();
        if !self.attachments.is_empty() {
            text.push_str("\n\nAnexos fornecidos pela pessoa:");
            for item in &self.attachments {
                text.push_str("\n- ");
                text.push_str(&item.describe(hears_audio && item.audio.is_some()));
            }
        }
        text
    }
}

impl Agent {
    pub fn new(folder: PathBuf, exe: PathBuf, connection: PathBuf) -> Self {
        let mut prompts = vec![folder.join("producer-prompt.md")];
        if let Some(directory) = exe.parent() {
            prompts.push(directory.join("prompts/produtor.md"));
        }
        if let Ok(directory) = env::current_dir() {
            prompts.push(directory.join("prompts/produtor.md"));
        }
        prompts.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("prompts/produtor.md"));
        Self {
            state: Arc::default(),
            idle: Arc::default(),
            folder,
            exe,
            connection,
            prompts,
        }
    }

    pub fn instructions(&self) -> Result<String, io::Error> {
        for path in &self.prompts {
            match std::fs::read_to_string(path) {
                Ok(text) => return Ok(text),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(include_str!("../prompts/produtor.md").to_owned())
    }

    pub fn test_subscription(
        &self,
        provider: Provider,
        model: Option<String>,
    ) -> Result<(), AgentError> {
        let test = Self {
            state: Arc::default(),
            idle: Arc::default(),
            ..self.clone()
        };
        let (send, receive) = mpsc::channel();
        test.send_turn(
            Turn {
                provider,
                prompt: "Este é um teste de conexão. Responda apenas OK, sem chamar ferramentas."
                    .into(),
                model,
                api: false,
                attachments: Vec::new(),
                studio: None,
            },
            move |event| {
                let _ = send.send(event);
            },
        )?;
        let end = std::time::Instant::now() + Duration::from_secs(40);
        let result = loop {
            match receive.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
                Ok(Event::Done) => break Ok(()),
                Ok(Event::Failed(error)) => break Err(AgentError::Test(error)),
                Ok(_) => {}
                Err(_) => break Err(AgentError::TestTimeout),
            }
        };
        test.shutdown();
        result
    }

    pub fn send(
        &self,
        provider: Provider,
        prompt: String,
        emit: impl Fn(Event) + Send + 'static,
    ) -> Result<(), AgentError> {
        self.send_turn(
            Turn {
                provider,
                prompt,
                model: None,
                api: false,
                attachments: Vec::new(),
                studio: None,
            },
            emit,
        )
    }

    pub fn send_turn(
        &self,
        turn: Turn,
        emit: impl Fn(Event) + Send + 'static,
    ) -> Result<(), AgentError> {
        let agent = self.clone();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.active.is_some() {
            return Err(AgentError::Busy);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = state.generation;
        state.active = Some(cancel.clone());
        let started = std::thread::Builder::new()
            .name("conversa".into())
            .spawn(move || {
                let mut sessions = {
                    let mut state = agent.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.generation == generation {
                        std::mem::take(&mut state.sessions)
                    } else {
                        Sessions::default()
                    }
                };
                let result = agent.turn(&mut sessions, &turn, &cancel, &emit);
                let mut state = agent.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.generation == generation {
                    state.sessions = sessions;
                } else {
                    drop(state);
                    drop(sessions);
                    state = agent.state.lock().unwrap_or_else(|e| e.into_inner());
                }
                state.active = None;
                agent.idle.notify_all();
                drop(state);
                match result {
                    Ok(()) if !cancel.load(Ordering::Acquire) => emit(Event::Done),
                    Ok(()) | Err(AgentError::Stopped) => {
                        emit(Event::Failed(AgentError::Stopped.to_string()))
                    }
                    Err(error) => emit(Event::Failed(error.to_string())),
                }
            });
        if let Err(error) = started {
            state.active = None;
            return Err(error.into());
        }
        Ok(())
    }

    pub fn stop(&self) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cancel) = &state.active {
            cancel.store(true, Ordering::Release);
        }
    }

    /// Interrompe a resposta em andamento e espera ela parar, sem esquecer a conversa.
    pub fn finish_turn(&self) {
        self.stop();
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.idle.wait_while(state, |state| state.active.is_some()));
    }

    pub fn reset(&self) {
        let sessions = self.clear_sessions();
        if sessions.acp.is_some() {
            std::thread::spawn(move || drop(sessions));
        }
    }

    pub fn shutdown(&self) {
        drop(self.clear_sessions());
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.idle.wait_while(state, |state| state.active.is_some()));
    }

    fn clear_sessions(&self) -> Sessions {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cancel) = &state.active {
            cancel.store(true, Ordering::Release);
        }
        state.generation = state.generation.wrapping_add(1);
        std::mem::take(&mut state.sessions)
    }

    fn turn(
        &self,
        sessions: &mut Sessions,
        turn: &Turn,
        cancel: &AtomicBool,
        emit: &dyn Fn(Event),
    ) -> Result<(), AgentError> {
        check_stop(cancel)?;
        let provider = turn.provider;
        let model = turn.model.as_deref();
        let remembers = if turn.api {
            sessions
                .api
                .as_ref()
                .is_some_and(|chat| chat.continues(provider, model))
        } else {
            match provider {
                Provider::Agy => sessions
                    .acp
                    .as_ref()
                    .is_some_and(|acp| acp.model() == model),
                Provider::Claude => continues(&sessions.claude, model),
                Provider::Codex => continues(&sessions.codex, model),
            }
        };
        if !remembers && sessions.turns > 0 {
            emit(Event::Tool(
                "Começando sem lembrar das mensagens anteriores",
            ));
        }
        sessions.turns += 1;
        let images: Vec<_> = turn
            .attachments
            .iter()
            .flat_map(|item| item.media.iter())
            .cloned()
            .collect();
        if turn.api {
            let studio = turn.studio.as_ref().ok_or(AgentError::NoStudio)?;
            let key = settings::load_key(provider)?;
            let system = self.instructions()?;
            let prompt = turn.text(false);
            return Ok(api::run(
                api::Request {
                    provider,
                    key: key.expose(),
                    model,
                    system: &system,
                    prompt: &prompt,
                    images: &images,
                    studio,
                    cancel,
                    emit,
                },
                &mut sessions.api,
            )?);
        }
        if provider == Provider::Agy {
            let mut acp = match sessions.acp.take() {
                Some(acp) if acp.model() == model => acp,
                _ => Acp::start(self, model, cancel)?,
            };
            let result = acp.prompt(turn, cancel, emit);
            if acp.usable() {
                sessions.acp = Some(acp);
            }
            return result;
        }
        let session = match provider {
            Provider::Claude => &mut sessions.claude,
            _ => &mut sessions.codex,
        };
        if !continues(session, model) {
            *session = None;
        }
        let instructions = match session.as_ref() {
            Some(saved) => saved.instructions.clone(),
            None => self.instructions()?,
        };
        let mut config = None;
        let mut command =
            match provider {
                Provider::Claude => {
                    let mut file = tempfile::Builder::new()
                        .suffix(".json")
                        .tempfile_in(&self.folder)?;
                    serde_json::to_writer(file.as_file_mut(), &json!({
                    "mcpServers": { "musia": {"command": self.exe, "args": self.mcp_args()} }
                })).map_err(io::Error::other)?;
                    file.as_file_mut().flush()?;
                    let mut cmd = Command::new("claude");
                    cmd.args([
                        "-p",
                        "--output-format",
                        "stream-json",
                        "--verbose",
                        "--include-partial-messages",
                        "--setting-sources",
                        "",
                        "--strict-mcp-config",
                        "--mcp-config",
                    ])
                    .arg(file.path())
                    .args([
                        "--tools",
                        "",
                        "--allowedTools",
                        "mcp__musia",
                        "--system-prompt",
                        &instructions,
                    ]);
                    if let Some(saved) = session.as_ref() {
                        cmd.args(["--resume", &saved.id]);
                    }
                    if let Some(model) = model {
                        cmd.args(["--model", model]);
                    }
                    if !images.is_empty() {
                        cmd.args(["--input-format", "stream-json"]);
                    }
                    config = Some(file);
                    cmd
                }
                _ => self.codex_command(session.as_ref(), &instructions, model, &images)?,
            };
        let prompt = turn.text(false);
        let input = if provider == Provider::Claude && !images.is_empty() {
            let mut blocks = vec![json!({"type":"text","text":prompt})];
            for image in &images {
                blocks.push(json!({"type":"image","source":{"type":"base64","media_type":image.mime,"data":cli::encode(&image.path)?}}));
            }
            format!(
                "{}\n",
                json!({"type":"user","message":{"role":"user","content":blocks}})
            )
        } else {
            prompt
        };
        let mut process = Process::spawn(&mut command, &self.folder, provider)?;
        let mut stdin = process
            .stdin
            .take()
            .ok_or(io::ErrorKind::BrokenPipe)
            .map_err(io::Error::from)?;
        // A leitura dos eventos segue mesmo se a CLI sair antes de consumir a entrada.
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        let mut id = None;
        let mut done = false;
        let mut acted = false;
        let mut error = String::new();
        let read = loop {
            let line = match process.next_line(cancel) {
                Ok(Some(line)) => line,
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            };
            match parse_event(provider, &line) {
                Ok(Some(StreamEvent::Session(new_id))) => id = Some(new_id),
                Ok(Some(StreamEvent::Text(delta))) => {
                    acted = true;
                    emit(Event::Text(delta));
                }
                Ok(Some(StreamEvent::Tool(tool))) => {
                    acted = true;
                    emit(Event::Tool(tool));
                }
                Ok(Some(StreamEvent::Done)) => done = true,
                Ok(Some(StreamEvent::Error(detail))) => error = detail,
                Ok(None) if provider == Provider::Codex => {
                    if let Ok(value) = serde_json::from_str::<Value>(&line)
                        && value["type"] == "error"
                        && let Some(message) = value["message"].as_str()
                    {
                        error = message.into();
                    }
                }
                Err(_) if error.is_empty() => error = line,
                _ => {}
            }
        };
        // Vale também para um pedido parado no meio: o que ele já fez continua na música.
        if let Some(id) = id
            && (acted || done)
        {
            *session = Some(Saved {
                id,
                instructions,
                model: turn.model.clone(),
            });
        }
        read?;
        let status = process.wait(cancel)?;
        let written = writer.join().ok().and_then(Result::ok).is_some();
        drop(config);
        if !status.success() || !done || !written {
            return Err(process.failure(&error));
        }
        Ok(())
    }

    fn mcp_args(&self) -> [String; 2] {
        ["mcp".into(), self.connection.to_string_lossy().into_owned()]
    }

    fn codex_command(
        &self,
        saved: Option<&Saved>,
        instructions: &str,
        model: Option<&str>,
        images: &[crate::attachments::Media],
    ) -> Result<Command, AgentError> {
        let mut cmd = cli::command(Provider::Codex)?;
        cmd.arg("exec");
        if let Some(saved) = saved {
            cmd.arg("resume").arg(&saved.id);
        } else {
            cmd.args(["--sandbox", "read-only"]);
        }
        cmd.args(["--json", "--ignore-user-config", "--skip-git-repo-check"]);
        // Só as ferramentas do Musia: um anexo malicioso não pode alcançar a conta nem o computador.
        for feature in CODEX_OFF {
            cmd.arg("-c").arg(format!("features.{feature}=false"));
        }
        for (key, value) in [
            ("web_search", json!("disabled")),
            ("sandbox_mode", json!("read-only")),
            ("approval_policy", json!("never")),
            ("developer_instructions", json!(instructions)),
            ("mcp_servers.musia.command", json!(self.exe)),
            ("mcp_servers.musia.args", json!(self.mcp_args())),
            (
                "mcp_servers.musia.default_tools_approval_mode",
                json!("approve"),
            ),
        ] {
            cmd.arg("-c").arg(format!("{key}={}", toml_value(value)));
        }
        if let Some(model) = model {
            cmd.args(["--model", model]);
        }
        for image in images {
            cmd.arg("-i").arg(&image.path);
        }
        cmd.arg("-");
        Ok(cmd)
    }
}

fn continues(session: &Option<Saved>, model: Option<&str>) -> bool {
    session
        .as_ref()
        .is_some_and(|saved| saved.model.as_deref() == model)
}

const CODEX_OFF: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "apps",
    "plugins",
    "remote_plugin",
    "browser_use",
    "browser_use_external",
    "in_app_browser",
    "computer_use",
    "multi_agent",
    "view_image",
    "image_generation",
    "hooks",
    "goals",
    "tool_suggest",
    "skill_mcp_dependency_install",
];

fn toml_value(value: Value) -> String {
    // Escapes de string JSON também são válidos em TOML, exceto controles brutos como DEL.
    value.to_string().replace('\u{7f}', "\\u007f")
}

fn check_stop(cancel: &AtomicBool) -> Result<(), AgentError> {
    if cancel.load(Ordering::Acquire) {
        Err(AgentError::Stopped)
    } else {
        Ok(())
    }
}

#[cfg(windows)]
pub fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
pub fn hide_console(_: &mut Command) {}

struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<io::Result<String>>,
    stderr: Option<std::thread::JoinHandle<()>>,
    diagnostic: Arc<Mutex<String>>,
    provider: Provider,
    reaped: bool,
}

impl Process {
    fn spawn(cmd: &mut Command, cwd: &Path, provider: Provider) -> Result<Self, AgentError> {
        hide_console(cmd);
        cli::subscription_environment(cmd);
        let mut child = cmd
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    AgentError::Missing(provider)
                } else {
                    e.into()
                }
            })?;
        let stdin = child.stdin.take();
        let (send, lines) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        let diagnostic = Arc::new(Mutex::new(String::new()));
        let stderr = child.stderr.take().map(|stderr| {
            let diagnostic = diagnostic.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut tail = diagnostic.lock().unwrap_or_else(|e| e.into_inner());
                    if tail.len() > 8192 {
                        tail.clear();
                    }
                    tail.push_str(&line);
                    tail.push('\n');
                }
            })
        });
        Ok(Self {
            child,
            stdin,
            lines,
            stderr,
            diagnostic,
            provider,
            reaped: false,
        })
    }

    fn next_line(&self, cancel: &AtomicBool) -> Result<Option<String>, AgentError> {
        loop {
            check_stop(cancel)?;
            match self.lines.recv_timeout(Duration::from_millis(50)) {
                Ok(line) => return Ok(Some(line?)),
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn wait(&mut self, cancel: &AtomicBool) -> Result<std::process::ExitStatus, AgentError> {
        loop {
            check_stop(cancel)?;
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                if let Some(stderr) = self.stderr.take() {
                    let _ = stderr.join();
                }
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn failure(&self, detail: &str) -> AgentError {
        let diagnostic = self.diagnostic.lock().unwrap_or_else(|e| e.into_inner());
        let lower = format!("{detail} {diagnostic}").to_lowercase();
        if self.provider == Provider::Claude
            && (lower.contains("oauth session expired") || lower.contains("could not be refreshed"))
        {
            AgentError::ClaudeExpired
        } else if [
            "rate limit",
            "quota",
            "usage limit",
            "limit reached",
            "too many requests",
            "429",
            "out of credits",
            "hit your limit",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            AgentError::Quota(self.provider)
        } else if [
            "not logged in",
            "login required",
            "authentication",
            "failed to authenticate",
            "unauthorized",
            "401",
            "api key",
            "please log in",
            "not authenticated",
            "run /login",
            "login to continue",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            AgentError::Login(self.provider)
        } else {
            let message = if detail.trim().is_empty() {
                diagnostic.trim()
            } else {
                detail.trim()
            };
            AgentError::Protocol(self.provider, message.chars().take(600).collect())
        }
    }

    fn rpc(&mut self, message: &Value, cancel: &AtomicBool) -> Result<(), AgentError> {
        let mut stdin = self
            .stdin
            .take()
            .ok_or(io::ErrorKind::BrokenPipe)
            .map_err(io::Error::from)?;
        let line = message.to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = writeln!(stdin, "{line}").and_then(|()| stdin.flush());
            let _ = tx.send((stdin, result));
        });
        loop {
            check_stop(cancel)?;
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok((stdin, result)) => {
                    self.stdin = Some(stdin);
                    if let Err(error) = result {
                        if error.kind() == io::ErrorKind::BrokenPipe {
                            self.wait(cancel)?;
                            return Err(self.failure(""));
                        }
                        return Err(error.into());
                    }
                    return Ok(());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        #[cfg(windows)]
        {
            let mut kill = Command::new("taskkill.exe");
            hide_console(&mut kill);
            let _ = kill
                .args(["/T", "/F", "/PID", &self.child.id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
