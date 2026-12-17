mod chat;
mod editor;
mod files;
mod preferences;

pub use chat::append_message;
pub use editor::show_song;

use crate::agent::Agent;
use crate::bridge;
use crate::settings::Store;
use crate::studio::{Caller, SongView, Studio, StudioError};
use crate::{Api, AppWindow};
use serde_json::Value;
use slint::{CloseRequestResponse, ComponentHandle};
use std::io;
use std::sync::{Arc, Mutex};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("The Musia data directory could not be located.")]
    DataFolder,
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Studio(#[from] StudioError),
    #[error(transparent)]
    Window(#[from] slint::PlatformError),
    #[error(transparent)]
    Settings(#[from] crate::settings::Error),
}

pub fn run() -> Result<(), AppError> {
    let data = dirs::data_local_dir()
        .ok_or(AppError::DataFolder)?
        .join("Musia");
    std::fs::create_dir_all(&data)?;
    let settings = Store::open(data.clone())?;
    let mut saved = settings.snapshot();
    // A escolhida pode estar num pendrive que não está mais aí.
    let (folder, replaced_folder) = settings.ready_folder()?;
    saved.songs_folder = folder;
    let connection_dir = tempfile::Builder::new()
        .prefix("ponte-")
        .tempdir_in(&data)?;
    let connection = connection_dir.path().join("connection.json");
    let agent = Agent::new(data.clone(), std::env::current_exe()?, connection.clone());
    std::env::set_current_dir(&data)?;
    let window = AppWindow::new()?;
    let weak = window.as_weak();
    let studio = Studio::open(&saved.songs_folder, true, {
        let previous = Arc::new(Mutex::new(SongView::default()));
        move |update| {
            let previous = previous.clone();
            let _ = weak.upgrade_in_event_loop(move |window| {
                editor::update(
                    &window,
                    update,
                    &mut previous.lock().unwrap_or_else(|e| e.into_inner()),
                );
            });
        }
    })?;
    let bridge = Arc::new(bridge::serve(studio.clone(), &connection)?);
    editor::wire(&window, &studio);
    files::wire(&window, &studio, &settings, &agent);
    chat::wire(&window, &studio, &agent, &settings);
    preferences::wire(&window, &studio, &agent, &settings, &data);
    if !saved.audio_device.is_empty() {
        studio.post(
            "musia.set-audio-output",
            serde_json::json!({"label":saved.audio_device}),
        );
    }
    if replaced_folder {
        status(
            &window,
            "A pasta das músicas não está disponível. Escolha outra em Configurações.",
            true,
        );
    }

    window.window().on_close_requested({
        let weak = window.as_weak();
        let agent = agent.clone();
        move || {
            let Some(window) = weak.upgrade() else {
                return CloseRequestResponse::HideWindow;
            };
            if window.global::<Api>().get_busy() {
                status(&window, "Espere terminar para fechar o Musia.", false);
            } else {
                let dialogs = files::Dialogs::new(&window);
                let bridge = bridge.clone();
                let agent = agent.clone();
                let studio = studio.clone();
                run_task(&window, "Fechando…", move || {
                    agent.finish_turn();
                    if !files::keep_changes(&studio, &studio.folder(), &dialogs)? {
                        return Ok::<_, StudioError>(None);
                    }
                    bridge.accept_calls(false);
                    agent.shutdown();
                    // A pessoa já decidiu não salvar; a cópia é só uma segunda chance.
                    let _ = studio.call(Caller::Person, "musia.backup", Value::Null);
                    let _ = slint::quit_event_loop();
                    Ok(None)
                });
            }
            CloseRequestResponse::KeepWindowShown
        }
    });
    let result = window.run();
    agent.shutdown();
    Ok(result?)
}

fn file_dialog(window: &AppWindow) -> rfd::FileDialog {
    rfd::FileDialog::new().set_parent(&window.window().window_handle())
}

fn status(window: &AppWindow, message: &str, error: bool) {
    let api = window.global::<Api>();
    api.set_status(message.into());
    api.set_status_is_error(error);
}

fn run_task<E: std::fmt::Display + Send + 'static>(
    window: &AppWindow,
    label: &'static str,
    task: impl FnOnce() -> Result<Option<&'static str>, E> + Send + 'static,
) {
    let api = window.global::<Api>();
    if api.get_busy() {
        return;
    }
    api.set_busy(true);
    status(window, label, false);
    let weak = window.as_weak();
    if let Err(error) = std::thread::Builder::new()
        .name("arquivo".into())
        .spawn(move || {
            let result = task();
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.global::<Api>().set_busy(false);
                match result {
                    Ok(message) => status(&window, message.unwrap_or_default(), false),
                    Err(error) => status(&window, &error.to_string(), true),
                }
            });
        })
    {
        api.set_busy(false);
        status(window, &error.to_string(), true);
    }
}
