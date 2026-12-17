use crate::studio::{self, SongView, Studio, TrackView, Update};
use crate::{Api, AppWindow, Clip, Effect, EffectParam, Marker, Track};
use serde_json::json;
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};

fn clock(seconds: f32, fraction: bool) -> SharedString {
    let tenths = (seconds.max(0.0) * 10.0) as u64;
    if fraction {
        format!("{}:{:02}.{}", tenths / 600, (tenths / 10) % 60, tenths % 10).into()
    } else {
        format!("{}:{:02}", tenths / 600, (tenths / 10) % 60).into()
    }
}

fn track_row(track: &TrackView, old: Option<(&TrackView, Track)>) -> Track {
    let existing = old.filter(|(previous, _)| previous.id == track.id);
    let clips = existing
        .as_ref()
        .filter(|(previous, _)| previous.clips == track.clips)
        .map(|(_, row)| row.clips.clone())
        .unwrap_or_else(|| {
            ModelRc::new(VecModel::from(
                track
                    .clips
                    .iter()
                    .map(|clip| Clip {
                        id: clip.id,
                        name: clip.name.as_str().into(),
                        start: clip.start,
                        length: clip.length,
                        drawing: clip.drawing.as_str().into(),
                        is_notes: clip.is_notes,
                        muted: clip.muted,
                    })
                    .collect::<Vec<_>>(),
            ))
        });
    let effects = existing
        .filter(|(previous, _)| previous.effects == track.effects)
        .map(|(_, row)| row.effects)
        .unwrap_or_else(|| {
            ModelRc::new(VecModel::from(
                track
                    .effects
                    .iter()
                    .map(|effect| Effect {
                        slot: effect.slot,
                        name: effect.name.as_str().into(),
                        bypassed: effect.bypassed,
                    })
                    .collect::<Vec<_>>(),
            ))
        });
    let [red, green, blue] = track.color;
    Track {
        id: track.id,
        name: track.name.as_str().into(),
        kind: track.kind.as_str().into(),
        kind_label: track.kind_label.as_str().into(),
        color: Color::from_rgb_u8(red, green, blue),
        volume_db: track.volume_db,
        pan: track.pan,
        mute: track.mute,
        solo: track.solo,
        instrument: track.instrument.as_str().into(),
        clips,
        effects,
    }
}

pub fn show_song(window: &AppWindow, previous: &SongView, song: &SongView) {
    let api = window.global::<Api>();
    api.set_song_name(song.name.as_str().into());
    api.set_bpm(song.bpm);
    api.set_dirty(song.dirty);
    api.set_can_undo(song.can_undo);
    api.set_can_redo(song.can_redo);
    api.set_duration(song.seconds);
    api.set_time_total(clock(song.seconds, false));
    api.set_meter(song.meter.as_str().into());
    api.set_beats_per_bar(song.beats_per_bar);
    api.set_selected_track(song.selected_track);
    api.set_selected_clip(song.selected_clip);
    if previous.bars != song.bars {
        set_model(api.get_bars(), song.bars.iter().copied(), |m| {
            api.set_bars(m)
        });
    }
    if previous.markers != song.markers {
        set_model(
            api.get_markers(),
            song.markers.iter().map(|marker| Marker {
                time: marker.time,
                name: marker.name.as_str().into(),
            }),
            |m| api.set_markers(m),
        );
    }
    api.set_effect_open(song.effect.is_some());
    if let Some(effect) = &song.effect {
        api.set_effect_track(effect.track);
        api.set_effect_slot(effect.slot);
        api.set_effect_title(effect.title.as_str().into());
        api.set_effect_bypassed(effect.bypassed);
        set_model(
            api.get_effect_params(),
            effect.params.iter().map(|param| EffectParam {
                index: param.index,
                name: param.name.as_str().into(),
                value: param.value,
                text: param.text.as_str().into(),
            }),
            |m| api.set_effect_params(m),
        );
    }
    let model = api.get_tracks();
    let Some(rows) = model.as_any().downcast_ref::<VecModel<Track>>() else {
        api.set_tracks(ModelRc::new(VecModel::from(
            song.tracks
                .iter()
                .map(|track| track_row(track, None))
                .collect::<Vec<_>>(),
        )));
        return;
    };
    for (index, track) in song.tracks.iter().enumerate() {
        let old = previous.tracks.get(index);
        if let Some(row) = rows.row_data(index) {
            if old != Some(track) {
                rows.set_row_data(index, track_row(track, old.map(|view| (view, row))));
            }
        } else {
            rows.push(track_row(track, None));
        }
    }
    while rows.row_count() > song.tracks.len() {
        rows.remove(rows.row_count() - 1);
    }
}

fn set_model<T: Clone + PartialEq + 'static>(
    model: ModelRc<T>,
    data: impl IntoIterator<Item = T>,
    set: impl FnOnce(ModelRc<T>),
) {
    if let Some(rows) = model.as_any().downcast_ref::<VecModel<T>>() {
        let mut count = 0;
        for entry in data {
            match rows.row_data(count) {
                Some(before) if before != entry => rows.set_row_data(count, entry),
                Some(_) => {}
                None => rows.push(entry),
            }
            count += 1;
        }
        while rows.row_count() > count {
            rows.remove(rows.row_count() - 1);
        }
    } else {
        set(ModelRc::new(VecModel::from(
            data.into_iter().collect::<Vec<_>>(),
        )));
    }
}

pub(super) fn update(window: &AppWindow, update: Update, previous: &mut SongView) {
    let api = window.global::<Api>();
    match update {
        Update::Song(song) => {
            show_song(window, previous, &song);
            *previous = song;
        }
        Update::Transport {
            playing,
            seconds,
            bar_now,
            track_levels,
            level_left,
            level_right,
            looping,
            loop_start,
            loop_end,
            snap,
            ..
        } => {
            api.set_playing(playing);
            api.set_position(seconds);
            api.set_time_now(clock(seconds, true));
            api.set_bar_now(bar_now.into());
            api.set_level_left(level_left);
            api.set_level_right(level_right);
            api.set_looping(looping);
            api.set_loop_start(loop_start);
            api.set_loop_end(loop_end);
            api.set_snap(snap);
            set_model(api.get_track_levels(), track_levels, |m| {
                api.set_track_levels(m)
            });
        }
        Update::Error(error) => super::status(window, &error, true),
    }
}

pub(super) fn wire(window: &AppWindow, studio: &Studio) {
    let api = window.global::<Api>();
    api.set_available_effects(ModelRc::new(VecModel::from(
        studio::available_effects()
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    )));
    api.set_available_instruments(ModelRc::new(VecModel::from(
        studio::available_instruments()
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    )));
    let post = {
        let weak = window.as_weak();
        let studio = studio.clone();
        move |command, params| {
            if let Some(window) = weak.upgrade()
                && !window.global::<Api>().get_busy()
            {
                studio.post(command, params);
            }
        }
    };
    macro_rules! wire {
        ($setter:ident, $command:literal $(, $value:ident)*) => {{
            let post = post.clone();
            api.$setter(move |$($value),*| post(concat!("musia.",$command), json!({$((stringify!($value)):$value),*})));
        }};
    }
    wire!(on_undo, "undo");
    wire!(on_redo, "redo");
    wire!(on_toggle_play, "toggle-play");
    wire!(on_go_to_start, "go-to-start");
    wire!(on_go_to_end, "go-to-end");
    wire!(on_seek, "seek", at);
    wire!(on_toggle_loop, "toggle-loop");
    wire!(on_set_loop, "set-loop", start, end);
    wire!(on_toggle_snap, "toggle-snap");
    wire!(on_set_bpm, "set-bpm", bpm);
    wire!(on_add_audio_track, "add-audio-track");
    wire!(on_add_instrument_track, "add-instrument-track", index);
    wire!(on_delete_track, "delete-track", id);
    wire!(on_select_track, "select-track", id);
    wire!(on_set_volume, "set-volume", id, db);
    wire!(on_set_pan, "set-pan", id, pan);
    wire!(on_toggle_mute, "toggle-mute", id);
    wire!(on_toggle_solo, "toggle-solo", id);
    wire!(on_select_clip, "select-clip", id);
    wire!(on_move_clip, "move-clip", id, start, track);
    wire!(on_trim_clip, "trim-clip", id, start, end);
    wire!(on_split_clip, "split-clip", id, at);
    wire!(on_duplicate_clip, "duplicate-clip", id);
    wire!(on_delete_clip, "delete-clip", id);
    wire!(on_add_effect, "add-effect", id, index);
    wire!(on_open_effect, "open-effect", id, slot);
    wire!(on_close_effect, "close-effect");
    wire!(on_remove_effect, "remove-effect", id, slot);
    wire!(on_toggle_effect, "toggle-effect", id, slot);
    wire!(on_set_effect_param, "set-effect-param", index, value);
    api.on_rename_track(move |id, name| {
        post("musia.rename-track", json!({"id":id, "name":name.as_str()}))
    });
}
