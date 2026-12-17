//! O que um agente pode fazer com arquivos.
//!
//! O agente lê anexos e músicas de terceiros, que podem trazer instruções escondidas. Por isso ele
//! só cria arquivos de música, nunca troca um que já existe e não carrega plugins nativos.

use super::StudioError;
use serde_json::{Value, json};
use soundcraft_engine::{file_access, io::MAX_SESSION_BYTES};
use std::path::Path;

const SESSION: &[&str] = &["scraft"];

/// Comandos que gravam um arquivo em `path` e as extensões aceitas.
const WRITES: &[(&str, &[&str])] = &[
    ("session.save", SESSION),
    ("session.save_as", SESSION),
    ("session.save_copy", SESSION),
    ("session.save_template", SESSION),
    ("file.export_selected_tracks_as_session", SESSION),
    ("file.bounce_mix", &["wav", "aif", "aiff", "flac"]),
    ("file.export_midi", &["mid", "midi"]),
    ("file.export_clip_groups", &["scgrp"]),
    ("file.export_sibelius", &["musicxml"]),
    ("file.send_to_sibelius", &["musicxml"]),
    ("file.print_score", &["svg"]),
    ("file.export_session_text", &["txt"]),
    ("track.save_preset", &["json"]),
];

/// Confere um comando do agente e ajusta os parâmetros. Roda com as pastas do agente já impostas.
pub(super) fn check(folder: &Path, id: &str, params: &mut Value) -> Result<(), StudioError> {
    if id == "media.configure" {
        return Err(StudioError::Unsupported(id.into()));
    }
    if uses_host_plugin(id, params) {
        return Err(StudioError::HostedPlugin);
    }
    resolve_paths(folder, params);
    if let Some((_, extensions)) = WRITES.iter().find(|(command, _)| *command == id) {
        if let Some(params) = params.as_object_mut() {
            params.remove("replace");
        }
        if let Some(path) = params["path"].as_str() {
            check_new_file(Path::new(path), extensions)?;
        }
    }
    if matches!(id, "file.bounce_stems" | "file.export_clips")
        && let Some(dir) = params["dir"].as_str()
    {
        file_access::check_read(dir).map_err(StudioError::AgentFile)?;
        if std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some()) {
            return Err(StudioError::AgentFile(
                "use uma pasta nova para esses arquivos".into(),
            ));
        }
    }
    if matches!(
        id,
        "session.open" | "file.import_session_data" | "track.load_preset"
    ) && let Some(path) = params["path"].as_str()
    {
        refuse_hosted_plugins(Path::new(path))?;
    }
    Ok(())
}

fn check_new_file(path: &Path, extensions: &[&str]) -> Result<(), StudioError> {
    file_access::check_write(path).map_err(StudioError::AgentFile)?;
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    let session = extensions == SESSION;
    match extension {
        // O motor completa o nome de uma música e recusa ele mesmo trocar outra.
        None if session => return Ok(()),
        Some(extension) if extensions.contains(&extension.as_str()) => {}
        _ => {
            return Err(StudioError::AgentFile(format!(
                "o nome do arquivo precisa terminar em .{}",
                extensions.join(" ou .")
            )));
        }
    }
    if !session && path.symlink_metadata().is_ok() {
        return Err(StudioError::AgentFile(
            "esse arquivo já existe; escolha outro nome".into(),
        ));
    }
    Ok(())
}

fn refuse_hosted_plugins(path: &Path) -> Result<(), StudioError> {
    file_access::check_read(path).map_err(StudioError::AgentFile)?;
    let unreadable = || StudioError::AgentFile("não foi possível ler esse arquivo".into());
    let size = std::fs::metadata(path).map_err(|_| unreadable())?.len();
    if size > MAX_SESSION_BYTES {
        return Err(unreadable());
    }
    let content: Value = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(unreadable)?;
    if mentions_hosted(&content) {
        return Err(StudioError::HostedPlugin);
    }
    Ok(())
}

fn mentions_hosted(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(mentions_hosted),
        Value::Object(fields) => fields
            .iter()
            .any(|(name, field)| (name == "plugin" && is_hosted(field)) || mentions_hosted(field)),
        _ => false,
    }
}

fn is_hosted(id: &Value) -> bool {
    id.as_str().is_some_and(|id| {
        ["clap:", "vst3:", "au:"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
    })
}

fn uses_host_plugin(command: &str, args: &Value) -> bool {
    match command {
        "engine.clap_plugins" | "engine.vst3_plugins" => true,
        "mix.instrument" | "mix.insert" => is_hosted(&args["plugin"]),
        "track.new" => {
            is_hosted(&args["instrument"])
                || args["rows"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|row| is_hosted(&row["instrument"]))
        }
        _ => false,
    }
}

fn resolve_paths(folder: &Path, params: &mut Value) {
    let resolve = |value: &mut Value| {
        if let Some(path) = value
            .as_str()
            .map(Path::new)
            .filter(|path| !path.as_os_str().is_empty() && path.is_relative())
        {
            *value = json!(folder.join(path).to_string_lossy());
        }
    };
    for name in ["path", "dir"] {
        if let Some(path) = params.get_mut(name) {
            resolve(path);
        }
    }
    if let Some(paths) = params.get_mut("paths").and_then(Value::as_array_mut) {
        paths.iter_mut().for_each(resolve);
    }
}
