//! O estúdio mantém o documento e o Player numa thread. A janela e o MCP passam por aqui.

mod agent_rules;
mod editor;
mod effects;
mod transport;
mod view;
mod waveform;

use editor::Editor;
pub use effects::{available_effects, available_instruments};
pub use view::{
    ClipView, EffectParamView, EffectView, MarkerView, OpenEffectView, SongView, TrackView, Update,
};

use serde_json::{Value, json};
use soundcraft_engine::file_access::{self, AutomationRoots};
use soundcraft_engine::{Engine, inspect};
use soundcraft_model::TrackId;
use soundcraft_playback::{AudioConfig, MeterSnapshot, Player};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use transport::OutputChoice;
use waveform::Waveforms;

const TICK: Duration = Duration::from_millis(33);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    Person,
    Agent,
}

#[derive(Debug, thiserror::Error)]
pub enum StudioError {
    #[error("falha de E/S: {0}")]
    Io(#[from] std::io::Error),
    #[error("pasta do estúdio: {0}")]
    Roots(#[from] file_access::RootError),
    #[error("o estúdio foi fechado")]
    Closed,
    #[error("falta o nome do comando")]
    MissingCommand,
    #[error("{0} não existe no Musia")]
    Unsupported(String),
    #[error("o Musia ainda não grava voz")]
    Recording,
    #[error("o agente só pode usar instrumentos e efeitos internos do Musia")]
    HostedPlugin,
    #[error("o agente não pode usar esse arquivo: {0}")]
    AgentFile(String),
    #[error("cópia de segurança: {0}")]
    Backup(String),
    #[error("valor inválido para {0}")]
    InvalidField(&'static str),
    #[error("a faixa, o efeito ou a opção não está mais disponível")]
    InvalidIndex,
    #[error("o trecho não está mais disponível")]
    MissingClip,
    #[error("o trecho está bloqueado")]
    LockedClip,
    #[error("escolha um intervalo válido da música")]
    InvalidRange,
    #[error("o Musia não conseguiu abrir a saída de áudio selecionada")]
    AudioOutput,
    #[error("não foi possível editar o trecho: {0}")]
    Edit(&'static str),
    #[error(transparent)]
    Engine(#[from] soundcraft_engine::EngineError),
}

type Answer = Result<Value, StudioError>;

struct Request {
    method: String,
    params: Value,
    caller: Caller,
    reply: Option<Sender<Answer>>,
}

#[derive(Clone)]
pub struct Studio {
    tx: Sender<Request>,
    folder: Arc<RwLock<PathBuf>>,
}

impl Studio {
    /// Abre o estúdio. Com audio:false, nem o driver nem a lista de dispositivos são abertos.
    pub fn open(
        folder: &Path,
        audio: bool,
        on_update: impl Fn(Update) + Send + 'static,
    ) -> Result<Self, StudioError> {
        let roots = scoped_folder(folder)?;
        let waves = Waveforms::new()?;
        let folder = Arc::new(RwLock::new(folder.to_owned()));
        let (tx, rx) = channel();
        let studio = Self {
            tx,
            folder: folder.clone(),
        };
        std::thread::Builder::new()
            .name("estúdio".into())
            .spawn(move || {
                Room::new(roots, folder, audio, waves).run(&rx, &on_update);
            })?;
        Ok(studio)
    }

    pub fn folder(&self) -> PathBuf {
        folder_path(&self.folder)
    }

    pub fn set_folder(&self, folder: &Path) -> Result<(), StudioError> {
        self.call(
            Caller::Person,
            "musia.folder",
            json!({"path":folder.to_string_lossy()}),
        )?;
        Ok(())
    }

    pub fn audio_outputs(&self) -> Result<Vec<String>, StudioError> {
        let result = self.call(Caller::Person, "musia.audio-outputs", Value::Null)?;
        Ok(result
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect())
    }

    pub fn set_audio_output(&self, label: Option<&str>) -> Result<(), StudioError> {
        self.run("musia.set-audio-output", json!({"label":label}))?;
        Ok(())
    }

    pub fn call(&self, caller: Caller, method: &str, params: Value) -> Answer {
        let (reply, answer) = channel();
        self.tx
            .send(Request {
                method: method.into(),
                params,
                caller,
                reply: Some(reply),
            })
            .map_err(|_| StudioError::Closed)?;
        answer.recv().map_err(|_| StudioError::Closed)?
    }

    pub fn run(&self, command: &str, params: Value) -> Answer {
        self.call(
            Caller::Person,
            "engine.execute",
            json!({"command":command,"params":params}),
        )
    }

    /// Enfileira uma ação da interface sem esperar pelo motor.
    pub fn post(&self, command: &str, params: Value) {
        let _ = self.tx.send(Request {
            method: "engine.execute".into(),
            params: json!({"command":command,"params":params}),
            caller: Caller::Person,
            reply: None,
        });
    }
}

struct Room {
    engine: Engine,
    player: Option<Player>,
    roots: Arc<AutomationRoots>,
    folder: Arc<RwLock<PathBuf>>,
    player_revision: u64,
    sent_state: Option<SongState>,
    sent_song: Option<SongView>,
    meters: MeterSnapshot,
    editor: Editor,
    waveforms: Waveforms,
    outputs: Vec<OutputChoice>,
    output_config: AudioConfig,
    output_lost: bool,
}

#[derive(PartialEq)]
struct SongState {
    revision: u64,
    path: Option<String>,
    dirty: bool,
    can_undo: bool,
    can_redo: bool,
    effect: Option<(TrackId, usize)>,
}

impl Room {
    fn new(
        roots: Arc<AutomationRoots>,
        folder: Arc<RwLock<PathBuf>>,
        audio: bool,
        waveforms: Waveforms,
    ) -> Self {
        let engine = Engine::default();
        let player = audio.then(|| Player::new(engine.session_arc()));
        Room {
            player_revision: engine.revision,
            engine,
            player,
            roots,
            folder,
            sent_state: None,
            sent_song: None,
            meters: MeterSnapshot::default(),
            editor: Editor::default(),
            waveforms,
            outputs: Vec::new(),
            output_config: AudioConfig::default(),
            output_lost: false,
        }
    }

    fn run(mut self, rx: &Receiver<Request>, on_update: &dyn Fn(Update)) {
        let mut next_tick = Instant::now();
        loop {
            let now = Instant::now();
            if now >= next_tick {
                self.publish(on_update);
                next_tick = now + TICK;
            }
            match rx.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
                Ok(request) => self.serve(request, on_update),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn serve(&mut self, request: Request, on_update: &dyn Fn(Update)) {
        let Request {
            method,
            params,
            caller,
            reply,
        } = request;
        let roots = (caller == Caller::Agent).then(|| self.roots.clone());
        let result = file_access::confine(roots.as_ref(), || self.answer(caller, &method, &params));
        self.sync_player();
        if let Some(reply) = reply {
            let _ = reply.send(result);
        } else if let Err(error) = result {
            on_update(Update::Error(error.to_string()));
        }
    }

    fn answer(&mut self, caller: Caller, method: &str, params: &Value) -> Answer {
        match method {
            "musia.backup" if caller == Caller::Person => {
                self.back_up()?;
                Ok(Value::Null)
            }
            "musia.folder" if caller == Caller::Person => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or(StudioError::InvalidField("path"))?;
                let path = Path::new(path);
                let roots = scoped_folder(path)?;
                self.roots = roots;
                *self.folder.write().unwrap_or_else(|e| e.into_inner()) = path.to_owned();
                Ok(Value::Null)
            }
            "musia.audio-outputs" if caller == Caller::Person => Ok(self.outputs()),
            "engine.execute" => self.engine_command(caller, params),
            "engine.commands" => Ok(self.engine.execute("engine.commands", params)?),
            "engine.parity" => Ok(soundcraft_engine::catalog::parity_json()),
            "agent.folders" => Ok(soundcraft_automation::agents::folders_answer(Some(
                &self.roots,
            ))),
            "session.inspect" => Ok(inspect::session(
                &self.engine,
                params.get("detail").and_then(Value::as_str) == Some("full"),
            )),
            other => Err(StudioError::Unsupported(other.into())),
        }
    }

    fn engine_command(&mut self, caller: Caller, params: &Value) -> Answer {
        let id = params
            .get("command")
            .and_then(Value::as_str)
            .ok_or(StudioError::MissingCommand)?;
        let mut p = params.get("params").cloned().unwrap_or_else(|| json!({}));

        if let Some(cmd) = id.strip_prefix("musia.") {
            if caller == Caller::Agent {
                return Err(StudioError::Unsupported(id.into()));
            }
            return if cmd == "set-audio-output" {
                self.set_output(&p)
            } else {
                self.edit(cmd, &p)
            };
        }
        self.end_control();
        // Sem intervalo, o motor exportaria só o trecho selecionado.
        if matches!(id, "file.bounce_mix" | "file.bounce_stems")
            && let Some(p) = p.as_object_mut()
            && !p.contains_key("start")
            && !p.contains_key("end")
        {
            p.insert("start".into(), json!(0));
            p.insert(
                "end".into(),
                json!(self.engine.session().content_end().max(1)),
            );
        }
        if id == "transport.record" {
            return Err(StudioError::Recording);
        }
        if soundcraft_engine::cmd::needs_window(id) {
            return Err(StudioError::Unsupported(id.into()));
        }
        if caller == Caller::Agent {
            agent_rules::check(&folder_path(&self.folder), id, &mut p)?;
        }
        if matches!(
            id,
            "session.new" | "session.open" | "session.close" | "session.revert"
        ) {
            self.back_up()?;
        }
        Ok(self.engine.execute(id, &p)?)
    }

    fn back_up(&mut self) -> Result<(), StudioError> {
        if !self.engine.is_dirty() {
            return Ok(());
        }
        let songs = folder_path(&self.folder);
        self.back_up_in(&songs).or_else(|error| {
            // A pasta pode estar num pendrive que saiu: o trabalho vai para a pasta do app.
            match dirs::data_local_dir() {
                Some(data) => self.back_up_in(&data.join("Musia")),
                None => Err(error),
            }
        })
    }

    fn back_up_in(&mut self, folder: &Path) -> Result<(), StudioError> {
        let backups = folder.join("Backups");
        file_access::check_write(&backups).map_err(StudioError::Backup)?;
        std::fs::create_dir_all(&backups)?;
        let folder = tempfile::Builder::new()
            .prefix("musica-")
            .tempdir_in(&backups)?;
        let path = folder.path().join("musica.scraft");
        self.engine
            .execute("session.save_copy", &json!({"path":path.to_string_lossy()}))
            .map_err(|e| StudioError::Backup(e.to_string()))?;
        let _ = folder.keep();
        prune(&backups);
        Ok(())
    }

    fn publish(&mut self, on_update: &dyn Fn(Update)) {
        let engine = &self.engine;
        let state = SongState {
            revision: engine.revision,
            path: engine.path.clone(),
            dirty: engine.is_dirty(),
            can_undo: engine.can_undo(),
            can_redo: engine.can_redo(),
            effect: self.editor.effect,
        };
        if self.waveforms.collect() || self.sent_state.as_ref() != Some(&state) {
            self.sent_state = Some(state);
            self.waveforms.begin();
            let song = view::song_view(engine, &self.editor, &mut self.waveforms);
            self.waveforms.finish();
            if self.sent_song.as_ref() != Some(&song) {
                self.sent_song = Some(song.clone());
                on_update(Update::Song(song));
            }
        }
        if self.lost_output() {
            on_update(Update::Error(
                "A saída de som parou. Confira o aparelho e escolha a saída de novo em Configurações."
                    .into(),
            ));
        }
        on_update(self.transport());
    }
}

fn scoped_folder(folder: &Path) -> Result<Arc<AutomationRoots>, StudioError> {
    std::fs::create_dir_all(folder)?;
    Ok(AutomationRoots::new(&[folder], &[folder])?.unwrap_or_else(AutomationRoots::none))
}

/// Guarda só as cópias mais recentes.
fn prune(backups: &Path) {
    const KEPT: usize = 20;
    let mut copies: Vec<_> = std::fs::read_dir(backups)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("musica-"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    copies.sort_unstable_by(|a, b| b.cmp(a));
    for (_, path) in copies.into_iter().skip(KEPT) {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn folder_path(folder: &RwLock<PathBuf>) -> PathBuf {
    folder.read().unwrap_or_else(|e| e.into_inner()).clone()
}
