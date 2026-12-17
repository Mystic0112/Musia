use super::{EffectParamView, OpenEffectView};
use soundcraft_dsp::{PluginInfo, Unit, plugin_info, plugins};
use soundcraft_model::Track;

pub fn available_effects() -> Vec<String> {
    catalog(false).map(|p| plugin_name(p.id).into()).collect()
}

pub fn available_instruments() -> Vec<String> {
    catalog(true).map(|p| plugin_name(p.id).into()).collect()
}

pub(super) fn catalog(instruments: bool) -> impl Iterator<Item = &'static PluginInfo> {
    plugins()
        .iter()
        .copied()
        .filter(move |p| p.is_instrument == instruments)
}

pub(super) fn plugin_name(id: &str) -> &str {
    match id {
        "eq_1band" => "Equalizador de 1 banda",
        "eq_7band" => "Equalizador de 7 bandas",
        "compressor" => "Compressor",
        "expander_gate" => "Redutor de ruído",
        "de_esser" => "Suavizador de sibilância",
        "maximizer" => "Maximizador",
        "channel_strip" => "Processador de canal",
        "room_reverb" => "Reverberação de sala",
        "plate_reverb" => "Reverberação de placa",
        "mod_delay" => "Eco modulado",
        "auto_pan" => "Panorama automático",
        "chorus" => "Coro",
        "flanger" => "Flanger",
        "phaser" => "Modulador de fase",
        "ring_mod" => "Modulador em anel",
        "freq_shifter" => "Deslocador de frequência",
        "saturator" => "Saturação",
        "lofi" => "Redutor de resolução",
        "rectifier" => "Retificador",
        "subharmonic" => "Reforço de subgraves",
        "pitch_shifter" => "Ajuste de afinação",
        "time_shift" => "Deslocamento de tempo",
        "gain" => "Ganho",
        "trim" => "Ajuste de nível",
        "invert" => "Inversor de fase",
        "dc_offset_removal" => "Correção de offset",
        "signal_generator" => "Gerador de sinal",
        "dither" => "Suavização de quantização",
        "subtractive_synth" => "Sintetizador",
        "drum_synth" => "Bateria eletrônica",
        "sampler" => "Reprodutor de amostras",
        _ => id,
    }
}

pub(super) fn view(track: &Track, slot: usize) -> Option<OpenEffectView> {
    let insert = track.mixer.inserts.get(slot)?.as_ref()?;
    let title = format!("{} · {}", track.name, plugin_name(&insert.plugin));
    let params = plugin_info(&insert.plugin)
        .into_iter()
        .flat_map(|p| p.params)
        .enumerate()
        .filter_map(|(index, parameter)| {
            let value = insert
                .params
                .get(parameter.id)
                .copied()
                .unwrap_or(parameter.default);
            let text = if parameter.unit == Unit::Toggle {
                if parameter.clamp(value) >= 0.5 {
                    "Ligado"
                } else {
                    "Desligado"
                }
                .into()
            } else {
                let formatted = parameter.format(value);
                if parameter.unit == Unit::Choice {
                    parameter_name(&formatted)
                } else {
                    formatted
                }
            };
            Some(EffectParamView {
                index: i32::try_from(index).ok()?,
                name: parameter_name(parameter.name),
                value: parameter.to_normalized(value),
                text,
            })
        })
        .collect();
    Some(OpenEffectView {
        track: super::view::id32(track.id.0),
        slot: i32::try_from(slot).ok()?,
        title,
        bypassed: insert.bypass,
        params,
    })
}

fn parameter_name(name: &str) -> String {
    let phrase = match name {
        "Threshold" => "Limite",
        "Knee" => "Transição",
        "Makeup" => "Compensação",
        "Lookahead" => "Antecipação",
        "Noise Shaping" => "Molde do ruído",
        "Highest Velocity" => "Intensidade máxima",
        "Lowest Velocity" => "Intensidade mínima",
        "Link to Tempo" => "Sincronizar com o tempo",
        "Root Note" => "Nota fundamental",
        "Sample Rate" => "Taxa de amostragem",
        "Bit Depth" => "Resolução em bits",
        "Fine Tune" => "Afinação fina",
        "Pre-Delay" => "Pré-atraso",
        "Phase Invert" => "Inverter fase",
        "Play Mode" => "Modo de reprodução",
        "Key Tracking" => "Acompanhar a nota",
        "Velocity Sens" => "Sensibilidade ao toque",
        "Loop Start" => "Início do laço",
        "Loop End" => "Fim do laço",
        "Sample Start" => "Início da amostra",
        "HPF" | "High Pass" => "Corte de graves",
        "LPF" | "Low Pass" => "Corte de agudos",
        "Low Shelf" => "Prateleira de graves",
        "High Shelf" => "Prateleira de agudos",
        "Band Pass" => "Passa-faixa",
        "Peak" => "Pico",
        "Notch" => "Rejeita-faixa",
        "SC HPF" => "Corte de graves do detector",
        "SC HPF Freq" => "Frequência do detector",
        "Direct Gain" => "Ganho do som original",
        "Wet Solo" => "Só o efeito",
        "Direct Solo" => "Só o original",
        _ => "",
    };
    if !phrase.is_empty() {
        return phrase.into();
    }
    name.split_whitespace()
        .map(|word| match word {
            "Amp" => "Volume",
            "Asymmetry" => "Assimetria",
            "Attack" => "Ataque",
            "Ceiling" => "Teto",
            "Center" => "Centro",
            "Character" => "Caráter",
            "Closed" => "Fechado",
            "Comp" => "Compressor",
            "Cutoff" => "Frequência de corte",
            "Cymbal" => "Prato",
            "Damping" => "Amortecimento",
            "Decay" => "Queda",
            "Delay" => "Atraso",
            "Depth" => "Profundidade",
            "Diffusion" => "Difusão",
            "Drive" => "Intensidade",
            "Duration" => "Duração",
            "Effect" => "Efeito",
            "Env" => "Envelope",
            "Feedback" => "Realimentação",
            "Filter" => "Filtro",
            "Fine" => "Fino",
            "Freq" | "Frequency" => "Frequência",
            "Gain" => "Ganho",
            "Gate" => "Redutor de ruído",
            "Glide" => "Deslize",
            "Hat" => "Chimbal",
            "High" | "HF" => "Agudos",
            "HMF" => "Médios-agudos",
            "Hold" => "Duração mínima",
            "HP" | "HPF" => "Corte de graves",
            "Input" => "Entrada",
            "Kick" => "Bumbo",
            "Level" => "Nível",
            "Limit" => "Limitar",
            "Listen" => "Ouvir",
            "LMF" => "Médios-graves",
            "Loop" => "Laço",
            "Low" | "LF" => "Graves",
            "Lower" => "Inferior",
            "LP" | "LPF" => "Corte de agudos",
            "Manual" => "Manual",
            "Makeup" => "Compensação",
            "Mid" | "MF" => "Médios",
            "Mix" => "Mistura",
            "Mod" => "Modulação",
            "Mode" => "Modo",
            "Noise" => "Ruído",
            "Open" => "Aberto",
            "Osc" => "Oscilador",
            "Output" => "Saída",
            "Path" => "Caminho",
            "Pitch" | "Tune" | "Detune" => "Afinação",
            "Range" => "Faixa",
            "Rate" => "Velocidade",
            "Ratio" => "Proporção",
            "Release" => "Liberação",
            "Resonance" => "Ressonância",
            "Samples" => "Amostras",
            "Semitones" => "Semitons",
            "Size" => "Tamanho",
            "Slope" => "Inclinação",
            "Snappy" => "Esteira",
            "Snare" => "Caixa",
            "Source" => "Origem",
            "Spread" => "Abertura",
            "Stages" => "Estágios",
            "Sustain" => "Sustentação",
            "Thresh" => "Limite",
            "Time" => "Tempo",
            "Tone" => "Tom",
            "Transpose" => "Transpor",
            "Trigger" => "Disparo",
            "Trim" => "Ajuste de nível",
            "Type" => "Tipo",
            "Upper" => "Superior",
            "Waveform" => "Forma de onda",
            "Width" => "Largura",
            _ => word,
        })
        .collect::<Vec<_>>()
        .join(" ")
}
