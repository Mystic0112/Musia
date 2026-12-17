use super::{run_task, status};
use crate::agent::{Agent, Event, Provider, Turn};
use crate::attachments::{self, Attachment, Kind};
use crate::settings::Store;
use crate::studio::Studio;
use crate::{Api, AppWindow, Attachment as Row, Author, MediaKind, Message};
use serde_json::json;
use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct Entry {
    attachment: Attachment,
    thumb: Option<Arc<Thumbnail>>,
}

struct Thumbnail {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Thumbnail {
    fn load(path: &Path) -> Option<Self> {
        let image = image::open(path).ok()?.into_rgba8();
        let (width, height) = image.dimensions();
        Some(Self {
            width,
            height,
            rgba: image.into_raw(),
        })
    }

    fn image(&self) -> Image {
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            self.width,
            self.height,
        ))
    }
}

impl Entry {
    fn row(&self) -> Row {
        let item = &self.attachment;
        Row {
            id: item.id,
            name: item.name.as_str().into(),
            detail: item.detail.as_str().into(),
            kind: match item.kind {
                Kind::Image => MediaKind::Image,
                Kind::Audio => MediaKind::Audio,
                Kind::Video => MediaKind::Video,
            },
            ready: item.copied.is_some(),
            thumb: self
                .thumb
                .as_ref()
                .map_or_else(Image::default, |thumb| thumb.image()),
        }
    }
}

#[derive(Default)]
struct Draft {
    order: Vec<i32>,
    entries: HashMap<i32, Entry>,
}

impl Draft {
    fn rows(&self) -> Vec<Row> {
        self.order
            .iter()
            .filter_map(|id| self.entries.get(id))
            .map(Entry::row)
            .collect()
    }
}

pub fn append_message(window: &AppWindow, author: Author, text: SharedString, merge: bool) {
    append(window, author, text, ModelRc::default(), merge);
}

fn append(
    window: &AppWindow,
    author: Author,
    text: SharedString,
    attachments: ModelRc<Row>,
    merge: bool,
) {
    let api = window.global::<Api>();
    let model = api.get_messages();
    let Some(rows) = model.as_any().downcast_ref::<VecModel<Message>>() else {
        api.set_messages(ModelRc::new(VecModel::from(vec![Message {
            author,
            text,
            attachments,
        }])));
        return;
    };
    if let Some(index) = rows.row_count().checked_sub(1)
        && let Some(mut last) = rows.row_data(index)
        && last.author == author
    {
        if author == Author::Tool && last.text == text {
            return;
        }
        if merge {
            last.text += text.as_str();
            rows.set_row_data(index, last);
            return;
        }
    }
    rows.push(Message {
        author,
        text,
        attachments,
    });
}

pub(super) fn wire(window: &AppWindow, studio: &Studio, agent: &Agent, settings: &Store) {
    let api = window.global::<Api>();
    api.set_messages(ModelRc::new(VecModel::default()));
    api.set_attachments(ModelRc::new(VecModel::default()));
    api.set_agent_index(
        i32::try_from(
            settings
                .snapshot()
                .initial_agent
                .min(Provider::ALL.len() - 1),
        )
        .unwrap_or_default(),
    );

    let generation = Arc::new(AtomicU64::new(0));
    let draft = Arc::new(Mutex::new(Draft::default()));
    wire_attachments(window, studio, &draft);

    api.on_agent_changed({
        let settings = settings.clone();
        let weak = window.as_weak();
        move |index| {
            if let Ok(index) = usize::try_from(index)
                && index < Provider::ALL.len()
                && let Some(window) = weak.upgrade()
            {
                window.global::<Api>().set_agent_index(index as i32);
                let settings = settings.clone();
                let weak = weak.clone();
                std::thread::spawn(move || {
                    if let Err(error) = settings.update(|s| s.initial_agent = index) {
                        let _ = weak.upgrade_in_event_loop(move |window| {
                            status(&window, &error.to_string(), true)
                        });
                    }
                });
            }
        }
    });
    api.on_send({
        let weak = window.as_weak();
        let studio = studio.clone();
        let agent = agent.clone();
        let settings = settings.clone();
        let generation = generation.clone();
        let draft = draft.clone();
        move |text| {
            let Some(window) = weak.upgrade() else {
                return false;
            };
            let api = window.global::<Api>();
            let prompt = text.trim();
            if api.get_thinking() || api.get_busy() {
                return false;
            }
            let mut draft = draft.lock().unwrap_or_else(|e| e.into_inner());
            let attachments: Vec<_> = draft
                .order
                .iter()
                .filter_map(|id| draft.entries.get(id))
                .map(|entry| entry.attachment.clone())
                .collect();
            if prompt.is_empty() && attachments.is_empty() {
                return false;
            }
            if attachments.iter().any(|item| item.copied.is_none()) {
                status(&window, "Aguarde o preparo dos anexos.", false);
                return false;
            }
            let Some(provider) = usize::try_from(api.get_agent_index())
                .ok()
                .and_then(|index| Provider::ALL.get(index))
                .copied()
            else {
                return false;
            };
            let prefs = settings.snapshot().providers[provider.index()].clone();
            let turn = Turn {
                provider,
                prompt: prompt.to_owned(),
                model: prefs.model,
                api: prefs.use_api,
                attachments,
                studio: Some(studio.clone()),
            };
            let weak = weak.clone();
            let generation = generation.clone();
            let current = generation.load(Ordering::Relaxed);
            let result = agent.send_turn(turn, move |event| {
                let generation = generation.clone();
                let _ = weak.upgrade_in_event_loop(move |window| {
                    if matches!(event, Event::Done | Event::Failed(_)) {
                        window.global::<Api>().set_thinking(false);
                    }
                    if current == generation.load(Ordering::Relaxed) {
                        match event {
                            Event::Text(text) => {
                                append_message(&window, Author::Agent, text.into(), true)
                            }
                            Event::Tool(label) => {
                                append_message(&window, Author::Tool, label.into(), false)
                            }
                            Event::Failed(error) => {
                                append_message(&window, Author::Error, error.into(), false)
                            }
                            Event::Done => {}
                        }
                    }
                });
            });
            match result {
                Ok(()) => {
                    append(
                        &window,
                        Author::Person,
                        prompt.into(),
                        ModelRc::new(VecModel::from(draft.rows())),
                        false,
                    );
                    draft.order.clear();
                    api.set_attachments(ModelRc::new(VecModel::default()));
                    api.set_thinking(true);
                    true
                }
                Err(error) => {
                    append_message(&window, Author::Error, error.to_string().into(), false);
                    false
                }
            }
        }
    });
    api.on_stop_agent({
        let agent = agent.clone();
        move || agent.stop()
    });
    api.on_new_chat({
        let weak = window.as_weak();
        let agent = agent.clone();
        move || {
            generation.fetch_add(1, Ordering::Relaxed);
            agent.reset();
            if let Some(window) = weak.upgrade() {
                window
                    .global::<Api>()
                    .set_messages(ModelRc::new(VecModel::default()));
            }
        }
    });
}

fn wire_attachments(window: &AppWindow, studio: &Studio, draft: &Arc<Mutex<Draft>>) {
    let api = window.global::<Api>();
    api.on_attach({
        let weak = window.as_weak();
        let studio = studio.clone();
        let draft = draft.clone();
        let sequence = Arc::new(AtomicI32::new(1));
        move || {
            let Some(dialog) = weak.upgrade().map(|window| super::file_dialog(&window)) else {
                return;
            };
            let weak = weak.clone();
            let root = studio.folder().to_path_buf();
            let draft = draft.clone();
            let sequence = sequence.clone();
            std::thread::spawn(move || {
                let Some(paths) = dialog
                    .set_title("Anexar mídia")
                    .add_filter("Imagens, áudio e vídeo", attachments::EXTENSIONS)
                    .pick_files()
                else {
                    return;
                };
                for source in paths {
                    let id = sequence.fetch_add(1, Ordering::Relaxed);
                    let result = Attachment::new(id, &source).and_then(|pending| {
                        let mut state = draft.lock().unwrap_or_else(|e| e.into_inner());
                        state.entries.insert(
                            id,
                            Entry {
                                attachment: pending.clone(),
                                thumb: None,
                            },
                        );
                        state.order.push(id);
                        drop(state);
                        refresh(&weak, &draft);
                        pending.prepare(&root, &source)
                    });
                    match result {
                        Ok(attachment) => {
                            let thumb = attachment
                                .thumb
                                .as_deref()
                                .and_then(Thumbnail::load)
                                .map(Arc::new);
                            let mut state = draft.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(entry) = state.entries.get_mut(&id) {
                                *entry = Entry { attachment, thumb };
                            }
                        }
                        Err(error) => {
                            let mut state = draft.lock().unwrap_or_else(|e| e.into_inner());
                            state.entries.remove(&id);
                            state.order.retain(|entry| *entry != id);
                            drop(state);
                            let _ = weak.upgrade_in_event_loop(move |window| {
                                append_message(
                                    &window,
                                    Author::Error,
                                    error.to_string().into(),
                                    false,
                                );
                            });
                        }
                    }
                    refresh(&weak, &draft);
                }
            });
        }
    });
    api.on_remove_attachment({
        let weak = window.as_weak();
        let draft = draft.clone();
        move |id| {
            let mut state = draft.lock().unwrap_or_else(|e| e.into_inner());
            state.order.retain(|entry| *entry != id);
            state.entries.remove(&id);
            drop(state);
            refresh(&weak, &draft);
        }
    });
    api.on_import_attachment({
        let weak = window.as_weak();
        let draft = draft.clone();
        let studio = studio.clone();
        move |id| {
            let Some(window) = weak.upgrade() else { return };
            let path = draft
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries
                .get(&id)
                .and_then(|entry| entry.attachment.import_audio.clone());
            let Some(path) = path else {
                status(
                    &window,
                    "Este anexo não tem áudio disponível para importar.",
                    true,
                );
                return;
            };
            let studio = studio.clone();
            run_task(&window, "Importando o áudio do anexo…", move || {
                studio.run("file.import_audio", json!({"path":path}))?;
                Ok::<_, crate::studio::StudioError>(Some("Áudio importado."))
            });
        }
    });
}

fn refresh(window: &slint::Weak<AppWindow>, draft: &Arc<Mutex<Draft>>) {
    let draft = draft.clone();
    let _ = window.upgrade_in_event_loop(move |window| {
        let rows = draft.lock().unwrap_or_else(|e| e.into_inner()).rows();
        window
            .global::<Api>()
            .set_attachments(ModelRc::new(VecModel::from(rows)));
    });
}
