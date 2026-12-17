use super::{AppError, run_task, status};
use crate::agent::{self, Agent, Provider};
use crate::settings::{self, EXPORT_FORMATS, ProviderPrefs, Store};
use crate::studio::Studio;
use crate::{Api, AppWindow, Provider as Row};
use serde_json::json;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};

fn strings(data: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        data.into_iter().map(SharedString::from).collect::<Vec<_>>(),
    ))
}

fn provider(index: i32) -> Option<Provider> {
    usize::try_from(index)
        .ok()
        .and_then(|i| Provider::ALL.get(i))
        .copied()
}

fn edit_row(window: &AppWindow, provider: Provider, change: impl FnOnce(&mut Row)) {
    let model = window.global::<Api>().get_providers();
    if let Some(rows) = model.as_any().downcast_ref::<VecModel<Row>>()
        && let Some(mut row) = rows.row_data(provider.index())
    {
        change(&mut row);
        rows.set_row_data(provider.index(), row);
    }
}

fn basic(p: Provider, prefs: &ProviderPrefs) -> Row {
    Row {
        name: p.name().into(),
        company: p.company().into(),
        use_api: prefs.use_api,
        model_index: -1,
        ..Default::default()
    }
}

fn refresh_provider(
    window: &slint::Weak<AppWindow>,
    store: &Store,
    data: &Path,
    p: Provider,
    fetch: bool,
) {
    let window = window.clone();
    let store = store.clone();
    let data = data.to_owned();
    std::thread::spawn(move || {
        let prefs = store.snapshot().providers[p.index()].clone();
        let installed = agent::installed(p);
        let key = settings::load_key(p);
        let has_key = key.is_ok();
        let hint = key
            .as_ref()
            .map_or_else(|_| String::new(), settings::Key::hint);
        let models = if fetch && prefs.use_api {
            key.as_ref()
                .map(|key| crate::api::models(p, key.expose()).map_err(|error| error.to_string()))
                .ok()
        } else if !prefs.use_api && (fetch && installed || p == Provider::Claude) {
            Some(agent::subscription_models(p, &data).map_err(|error| error.to_string()))
        } else {
            None
        };
        let mut label = if prefs.use_api {
            if has_key {
                "Chave cadastrada"
            } else {
                "Falta a chave"
            }
        } else if installed {
            "CLI instalada"
        } else {
            "CLI ausente"
        }
        .to_owned();
        let mut failed = if prefs.use_api { !has_key } else { !installed };
        let models = match models {
            Some(Ok(models)) => Some(models),
            Some(Err(error)) => {
                label = error;
                failed = true;
                None
            }
            None => None,
        };
        let _ = window.upgrade_in_event_loop(move |window| {
            let latest = &store.snapshot().providers[p.index()];
            if latest.use_api != prefs.use_api {
                return;
            }
            edit_row(&window, p, |row| {
                row.use_api = prefs.use_api;
                row.installed = installed;
                row.has_key = has_key;
                row.key_hint = hint.into();
                if !row.testing {
                    row.status = label.into();
                    row.status_is_error = failed;
                }
                if let Some(mut models) = models {
                    if let Some(current) = &latest.model
                        && !models.contains(current)
                    {
                        models.insert(0, current.clone());
                    }
                    row.model_index = latest
                        .model
                        .as_ref()
                        .and_then(|current| models.iter().position(|name| name == current))
                        .and_then(|i| i32::try_from(i).ok())
                        .unwrap_or(-1);
                    row.models = strings(models);
                }
            });
        });
    });
}

fn refresh_settings(
    window: &AppWindow,
    studio: &Studio,
    store: &Store,
    agent: &Agent,
    data: &Path,
) {
    let weak = window.as_weak();
    let api = window.global::<Api>();
    let saved = store.snapshot();
    api.set_songs_folder(saved.songs_folder.to_string_lossy().as_ref().into());
    api.set_export_format_index(i32::try_from(saved.export_format).unwrap_or_default());
    api.set_settings_open(true);
    for p in Provider::ALL {
        refresh_provider(&weak, store, data, p, true);
    }
    let studio = studio.clone();
    let agent = agent.clone();
    std::thread::spawn(move || {
        let outputs = studio.audio_outputs();
        let prompt = agent.instructions();
        let _ = weak.upgrade_in_event_loop(move |window| {
            let api = window.global::<Api>();
            match outputs {
                Ok(outputs) => {
                    let current = outputs
                        .iter()
                        .position(|name| *name == saved.audio_device)
                        .unwrap_or_default();
                    api.set_audio_outputs(strings(outputs));
                    api.set_audio_output_index(i32::try_from(current).unwrap_or_default());
                }
                Err(e) => status(&window, &e.to_string(), true),
            }
            match prompt {
                Ok(prompt) => api.set_producer_prompt(prompt.into()),
                Err(e) => status(&window, &e.to_string(), true),
            }
        });
    });
}

fn report<E: std::fmt::Display + Send + 'static>(
    weak: &slint::Weak<AppWindow>,
    result: Result<(), E>,
) -> bool {
    if let Err(error) = result {
        let text = error.to_string();
        let _ = weak.upgrade_in_event_loop(move |window| status(&window, &text, true));
        false
    } else {
        true
    }
}

pub(super) fn wire(window: &AppWindow, studio: &Studio, agent: &Agent, store: &Store, data: &Path) {
    let saved = store.snapshot();
    let api = window.global::<Api>();
    api.set_providers(ModelRc::new(VecModel::from(
        Provider::ALL
            .map(|p| basic(p, &saved.providers[p.index()]))
            .to_vec(),
    )));
    api.set_export_formats(strings(EXPORT_FORMATS.map(|(name, _, _)| name.to_owned())));
    api.set_version(env!("CARGO_PKG_VERSION").into());
    for p in Provider::ALL {
        refresh_provider(&window.as_weak(), store, data, p, false);
    }
    api.on_open_settings({
        let weak = window.as_weak();
        let store = store.clone();
        let studio = studio.clone();
        let agent = agent.clone();
        let data = data.to_owned();
        move || {
            if let Some(window) = weak.upgrade() {
                refresh_settings(&window, &studio, &store, &agent, &data)
            }
        }
    });
    wire_providers(window, agent, store, data);
    wire_storage(window, studio, agent, store);
}

fn wire_providers(window: &AppWindow, agent: &Agent, store: &Store, data: &Path) {
    let api = window.global::<Api>();
    api.on_set_provider_api({
        let weak = window.as_weak();
        let store = store.clone();
        let data = data.to_owned();
        move |index, value| {
            let Some(p) = provider(index) else { return };
            let (weak, store, data) = (weak.clone(), store.clone(), data.clone());
            std::thread::spawn(move || {
                if report(
                    &weak,
                    store.update(|s| {
                        let prefs = &mut s.providers[p.index()];
                        if prefs.use_api != value {
                            prefs.use_api = value;
                            prefs.model = None;
                        }
                    }),
                ) {
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        edit_row(&window, p, |row| {
                            row.use_api = value;
                            row.model_index = -1;
                            row.models = ModelRc::default();
                        })
                    });
                    refresh_provider(&weak, &store, &data, p, true);
                }
            });
        }
    });
    api.on_save_key({
        let weak = window.as_weak();
        let store = store.clone();
        let data = data.to_owned();
        move |index, key| {
            let Some(p) = provider(index) else { return };
            let key = key.to_string();
            let (weak, store, data) = (weak.clone(), store.clone(), data.clone());
            std::thread::spawn(move || {
                if report(&weak, settings::save_key(p, &key)) {
                    refresh_provider(&weak, &store, &data, p, true);
                }
            });
        }
    });
    api.on_remove_key({
        let weak = window.as_weak();
        let store = store.clone();
        let data = data.to_owned();
        move |index| {
            let Some(p) = provider(index) else { return };
            let (weak, store, data) = (weak.clone(), store.clone(), data.clone());
            std::thread::spawn(move || {
                if report(&weak, settings::remove_key(p)) {
                    refresh_provider(&weak, &store, &data, p, true);
                }
            });
        }
    });
    api.on_set_model({
        let weak = window.as_weak();
        let store = store.clone();
        move |index, model_index| {
            let (Some(p), Some(window)) = (provider(index), weak.upgrade()) else {
                return;
            };
            let model = usize::try_from(model_index)
                .ok()
                .and_then(|i| {
                    window
                        .global::<Api>()
                        .get_providers()
                        .row_data(p.index())?
                        .models
                        .row_data(i)
                })
                .map(|name| name.to_string());
            if model.is_none() && model_index != -1 {
                return;
            }
            let (weak, store) = (weak.clone(), store.clone());
            std::thread::spawn(move || {
                if report(
                    &weak,
                    store.update(|s| s.providers[p.index()].model = model),
                ) {
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        edit_row(&window, p, |row| row.model_index = model_index)
                    });
                }
            });
        }
    });
    api.on_test_provider({
        let weak = window.as_weak();
        let agent = agent.clone();
        let store = store.clone();
        move |index| {
            let (Some(p), Some(window)) = (provider(index), weak.upgrade()) else {
                return;
            };
            if window
                .global::<Api>()
                .get_providers()
                .row_data(p.index())
                .is_some_and(|row| row.testing)
            {
                return;
            }
            edit_row(&window, p, |row| {
                row.testing = true;
                row.status = "Testando…".into();
                row.status_is_error = false;
            });
            let weak = weak.clone();
            let agent = agent.clone();
            let prefs = store.snapshot().providers[p.index()].clone();
            std::thread::spawn(move || {
                let result = if prefs.use_api {
                    settings::load_key(p)
                        .map_err(|e| e.to_string())
                        .and_then(|key| {
                            crate::api::test(p, key.expose(), prefs.model.as_deref())
                                .map_err(|e| e.to_string())
                        })
                } else {
                    agent
                        .test_subscription(p, prefs.model)
                        .map_err(|e| e.to_string())
                };
                let _ = weak.upgrade_in_event_loop(move |window| {
                    edit_row(&window, p, |row| {
                        row.testing = false;
                        row.status_is_error = result.is_err();
                        row.status = result.err().unwrap_or_else(|| "Conectado".into()).into();
                    })
                });
            });
        }
    });
    api.on_login_provider({
        let weak = window.as_weak();
        let data = data.to_owned();
        move |index| {
            let Some(p) = provider(index) else { return };
            let (weak, data) = (weak.clone(), data.clone());
            std::thread::spawn(move || {
                report(&weak, agent::login(p, &data));
            });
        }
    });
}

fn wire_storage(window: &AppWindow, studio: &Studio, agent: &Agent, store: &Store) {
    let api = window.global::<Api>();
    api.on_set_export_format({
        let weak = window.as_weak();
        let store = store.clone();
        move |index| {
            let Some(value) = usize::try_from(index)
                .ok()
                .filter(|i| *i < EXPORT_FORMATS.len())
            else {
                return;
            };
            let (weak, store) = (weak.clone(), store.clone());
            std::thread::spawn(move || {
                if report(&weak, store.update(|s| s.export_format = value)) {
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.global::<Api>().set_export_format_index(index)
                    });
                }
            });
        }
    });
    api.on_set_audio_output({
        let weak = window.as_weak();
        let store = store.clone();
        let studio = studio.clone();
        move |index| {
            let (weak, store, studio) = (weak.clone(), store.clone(), studio.clone());
            std::thread::spawn(move || {
                let result = (|| -> Result<(), AppError> {
                    let label = studio.run("musia.set-audio-output", json!({"index":index}))?;
                    store.update(|s| {
                        s.audio_device = match (index, label.as_str()) {
                            (1.., Some(label)) => label.into(),
                            _ => String::new(),
                        }
                    })?;
                    Ok(())
                })();
                if report(&weak, result) {
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.global::<Api>().set_audio_output_index(index)
                    });
                }
            });
        }
    });
    api.on_choose_songs_folder({
        let weak = window.as_weak();
        let store = store.clone();
        let studio = studio.clone();
        let agent = agent.clone();
        move || {
            let Some(window) = weak.upgrade() else { return };
            if window.global::<Api>().get_thinking() {
                status(&window, "Pare a conversa antes de trocar a pasta.", false);
                return;
            }
            let (weak, store, studio, agent) =
                (weak.clone(), store.clone(), studio.clone(), agent.clone());
            let dialog = super::file_dialog(&window);
            run_task(&window, "Escolhendo a pasta…", move || {
                let before = store.snapshot().songs_folder;
                let Some(folder) = dialog.set_directory(&before).pick_folder() else {
                    return Ok::<_, AppError>(None);
                };
                change_folder(&store, &studio, folder.clone(), &before)?;
                agent.reset();
                let _ = weak.upgrade_in_event_loop(move |window| {
                    window
                        .global::<Api>()
                        .set_songs_folder(folder.to_string_lossy().as_ref().into())
                });
                Ok(Some("Pasta das músicas atualizada."))
            });
        }
    });
    let weak = window.as_weak();
    let store = store.clone();
    let agent = agent.clone();
    let edit_prompt = move |prompt: Option<String>| {
        if let Some(owner) = weak.upgrade() {
            let (store, agent) = (store.clone(), agent.clone());
            run_task(&owner, "Atualizando as instruções…", {
                let weak = weak.clone();
                move || {
                    match prompt {
                        Some(ref text) => store.set_prompt(text)?,
                        None => store.reset_prompt()?,
                    }
                    let text = agent.instructions()?;
                    let _ = weak.upgrade_in_event_loop(move |window| {
                        window.global::<Api>().set_producer_prompt(text.into())
                    });
                    Ok::<_, AppError>(Some("Instruções do produtor atualizadas."))
                }
            });
        }
    };
    api.on_save_producer_prompt({
        let edit_prompt = edit_prompt.clone();
        move |prompt| edit_prompt(Some(prompt.to_string()))
    });
    api.on_reset_producer_prompt(move || edit_prompt(None));
}

fn change_folder(
    store: &Store,
    studio: &Studio,
    folder: PathBuf,
    before: &Path,
) -> Result<(), AppError> {
    if store.holds_app_data(&folder) {
        return Err(crate::settings::Error::AppFolder.into());
    }
    studio.set_folder(&folder)?;
    if let Err(error) = store.update(|s| s.songs_folder = folder) {
        studio.set_folder(before)?;
        return Err(error.into());
    }
    Ok(())
}
