use super::{Editor, effects, waveform::Waveforms};
use soundcraft_engine::Engine;
use soundcraft_model::{ClipContent, TRACK_COLORS};
use soundcraft_time::Samples;

const COLORS: [[u8; 3]; 8] = [
    [255, 138, 122],
    [255, 180, 112],
    [240, 210, 110],
    [126, 211, 148],
    [98, 205, 200],
    [122, 174, 255],
    [171, 148, 255],
    [240, 142, 196],
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClipView {
    pub id: i32,
    pub name: String,
    pub start: f32,
    pub length: f32,
    pub drawing: String,
    pub is_notes: bool,
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectView {
    pub slot: i32,
    pub name: String,
    pub bypassed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectParamView {
    pub index: i32,
    pub name: String,
    pub value: f32,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenEffectView {
    pub track: i32,
    pub slot: i32,
    pub title: String,
    pub bypassed: bool,
    pub params: Vec<EffectParamView>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackView {
    pub id: i32,
    pub name: String,
    pub kind: String,
    pub kind_label: String,
    pub color: [u8; 3],
    pub volume_db: f32,
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    pub instrument: String,
    pub effects: Vec<EffectView>,
    pub clips: Vec<ClipView>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkerView {
    pub time: f32,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SongView {
    pub name: String,
    pub path: Option<String>,
    pub seconds: f32,
    pub samples: i64,
    pub bpm: f32,
    pub meter: String,
    pub beats_per_bar: i32,
    pub bars: Vec<f32>,
    pub markers: Vec<MarkerView>,
    pub selected_track: i32,
    pub selected_clip: i32,
    pub dirty: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub tracks: Vec<TrackView>,
    pub effect: Option<OpenEffectView>,
}

pub enum Update {
    Song(SongView),
    Transport {
        playing: bool,
        seconds: f32,
        level: f32,
        bar_now: String,
        track_levels: Vec<f32>,
        level_left: f32,
        level_right: f32,
        looping: bool,
        loop_start: f32,
        loop_end: f32,
        snap: bool,
    },
    Error(String),
}

pub(super) fn song_view(engine: &Engine, editor: &Editor, waves: &mut Waveforms) -> SongView {
    let s = engine.session();
    let dur = s.content_end();
    let rate = s.sample_rate.as_f64();
    let seconds = |samples: Samples| (samples as f64 / rate) as f32;
    // A grade passa do fim da música, para haver onde pôr o próximo trecho.
    let grid_end = dur.saturating_add((60.0 * rate) as Samples);
    let first_bar = s.tempo.first_bar();
    let bars = (first_bar..first_bar.saturating_add(2000))
        .map(|bar| {
            s.tempo
                .tick_to_samples(s.tempo.bar_start_tick(bar), s.sample_rate)
        })
        .take_while(|start| *start <= grid_end)
        .map(seconds)
        .collect();
    let meter = s.tempo.meter_at_tick(0);
    let markers = s
        .markers
        .iter()
        .map(|m| MarkerView {
            time: seconds(m.start),
            name: m.name.clone(),
        })
        .collect();
    let clip_id = s
        .edit
        .selected_clips
        .first()
        .filter(|id| s.find_clip(**id).is_some());
    let track_id = s
        .edit
        .selected_tracks
        .first()
        .filter(|id| s.track(**id).is_some());
    let tracks = s
        .tracks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let kind = t.kind.id();
            let kind_label = match kind {
                "audio" => "Áudio",
                "instrument" => "Instrumento",
                "midi" => "MIDI",
                "aux" => "Retorno",
                "master" => "Master",
                "folder" => "Pasta",
                "routing_folder" => "Pasta de mixagem",
                "video" => "Vídeo",
                _ => kind,
            };
            let pan = match t.mixer.pan.as_slice() {
                [left, right, ..] => ((left + right) / 2.0).clamp(-1.0, 1.0),
                [pan] => *pan,
                [] => 0.0,
            };
            // As cores de fábrica do motor são fortes demais para a tela do Musia.
            let color = if t.color == [0; 3] {
                COLORS[i % COLORS.len()]
            } else {
                TRACK_COLORS
                    .iter()
                    .position(|color| *color == t.color)
                    .map_or(t.color, |n| COLORS[n % COLORS.len()])
            };
            TrackView {
                id: id32(t.id.0),
                name: t.name.clone(),
                kind: kind.into(),
                kind_label: kind_label.into(),
                color,
                volume_db: t.mixer.volume_db,
                pan,
                mute: t.mixer.mute,
                solo: t.mixer.solo,
                instrument: t
                    .instrument
                    .as_ref()
                    .map_or_else(String::new, |i| effects::plugin_name(&i.plugin).into()),
                effects: t
                    .mixer
                    .inserts
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, insert)| {
                        let insert = insert.as_ref()?;
                        Some(EffectView {
                            slot: i32::try_from(slot).ok()?,
                            name: effects::plugin_name(&insert.plugin).into(),
                            bypassed: insert.bypass,
                        })
                    })
                    .collect(),
                clips: t
                    .clips()
                    .iter()
                    .map(|c| ClipView {
                        id: id32(c.id.0),
                        name: c.name.clone(),
                        start: seconds(c.start),
                        length: seconds(c.length),
                        drawing: waves.drawing(s, c),
                        is_notes: matches!(c.content, ClipContent::Midi { .. }),
                        muted: c.muted,
                    })
                    .collect(),
            }
        })
        .collect();
    SongView {
        name: s.name.clone(),
        path: engine.path.clone(),
        samples: dur,
        seconds: seconds(dur),
        bpm: s.tempo.tempo_at_tick(0) as f32,
        meter: format!("{}/{}", meter.numerator, meter.denominator),
        beats_per_bar: i32::try_from(meter.numerator).unwrap_or(4),
        bars,
        markers,
        selected_track: track_id.map_or(-1, |id| id32(id.0)),
        selected_clip: clip_id.map_or(-1, |id| id32(id.0)),
        dirty: engine.is_dirty(),
        can_undo: engine.can_undo(),
        can_redo: engine.can_redo(),
        effect: editor
            .effect
            .and_then(|(track, slot)| effects::view(s.track(track)?, slot)),
        tracks,
    }
}

pub(super) fn id32(id: u64) -> i32 {
    i32::try_from(id).unwrap_or(-1)
}
