use super::{AttachmentError, MAX_BYTES, MAX_SECONDS, duration_label, extension};
use craft_audio::{AudioBuffer, BitDepth, DecodeOptions, EncodeFormat, EncodeOptions};
use image::{Rgb, RgbImage};
use soundcraft_dsp::{meter::LoudnessMeter, offline};
use std::f32::consts::TAU;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_SAMPLES: u64 = 32 * 1024 * 1024;
const PREVIEW_RATE: u32 = 24_000;
const PREVIEW_SECONDS: usize = 60;
const WINDOW: usize = 1024;
const COLUMNS: u32 = 384;
const BANDS: u32 = 96;

pub(super) fn decode(path: &Path) -> Result<AudioBuffer, AttachmentError> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(AttachmentError::TooLarge);
    }
    let extension = extension(path);
    let options = DecodeOptions::default().with_max_samples(MAX_SAMPLES);
    let (_, mut signal) = craft_audio::decode_with(&bytes, Some(&extension), &options)?;
    if signal.frames() == 0 || !(1_000..=384_000).contains(&signal.sample_rate) {
        return Err(AttachmentError::EmptyAudio);
    }
    if signal.duration_secs() > f64::from(MAX_SECONDS) {
        return Err(AttachmentError::TooLong);
    }
    for sample in signal.channels.iter_mut().flatten() {
        if !sample.is_finite() {
            *sample = 0.0;
        }
    }
    Ok(signal)
}

pub(super) fn detail(signal: &AudioBuffer) -> String {
    let mut meter = LoudnessMeter::new(signal.sample_rate as f32, signal.channels.len());
    let width = (signal.sample_rate as usize / 2).max(1);
    let total = signal.frames();
    let windows = total.div_ceil(width).clamp(1, 12);
    for i in 0..windows {
        let start = total.saturating_sub(width) * i / (windows - 1).max(1);
        let end = start.saturating_add(width).min(total);
        let slices: Vec<_> = signal
            .channels
            .iter()
            .filter_map(|channel| {
                channel.get(start..end).map(|samples| {
                    let mut samples = samples.to_vec();
                    // O medidor integra blocos de 400 ms, inclusive em amostras curtas.
                    if windows == 1 {
                        samples.resize(samples.len().max(width), 0.0);
                    }
                    samples
                })
            })
            .collect();
        meter.process(&slices, slices.first().map_or(0, Vec::len));
    }
    let peak = signal.peak();
    let peak = if peak > 0.0 {
        format!("{:.1} dBFS", 20.0 * peak.log10())
    } else {
        "silêncio".into()
    };
    let lufs = meter.integrated_lufs();
    let loudness = if lufs <= -70.0 {
        "abaixo de -70 LUFS".into()
    } else {
        format!("{lufs:.1} LUFS")
    };
    format!(
        "{} · {} Hz · {} canal(is) · pico {peak} · {loudness} aprox.",
        duration_label(signal.duration_secs()),
        signal.sample_rate,
        signal.num_channels(),
    )
}

pub(super) fn write_preview(signal: &AudioBuffer, path: &Path) -> Result<(), AttachmentError> {
    let take = PREVIEW_SECONDS * signal.sample_rate as usize;
    let preview: Vec<_> = signal
        .channels
        .iter()
        .take(2)
        .map(|channel| channel.iter().copied().take(take).collect())
        .collect();
    let channels = if signal.sample_rate == PREVIEW_RATE {
        preview
    } else {
        offline::resample(&preview, signal.sample_rate, PREVIEW_RATE)
    };
    let buffer = AudioBuffer {
        sample_rate: PREVIEW_RATE,
        channels,
    };
    let options = EncodeOptions::new(EncodeFormat::Wav).with_bit_depth(BitDepth::Int16);
    fs::write(path, craft_audio::encode(&buffer, &options)?)?;
    Ok(())
}

pub(super) fn spectrogram(signal: &AudioBuffer, path: &Path) -> Result<(), AttachmentError> {
    let mut image = RgbImage::new(COLUMNS, BANDS);
    let columns = signal.frames();
    let rate = signal.sample_rate as f32;
    let top_hz = (rate * 0.48).min(20_000.0);
    let coefficients: Vec<_> = (0..BANDS)
        .map(|bin| {
            let hz = 32.0 * (top_hz / 32.0).powf(bin as f32 / (BANDS - 1) as f32);
            2.0 * (TAU * hz / rate).cos()
        })
        .collect();
    let hann: Vec<_> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (TAU * i as f32 / (WINDOW - 1) as f32).cos())
        .collect();
    let chans = signal.channels.len().min(2);
    let mut windows = vec![vec![0.0; WINDOW]; chans];
    for x in 0..COLUMNS {
        let center = columns * x as usize / (COLUMNS - 1) as usize;
        for (samples, channel) in windows.iter_mut().zip(&signal.channels) {
            for (i, (sample, weight)) in samples.iter_mut().zip(&hann).enumerate() {
                *sample = (center + i)
                    .checked_sub(WINDOW / 2)
                    .and_then(|pos| channel.get(pos))
                    .copied()
                    .unwrap_or(0.0)
                    * weight;
            }
        }
        for (bin, coefficient) in (0..BANDS).zip(&coefficients) {
            let power = windows
                .iter()
                .map(|samples| band_power(samples, *coefficient))
                .sum::<f32>();
            let db = 10.0 * (power / chans as f32).max(1e-12).log10();
            let intensity = ((db + 74.0) / 74.0).clamp(0.0, 1.0);
            let color = Rgb([
                (12.0 + 232.0 * intensity.powi(3)) as u8,
                (16.0 + 193.0 * intensity) as u8,
                (29.0 + 179.0 * intensity.sqrt()) as u8,
            ]);
            image.put_pixel(x, BANDS - 1 - bin, color);
        }
    }
    image.save(path)?;
    Ok(())
}

fn band_power(signal: &[f32], coefficient: f32) -> f32 {
    // O algoritmo de Goertzel mede só as bandas desenhadas na imagem.
    let (last, before) = signal.iter().fold((0.0, 0.0), |(last, before), sample| {
        (sample + coefficient * last - before, last)
    });
    (last * last + before * before - coefficient * last * before).max(0.0)
        / (WINDOW as f32 / 4.0).powi(2)
}
