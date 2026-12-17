use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use thiserror::Error;

mod audio;
mod ffmpeg;

const IMAGE_BOUND: u32 = 1568;
const THUMB_BOUND: u32 = 320;
const MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SECONDS: u32 = 10 * 60;

pub const EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "wav", "mp3", "flac", "ogg", "m4a", "aiff", "aif", "mp4",
    "mov", "mkv", "webm",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Audio,
    Video,
}

impl Kind {
    fn for_path(path: &Path) -> Result<Self, AttachmentError> {
        match extension(path).as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" => Ok(Self::Image),
            "wav" | "mp3" | "flac" | "ogg" | "m4a" | "aiff" | "aif" => Ok(Self::Audio),
            "mp4" | "mov" | "mkv" | "webm" => Ok(Self::Video),
            _ => Err(AttachmentError::Format),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "imagem",
            Self::Audio => "áudio",
            Self::Video => "vídeo",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    pub path: PathBuf,
    pub mime: &'static str,
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub id: i32,
    pub name: String,
    pub kind: Kind,
    pub detail: String,
    pub thumb: Option<PathBuf>,
    pub copied: Option<PathBuf>,
    pub import_audio: Option<PathBuf>,
    pub media: Vec<Media>,
    pub audio: Option<Media>,
    audio_detail: Option<String>,
    audio_excerpt: bool,
}

#[derive(Debug, Error)]
pub enum AttachmentError {
    #[error("Esse formato de anexo não é aceito.")]
    Format,
    #[error("Escolha um arquivo comum para anexar.")]
    NotFile,
    #[error("O anexo passou do limite de 512 MB.")]
    TooLarge,
    #[error("O limite para áudio e vídeo é de 10 minutos.")]
    TooLong,
    #[error("A pasta Anexos precisa ficar dentro da pasta do Musia.")]
    Folder,
    #[error("Para anexar vídeo, instale ffmpeg e ffprobe e adicione os dois ao PATH.")]
    VideoTools,
    #[error("O preparo do anexo demorou demais.")]
    Timeout,
    #[error("Não consegui preparar este vídeo com ffmpeg/ffprobe.")]
    Video,
    #[error("Não consegui ler este áudio: {0}")]
    Audio(#[from] craft_audio::AudioError),
    #[error("O anexo não contém amostras de áudio válidas.")]
    EmptyAudio,
    #[error("Não consegui preparar esta imagem: {0}")]
    Image(#[from] image::ImageError),
    #[error("Não consegui preparar o anexo: {0}")]
    Io(#[from] io::Error),
}

impl Attachment {
    pub fn new(id: i32, source: &Path) -> Result<Self, AttachmentError> {
        let kind = Kind::for_path(source)?;
        let name = source.file_name().ok_or(AttachmentError::NotFile)?;
        Ok(Self {
            id,
            name: name.to_string_lossy().into_owned(),
            kind,
            detail: "Preparando…".into(),
            thumb: None,
            copied: None,
            import_audio: None,
            media: Vec::new(),
            audio: None,
            audio_detail: None,
            audio_excerpt: false,
        })
    }

    pub fn prepare(mut self, root: &Path, source: &Path) -> Result<Self, AttachmentError> {
        let metadata = fs::metadata(source)?;
        if !metadata.is_file() {
            return Err(AttachmentError::NotFile);
        }
        if metadata.len() > MAX_BYTES {
            return Err(AttachmentError::TooLarge);
        }
        let tools = ffmpeg::Tools::find();
        if self.kind == Kind::Video && tools.is_none() {
            return Err(AttachmentError::VideoTools);
        }
        let root = std::path::absolute(root)?;
        fs::create_dir_all(&root)?;
        let attachments = root.join("Anexos");
        fs::create_dir_all(&attachments)?;
        if !attachments
            .canonicalize()?
            .starts_with(root.canonicalize()?)
        {
            return Err(AttachmentError::Folder);
        }
        let workspace = tempfile::Builder::new()
            .prefix(&format!("{}-", self.id))
            .tempdir_in(&attachments)?;
        let directory = workspace.path();
        let originals = directory.join("original");
        fs::create_dir(&originals)?;
        let copied = originals.join(source.file_name().ok_or(AttachmentError::NotFile)?);
        let mut input = File::open(source)?.take(MAX_BYTES + 1);
        let mut output = File::create_new(&copied)?;
        if io::copy(&mut input, &mut output)? > MAX_BYTES {
            return Err(AttachmentError::TooLarge);
        }
        drop(output);
        match self.kind {
            Kind::Image => self.prepare_image(&copied, directory)?,
            Kind::Audio => self.prepare_audio(&copied, directory, tools.as_ref(), true)?,
            Kind::Video => {
                let tools = tools.ok_or(AttachmentError::VideoTools)?;
                tools.prepare_video(&mut self, &copied, directory)?;
            }
        }
        self.copied = Some(copied);
        let _ = workspace.keep();
        Ok(self)
    }

    pub fn describe(&self, hears_audio: bool) -> String {
        let mut text = format!(
            "Anexo {:?} ({}): {}.",
            self.name,
            self.kind.label(),
            self.detail
        );
        if let Some(path) = &self.copied {
            text.push_str(&format!(" Arquivo copiado: {}.", path.display()));
        }
        if let (Some(input), Some(path)) = (&self.copied, &self.import_audio)
            && input != path
        {
            text.push_str(&format!(
                " Áudio extraído para importar: {}.",
                path.display()
            ));
        }
        if let Some(detail) = &self.audio_detail {
            text.push_str(&format!(" Análise do áudio: {detail}."));
            if hears_audio && self.audio.is_some() {
                if self.audio_excerpt {
                    text.push_str(" A amostra para escuta tem os primeiros 60 segundos.");
                }
            } else {
                text.push_str(" Você recebe só a análise visual e as medidas do áudio. Não está ouvindo o arquivo.");
            }
        }
        text
    }

    fn prepare_image(&mut self, copied: &Path, directory: &Path) -> Result<(), AttachmentError> {
        let image = read_image(copied)?;
        let (width, height) = image.dimensions();
        self.detail = format!("{width}×{height}");
        let thumb = directory.join("miniatura.png");
        image.thumbnail(THUMB_BOUND, THUMB_BOUND).save(&thumb)?;
        self.thumb = Some(thumb);
        let resized = if width.max(height) > IMAGE_BOUND {
            image.thumbnail(IMAGE_BOUND, IMAGE_BOUND)
        } else {
            image
        };
        let (name, mime, format) = if resized.color().has_alpha() {
            ("imagem.png", "image/png", ImageFormat::Png)
        } else {
            ("imagem.jpg", "image/jpeg", ImageFormat::Jpeg)
        };
        let path = directory.join(name);
        resized.save_with_format(&path, format)?;
        self.media.push(Media { path, mime });
        Ok(())
    }

    fn prepare_audio(
        &mut self,
        copied: &Path,
        directory: &Path,
        tools: Option<&ffmpeg::Tools>,
        use_detail: bool,
    ) -> Result<(), AttachmentError> {
        let signal = audio::decode(copied).or_else(|error| {
            if !matches!(error, AttachmentError::Audio(_)) {
                return Err(error);
            }
            let Some(tools) = tools else {
                return Err(error);
            };
            let fallback = directory.join("decodificado.wav");
            tools.convert_audio(copied, &fallback)?;
            let decoded = audio::decode(&fallback);
            let _ = fs::remove_file(fallback);
            decoded
        })?;
        let detail = audio::detail(&signal);
        if use_detail {
            self.detail = duration_label(signal.duration_secs());
        }
        self.audio_detail = Some(detail);
        self.audio_excerpt = signal.duration_secs() > 60.0;
        let chart = directory.join("espectrograma.png");
        audio::spectrogram(&signal, &chart)?;
        if self.thumb.is_none() {
            self.thumb = Some(chart.clone());
        }
        self.media.push(Media {
            path: chart,
            mime: "image/png",
        });
        let audio = directory.join("escuta.wav");
        audio::write_preview(&signal, &audio)?;
        self.audio = Some(Media {
            path: audio,
            mime: "audio/wav",
        });
        self.import_audio = Some(copied.to_owned());
        Ok(())
    }
}

fn read_image(path: &Path) -> Result<DynamicImage, AttachmentError> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder()?;
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn duration_label(seconds: f64) -> String {
    let whole = seconds.round() as u64;
    format!("{}:{:02}", whole / 60, whole % 60)
}
