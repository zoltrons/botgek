//! `/gif-yap`: converts an X video (H.264 MP4) to **animated WebP** without an external GIF service
//! or ffmpeg:
//! `shiguredo_mp4` (demux) → `openh264` (H.264 decoding) → `webp-animation` (libwebp, lossy).
//!
//! The format was chosen by measurement (540×370, 61 frames): WebP ~0.8 s / ~1 MB / ~70 MB memory;
//! in the same time GIF makes 9 MB and APNG 19 MB, while AVIF is 3 times slower and uses all cores.
//! The source resolution is kept (highest-bitrate version); a frame rate limit curbs size and CPU:
//! a 10 s 1080p landscape video at q80 takes ~30 MB at 30 fps (Discord's limit is 20 MB) and half
//! of that at 15 fps.
//!
//! Invariants:
//! - The decoder does **not** flush by itself (`Flush::NoFlush`): X videos have B-frames, and
//!   flushing after every NAL drops reference frames (9 of 61 frames come out). The rest is
//!   collected at the end with `flush_remaining`.
//! - The decoder outputs frames in display order; frame k gets the k-th sorted display time.
//! - A video longer than [`MAX_DURATION_MS`] is **rejected**, not cut; the frame rate is limited by
//!   [`MAX_FPS`]. Frames are streamed to the encoder without buffering.
//! - One command at a time: the caller takes [`CONVERT_SLOT`] **before** downloading and holds it
//!   until the result is uploaded, so waiting commands keep no video in memory.

use openh264::OpenH264API;
use openh264::decoder::{DecodedYUV, Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use shiguredo_mp4::TrackKind;
use shiguredo_mp4::boxes::SampleEntry;
use shiguredo_mp4::demux::{Input, Mp4FileDemuxer};
use tokio::sync::Semaphore;

/// Limit of the source MP4 download. A ≤10 s clip in 1080p (~10 Mbps) is ~13 MB.
pub const MAX_SOURCE_BYTES: u64 = 25 * 1024 * 1024;
/// Longest duration converted; longer videos are rejected.
pub const MAX_DURATION_MS: u64 = 10_000;
/// Frame rate limit; extra frames are skipped (file size and CPU).
const MAX_FPS: u64 = 15;
/// libwebp lossy quality (0-100) and method (0 is fastest). On a grainy 1080p film clip (SSIM, 1:1
/// crop) 80 cannot be told from the source; 90 makes the file 1.7 times larger, 60-70 softens the
/// grain.
const QUALITY: f32 = 80.0;
const METHOD: usize = 0;

/// One `/gif-yap` at a time: download, conversion and upload.
pub static CONVERT_SLOT: Semaphore = Semaphore::const_new(1);

#[derive(Debug, PartialEq, Eq)]
pub enum ConvertError {
    /// Video [`MAX_DURATION_MS`]'den uzun.
    TooLong,
    /// Download, decoding or encoding error.
    Failed(String),
}

/// Downloads an MP4 and converts it to animated WebP. The caller must hold [`CONVERT_SLOT`].
pub async fn from_url(url: &str) -> Result<Vec<u8>, ConvertError> {
    let file = super::media::download(url, MAX_SOURCE_BYTES)
        .await
        .ok_or_else(|| ConvertError::Failed(format!("video could not be downloaded: {url}")))?;
    tokio::task::spawn_blocking(move || convert(&file.bytes))
        .await
        .map_err(|err| ConvertError::Failed(format!("conversion task crashed: {err}")))?
}

/// H.264 MP4 → animated WebP (endless loop, lossy).
pub fn convert(mp4: &[u8]) -> Result<Vec<u8>, ConvertError> {
    let video = demux(mp4).map_err(ConvertError::Failed)?;
    let span = video.display_ms.last().unwrap_or(&0) - video.display_ms.first().unwrap_or(&0);
    if span >= MAX_DURATION_MS {
        return Err(ConvertError::TooLong);
    }
    encode(video).map_err(ConvertError::Failed)
}

/// Decodes the frames and encodes them to WebP.
fn encode(video: Video) -> Result<Vec<u8>, String> {
    let mut decoder = Decoder::with_api_config(
        OpenH264API::from_source(),
        DecoderConfig::new().flush_after_decode(Flush::NoFlush),
    )
    .map_err(|err| format!("H.264 decoder could not be opened: {err}"))?;
    let mut sink = FrameSink::new(video.display_ms);

    decoder
        .decode(&video.parameter_sets)
        .map_err(|err| format!("SPS/PPS could not be decoded: {err}"))?;
    for sample in &video.samples {
        if sink.done() {
            break;
        }
        // A single broken sample must not fail the whole conversion; OpenH264 conceals the error.
        if let Ok(Some(frame)) = decoder.decode(sample) {
            sink.push(&frame)?;
        }
    }
    if !sink.done() {
        for frame in decoder
            .flush_remaining()
            .map_err(|err| format!("remaining frames could not be read: {err}"))?
        {
            sink.push(&frame)?;
        }
    }
    sink.finish()
}

/// Demux result: SPS/PPS and samples in Annex B form (decoding order), sorted display times.
struct Video {
    parameter_sets: Vec<u8>,
    samples: Vec<Vec<u8>>,
    display_ms: Vec<u64>,
}

fn demux(mp4: &[u8]) -> Result<Video, String> {
    let mut demuxer = Mp4FileDemuxer::new();
    while let Some(required) = demuxer.required_input() {
        let start = usize::try_from(required.position).map_err(|_| "MP4 position overflow")?;
        let end = required
            .size
            .map_or(mp4.len(), |size| start.saturating_add(size).min(mp4.len()));
        let data = mp4.get(start..end).ok_or("MP4 is incomplete")?;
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
        .map_err(|err| format!("MP4 could not be read: {err}"))?
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .map(|track| track.track_id)
        .ok_or("no video track in the MP4")?;

    let mut video = Video {
        parameter_sets: Vec::new(),
        samples: Vec::new(),
        display_ms: Vec::new(),
    };
    let mut length_size = 4;
    while let Some(sample) = demuxer
        .next_sample()
        .map_err(|err| format!("MP4 sample could not be read: {err}"))?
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
            return Err("the video is not H.264".into());
        }
        let start = usize::try_from(sample.data_offset).map_err(|_| "sample position overflow")?;
        let data = mp4
            .get(start..start.saturating_add(sample.data_size))
            .ok_or("sample outside the file")?;
        video.samples.push(avcc_to_annex_b(data, length_size)?);

        let timescale = u64::from(sample.track.timescale.get());
        let pts =
            i128::from(sample.timestamp) + i128::from(sample.composition_time_offset.unwrap_or(0));
        let pts = u64::try_from(pts.max(0)).unwrap_or(0);
        video.display_ms.push(pts * 1000 / timescale);
    }
    if video.samples.is_empty() {
        return Err("no frames in the video".into());
    }
    video.display_ms.sort_unstable();
    Ok(video)
}

fn push_annex_b(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

/// MP4 sample (NALs with a length prefix) → Annex B (with start codes).
fn avcc_to_annex_b(mut data: &[u8], length_size: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len() + 16);
    while !data.is_empty() {
        let (len, rest) = data
            .split_at_checked(length_size)
            .ok_or("NAL length missing")?;
        let len = len
            .iter()
            .fold(0usize, |acc, &byte| (acc << 8) | usize::from(byte));
        let (nal, rest) = rest.split_at_checked(len).ok_or("NAL is cut off")?;
        push_annex_b(&mut out, nal);
        data = rest;
    }
    Ok(out)
}

/// Takes decoded frames in order, limits frame rate/duration and streams them to the encoder.
struct FrameSink {
    display_ms: Vec<u64>,
    index: usize,
    /// 1/[`MAX_FPS`] s slice of the last frame kept.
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

    /// Time of the next frame; `Some` if it is within the frame rate/duration limit.
    fn next_kept_ms(&mut self) -> Option<u64> {
        // If the decoder returns more frames than samples, the extra ones have no time and are
        // skipped.
        if self.done() {
            return None;
        }
        let ms = self.relative_ms(self.index);
        self.index += 1;
        // At most one frame per 1/MAX_FPS s slice: a 20 fps source drops to 15 without accumulating
        // drift.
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
                u32::try_from(width).map_err(|_| "width overflow")?,
                u32::try_from(height).map_err(|_| "height overflow")?,
            );
            self.encoder = Some(
                webp_animation::Encoder::new_with_options(size, options)
                    .map_err(|err| format!("WebP encoder could not be opened: {err:?}"))?,
            );
            self.rgba = vec![0; width * height * 4];
        }
        if self.rgba.len() != width * height * 4 {
            return Err("the resolution changed mid-video".into());
        }
        frame.write_rgba8(&mut self.rgba);
        let timestamp = i32::try_from(ms).map_err(|_| "timestamp overflow")?;
        self.encoder
            .as_mut()
            .ok_or("no encoder")?
            .add_frame(&self.rgba, timestamp)
            .map_err(|err| format!("frame could not be encoded: {err:?}"))?;
        self.last_ms = ms;
        Ok(())
    }

    fn finish(self) -> Result<Vec<u8>, String> {
        // The last frame lasts until the next frame's time in the source, or for the source's frame
        // duration if there is none.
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
        let end = i32::try_from(end).map_err(|_| "duration overflow")?;
        self.encoder
            .ok_or("no frame could be decoded")?
            .finalize(end)
            .map(|data| data.to_vec())
            .map_err(|err| format!("WebP could not be finished: {err:?}"))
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

    /// ffmpeg `testsrc2`, 160×96, 20 fps, 1 s, Main profile, with B-frames (I B B P …).
    const B_FRAME_MP4: &[u8] =
        include_bytes!("../../../tests/fixtures/testsrc-main-bframes-1s.mp4");

    #[test]
    fn b_frame_video_converts_to_animated_webp_at_capped_rate() {
        let webp = convert(B_FRAME_MP4).expect("the conversion must succeed");
        let decoder = webp_animation::Decoder::new(&webp).expect("the WebP must decode");
        assert_eq!(decoder.dimensions(), (160, 96));
        let timestamps: Vec<i32> = decoder.into_iter().map(|frame| frame.timestamp()).collect();
        // All 20 frames are decoded (the flush bug gives fewer); at 15 fps 15 remain. The decoder
        // reports the end time of each frame: frames start at 0, 100, 150 … 950 ms.
        assert_eq!(
            timestamps,
            vec![
                100, 150, 200, 300, 350, 400, 500, 550, 600, 700, 750, 800, 900, 950, 1000
            ]
        );
    }

    #[test]
    fn frame_rate_is_capped_without_drift() {
        // 30 fps, 9 s: drops to 15 fps without accumulating drift from integer division.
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
