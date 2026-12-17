use craft_audio::{AudioBuffer, EncodeFormat, EncodeOptions};
use image::{Rgb, RgbImage};
use musia::attachments::{Attachment, Kind};
use std::fs;

#[test]
fn prepares_image_inside_the_musia_folder_without_changing_the_original() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("-capa.png");
    let root = temp.path().join("Musia");
    RgbImage::from_pixel(1800, 600, Rgb([190, 30, 60]))
        .save(&source)
        .unwrap();
    let original = fs::read(&source).unwrap();

    let attachment = Attachment::new(7, &source)
        .unwrap()
        .prepare(&root, &source)
        .unwrap();
    assert_eq!(attachment.kind, Kind::Image);
    assert_eq!(attachment.detail, "1800×600");
    let copied = attachment.copied.as_ref().unwrap();
    assert!(copied.starts_with(root.join("Anexos")));
    assert_eq!(fs::read(copied).unwrap(), original);
    assert_eq!(fs::read(&source).unwrap(), original);
    assert_eq!(attachment.media.len(), 1);
    let preview = &attachment.media[0];
    assert_eq!(preview.mime, "image/jpeg");
    assert_eq!(image::image_dimensions(&preview.path).unwrap(), (1568, 523));
    assert_eq!(
        image::image_dimensions(attachment.thumb.as_ref().unwrap()).unwrap(),
        (320, 107)
    );
    assert!(attachment.describe(false).contains("-capa.png"));
}

#[test]
fn prepares_audio_preview_and_a_spectrogram_without_audio_hardware() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("nota.wav");
    let rate = 24_000;
    let signal = AudioBuffer {
        sample_rate: rate,
        channels: vec![
            (0..rate)
                .map(|frame| {
                    (std::f32::consts::TAU * 440.0 * frame as f32 / rate as f32).sin() * 0.25
                })
                .collect(),
        ],
    };
    let data = craft_audio::encode(&signal, &EncodeOptions::new(EncodeFormat::Wav)).unwrap();
    fs::write(&source, data).unwrap();

    let prepared = Attachment::new(9, &source)
        .unwrap()
        .prepare(temp.path(), &source)
        .unwrap();
    assert_eq!(prepared.kind, Kind::Audio);
    assert_eq!(prepared.detail, "0:01");
    assert_eq!(prepared.import_audio, prepared.copied);
    let chart = image::open(prepared.thumb.as_ref().unwrap())
        .unwrap()
        .to_rgb8();
    assert_eq!(chart.dimensions(), (384, 96));
    let mut pixels = chart.pixels();
    let first = pixels.next().unwrap();
    assert!(pixels.any(|pixel| pixel != first));

    let preview = prepared.audio.as_ref().unwrap();
    assert_eq!(preview.mime, "audio/wav");
    let (_, decoded) = craft_audio::decode(&fs::read(&preview.path).unwrap(), Some("wav")).unwrap();
    assert_eq!(decoded.frames(), rate as usize);
    assert!((decoded.peak() - 0.25).abs() < 0.001);
    let without_sound = prepared.describe(false);
    assert!(without_sound.contains("-12.0 dBFS"));
    assert!(without_sound.contains("LUFS"));
    assert!(without_sound.contains("Não está ouvindo"));
    assert!(!prepared.describe(true).contains("Não está ouvindo"));
}

#[test]
fn failed_decoding_does_not_leave_a_partial_attachment() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("quebrado.png");
    fs::write(&source, b"broken").unwrap();
    let result = Attachment::new(11, &source)
        .unwrap()
        .prepare(temp.path(), &source);
    assert!(result.is_err());
    assert_eq!(fs::read_dir(temp.path().join("Anexos")).unwrap().count(), 0);
}
