use super::{file_dialog, run_task};
use crate::agent::Agent;
use crate::settings::{EXPORT_FORMATS, Store};
use crate::studio::{Caller, Studio, StudioError};
use crate::{Api, AppWindow};
use serde_json::{Value, json};
use slint::ComponentHandle;
use std::io;
use std::path::Path;

#[derive(Clone, Copy)]
enum FileAction {
    New,
    Demo,
    Open,
    Save,
    Import,
    Export,
}

impl FileAction {
    fn label(self) -> &'static str {
        match self {
            Self::New | Self::Demo => "Preparando a música…",
            Self::Open => "Abrindo a música…",
            Self::Save => "Salvando a música…",
            Self::Import => "Importando áudio…",
            Self::Export => "Exportando a música…",
        }
    }

    fn run(
        self,
        studio: &Studio,
        folder: &Path,
        format: usize,
        dialogs: Dialogs,
    ) -> Result<Option<&'static str>, StudioError> {
        if matches!(self, Self::New | Self::Demo | Self::Open)
            && !keep_changes(studio, folder, &dialogs)?
        {
            return Ok(None);
        }
        if matches!(self, Self::New | Self::Demo) {
            let options = if matches!(self, Self::Demo) {
                json!({"template":"demo"})
            } else {
                json!({"name":"Sem título"})
            };
            studio.run("session.new", options)?;
            return Ok(None);
        }
        if matches!(self, Self::Save)
            && studio.call(Caller::Person, "session.inspect", Value::Null)?["path"].is_string()
        {
            studio.run("session.save", json!({}))?;
            return Ok(Some("Música salva."));
        }
        let &(format_name, extension, bits) =
            EXPORT_FORMATS.get(format).unwrap_or(&EXPORT_FORMATS[0]);
        std::fs::create_dir_all(folder)?;
        let dialog = dialogs.files.set_directory(folder);
        let selection = match self {
            Self::Open => dialog
                .set_title("Abrir música")
                .add_filter("Sessão SoundCraft", &["scraft"])
                .pick_file()
                .map(|path| ("session.open", path, "Música aberta.")),
            Self::Save => dialog
                .set_title("Salvar música")
                .add_filter("Sessão SoundCraft", &["scraft"])
                .set_file_name("Música.scraft")
                .save_file()
                .map(|path| ("session.save", path, "Música salva.")),
            Self::Import => dialog
                .set_title("Importar áudio")
                .add_filter(
                    "Áudio",
                    &["wav", "aif", "aiff", "flac", "mp3", "ogg", "m4a", "opus"],
                )
                .pick_file()
                .map(|path| ("file.import_audio", path, "Áudio importado.")),
            Self::Export => dialog
                .set_title("Exportar música")
                .add_filter(format_name, &[extension])
                .set_file_name(format!("Música.{extension}"))
                .save_file()
                .map(|path| ("file.bounce_mix", path, "Música exportada.")),
            _ => None,
        };
        let Some((command, mut path, success)) = selection else {
            return Ok(None);
        };
        let mut replace = true;
        if path.extension().is_none() {
            let ext = match self {
                Self::Save => Some("scraft"),
                Self::Export => Some(extension),
                _ => None,
            };
            if let Some(ext) = ext {
                path.set_extension(ext);
                replace = false;
                if path.exists() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Escolha o arquivo com sua extensão para confirmar a substituição.",
                    )
                    .into());
                }
            }
        }
        let mut params = json!({"path":path});
        if matches!(self, Self::Save) {
            params["replace"] = json!(replace);
        } else if matches!(self, Self::Export) {
            params["format"] = json!(extension);
            params["bit_depth"] = json!(bits);
        }
        studio.run(command, params)?;
        Ok(Some(success))
    }
}

/// As janelas do sistema, presas à do Musia para não se esconderem atrás dela.
#[derive(Clone)]
pub(super) struct Dialogs {
    files: rfd::FileDialog,
    question: rfd::MessageDialog,
}

impl Dialogs {
    pub(super) fn new(window: &AppWindow) -> Self {
        Self {
            files: file_dialog(window),
            question: rfd::MessageDialog::new()
                .set_parent(&window.window().window_handle())
                .set_title("Musia")
                .set_level(rfd::MessageLevel::Warning)
                .set_buttons(rfd::MessageButtons::YesNoCancel),
        }
    }
}

/// Pergunta o que fazer com alterações ainda não salvas. `false` quando a pessoa desiste.
pub(super) fn keep_changes(
    studio: &Studio,
    folder: &Path,
    dialogs: &Dialogs,
) -> Result<bool, StudioError> {
    let song = studio.call(Caller::Person, "session.inspect", Value::Null)?;
    if song["dirty"] != true {
        return Ok(true);
    }
    let name = song["name"].as_str().unwrap_or("esta música");
    let answer = dialogs
        .question
        .clone()
        .set_description(format!(
            "Salvar as alterações em “{name}” antes de continuar?"
        ))
        .show();
    match answer {
        rfd::MessageDialogResult::Yes => {
            FileAction::Save.run(studio, folder, 0, dialogs.clone())?;
            // Continua com alterações se a pessoa fechou a janela de salvar.
            let song = studio.call(Caller::Person, "session.inspect", Value::Null)?;
            Ok(song["dirty"] != true)
        }
        rfd::MessageDialogResult::No => Ok(true),
        _ => Ok(false),
    }
}

pub(super) fn wire(window: &AppWindow, studio: &Studio, settings: &Store, agent: &Agent) {
    let api = window.global::<Api>();
    let file = |action: FileAction| {
        let weak = window.as_weak();
        let studio = studio.clone();
        let settings = settings.clone();
        let agent = agent.clone();
        move || {
            if let Some(window) = weak.upgrade() {
                let dialogs = Dialogs::new(&window);
                let agent = agent.clone();
                let studio = studio.clone();
                let settings = settings.snapshot();
                run_task(&window, action.label(), move || {
                    if matches!(
                        action,
                        FileAction::New | FileAction::Demo | FileAction::Open
                    ) {
                        // Senão o agente continuaria o pedido na música errada.
                        agent.finish_turn();
                    }
                    action.run(&studio, &studio.folder(), settings.export_format, dialogs)
                });
            }
        }
    };
    api.on_new_song(file(FileAction::New));
    api.on_open_demo(file(FileAction::Demo));
    api.on_open_song(file(FileAction::Open));
    api.on_save_song(file(FileAction::Save));
    api.on_import_audio(file(FileAction::Import));
    api.on_export_song(file(FileAction::Export));
}
