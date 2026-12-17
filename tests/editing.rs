use musia::studio::{Caller, SongView, Studio, Update};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Song {
    studio: Studio,
    view: Arc<Mutex<SongView>>,
    _folder: tempfile::TempDir,
}

impl Song {
    /// Uma música de 120 BPM com um instrumento e um trecho de 0 a 4 segundos.
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let view = Arc::new(Mutex::new(SongView::default()));
        let latest = view.clone();
        let studio = Studio::open(folder.path(), false, move |update| {
            if let Update::Song(song) = update {
                *latest.lock().unwrap() = song;
            }
        })
        .unwrap();
        studio
            .run("musia.add-instrument-track", json!({"index": 0}))
            .unwrap();
        let track = studio
            .call(Caller::Person, "session.inspect", Value::Null)
            .unwrap()["tracks"][0]["id"]
            .clone();
        studio
            .run(
                "midi.new_clip",
                json!({"track": track, "start": 0, "end": 4 * 48_000}),
            )
            .unwrap();
        Self {
            studio,
            view,
            _folder: folder,
        }
    }

    fn clips(&self) -> Vec<(f32, f32)> {
        std::thread::sleep(Duration::from_millis(120));
        let view = self.view.lock().unwrap();
        view.tracks[0]
            .clips
            .iter()
            .map(|clip| (clip.start, clip.length))
            .collect()
    }

    fn clip(&self) -> i32 {
        self.clips();
        self.view.lock().unwrap().tracks[0].clips[0].id
    }
}

#[test]
fn each_clip_gesture_snaps_to_the_beat_and_undoes_in_one_step() {
    let song = Song::new();
    let before = song.clips();
    assert_eq!(before.len(), 1, "{before:?}");
    let id = song.clip();
    let track = song.view.lock().unwrap().tracks[0].id;
    let end = before[0].0 + before[0].1;

    type Check = fn(&[(f32, f32)]) -> bool;
    let gestures: [(&str, Value, Check); 3] = [
        (
            "musia.move-clip",
            json!({"id": id, "start": 2.1, "track": track}),
            |clips| clips.len() == 1 && (clips[0].0 - 2.0).abs() < 0.001,
        ),
        (
            "musia.trim-clip",
            json!({"id": id, "start": 0.95, "end": end}),
            |clips| clips.len() == 1 && (clips[0].0 - 1.0).abs() < 0.001,
        ),
        ("musia.split-clip", json!({"id": id, "at": 1.6}), |clips| {
            clips.len() == 2 && (clips[1].0 - 1.5).abs() < 0.001
        }),
    ];
    for (command, params, check) in gestures {
        song.studio.run(command, params).unwrap();
        let after = song.clips();
        assert!(check(&after), "{command}: {after:?}");
        song.studio.run("musia.undo", json!({})).unwrap();
        assert_eq!(song.clips(), before, "{command}");
    }
}

#[test]
fn without_snap_the_clip_stays_where_it_was_dropped() {
    let song = Song::new();
    let id = song.clip();
    song.studio.run("musia.toggle-snap", json!({})).unwrap();
    song.studio
        .run("musia.move-clip", json!({"id": id, "start": 2.1}))
        .unwrap();
    assert!((song.clips()[0].0 - 2.1).abs() < 0.001);
}

#[test]
fn the_open_effect_says_where_it_is_and_closes_when_removed() {
    let song = Song::new();
    song.clips();
    let track = song.view.lock().unwrap().tracks[0].id;
    song.studio
        .run("musia.add-effect", json!({"id": track, "index": 0}))
        .unwrap();
    song.studio
        .run("musia.open-effect", json!({"id": track, "slot": 0}))
        .unwrap();
    song.clips();
    let open = song.view.lock().unwrap().effect.clone().unwrap();
    assert_eq!((open.track, open.slot), (track, 0));
    assert!(!open.params.is_empty());
    song.studio
        .run("musia.remove-effect", json!({"id": track, "slot": 0}))
        .unwrap();
    song.clips();
    assert!(song.view.lock().unwrap().effect.is_none());
}

#[test]
fn duplicating_fills_the_next_free_space_and_repeats() {
    let song = Song::new();
    let first = song.clip();
    song.studio
        .run("musia.split-clip", json!({"id": first, "at": 2.0}))
        .unwrap();
    assert_eq!(song.clips(), [(0.0, 2.0), (2.0, 2.0)]);
    let mut selected = song.clip();
    for copies in 1..=3 {
        song.studio
            .run("musia.duplicate-clip", json!({"id": selected}))
            .unwrap();
        let clips = song.clips();
        assert_eq!(clips.len(), 2 + copies, "{clips:?}");
        assert_eq!(*clips.last().unwrap(), (2.0 + 2.0 * copies as f32, 2.0));
        selected = song.view.lock().unwrap().selected_clip;
    }
}

#[test]
fn exporting_writes_the_whole_song_even_with_a_clip_selected() {
    let song = Song::new();
    let first = song.clip();
    song.studio
        .run("musia.split-clip", json!({"id": first, "at": 1.0}))
        .unwrap();
    let id = song.clip();
    song.studio
        .run("musia.select-clip", json!({"id": id}))
        .unwrap();
    let path = song._folder.path().join("mix.wav");
    song.studio
        .run(
            "file.bounce_mix",
            json!({"path": path, "format": "wav", "bit_depth": 16}),
        )
        .unwrap();
    // 4 segundos em estéreo de 16 bits, mais o cabeçalho.
    assert!(std::fs::metadata(path).unwrap().len() > 4 * 48_000 * 4);
}

#[test]
fn the_pan_shown_is_the_pan_that_was_set() {
    let song = Song::new();
    song.clips();
    let track = song.view.lock().unwrap().tracks[0].id;
    for pan in [0.3, -0.8, 1.0] {
        song.studio
            .run("musia.set-pan", json!({"id": track, "pan": pan}))
            .unwrap();
        song.clips();
        let shown = song.view.lock().unwrap().tracks[0].pan;
        assert!((f64::from(shown) - pan).abs() < 0.001, "{pan} {shown}");
    }
}
