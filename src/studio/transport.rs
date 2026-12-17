use super::{Room, StudioError, Update};
use serde_json::{Value, json};
use soundcraft_engine::TransportRequest;
use soundcraft_playback::{AudioConfig, Player, devices, loops};
use soundcraft_time::Samples;

const DEFAULT_OUTPUT: &str = "Padrão do sistema";

pub(super) struct OutputChoice {
    label: String,
    config: AudioConfig,
}

impl OutputChoice {
    pub(super) fn enumerate(with_audio: bool) -> Vec<Self> {
        let mut choices = vec![Self {
            label: DEFAULT_OUTPUT.into(),
            config: AudioConfig::default(),
        }];
        if with_audio {
            for system in devices::audio_systems() {
                for output in system.outputs {
                    let label = if system.is_default {
                        output.name.clone()
                    } else {
                        format!("{} · {}", output.name, system.name)
                    };
                    if choices.iter().any(|o| o.label == label) {
                        continue;
                    }
                    choices.push(Self {
                        label,
                        config: AudioConfig {
                            system: Some(system.name.clone()),
                            output: Some(output.name),
                            ..AudioConfig::default()
                        },
                    });
                }
            }
        }
        choices
    }
}

impl Room {
    pub(super) fn outputs(&mut self) -> Value {
        self.outputs = OutputChoice::enumerate(self.player.is_some());
        json!(
            self.outputs
                .iter()
                .map(|output| &output.label)
                .collect::<Vec<_>>()
        )
    }

    pub(super) fn set_output(&mut self, p: &Value) -> Result<Value, StudioError> {
        let Some(player) = &self.player else {
            return Ok(json!(DEFAULT_OUTPUT));
        };
        if self.outputs.is_empty() {
            self.outputs = OutputChoice::enumerate(true);
        }
        let choice = if let Some(index) = p
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
        {
            self.outputs.get(index)
        } else if let Some(label) = p.get("label").and_then(Value::as_str) {
            self.outputs.iter().find(|item| item.label == label)
        } else {
            self.outputs.first()
        }
        .ok_or(StudioError::InvalidIndex)?;
        if self.output_lost || self.output_config != choice.config {
            let next = Player::with_config(self.engine.session_arc(), &choice.config);
            if let Some(name) = choice.config.output.as_deref()
                && (next.silent || next.device_name != name)
            {
                return Err(StudioError::AudioOutput);
            }
            let at = player.position();
            if player.is_playing() {
                self.start_player(&next, at);
            } else {
                next.locate(at);
            }
            self.player = Some(next);
            self.player_revision = self.engine.revision;
            self.output_config = choice.config.clone();
            self.output_lost = false;
        }
        Ok(json!(choice.label))
    }

    /// Se o aparelho de som sumiu desde a última vez. Para o player, que não sairia do lugar.
    pub(super) fn lost_output(&mut self) -> bool {
        let Some(player) = &self.player else {
            return false;
        };
        if player.trouble().is_none() {
            return false;
        }
        player.stop();
        self.output_lost = true;
        true
    }

    pub(super) fn restart_active_player(&self) {
        if let Some(player) = &self.player
            && player.is_playing()
        {
            self.start_player(player, player.position());
        }
    }

    fn start_player(&self, player: &Player, from: Samples) {
        let range = self.editor.loop_range;
        if self.editor.looping && loops(range) {
            let at = if range.contains(from) {
                from
            } else {
                range.start
            };
            // Adianta a leitura dos áudios longos, para o começo não sair mudo.
            soundcraft_mix::cue_streams(self.engine.session(), &[at, range.start]);
            player.play(at, Some(range.end), Some(range));
            return;
        }
        let end = self.engine.session().content_end();
        if end > 0 {
            let at = if from >= end { 0 } else { from };
            soundcraft_mix::cue_streams(self.engine.session(), &[at]);
            player.play(at, Some(end), None);
        }
    }

    pub(super) fn sync_player(&mut self) {
        let requests = std::mem::take(&mut self.engine.transport_requests);
        if requests
            .iter()
            .any(|r| matches!(r, TransportRequest::ResetSession))
        {
            self.editor.reset_song();
        }
        let Some(player) = &self.player else {
            for request in requests {
                if let TransportRequest::Locate(at) | TransportRequest::PlayFrom(at) = request {
                    self.engine.transport.position = at;
                }
            }
            return;
        };
        if self.player_revision != self.engine.revision {
            self.player_revision = self.engine.revision;
            player.update_session(self.engine.session_arc());
        }
        for request in requests {
            match request {
                TransportRequest::ResetSession => {
                    player.stop();
                    player.locate(self.engine.transport.position);
                }
                TransportRequest::Play | TransportRequest::TogglePlay if !player.is_playing() => {
                    self.start_player(player, player.position());
                }
                TransportRequest::PlayFrom(at) => self.start_player(player, at),
                TransportRequest::PlaySelection => {
                    let selection = self.engine.session().edit.selection;
                    if self.editor.looping || selection.is_empty() {
                        self.start_player(player, selection.start);
                    } else {
                        soundcraft_mix::cue_streams(self.engine.session(), &[selection.start]);
                        player.play(selection.start, Some(selection.end), None);
                    }
                }
                TransportRequest::Stop | TransportRequest::Pause | TransportRequest::TogglePlay => {
                    player.stop()
                }
                TransportRequest::Locate(at) => {
                    if self.editor.looping && player.is_playing() {
                        self.start_player(player, at);
                    } else {
                        player.locate(at);
                    }
                }
                TransportRequest::Play
                | TransportRequest::Record
                | TransportRequest::HalfSpeed
                | TransportRequest::Scrub(_)
                | TransportRequest::AllNotesOff => {}
            }
        }
    }

    pub(super) fn transport(&mut self) -> Update {
        if let Some(player) = &self.player {
            self.engine.transport.playing = player.is_playing();
            self.engine.transport.position = player.position();
            player.take_meters(&mut self.meters);
            if !self.engine.transport.playing {
                self.meters.clear_levels();
            }
        }
        let session = self.engine.session();
        let transport = self.engine.transport;
        let position = session
            .tempo
            .bar_beat_at(transport.position, session.sample_rate);
        let seconds = |x| (x as f64 / session.sample_rate.as_f64()) as f32;
        let levels = &self.meters.main.peak;
        let level_left = levels.first().copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let level_right = levels.get(1).copied().unwrap_or(level_left).clamp(0.0, 1.0);
        let track_levels = session
            .tracks
            .iter()
            .map(|track| {
                self.meters.tracks.get(&track.id).map_or(0.0, |v| {
                    v.peak.iter().copied().fold(0.0, f32::max).clamp(0.0, 1.0)
                })
            })
            .collect();
        Update::Transport {
            playing: transport.playing,
            seconds: seconds(transport.position),
            level: level_left.max(level_right),
            bar_now: format!("{}|{}", position.bar, position.beat),
            track_levels,
            level_left,
            level_right,
            looping: self.editor.looping,
            loop_start: seconds(self.editor.loop_range.start),
            loop_end: seconds(self.editor.loop_range.end),
            snap: self.editor.snap,
        }
    }
}
