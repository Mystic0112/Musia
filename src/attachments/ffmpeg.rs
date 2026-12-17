use super::{
    Attachment, AttachmentError, IMAGE_BOUND, MAX_SECONDS, Media, THUMB_BOUND, duration_label,
    read_image,
};
use serde_json::Value;
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOOL_LIMIT: Duration = Duration::from_secs(60);
const SAFE_DEMUXERS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,wav,mp3,flac,ogg,aiff";
const PROBE_LIMIT: u64 = 1 << 20;

pub(super) struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl Tools {
    pub(super) fn find() -> Option<Self> {
        Some(Self {
            ffmpeg: find_program("ffmpeg")?,
            ffprobe: find_program("ffprobe")?,
        })
    }

    pub(super) fn convert_audio(&self, input: &Path, output: &Path) -> Result<(), AttachmentError> {
        self.extract_audio(input, output, Instant::now() + TOOL_LIMIT)
    }

    pub(super) fn prepare_video(
        &self,
        attachment: &mut Attachment,
        input: &Path,
        directory: &Path,
    ) -> Result<(), AttachmentError> {
        let deadline = Instant::now() + TOOL_LIMIT;
        let meta = self.probe(input, directory, deadline)?;
        let streams = meta["streams"].as_array().ok_or(AttachmentError::Video)?;
        let stream = streams
            .iter()
            .find(|item| {
                item["codec_type"] == "video"
                    && item["disposition"]["attached_pic"].as_u64() != Some(1)
            })
            .ok_or(AttachmentError::Video)?;
        let duration = seconds(&meta["format"])
            .or_else(|| seconds(stream))
            .ok_or(AttachmentError::Video)?;
        if duration > f64::from(MAX_SECONDS) {
            return Err(AttachmentError::TooLong);
        }
        let width = stream["width"].as_u64().ok_or(AttachmentError::Video)?;
        let height = stream["height"].as_u64().ok_or(AttachmentError::Video)?;
        if width.max(height) > 8192 || width.min(height) == 0 {
            return Err(AttachmentError::Video);
        }
        let count = duration.ceil().clamp(1.0, 6.0) as u32;
        for i in 0..count {
            let at = duration * (f64::from(i) + 0.5) / f64::from(count);
            let frame = directory.join(format!("quadro-{}.jpg", i + 1));
            if self.frame(input, &frame, at, deadline)? {
                attachment.media.push(Media {
                    path: frame,
                    mime: "image/jpeg",
                });
            }
        }
        if attachment.media.is_empty() {
            let frame = directory.join("quadro-inicial.jpg");
            if !self.frame(input, &frame, 0.0, deadline)? {
                return Err(AttachmentError::Video);
            }
            attachment.media.push(Media {
                path: frame,
                mime: "image/jpeg",
            });
        }
        let first = attachment.media.first().ok_or(AttachmentError::Video)?;
        let thumb = directory.join("miniatura.png");
        read_image(&first.path)?
            .thumbnail(THUMB_BOUND, THUMB_BOUND)
            .save(&thumb)?;
        attachment.thumb = Some(thumb);
        attachment.detail = format!("{} · {width}×{height}", duration_label(duration));
        if streams.iter().any(|item| item["codec_type"] == "audio") {
            let audio = directory.join("audio.wav");
            self.extract_audio(input, &audio, deadline)?;
            attachment.prepare_audio(&audio, directory, None, false)?;
        }
        Ok(())
    }

    fn probe(
        &self,
        input: &Path,
        directory: &Path,
        deadline: Instant,
    ) -> Result<Value, AttachmentError> {
        // O arquivo temporário drena o stdout sem depender de um pipe cujo buffer pode encher.
        let output = tempfile::NamedTempFile::new_in(directory)?;
        let mut command = Command::new(&self.ffprobe);
        command.args([
            "-v", "error", "-max_alloc", "134217728",
            "-protocol_whitelist", "file",
            "-format_whitelist", SAFE_DEMUXERS,
            "-show_entries",
            "format=duration:stream=codec_type,width,height,duration:stream_disposition=attached_pic",
            "-of", "json", "-i",
        ]).arg(input).stdout(Stdio::from(output.reopen()?));
        run(&mut command, deadline, Some(output.path()))?;
        let mut bytes = Vec::new();
        File::open(output.path())?
            .take(PROBE_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > PROBE_LIMIT {
            return Err(AttachmentError::Video);
        }
        serde_json::from_slice(&bytes).map_err(|_| AttachmentError::Video)
    }

    fn frame(
        &self,
        input: &Path,
        output: &Path,
        at: f64,
        deadline: Instant,
    ) -> Result<bool, AttachmentError> {
        let mut command = self.command();
        let scale = format!(
            "scale=w='min({IMAGE_BOUND},iw)':h='min({IMAGE_BOUND},ih)':force_original_aspect_ratio=decrease"
        );
        command
            .args(["-ss", &format!("{at:.3}"), "-i"])
            .arg(input)
            .args([
                "-map",
                "0:V:0",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &scale,
                "-frames:v",
                "1",
                "-threads",
                "1",
                "-pix_fmt",
                "yuvj444p",
                "-q:v",
                "3",
                "-update",
                "1",
            ])
            .arg(output);
        run(&mut command, deadline, None)?;
        Ok(output.is_file())
    }

    fn extract_audio(
        &self,
        input: &Path,
        output: &Path,
        deadline: Instant,
    ) -> Result<(), AttachmentError> {
        let mut command = self.command();
        command
            .arg("-i")
            .arg(input)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-sn",
                "-dn",
                "-t",
                &(MAX_SECONDS + 1).to_string(),
                "-ac",
                "2",
                "-ar",
                "48000",
                "-c:a",
                "pcm_s24le",
                "-f",
                "wav",
            ])
            .arg(output);
        run(&mut command, deadline, None)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.ffmpeg);
        command
            .args([
                "-nostdin",
                "-v",
                "error",
                "-n",
                "-max_alloc",
                "134217728",
                "-threads",
                "2",
                "-filter_threads",
                "1",
                "-protocol_whitelist",
                "file",
                "-format_whitelist",
                SAFE_DEMUXERS,
            ])
            .stdout(Stdio::null());
        command
    }
}

fn seconds(node: &Value) -> Option<f64> {
    node["duration"]
        .as_str()?
        .parse::<f64>()
        .ok()
        .filter(|duration| duration.is_finite() && *duration > 0.0)
}

fn find_program(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    let executable = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.into()
    };
    env::split_paths(&paths)
        .filter(|path| path.is_absolute())
        .map(|directory| directory.join(&executable))
        .find(|path| path.is_file())
}

fn run(
    command: &mut Command,
    deadline: Instant,
    output: Option<&Path>,
) -> Result<(), AttachmentError> {
    if Instant::now() >= deadline {
        return Err(AttachmentError::Timeout);
    }
    crate::agent::hide_console(command);
    // Quem abre mídia de terceiros não precisa enxergar chaves guardadas no ambiente.
    command.env_clear().envs(
        ["SystemRoot", "PATH", "TEMP", "TMP"]
            .iter()
            .filter_map(|name| Some((name, env::var_os(name)?))),
    );
    let mut child = command.stdin(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let result = loop {
        if Instant::now() >= deadline {
            break Err(AttachmentError::Timeout);
        }
        if output
            .and_then(|path| fs::metadata(path).ok())
            .is_some_and(|meta| meta.len() > PROBE_LIMIT)
        {
            break Err(AttachmentError::Video);
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(AttachmentError::Video),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(error) => break Err(error.into()),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}
