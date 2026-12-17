use super::{Room, StudioError, effects};
use serde_json::{Value, json};
use soundcraft_engine::edit::{self, TimeCtx};
use soundcraft_model::{ClipId, Session, TrackId};
use soundcraft_time::{MAX_POSITION, Range, Samples};
use std::time::{Duration, Instant};

pub(super) struct Editor {
    pub effect: Option<(TrackId, usize)>,
    pub snap: bool,
    pub looping: bool,
    pub loop_range: Range,
    last_control: Option<(String, Instant)>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            effect: None,
            snap: true,
            looping: false,
            loop_range: Range::point(0),
            last_control: None,
        }
    }
}

impl Editor {
    pub(super) fn reset_song(&mut self) {
        self.effect = None;
        self.looping = false;
        self.loop_range = Range::point(0);
        self.last_control = None;
    }
}

type Result<T = Value> = std::result::Result<T, StudioError>;

impl Room {
    pub(super) fn edit(&mut self, command: &str, p: &Value) -> Result {
        if !matches!(command, "set-volume" | "set-pan" | "set-effect-param") {
            self.end_control();
        }
        match command {
            "toggle-play" => self.execute("transport.toggle", json!({})),
            "go-to-start" => self.execute("transport.locate", json!({"at":0})),
            "go-to-end" => self.execute(
                "transport.locate",
                json!({"at":self.engine.session().content_end()}),
            ),
            "seek" => self.execute("transport.locate", json!({"at":self.position(p, "at")?})),
            "toggle-loop" => self.toggle_loop(),
            "set-loop" => self.set_loop(p),
            "toggle-snap" => {
                self.editor.snap = !self.editor.snap;
                Ok(json!(self.editor.snap))
            }
            "set-bpm" => self.execute("event.tempo", json!({"bpm": number(p,"bpm")?})),
            "add-audio-track" => {
                self.execute("track.new", json!({"kind":"audio","format":"stereo"}))
            }
            "add-instrument-track" => {
                let i = index(p, "index")?;
                let plugin = effects::catalog(true)
                    .nth(i)
                    .ok_or(StudioError::InvalidIndex)?;
                self.execute(
                    "track.new",
                    json!({"kind":"instrument","instrument":plugin.id}),
                )
            }
            "rename-track" => self.execute(
                "track.rename",
                json!({"track": id(p,"id")?, "name":p.get("name")}),
            ),
            "delete-track" => self.execute("track.delete", json!({"tracks":[id(p,"id")?]})),
            "select-track" => {
                if p.get("id").and_then(Value::as_i64) == Some(-1) {
                    self.execute("edit.select_none", json!({}))
                } else {
                    self.execute("edit.select", json!({"tracks":[id(p,"id")?],"exact":true}))
                }
            }
            "set-volume" => {
                let track = id(p, "id")?;
                let db = number(p, "db")?;
                self.control(
                    "mix.volume",
                    json!({"tracks":[track],"db":db}),
                    format!("volume {track}"),
                )
            }
            "set-pan" => self.pan(p),
            "toggle-mute" => self.execute("mix.mute", json!({"tracks":[id(p,"id")?]})),
            "toggle-solo" => self.execute("mix.solo", json!({"tracks":[id(p,"id")?]})),
            "select-clip" => {
                if p.get("id").and_then(Value::as_i64) == Some(-1) {
                    self.execute("edit.select", json!({"clips":[],"exact":true}))
                } else {
                    self.execute("edit.select", json!({"clips":[id(p,"id")?],"exact":true}))
                }
            }
            "move-clip" => self.move_clip(p),
            "trim-clip" => self.trim_clip(p),
            "split-clip" => self.split_clip(p),
            "duplicate-clip" => self.duplicate_clip(p),
            "delete-clip" => {
                let (track, clip) = self.clip(p)?;
                self.execute(
                    "edit.clear",
                    json!({"tracks":[track.0],"clips":[clip.id.0],"start":clip.start}),
                )
            }
            "add-effect" => {
                let plugin = effects::catalog(false)
                    .nth(index(p, "index")?)
                    .ok_or(StudioError::InvalidIndex)?;
                self.execute(
                    "mix.insert",
                    json!({"track":id(p,"id")?, "plugin":plugin.id}),
                )
            }
            "open-effect" => {
                let track = TrackId(id(p, "id")?);
                let slot = index(p, "slot")?;
                self.effect(track, slot)?;
                self.editor.effect = Some((track, slot));
                Ok(Value::Null)
            }
            "close-effect" => {
                self.editor.effect = None;
                Ok(Value::Null)
            }
            "remove-effect" => self.execute(
                "mix.insert_remove",
                json!({"track":id(p,"id")?, "slot":index(p,"slot")?}),
            ),
            "toggle-effect" => {
                let track = TrackId(id(p, "id")?);
                let slot = index(p, "slot")?;
                let bypass = !self.effect(track, slot)?.bypass;
                self.execute(
                    "mix.insert_bypass",
                    json!({"track":track.0,"slot":slot,"value":bypass}),
                )
            }
            "set-effect-param" => self.set_effect_param(p),
            "undo" => self.execute("edit.undo", json!({})),
            "redo" => self.execute("edit.redo", json!({})),
            other => Err(StudioError::Unsupported(other.into())),
        }
    }

    fn execute(&mut self, command: &str, params: Value) -> Result {
        Ok(self.engine.execute(command, &params)?)
    }

    pub(super) fn end_control(&mut self) {
        if self.editor.last_control.take().is_some() {
            self.engine.end_merge();
        }
    }

    fn control(&mut self, command: &str, params: Value, key: String) -> Result {
        let now = Instant::now();
        if self
            .editor
            .last_control
            .as_ref()
            .is_none_or(|(previous, at)| {
                previous != &key || now.duration_since(*at) > Duration::from_millis(300)
            })
        {
            self.end_control();
        }
        let result = self.engine.execute_merged(command, &params, &key)?;
        self.editor.last_control = Some((key, now));
        Ok(result)
    }

    fn pan(&mut self, p: &Value) -> Result {
        let track = id(p, "id")?;
        let value = number(p, "pan")?.clamp(-1.0, 1.0);
        let key = format!("pan {track}");
        let t = self
            .engine
            .session()
            .track(TrackId(track))
            .ok_or(StudioError::InvalidIndex)?;
        if t.mixer.pan.len() == 2 {
            let left = -1.0 + 2.0 * value.max(0.0);
            let right = 1.0 + 2.0 * value.min(0.0);
            self.control(
                "mix.pan",
                json!({"tracks":[track],"pan":left,"index":0}),
                key.clone(),
            )?;
            self.control(
                "mix.pan",
                json!({"tracks":[track],"pan":right,"index":1}),
                key,
            )
        } else {
            self.control("mix.pan", json!({"tracks":[track],"pan":value}), key)
        }
    }

    fn effect(&self, track: TrackId, slot: usize) -> Result<&soundcraft_model::Insert> {
        self.engine
            .session()
            .track(track)
            .and_then(|t| t.mixer.inserts.get(slot))
            .and_then(Option::as_ref)
            .ok_or(StudioError::InvalidIndex)
    }

    fn set_effect_param(&mut self, p: &Value) -> Result {
        let (track, slot) = self.editor.effect.ok_or(StudioError::InvalidIndex)?;
        let index = index(p, "index")?;
        let insert = self.effect(track, slot)?;
        let parameter = soundcraft_dsp::plugin_info(&insert.plugin)
            .and_then(|info| info.params.get(index))
            .ok_or(StudioError::InvalidIndex)?;
        let value = parameter.from_normalized(number(p, "value")? as f32);
        self.control(
            "mix.insert_param",
            json!({"track":track.0,"slot":slot,"param":parameter.id,"value":value}),
            format!("efeito {} {slot} {index}", track.0),
        )
    }

    fn clip(&self, p: &Value) -> Result<(TrackId, &soundcraft_model::Clip)> {
        self.engine
            .session()
            .find_clip(ClipId(id(p, "id")?))
            .ok_or(StudioError::MissingClip)
    }

    fn position(&self, p: &Value, key: &'static str) -> Result<Samples> {
        let seconds = number(p, key)?;
        Ok((seconds * self.engine.session().sample_rate.as_f64())
            .round()
            .clamp(0.0, MAX_POSITION as f64) as Samples)
    }

    fn snap(&self, at: Samples) -> Samples {
        if self.editor.snap {
            snap_to_beat(self.engine.session(), at)
        } else {
            at
        }
    }

    fn move_clip(&mut self, p: &Value) -> Result {
        let (source_track, clip) = self.clip(p)?;
        let track = p
            .get("track")
            .and_then(Value::as_u64)
            .unwrap_or(source_track.0);
        let at = self.position(p, "start")?;
        let to = if same_place(at, clip.start) {
            clip.start
        } else {
            self.snap(at)
        };
        // O modo Grid do SoundCraft também encaixa o ponto de sincronização. O gesto
        // do Musia encaixa o próprio início do trecho e por isso envia um deslocamento.
        self.execute(
            "edit.move_clips",
            json!({"clips":[clip.id.0],"by":to.saturating_sub(clip.start),"track":track}),
        )
    }

    fn trim_clip(&mut self, p: &Value) -> Result {
        let (_, clip) = self.clip(p)?;
        let mut start = self.position(p, "start")?;
        let mut end = self.position(p, "end")?;
        start = if same_place(start, clip.start) {
            clip.start
        } else {
            self.snap(start)
        };
        end = if same_place(end, clip.end()) {
            clip.end()
        } else {
            self.snap(end)
        };
        if end <= start {
            return Err(StudioError::InvalidRange);
        }
        self.execute(
            "edit.trim_clip",
            json!({"clip":clip.id.0,"start":start,"end":end}),
        )
    }

    fn split_clip(&mut self, p: &Value) -> Result {
        let (track, clip) = self.clip(p)?;
        let at = self.snap(self.position(p, "at")?);
        if at <= clip.start || at >= clip.end() {
            return Err(StudioError::InvalidRange);
        }
        if clip.edit_locked || clip.time_locked {
            return Err(StudioError::LockedClip);
        }

        // Separar pela régua corta a faixa. Sobre uma transição cruzada, corta só o
        // trecho escolhido e conserva o outro, usando o mesmo algoritmo do motor.
        let s = self.engine.session();
        let overlaps = s.track(track).is_some_and(|t| {
            t.clips().iter().any(|c| {
                c.id != clip.id && !c.edit_locked && !c.time_locked && c.start < at && at < c.end()
            })
        });
        if !overlaps {
            return self.execute("edit.separate", json!({"tracks":[track.0],"at":at}));
        }
        let before = self.engine.session_arc();
        let clip = clip.clone();
        let s = self.engine.session_mut();
        let right_id = s.new_clip_id();
        let (left, right) = edit::split_clip(&clip, at, right_id, TimeCtx::of(s))
            .ok_or(StudioError::InvalidRange)?;
        let list = s
            .track_mut(track)
            .and_then(|t| t.playlist_mut())
            .ok_or(StudioError::MissingClip)?;
        list.clips.retain(|c| c.id != clip.id);
        list.clips.extend([left, right]);
        list.sort();
        self.engine.push_undo("Dividir trecho", before);
        Ok(json!({"split":1}))
    }

    /// Põe a cópia no primeiro espaço livre depois do trecho e a seleciona, para que repetir
    /// o comando monte uma sequência.
    fn duplicate_clip(&mut self, p: &Value) -> Result {
        let (track, clip) = self.clip(p)?;
        let length = clip.length;
        let mut at = clip.end();
        let mut others: Vec<_> = self
            .engine
            .session()
            .track(track)
            .into_iter()
            .flat_map(|t| t.clips())
            .filter(|c| c.id != clip.id)
            .map(|c| (c.start, c.end()))
            .collect();
        others.sort_unstable();
        for (start, end) in others {
            if start < at + length && end > at {
                at = end;
            }
        }
        let mut copy = clip.clone();
        copy.start = 0;
        let before = self.engine.session_arc();
        let ids = edit::paste(self.engine.session_mut(), track, at, &[copy], length, false)
            .map_err(StudioError::Edit)?;
        self.engine.push_undo("Duplicar trecho", before);
        self.execute("edit.select", json!({"clips":ids,"exact":true}))?;
        Ok(json!({"duplicated":ids.len()}))
    }

    fn set_loop(&mut self, p: &Value) -> Result {
        let (start, end) = (self.position(p, "start")?, self.position(p, "end")?);
        if end <= start || !soundcraft_playback::loops(Range::new(start, end)) {
            return Err(StudioError::InvalidRange);
        }
        self.editor.loop_range = Range::new(start, end);
        self.restart_active_player();
        Ok(Value::Null)
    }

    fn toggle_loop(&mut self) -> Result {
        if !self.editor.looping && !soundcraft_playback::loops(self.editor.loop_range) {
            let session = self.engine.session();
            let selection = session.edit.selection;
            let range = if soundcraft_playback::loops(selection) {
                selection
            } else {
                Range::new(0, session.content_end())
            };
            if !soundcraft_playback::loops(range) {
                return Err(StudioError::InvalidRange);
            }
            self.editor.loop_range = range;
        }
        self.editor.looping = !self.editor.looping;
        self.restart_active_player();
        Ok(json!(self.editor.looping))
    }
}

fn id(p: &Value, field: &'static str) -> Result<u64> {
    p.get(field)
        .and_then(Value::as_u64)
        .ok_or(StudioError::InvalidField(field))
}

fn index(p: &Value, field: &'static str) -> Result<usize> {
    usize::try_from(id(p, field)?).map_err(|_| StudioError::InvalidIndex)
}

fn number(p: &Value, field: &'static str) -> Result<f64> {
    p.get(field)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .ok_or(StudioError::InvalidField(field))
}

fn snap_to_beat(session: &Session, at: Samples) -> Samples {
    let tempo = &session.tempo;
    let rate = session.sample_rate;
    let tick = tempo.samples_to_ticks(at, rate);
    let position = tempo.bar_beat_at_tick(tick);
    let start = tempo.bar_start_tick(position.bar);
    let beat = tempo.meter_at_tick(start).ticks_per_beat();
    let before = tempo.tick_to_samples(start + (position.beat - 1) * beat, rate);
    let after = tempo.tick_to_samples(start + position.beat * beat, rate);
    if at.abs_diff(before) <= at.abs_diff(after) {
        before
    } else {
        after
    }
}

/// A tela trabalha em segundos f32, que perdem amostras conforme a música avança.
fn same_place(a: Samples, b: Samples) -> bool {
    a.abs_diff(b) <= 2 + b.unsigned_abs() / 2_000_000
}
