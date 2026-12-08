//! `/gif-yap`: X videosunu (H.264 MP4) **animasyonlu WebP**'ye çevirir. Dış GIF servisi ve
//! ffmpeg yoktur, zincir hazır crate'lerden oluşur:
//! `shiguredo_mp4` (demux) → `openh264` (H.264 çözme) → `webp-animation` (libwebp, kayıplı).
//!
//! Format seçimi ölçüme dayanır (540×370, 61 kare): WebP ~0,8 sn / ~1 MB / ~70 MB bellek;
//! GIF aynı sürede 9 MB, APNG 19 MB, AVIF 3 kat yavaş ve tüm çekirdekleri kullanır.
//! Kaynak çözünürlüğü korunur (en yüksek bit hızlı sürüm); boyut ve CPU kare hızı sınırıyla
//! dizginlenir: 10 sn 1080p yatay video q80'de 30 fps ~30 MB (Discord sınırı 20 MB), 15 fps yarısı.
//!
//! Değişmezler:
//! - Çözücü kendiliğinden flush **yapmaz** (`Flush::NoFlush`): X videoları B-kare taşır;
//!   her NAL'den sonra flush referans kareleri düşürür (61 karenin 9'u çıkar). Kalanlar en
//!   sonda `flush_remaining` ile alınır.
//! - Çözücü kareleri gösterim sırasıyla verir; k. kareye sıralanmış k. gösterim zamanı atanır.
//! - [`MAX_DURATION_MS`]'den uzun video kesilmez, **reddedilir**; kare hızı [`MAX_FPS`] ile
//!   sınırlanır. Kareler biriktirilmeden kodlayıcıya akıtılır.
//! - Aynı anda tek dönüşüm çalışır ([`CONVERT_SLOT`]); yuva iş parçacığı bitene dek tutulur.
//!   Zaman aşımı yoktur: süre sınırı dönüşümü zaten kısa tutar.

use openh264::OpenH264API;
use openh264::decoder::{DecodedYUV, Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use shiguredo_mp4::TrackKind;
use shiguredo_mp4::boxes::SampleEntry;
use shiguredo_mp4::demux::{Input, Mp4FileDemuxer};
use tokio::sync::Semaphore;

/// İndirilecek kaynak MP4'ün üst sınırı. ≤10 sn, 1080p (~10 Mbps) bir klip ~13 MB'tır.
pub const MAX_SOURCE_BYTES: u64 = 25 * 1024 * 1024;
/// Çevrilen en uzun süre; daha uzun video reddedilir.
pub const MAX_DURATION_MS: u64 = 10_000;
/// Kare hızı üst sınırı; fazlası atlanır (dosya boyutu ve CPU).
const MAX_FPS: u64 = 15;
/// libwebp kayıplı kalite (0-100) ve yöntem (0 en hızlı). 1080p grenli film klibinde (SSIM, 1:1
/// kırpma) 80 kaynaktan ayırt edilemiyor; 90 boyutu 1,7 katına çıkarıyor, 60-70 greni yumuşatıyor.
const QUALITY: f32 = 80.0;
const METHOD: usize = 0;

/// Aynı anda tek dönüşüm.
static CONVERT_SLOT: Semaphore = Semaphore::const_new(1);

#[derive(Debug, PartialEq, Eq)]
pub enum ConvertError {
    /// Video [`MAX_DURATION_MS`]'den uzun.
    TooLong,
    /// İndirme, çözme ya da kodlama hatası.
    Failed(String),
}

/// MP4 adresini indirip animasyonlu WebP'ye çevirir.
pub async fn from_url(url: &str) -> Result<Vec<u8>, ConvertError> {
    let file = super::media::download(url, MAX_SOURCE_BYTES)
        .await
        .ok_or_else(|| ConvertError::Failed(format!("video indirilemedi: {url}")))?;
    let slot = CONVERT_SLOT
        .acquire()
        .await
        .map_err(|_| ConvertError::Failed("dönüşüm yuvası kapalı".into()))?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        convert(&file.bytes)
    })
    .await
    .map_err(|err| ConvertError::Failed(format!("dönüşüm görevi çöktü: {err}")))?
}

/// H.264 MP4 → animasyonlu WebP (sonsuz döngü, kayıplı).
pub fn convert(mp4: &[u8]) -> Result<Vec<u8>, ConvertError> {
    let video = demux(mp4).map_err(ConvertError::Failed)?;
    let span = video.display_ms.last().unwrap_or(&0) - video.display_ms.first().unwrap_or(&0);
    if span >= MAX_DURATION_MS {
        return Err(ConvertError::TooLong);
    }
    encode(video).map_err(ConvertError::Failed)
}

/// Kareleri çözer ve WebP'ye kodlar.
fn encode(video: Video) -> Result<Vec<u8>, String> {
    let mut decoder = Decoder::with_api_config(
        OpenH264API::from_source(),
        DecoderConfig::new().flush_after_decode(Flush::NoFlush),
    )
    .map_err(|err| format!("H.264 çözücü açılamadı: {err}"))?;
    let mut sink = FrameSink::new(video.display_ms);

    decoder
        .decode(&video.parameter_sets)
        .map_err(|err| format!("SPS/PPS çözülemedi: {err}"))?;
    for sample in &video.samples {
        if sink.done() {
            break;
        }
        // Bozuk tek bir örnek bütün dönüşümü düşürmesin; OpenH264 hatayı gizler.
        if let Ok(Some(frame)) = decoder.decode(sample) {
            sink.push(&frame)?;
        }
    }
    if !sink.done() {
        for frame in decoder
            .flush_remaining()
            .map_err(|err| format!("kalan kareler alınamadı: {err}"))?
        {
            sink.push(&frame)?;
        }
    }
    sink.finish()
}

/// Demux sonucu: Annex B biçiminde SPS/PPS ve örnekler (çözme sırası), sıralı gösterim zamanları.
struct Video {
    parameter_sets: Vec<u8>,
    samples: Vec<Vec<u8>>,
    display_ms: Vec<u64>,
}

fn demux(mp4: &[u8]) -> Result<Video, String> {
    let mut demuxer = Mp4FileDemuxer::new();
    while let Some(required) = demuxer.required_input() {
        let start = usize::try_from(required.position).map_err(|_| "MP4 konumu taştı")?;
        let end = required
            .size
            .map_or(mp4.len(), |size| start.saturating_add(size).min(mp4.len()));
        let data = mp4.get(start..end).ok_or("MP4 eksik")?;
        demuxer.handle_input(Input {
            position: required.position,
            data,
        });
        if data.is_empty() {
            break;
        }
    }
    let track_id = demuxer
        .tracks()
        .map_err(|err| format!("MP4 okunamadı: {err}"))?
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .map(|track| track.track_id)
        .ok_or("MP4'te video izi yok")?;

    let mut video = Video {
        parameter_sets: Vec::new(),
        samples: Vec::new(),
        display_ms: Vec::new(),
    };
    let mut length_size = 4;
    while let Some(sample) = demuxer
        .next_sample()
        .map_err(|err| format!("MP4 örneği okunamadı: {err}"))?
    {
        if sample.track.track_id != track_id {
            continue;
        }
        if let Some(SampleEntry::Avc1(avc1)) = sample.sample_entry
            && video.parameter_sets.is_empty()
        {
            let avcc = &avc1.avcc_box;
            length_size = usize::from(avcc.length_size_minus_one.get()) + 1;
            for nal in avcc.sps_list.iter().chain(&avcc.pps_list) {
                push_annex_b(&mut video.parameter_sets, nal);
            }
        } else if video.parameter_sets.is_empty() {
            return Err("video H.264 değil".into());
        }
        let start = usize::try_from(sample.data_offset).map_err(|_| "örnek konumu taştı")?;
        let data = mp4
            .get(start..start.saturating_add(sample.data_size))
            .ok_or("örnek dosyanın dışında")?;
        video.samples.push(avcc_to_annex_b(data, length_size)?);

        let timescale = u64::from(sample.track.timescale.get());
        let pts =
            i128::from(sample.timestamp) + i128::from(sample.composition_time_offset.unwrap_or(0));
        let pts = u64::try_from(pts.max(0)).unwrap_or(0);
        video.display_ms.push(pts * 1000 / timescale);
    }
    if video.samples.is_empty() {
        return Err("videoda kare yok".into());
    }
    video.display_ms.sort_unstable();
    Ok(video)
}

fn push_annex_b(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

/// MP4 örneği (uzunluk önekli NAL'ler) → Annex B (başlangıç kodlu).
fn avcc_to_annex_b(mut data: &[u8], length_size: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len() + 16);
    while !data.is_empty() {
        let (len, rest) = data
            .split_at_checked(length_size)
            .ok_or("NAL uzunluğu eksik")?;
        let len = len
            .iter()
            .fold(0usize, |acc, &byte| (acc << 8) | usize::from(byte));
        let (nal, rest) = rest.split_at_checked(len).ok_or("NAL kesik")?;
        push_annex_b(&mut out, nal);
        data = rest;
    }
    Ok(out)
}

/// Çözülen kareleri sırayla alır, kare hızını/süreyi sınırlar ve kodlayıcıya akıtır.
struct FrameSink {
    display_ms: Vec<u64>,
    index: usize,
    /// Son tutulan karenin 1/[`MAX_FPS`] sn'lik dilimi.
    last_slot: Option<u64>,
    last_ms: u64,
    rgba: Vec<u8>,
    encoder: Option<webp_animation::Encoder>,
}

impl FrameSink {
    fn new(display_ms: Vec<u64>) -> Self {
        Self {
            display_ms,
            index: 0,
            last_slot: None,
            last_ms: 0,
            rgba: Vec::new(),
            encoder: None,
        }
    }

    fn done(&self) -> bool {
        self.index >= self.display_ms.len()
    }

    fn relative_ms(&self, index: usize) -> u64 {
        let first = self.display_ms.first().copied().unwrap_or(0);
        self.display_ms.get(index).map_or(u64::MAX, |ms| ms - first)
    }

    /// Sıradaki karenin zamanı; kare hızı/süre sınırı içindeyse `Some`.
    fn next_kept_ms(&mut self) -> Option<u64> {
        // Çözücü örnek sayısından fazla kare verirse zamanı yoktur; atlanır.
        if self.done() {
            return None;
        }
        let ms = self.relative_ms(self.index);
        self.index += 1;
        // Her 1/MAX_FPS sn'lik dilime en çok bir kare: 20 fps kaynak 15'e iner, kayma birikmez.
        let slot = ms * MAX_FPS / 1000;
        if self.last_slot.is_some_and(|last| slot <= last) {
            return None;
        }
        self.last_slot = Some(slot);
        Some(ms)
    }

    fn push(&mut self, frame: &DecodedYUV) -> Result<(), String> {
        let Some(ms) = self.next_kept_ms() else {
            return Ok(());
        };

        let (width, height) = frame.dimensions();
        if self.encoder.is_none() {
            let options = webp_animation::EncoderOptions {
                encoding_config: Some(webp_animation::EncodingConfig {
                    quality: QUALITY,
                    method: METHOD,
                    encoding_type: webp_animation::EncodingType::new_lossy(),
                }),
                ..Default::default()
            };
            let size = (
                u32::try_from(width).map_err(|_| "genişlik taştı")?,
                u32::try_from(height).map_err(|_| "yükseklik taştı")?,
            );
            self.encoder = Some(
                webp_animation::Encoder::new_with_options(size, options)
                    .map_err(|err| format!("WebP kodlayıcı açılamadı: {err:?}"))?,
            );
            self.rgba = vec![0; width * height * 4];
        }
        if self.rgba.len() != width * height * 4 {
            return Err("video ortasında çözünürlük değişti".into());
        }
        frame.write_rgba8(&mut self.rgba);
        let timestamp = i32::try_from(ms).map_err(|_| "zaman damgası taştı")?;
        self.encoder
            .as_mut()
            .ok_or("kodlayıcı yok")?
            .add_frame(&self.rgba, timestamp)
            .map_err(|err| format!("kare kodlanamadı: {err:?}"))?;
        self.last_ms = ms;
        Ok(())
    }

    fn finish(self) -> Result<Vec<u8>, String> {
        // Son kare, kaynaktaki bir sonraki karenin zamanına kadar durur; sonraki kare yoksa
        // kaynağın kare süresi kadar.
        let next = if self.index < self.display_ms.len() {
            self.relative_ms(self.index)
        } else {
            let source_step = match self.display_ms.as_slice() {
                [.., before, last] => last - before,
                _ => 1000 / MAX_FPS,
            };
            self.relative_ms(self.display_ms.len() - 1) + source_step
        };
        let end = next.max(self.last_ms + 1);
        let end = i32::try_from(end).map_err(|_| "süre taştı")?;
        self.encoder
            .ok_or("hiç kare çözülemedi")?
            .finalize(end)
            .map(|data| data.to_vec())
            .map_err(|err| format!("WebP tamamlanamadı: {err:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avcc_samples_become_annex_b() {
        let sample = [0, 0, 0, 2, 0x65, 0xAA, 0, 0, 0, 1, 0x41];
        assert_eq!(
            avcc_to_annex_b(&sample, 4).unwrap(),
            vec![0, 0, 0, 1, 0x65, 0xAA, 0, 0, 0, 1, 0x41]
        );
        assert!(avcc_to_annex_b(&[0, 0, 0, 9, 1], 4).is_err());
    }

    /// ffmpeg `testsrc2`, 160×96, 20 fps, 1 sn, Main profil, B-kareli (I B B P …).
    const B_FRAME_MP4: &[u8] =
        include_bytes!("../../../tests/fixtures/testsrc-main-bframes-1s.mp4");

    #[test]
    fn b_frame_video_converts_to_animated_webp_at_capped_rate() {
        let webp = convert(B_FRAME_MP4).expect("dönüşüm başarılı olmalı");
        let decoder = webp_animation::Decoder::new(&webp).expect("WebP çözülmeli");
        assert_eq!(decoder.dimensions(), (160, 96));
        let timestamps: Vec<i32> = decoder.into_iter().map(|frame| frame.timestamp()).collect();
        // 20 karenin hepsi çözülür (flush hatası 20'den azını verir); 15 fps'e inince 15 kalır.
        // Çözücü her karenin bitiş zamanını verir: kareler 0, 100, 150 … 950 ms'de başlar.
        assert_eq!(
            timestamps,
            vec![
                100, 150, 200, 300, 350, 400, 500, 550, 600, 700, 750, 800, 900, 950, 1000
            ]
        );
    }

    #[test]
    fn frame_rate_is_capped_without_drift() {
        // 30 fps, 9 sn: 15 fps'e iner, tam sayı bölmesi kayma biriktirmez.
        let display_ms: Vec<u64> = (0..270).map(|i| i * 1000 / 30).collect();
        let mut sink = FrameSink::new(display_ms);
        let mut kept = 0;
        while !sink.done() {
            kept += usize::from(sink.next_kept_ms().is_some());
        }
        assert_eq!(kept, 135);
    }

    #[test]
    fn videos_over_ten_seconds_are_rejected() {
        // ffmpeg `testsrc2`, 64×64, 5 fps, 11 sn.
        let long = include_bytes!("../../../tests/fixtures/testsrc-11s.mp4");
        assert_eq!(convert(long), Err(ConvertError::TooLong));
    }
}
