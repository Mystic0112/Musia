use soundcraft_mix::{OVERVIEW_FRAMES, StreamedAudio, streamed};
use soundcraft_model::{
    AUDIO_PAGE_FRAMES, Clip, ClipContent, PagedAudio, PoolAudio, Session, SourceAudio,
};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, channel, sync_channel};

const WIDTH: usize = 1000;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    allocation: usize,
    offset: i64,
    length: i64,
    stretch: u64,
    gain: u32,
    envelope: Vec<(i64, u32)>,
}

struct Work {
    key: Key,
    source: PoolAudio,
    clip: Clip,
}

pub(super) struct Waveforms {
    jobs: SyncSender<Work>,
    results: Receiver<(Key, String)>,
    pending: HashSet<Key>,
    ready: HashMap<Key, String>,
    visible: HashSet<Key>,
}

impl Waveforms {
    pub(super) fn new() -> io::Result<Self> {
        let (jobs, work) = sync_channel::<Work>(32);
        let (done, results) = channel();
        std::thread::Builder::new()
            .name("formas de onda".into())
            .spawn(move || {
                while let Ok(Work { key, source, clip }) = work.recv() {
                    if done.send((key, audio_drawing(&source, &clip))).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            jobs,
            results,
            pending: HashSet::new(),
            ready: HashMap::new(),
            visible: HashSet::new(),
        })
    }

    pub(super) fn collect(&mut self) -> bool {
        let mut changed = false;
        while let Ok((key, path)) = self.results.try_recv() {
            self.pending.remove(&key);
            if self.visible.contains(&key) {
                self.ready.insert(key, path);
                changed = true;
            } else {
                // Uma fila cheia pode conter trabalhos de uma sessão que já foi fechada.
                changed = true;
            }
        }
        changed
    }

    pub(super) fn begin(&mut self) {
        self.visible.clear();
    }

    pub(super) fn finish(&mut self) {
        self.ready.retain(|key, _| self.visible.contains(key));
    }

    pub(super) fn drawing(&mut self, session: &Session, clip: &Clip) -> String {
        match &clip.content {
            ClipContent::Midi { sequence } => {
                let mut path = String::new();
                let origin = session
                    .tempo
                    .samples_to_ticks(clip.start, session.sample_rate);
                let x = |tick: i64| {
                    let position = session
                        .tempo
                        .tick_to_samples(origin.saturating_add(tick), session.sample_rate);
                    ((position - clip.start) as f64 / clip.length.max(1) as f64 * WIDTH as f64)
                        .clamp(0.0, WIDTH as f64)
                };
                // As notas usam a altura toda do trecho, com pelo menos uma oitava de folga.
                let pitches = || sequence.notes.iter().map(|note| f64::from(note.pitch));
                let low = pitches().fold(127.0, f64::min);
                let high = pitches().fold(0.0, f64::max);
                let middle = (low + high) / 2.0;
                let span = (high - low).max(12.0);
                for note in sequence.notes.iter().take(2000) {
                    let start = x(note.start);
                    let end = x(note.end());
                    if end <= start {
                        continue;
                    }
                    let y = 47.0 - (f64::from(note.pitch) - middle) / span * 80.0;
                    let _ = write!(path, "M{start:.1} {y:.1}H{end:.1}v6H{start:.1}Z");
                }
                path
            }
            ClipContent::Audio { source, offset } => {
                let Some(audio) = session.pool.media(*source) else {
                    return String::new();
                };
                let allocation = match audio {
                    PoolAudio::Resident(audio) => Arc::as_ptr(audio) as usize,
                    PoolAudio::Paged(audio) => Arc::as_ptr(audio) as usize,
                };
                let key = Key {
                    allocation,
                    offset: *offset,
                    length: clip.length,
                    stretch: clip.stretch.to_bits(),
                    gain: clip.gain_db.to_bits(),
                    envelope: clip
                        .gain_env
                        .iter()
                        .map(|(t, v)| (*t, v.to_bits()))
                        .collect(),
                };
                self.visible.insert(key.clone());
                if let Some(path) = self.ready.get(&key) {
                    return path.clone();
                }
                if !self.pending.contains(&key)
                    && self
                        .jobs
                        .try_send(Work {
                            key: key.clone(),
                            source: audio.clone(),
                            clip: clip.clone(),
                        })
                        .is_ok()
                {
                    self.pending.insert(key);
                }
                String::new()
            }
            _ => String::new(),
        }
    }
}

fn audio_drawing(source: &PoolAudio, clip: &Clip) -> String {
    let streaming = source.ready_full().and_then(|audio| streamed(audio));
    let frames = streaming.as_ref().map_or(source.frames(), |audio| {
        usize::try_from(audio.frames()).unwrap_or(usize::MAX)
    });
    if frames == 0 {
        return String::new();
    }
    let stretch = if clip.stretch.is_finite() && clip.stretch > 0.0 {
        clip.stretch
    } else {
        1.0
    };
    let offset = clip.source_offset() as f64;
    let cols = usize::try_from(clip.length.max(1))
        .unwrap_or(WIDTH)
        .min(WIDTH);
    let mut hi = Vec::with_capacity(cols);
    let mut lo = Vec::with_capacity(cols);
    for col in 0..cols {
        let left = col as f64 / cols as f64 * clip.length as f64;
        let right = (col + 1) as f64 / cols as f64 * clip.length as f64;
        let a = ((offset + left / stretch).floor() as usize).min(frames);
        let b = ((offset + right / stretch).ceil() as usize).min(frames);
        let (bottom, top) = if b <= a {
            (0.0, 0.0)
        } else if let Some(audio) = &streaming {
            streamed_range(audio, a, b)
        } else {
            match source {
                PoolAudio::Resident(audio) => resident_range(audio, a, b),
                PoolAudio::Paged(audio) => paged_range(audio, a, b),
            }
        };
        let gain = clip.gain_at(((left + right) * 0.5) as i64);
        hi.push(y(top * gain));
        lo.push(y(bottom * gain));
    }

    let mut path = String::new();
    let x = |i: usize| i as f64 / cols.saturating_sub(1).max(1) as f64 * WIDTH as f64;
    for (i, &v) in hi.iter().enumerate() {
        let _ = write!(
            path,
            "{}{:.1} {:.1}",
            if i == 0 { "M" } else { "L" },
            x(i),
            v
        );
    }
    for (i, &v) in lo.iter().enumerate().rev() {
        let _ = write!(path, "L{:.1} {:.1}", x(i), v);
    }
    path.push('Z');
    path
}

fn y(value: f32) -> f32 {
    let value = if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    50.0 - 49.0 * value
}

fn merge((lo, hi): (f32, f32), (v, w): (f32, f32)) -> (f32, f32) {
    (lo.min(v), hi.max(w))
}

fn resident_range(audio: &SourceAudio, start: usize, end: usize) -> (f32, f32) {
    audio
        .peaks
        .iter()
        .enumerate()
        .filter_map(|(channel, peaks)| Some(peaks.minmax(audio.channel(channel)?, start, end)))
        .fold((0.0, 0.0), merge)
}

fn streamed_range(audio: &StreamedAudio, start: usize, end: usize) -> (f32, f32) {
    let a = start / OVERVIEW_FRAMES;
    let b = end.div_ceil(OVERVIEW_FRAMES);
    audio
        .overview()
        .iter()
        .flat_map(|runs| {
            runs.get(a..b.min(runs.len()))
                .unwrap_or_default()
                .iter()
                .copied()
        })
        .fold((0.0, 0.0), merge)
}

fn paged_range(audio: &PagedAudio, start: usize, end: usize) -> (f32, f32) {
    let first = start / AUDIO_PAGE_FRAMES;
    let last = (end - 1) / AUDIO_PAGE_FRAMES;
    // Para gravações muito longas, amostra páginas ao longo de cada coluna.
    let stride = (last - first + 1).div_ceil(4);
    (first..=last)
        .step_by(stride)
        .filter_map(|page| {
            let origin = page * AUDIO_PAGE_FRAMES;
            let data = audio.page(page).ok()?;
            Some(resident_range(
                &data,
                start.saturating_sub(origin),
                end - origin,
            ))
        })
        .fold((0.0, 0.0), merge)
}
