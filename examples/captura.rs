use musia::{
    Api, AppWindow, Attachment, Author, Clip, Effect, EffectParam, Marker, MediaKind, Message,
    Provider, Track,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{
    Color, ComponentHandle, Image, ModelRc, PhysicalSize, Rgb8Pixel, SharedPixelBuffer,
    SharedString, VecModel,
};
use std::io;
use std::rc::Rc;

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl slint::platform::Platform for Offscreen {
    fn create_window_adapter(
        &self,
    ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

const STATES: &str = "vazio|cheio|mixer|efeito|pensando|anexos|config";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [file, width, height, state] = args.as_slice() else {
        return Err(
            io::Error::other(format!("Usage: captura OUTPUT.png WIDTH HEIGHT {STATES}")).into(),
        );
    };
    let (width, height) = (width.parse::<u32>()?, height.parse::<u32>()?);
    if width == 0 || height == 0 || !STATES.split('|').any(|s| s == state) {
        return Err(
            io::Error::other(format!("Expected positive dimensions and state {STATES}")).into(),
        );
    }
    let count = usize::try_from(u64::from(width) * u64::from(height))?;
    let target = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(target.clone())))?;
    let window = AppWindow::new()?;
    target.set_size(PhysicalSize::new(width, height));
    fill(&window, state);
    // Só o adaptador em memória recebe o pedido de exibição.
    window.show()?;
    slint::platform::update_timers_and_animations();
    target.request_redraw();
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(count)?;
    pixels.resize(count, Rgb8Pixel::default());
    if !target.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    }) {
        return Err(io::Error::other("Slint did not render a frame").into());
    }
    window.hide()?;
    let rgb: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    image::save_buffer_with_format(
        file,
        &rgb,
        width,
        height,
        image::ColorType::Rgb8,
        image::ImageFormat::Png,
    )?;
    Ok(())
}

fn model<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items.into_iter().collect::<Vec<_>>()))
}

fn strings(items: &[&str]) -> ModelRc<SharedString> {
    model(items.iter().copied().map(SharedString::from))
}

fn fill(window: &AppWindow, state: &str) {
    let api = window.global::<Api>();
    api.set_providers(model([
        Provider {
            name: "Claude".into(),
            company: "Anthropic".into(),
            installed: true,
            status: "CLI instalada".into(),
            models: strings(&["opus", "sonnet", "haiku"]),
            model_index: 1,
            ..Default::default()
        },
        Provider {
            name: "Codex".into(),
            company: "OpenAI".into(),
            installed: true,
            status: "Conectado".into(),
            models: strings(&["gpt-5.4", "gpt-5.4-mini"]),
            model_index: 0,
            ..Default::default()
        },
        Provider {
            name: "Antigravity".into(),
            company: "Google".into(),
            use_api: true,
            has_key: true,
            key_hint: "termina em a1b2".into(),
            status: "Chave cadastrada".into(),
            models: strings(&["gemini-2.5-flash"]),
            model_index: 0,
            ..Default::default()
        },
    ]));
    api.set_version(env!("CARGO_PKG_VERSION").into());
    api.set_available_effects(strings(&[
        "Equalizador",
        "Compressor",
        "Eco",
        "Reverberação",
    ]));
    api.set_available_instruments(strings(&[
        "Sintetizador",
        "Bateria eletrônica",
        "Piano elétrico",
    ]));
    if state == "vazio" {
        return;
    }
    api.set_song_name("Ensaio de domingo".into());
    api.set_bpm(96.0);
    api.set_meter("4/4".into());
    api.set_beats_per_bar(4);
    api.set_dirty(true);
    api.set_can_undo(true);
    api.set_duration(40.0);
    api.set_position(13.5);
    api.set_time_now("0:13.5".into());
    api.set_time_total("0:40".into());
    api.set_bar_now("6|2".into());
    api.set_bars(model((0..17).map(|bar| bar as f32 * 2.5)));
    api.set_markers(model([
        Marker {
            time: 0.0,
            name: "Intro".into(),
        },
        Marker {
            time: 10.0,
            name: "Verso".into(),
        },
        Marker {
            time: 25.0,
            name: "Refrão".into(),
        },
    ]));
    api.set_track_levels(model([0.61, 0.38, 0.78, 0.20]));
    api.set_level_left(0.74);
    api.set_level_right(0.68);
    api.set_looping(true);
    api.set_loop_start(10.0);
    api.set_loop_end(25.0);
    api.set_selected_track(3);
    api.set_selected_clip(31);
    api.set_tracks(model(tracks()));

    let messages = [
        Message {
            author: Author::Person,
            text: "Deixa a batida mais leve e abre espaço pra voz.".into(),
            attachments: ModelRc::default(),
        },
        Message {
            author: Author::Tool,
            text: "Olhando a música".into(),
            attachments: ModelRc::default(),
        },
        Message {
            author: Author::Agent,
            text: "Baixei a bateria. Escuta como a voz aparece melhor no refrão.".into(),
            attachments: ModelRc::default(),
        },
    ];
    api.set_messages(model(messages.into_iter().take(if state == "pensando" {
        2
    } else {
        3
    })));
    api.set_thinking(state == "pensando");
    if state == "efeito" || state == "mixer" {
        api.set_effect_open(state == "efeito");
        api.set_effect_title("Voz principal · Compressor".into());
        api.set_effect_params(model([
            EffectParam {
                index: 0,
                name: "Limiar".into(),
                value: 0.42,
                text: "−18,0 dB".into(),
            },
            EffectParam {
                index: 1,
                name: "Razão".into(),
                value: 0.26,
                text: "3:1".into(),
            },
            EffectParam {
                index: 2,
                name: "Ataque".into(),
                value: 0.40,
                text: "12 ms".into(),
            },
        ]));
    }
    if state == "anexos" {
        api.set_attachments(model([
            Attachment {
                id: 1,
                name: "referência.png".into(),
                kind: MediaKind::Image,
                detail: "1568×882".into(),
                thumb: thumb(),
                ready: true,
            },
            Attachment {
                id: 2,
                name: "voz-demo.wav".into(),
                kind: MediaKind::Audio,
                detail: "0:26 · −16 LUFS".into(),
                thumb: thumb(),
                ready: true,
            },
            Attachment {
                id: 3,
                name: "trecho.mov".into(),
                kind: MediaKind::Video,
                detail: "Preparando…".into(),
                thumb: Image::default(),
                ready: false,
            },
        ]));
    }
    if state == "config" {
        api.set_settings_open(true);
        api.set_audio_outputs(strings(&[
            "Padrão do sistema",
            "Alto-falantes",
            "Interface USB",
        ]));
        api.set_audio_output_index(0);
        api.set_songs_folder("C:\\Música\\Musia".into());
        api.set_export_formats(strings(&["WAV 24 bits", "WAV 16 bits", "FLAC 24 bits"]));
        api.set_producer_prompt(
            "Você é o produtor musical do Musia. Converse em português.".into(),
        );
    }
}

fn tracks() -> [Track; 4] {
    let notes = "M 32 60 h 90 v 8 h -90 Z M 205 50 h 88 v 8 h -88 Z M 410 70 h 150 v 8 h -150 Z M 680 30 h 240 v 8 h -240 Z";
    let wave = waveform();
    [
        Track {
            id: 1,
            name: "Bateria".into(),
            kind: "instrument".into(),
            kind_label: "Instrumento".into(),
            color: Color::from_rgb_u8(113, 186, 154),
            volume_db: -4.0,
            instrument: "Bateria eletrônica".into(),
            clips: model([
                clip(11, "Batida", 0.0, 10.0, notes, true),
                clip(12, "Virada", 10.0, 15.0, notes, true),
                clip(13, "Refrão", 25.0, 15.0, notes, true),
            ]),
            ..Default::default()
        },
        Track {
            id: 2,
            name: "Baixo".into(),
            kind: "instrument".into(),
            kind_label: "Instrumento".into(),
            color: Color::from_rgb_u8(178, 132, 207),
            volume_db: -8.0,
            pan: -0.12,
            instrument: "Sintetizador".into(),
            clips: model([clip(21, "Linha de baixo", 4.0, 31.0, notes, true)]),
            ..Default::default()
        },
        Track {
            id: 3,
            name: "Voz principal".into(),
            kind: "audio".into(),
            kind_label: "Áudio".into(),
            color: Color::from_rgb_u8(97, 151, 208),
            volume_db: -2.0,
            effects: model([
                Effect {
                    slot: 0,
                    name: "Equalizador".into(),
                    bypassed: false,
                },
                Effect {
                    slot: 1,
                    name: "Compressor".into(),
                    bypassed: false,
                },
            ]),
            clips: model([
                clip(31, "Verso", 10.0, 14.0, &wave, false),
                clip(32, "Refrão", 25.0, 15.0, &wave, false),
            ]),
            ..Default::default()
        },
        Track {
            id: 4,
            name: "Reverberação".into(),
            kind: "aux".into(),
            kind_label: "Retorno".into(),
            color: Color::from_rgb_u8(204, 154, 88),
            volume_db: -12.0,
            effects: model([Effect {
                slot: 0,
                name: "Reverberação".into(),
                bypassed: false,
            }]),
            ..Default::default()
        },
    ]
}

fn clip(id: i32, name: &str, start: f32, length: f32, drawing: &str, is_notes: bool) -> Clip {
    Clip {
        id,
        name: name.into(),
        start,
        length,
        drawing: drawing.into(),
        is_notes,
        muted: false,
    }
}

fn waveform() -> String {
    use std::fmt::Write;
    let mut path = String::from("M 0 50");
    for i in 0..200 {
        let x = i as f32 * 5.0;
        let amplitude = ((i as f32 * 0.91).sin() * (i as f32 * 0.06).cos()).abs() * 42.0;
        let _ = write!(
            path,
            " L {x:.0} {:.1} L {x:.0} {:.1}",
            50.0 - amplitude,
            50.0 + amplitude
        );
    }
    path
}

fn thumb() -> Image {
    let mut image = SharedPixelBuffer::<Rgb8Pixel>::new(96, 64);
    for (i, pixel) in image.make_mut_slice().iter_mut().enumerate() {
        let x = (i % 96) as u8;
        let y = (i / 96) as u8;
        *pixel = Rgb8Pixel::new(x.saturating_mul(2), y.saturating_mul(3), 100);
    }
    Image::from_rgb8(image)
}
