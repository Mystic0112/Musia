use crate::agent::Provider;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderPrefs {
    pub use_api: bool,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub providers: [ProviderPrefs; 3],
    pub initial_agent: usize,
    /// Nome do aparelho; vazio é o padrão do sistema. A posição na lista muda quando algo é plugado.
    pub audio_device: String,
    pub songs_folder: PathBuf,
    pub export_format: usize,
}

pub const EXPORT_FORMATS: [(&str, &str, i32); 3] = [
    ("WAV 24 bits", "wav", 24),
    ("WAV 16 bits", "wav", 16),
    ("FLAC 24 bits", "flac", 24),
];

#[derive(Clone)]
pub struct Store {
    data: PathBuf,
    settings: Arc<Mutex<Settings>>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Não foi possível acessar as configurações: {0}")]
    Io(#[from] io::Error),
    #[error("Não foi possível gravar as configurações.")]
    Format,
    #[error("Não foi possível acessar a chave no Gerenciador de Credenciais do Windows.")]
    Vault,
    #[error("Essa pasta guarda os arquivos do próprio Musia. Escolha outra.")]
    AppFolder,
    #[error("Informe uma chave de API válida.")]
    InvalidKey,
    #[error("Cadastre a chave de API nas Configurações.")]
    MissingKey,
}

const FALLBACK: &str = "Musicas";

impl Store {
    /// A pasta das músicas pronta para uso, e se foi preciso trocar a escolhida pela reserva.
    pub fn ready_folder(&self) -> io::Result<(PathBuf, bool)> {
        let chosen = self.snapshot().songs_folder;
        if std::fs::create_dir_all(&chosen).is_ok() && !self.holds_app_data(&chosen) {
            return Ok((chosen, false));
        }
        let fallback = self.data.join(FALLBACK);
        std::fs::create_dir_all(&fallback)?;
        Ok((fallback, true))
    }

    /// O agente grava na pasta das músicas, então ela não pode conter os arquivos do app.
    pub fn holds_app_data(&self, folder: &Path) -> bool {
        match (self.data.canonicalize(), folder.canonicalize()) {
            (Ok(data), Ok(folder)) => data.starts_with(folder),
            _ => true,
        }
    }

    pub fn open(data: PathBuf) -> Result<Self, Error> {
        let mut settings: Settings = match std::fs::read(data.join("settings.json")) {
            // Configuração estragada não pode impedir o app de abrir: guarda uma cópia e recomeça.
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                let _ = std::fs::write(data.join("settings.invalid.json"), &bytes);
                Settings::default()
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e.into()),
        };
        if settings.songs_folder.as_os_str().is_empty() {
            settings.songs_folder =
                dirs::audio_dir().map_or_else(|| data.join(FALLBACK), |p| p.join("Musia"));
        }
        Ok(Self {
            data,
            settings: Arc::new(Mutex::new(settings)),
        })
    }

    pub fn snapshot(&self) -> Settings {
        self.settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<(), Error> {
        let mut current = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = current.clone();
        change(&mut next);
        let bytes = serde_json::to_vec_pretty(&next).map_err(|_| Error::Format)?;
        atomic_write(&self.data.join("settings.json"), &bytes)?;
        *current = next;
        Ok(())
    }

    pub fn set_prompt(&self, prompt: &str) -> Result<(), Error> {
        atomic_write(&self.data.join("producer-prompt.md"), prompt.as_bytes())?;
        Ok(())
    }

    pub fn reset_prompt(&self) -> Result<(), Error> {
        match std::fs::remove_file(self.data.join("producer-prompt.md")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub struct Key(String);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key([protegida])")
    }
}

impl Key {
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn hint(&self) -> String {
        let chars: Vec<_> = self.0.chars().rev().take(5).collect();
        if chars.len() < 5 {
            return "Chave cadastrada".into();
        }
        let suffix: String = chars[..4].iter().rev().collect();
        format!("termina em {suffix}")
    }
}

fn entry(provider: Provider) -> Result<keyring::Entry, Error> {
    keyring::Entry::new("Musia", provider.company()).map_err(|_| Error::Vault)
}

pub fn load_key(provider: Provider) -> Result<Key, Error> {
    entry(provider)?
        .get_password()
        .map(Key)
        .map_err(|e| match e {
            keyring::Error::NoEntry => Error::MissingKey,
            _ => Error::Vault,
        })
}

pub fn save_key(provider: Provider, key: &str) -> Result<(), Error> {
    let key = key.trim();
    if key.is_empty() || key.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(Error::InvalidKey);
    }
    entry(provider)?.set_password(key).map_err(|_| Error::Vault)
}

pub fn remove_key(provider: Provider) -> Result<(), Error> {
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(Error::Vault),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_file_is_kept_aside_and_does_not_block_startup() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("settings.json"), "{quebrado").unwrap();
        let store = Store::open(temp.path().into()).unwrap();
        assert!(!store.snapshot().songs_folder.as_os_str().is_empty());
        let kept = std::fs::read_to_string(temp.path().join("settings.invalid.json")).unwrap();
        assert_eq!(kept, "{quebrado");
    }

    #[test]
    fn the_songs_folder_never_holds_the_app_files() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("dados");
        std::fs::create_dir(&data).unwrap();
        let store = Store::open(data.clone()).unwrap();
        for folder in [temp.path().to_owned(), data.clone()] {
            store.update(|s| s.songs_folder = folder).unwrap();
            assert_eq!(store.ready_folder().unwrap(), (data.join(FALLBACK), true));
        }
        let songs = temp.path().join("músicas");
        store.update(|s| s.songs_folder = songs.clone()).unwrap();
        assert_eq!(store.ready_folder().unwrap(), (songs, false));
    }

    #[test]
    fn settings_and_diagnostics_never_persist_a_key() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().into()).unwrap();
        let secret = Key("private-test-credential-1234".into());
        store
            .update(|s| {
                s.providers[0].use_api = true;
                s.providers[0].model = Some("model-test".into());
            })
            .unwrap();
        let bytes = std::fs::read_to_string(temp.path().join("settings.json")).unwrap();
        assert!(!bytes.contains(secret.expose()));
        assert!(!format!("{secret:?} {:?}", Error::Vault).contains(secret.expose()));
        assert_eq!(secret.hint(), "termina em 1234");
        assert!(
            Store::open(temp.path().into())
                .unwrap()
                .snapshot()
                .providers[0]
                .use_api
        );
    }
}
