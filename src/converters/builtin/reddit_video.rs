//! Merges Reddit (v.redd.it) videos into a **single MP4 with sound**.
//!
//! Reddit keeps video and audio in separate streams: `CMAF_{h}.m3u8/mp4` is **video-only**,
//! `CMAF_AUDIO_*` is **audio-only**. The project has **no ffmpeg**, so pure-Rust **`hls-transmux`**
//! merges them **without re-encoding** (samples stay opaque, only the container is rewritten): the
//! master playlist is resolved, the video and audio media playlists go into one session as **two
//! inputs** (`MultiTrackInputs::with_audio`) and the output is a single MP4.
//!
//! The sources (master playlist + segments) are available from the v.redd.it CDN **without
//! authentication**; no proxy is needed. HTTP goes through our own `reqwest` client (a `Source`
//! implementation), so the crate's optional `default-source` feature stays off and no second
//! `reqwest` version is pulled in.
//!
//! Merging happens **only when the video will be sent as an attachment** (`attach_videos`); if it
//! does not fit or fails, the caller falls back to the silent card video.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::Duration;

use hls_transmux::crypto::key::{
    KeyClock, KeyFuture, KeyProvider, KeyRequest, KeyResolution, KeySession, KeySessionOptions,
};
use hls_transmux::playlist::{InputId, PlaylistContext, parse_playlist_snapshot};
use hls_transmux::{
    ByteRange, ContinuousError, ContinuousInput, ContinuousLimits, ContinuousOptions,
    ContinuousWait, EmbeddedAudio, Error as HlsError, MultiTrackInputs, MultiTrackSession,
    OutputFormat, Source, SourceLocation, TextResource, TrackMetadata,
};
use tracing::{debug, warn};
use url::Url;

use super::media::MediaFile;
use super::{REQUEST_TIMEOUT, USER_AGENT};
use crate::utils::read_limited_bytes;

/// Upper limit for reading a single segment: 16 MB.
///
/// HLS segments are usually a few hundred KB; in lists without BYTERANGE a segment can be the whole
/// file, so this is larger than the card media limit (`MAX_BODY_BYTES` = 2 MB).
const MAX_PART_BYTES: usize = 16 * 1024 * 1024;
/// Maximum segments (video + audio) in the session queue; the size and time budgets are the real
/// limit.
const MAX_QUEUED_SEGMENTS: usize = 2048;
/// Share of every variant but the smallest: after the top two qualities a third of the budget is
/// left for it.
const UPPER_VARIANT_BUDGET: Duration = Duration::from_millis(1_666);
const MERGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the v.redd.it connection stays in the pool between merges.
const MERGE_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
static MERGE_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

/// Extracts the video id from a `v.redd.it/{id}/...` link (such as `4ilyyn689buh1`). Videos
/// embedded in comments live under `v.redd.it/link/{post}/asset/{id}/...`; the id is then that
/// whole path, and the master playlist is in the same folder.
fn video_id_from_url(url: &str) -> Option<String> {
    let rest = url.split("v.redd.it/").nth(1)?;
    let path = rest.split(['?', '#']).next()?;
    let segments: Vec<&str> = path.split('/').collect();
    let id_len = match segments.as_slice() {
        ["link", _, "asset", _, ..] => 4,
        _ => 1,
    };
    let id = segments.get(..id_len)?;
    id.iter()
        .all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| id.join("/"))
}

/// Builds the HLS master playlist link from the video id.
fn master_playlist_url(video_id: &str) -> String {
    format!("https://v.redd.it/{video_id}/HLSPlaylist.m3u8")
}

/// A selectable variant of the master playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Variant {
    /// Declared bandwidth (bps), used to sort from high to low.
    bandwidth: u64,
    /// Address of the video media playlist (may be relative to the master).
    video: String,
    /// Address of the audio media playlist matched by this variant's `AUDIO="group"`.
    audio: Option<String>,
}

/// Parses HLS attributes of the form `KEY=VALUE,KEY="VALUE"`.
fn parse_attributes(input: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut key = String::new();
    let mut value = String::new();
    let mut in_quotes = false;
    let mut reading_key = true;

    for ch in input.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                if !key.trim().is_empty() {
                    map.insert(key.trim().to_string(), value.trim().to_string());
                }
                key.clear();
                value.clear();
                reading_key = true;
            }
            '=' if reading_key && !in_quotes => reading_key = false,
            _ if reading_key => key.push(ch),
            _ => value.push(ch),
        }
    }
    if !key.trim().is_empty() {
        map.insert(key.trim().to_string(), value.trim().to_string());
    }

    map
}

/// Parses an HLS **master** playlist.
///
/// Reddit offers audio as a separate rendition (`#EXT-X-MEDIA:TYPE=AUDIO`), so `AUDIO="group"` in
/// the `EXT-X-STREAM-INF` line is mapped to the matching audio playlist.
fn parse_master_playlist(text: &str) -> Vec<Variant> {
    let mut audio_groups: HashMap<String, String> = HashMap::new();
    let mut variants: Vec<Variant> = Vec::new();
    let mut pending: Option<(u64, Option<String>)> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(attributes) = line.strip_prefix("#EXT-X-MEDIA:") {
            let parsed = parse_attributes(attributes);
            if parsed.get("TYPE").map(String::as_str) == Some("AUDIO")
                && let (Some(group), Some(uri)) = (parsed.get("GROUP-ID"), parsed.get("URI"))
            {
                audio_groups.insert(group.clone(), uri.clone());
            }
            continue;
        }

        if let Some(attributes) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let parsed = parse_attributes(attributes);
            let bandwidth = parsed
                .get("BANDWIDTH")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            pending = Some((bandwidth, parsed.get("AUDIO").cloned()));
            continue;
        }

        if line.starts_with('#') {
            continue;
        }

        // The variant URI is the first non-comment line after `EXT-X-STREAM-INF`.
        if let Some((bandwidth, audio_group)) = pending.take() {
            let audio = audio_group.and_then(|group| audio_groups.get(&group).cloned());
            variants.push(Variant {
                bandwidth,
                video: line.to_string(),
                audio,
            });
        }
    }

    variants
}

/// Silent MP4 file name of the video variant with the highest bandwidth (`CMAF_720.m3u8` →
/// `CMAF_720.mp4`); Reddit publishes an MP4 of the same name next to every video playlist.
pub(super) fn top_video_mp4(master: &str) -> Option<String> {
    let top = parse_master_playlist(master)
        .into_iter()
        .max_by_key(|variant| variant.bandwidth)?;
    let stem = top.video.strip_suffix(".m3u8")?;
    let safe = !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    safe.then(|| format!("{stem}.mp4"))
}

/// Variants to try: highest, middle and lowest quality (duplicate addresses dropped).
///
/// If the high quality exceeds Discord's attachment limit, a middle resolution is tried before the
/// lowest. The last step is the combination with the lowest **total** bandwidth: Reddit lists the
/// same video with two audio qualities, and the lowest video with 128 kbps audio can exceed the
/// limit (measured on a 5.5 min video: 220p + 128k = 10.2 MB, 220p + 64k = 7.45 MB).
fn variant_ladder(variants: &[Variant]) -> Vec<&Variant> {
    let mut sorted: Vec<&Variant> = variants.iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.bandwidth));
    let Some(&lowest) = sorted.last() else {
        return sorted;
    };
    sorted.dedup_by(|a, b| a.video == b.video);

    let mut ladder: Vec<&Variant> = Vec::new();
    for candidate in [sorted[0], sorted[sorted.len() / 2], lowest] {
        if !ladder
            .iter()
            .any(|existing| existing.video == candidate.video && existing.audio == candidate.audio)
        {
            ladder.push(candidate);
        }
    }
    ladder
}

/// Sum of the `#EXTINF` durations in a media playlist (seconds).
fn playlist_duration_secs(text: &str) -> f64 {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("#EXTINF:"))
        .filter_map(|rest| rest.split(',').next()?.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs > 0.0)
        .sum()
}

/// Sum of the playlist's `BYTERANGE` lengths (init segment included): the actual bytes to download.
/// `None` if the segments are separate files (no `BYTERANGE`).
fn playlist_bytes(text: &str) -> Option<u64> {
    let lengths: Vec<u64> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let range = if let Some(range) = line.strip_prefix("#EXT-X-BYTERANGE:") {
                range
            } else {
                let map = line.strip_prefix("#EXT-X-MAP:")?;
                let (_, rest) = map.split_once("BYTERANGE=\"")?;
                rest.split('"').next()?
            };
            range.split('@').next()?.trim().parse().ok()
        })
        .collect();
    (!lengths.is_empty()).then(|| lengths.iter().sum())
}

/// Output size (bytes) estimated from `BANDWIDTH` (bps) and duration.
fn estimated_bytes(bandwidth_bps: u64, duration_secs: f64) -> u64 {
    (bandwidth_bps as f64 / 8.0 * duration_secs) as u64
}

/// Builds a URL from a location (local file locations are not supported).
fn location_url(location: &SourceLocation) -> Result<Url, HlsError> {
    match location {
        SourceLocation::Url(url)
            if url.scheme() == "https"
                && url.host_str() == Some("v.redd.it")
                && url.username().is_empty()
                && url.password().is_none()
                && url.port_or_known_default() == Some(443) =>
        {
            Ok(url.clone())
        }
        SourceLocation::Url(_) => Err(HlsError::InvalidInput(
            "Reddit media must stay on v.redd.it".into(),
        )),
        SourceLocation::File(path) => Err(HlsError::InvalidInput(format!(
            "local file location not supported: {}",
            path.display()
        ))),
    }
}

/// Largest size at which the file of a byte-range playlist is downloaded whole, once. The segments
/// are consecutive ranges of a single file; with one request each, a 5.5 min video with 83+83
/// segments exceeded the 5 s merge budget. Larger files are requested segment by segment (file and
/// output are in memory together). Three times this size (video, audio, output) must fit the memory
/// limit.
const WHOLE_FILE_MAX_BYTES: usize = 50 * 1024 * 1024;

/// One-time whole download of a file; `None` = download failed or too large.
type WholeFile = Arc<tokio::sync::OnceCell<Option<Arc<Vec<u8>>>>>;

/// `Source` implementation on the bot's own `reqwest` client. Lives for one merge job; whole
/// downloaded files are released with the job.
#[derive(Debug)]
struct ReqwestSource {
    client: reqwest::Client,
    files: std::sync::Mutex<HashMap<Url, WholeFile>>,
}

impl ReqwestSource {
    fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            files: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Downloads the file whole, once; concurrent segment requests wait for the same download.
    async fn whole_file(&self, url: &Url) -> Option<Arc<Vec<u8>>> {
        let cell = self
            .files
            .lock()
            .ok()?
            .entry(url.clone())
            .or_default()
            .clone();
        cell.get_or_init(|| async {
            let response = self
                .client
                .get(url.clone())
                .header("user-agent", USER_AGENT)
                .header("accept", "*/*")
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                .ok()
                .filter(|response| response.status().is_success())?;
            read_limited_bytes(response, WHOLE_FILE_MAX_BYTES)
                .await
                .ok()
                .map(Arc::new)
        })
        .await
        .clone()
    }
}

impl fmt::Display for ReqwestSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("reqwest")
    }
}

impl Source for ReqwestSource {
    fn read_text<'a>(
        &'a self,
        location: &'a SourceLocation,
    ) -> Pin<Box<dyn Future<Output = Result<TextResource, HlsError>> + Send + 'a>> {
        Box::pin(async move {
            let url = location_url(location)?;
            let content = super::get_text(&self.client, url.as_str())
                .await
                .map_err(HlsError::Http)?;
            Ok(TextResource {
                content,
                location: SourceLocation::Url(url),
            })
        })
    }

    fn read_bytes<'a>(
        &'a self,
        location: &'a SourceLocation,
        range: Option<&'a ByteRange>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, HlsError>> + Send + 'a>> {
        Box::pin(async move {
            let url = location_url(location)?;
            if let Some(range) = range
                && let Some(file) = self.whole_file(&url).await
            {
                let slice = usize::try_from(range.offset)
                    .ok()
                    .zip(usize::try_from(range.length).ok())
                    .and_then(|(start, length)| file.get(start..start.checked_add(length)?));
                if let Some(slice) = slice {
                    let bytes = slice.to_vec();
                    return Ok(neutralize_sample_group_boxes(&bytes).unwrap_or(bytes));
                }
            }
            let mut request = self
                .client
                .get(url.clone())
                .header("user-agent", USER_AGENT)
                .header("accept", "*/*")
                .timeout(REQUEST_TIMEOUT);
            if let Some(range) = range {
                request = request.header(
                    "range",
                    format!(
                        "bytes={}-{}",
                        range.offset,
                        range.offset + range.length.saturating_sub(1)
                    ),
                );
            }

            let response = request
                .send()
                .await
                .map_err(|err| HlsError::Http(format!("{url}: {err}")))?;
            if !response.status().is_success() {
                return Err(HlsError::Http(format!("{url}: {}", response.status())));
            }

            let bytes = read_limited_bytes(response, MAX_PART_BYTES)
                .await
                .map_err(HlsError::Http)?;
            // The `sbgp`(roll) boxes in Reddit's AAC segments fail the engine's "resource-only"
            // profile. The box is **not removed** but turned into a `free` box of the same size
            // (see `neutralize_sample_group_boxes`): the number of returned bytes must match the
            // requested range exactly.
            Ok(neutralize_sample_group_boxes(&bytes).unwrap_or(bytes))
        })
    }
}

/// Reads an fMP4 box header: (size, type). `None` for an invalid/overflowing box.
fn read_box(data: &[u8], offset: usize) -> Option<(usize, [u8; 4])> {
    let header = data.get(offset..offset.checked_add(8)?)?;
    let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if size < 8 || offset.checked_add(size)? > data.len() {
        return None;
    }
    Some((size, [header[4], header[5], header[6], header[7]]))
}

/// Turns `sbgp`/`sgpd` (sample group) boxes into `free` boxes **without changing the byte count**.
///
/// In its "resource-only" profile `hls-transmux` rejects sample group boxes; Reddit's **AAC**
/// segments contain `sbgp`(**roll**) (video segments do not), so they fail validation. The roll
/// group is only a codec priming hint: neutralizing the box leaves the sample data untouched.
///
/// The box **cannot be removed**, only its type can change:
/// - Reddit now serves video and audio as one file each with `#EXT-X-BYTERANGE`, and the engine
///   requires **exactly** the requested number of bytes. Removal shortens the response and the
///   merge fails with `InvalidRange` (seen in production).
/// - Removal would also shift the `moof`/`traf` sizes and `trun.data_offset`; every offset would
///   have to be recomputed.
///
/// ISO-BMFF ignores a `free` box: only the 4-byte box type changes; sizes, sample data and offsets
/// stay the same. Returns `None` if no change is needed or the structure is unexpected (the caller
/// uses the original bytes).
fn neutralize_sample_group_boxes(data: &[u8]) -> Option<Vec<u8>> {
    // Scan first: video segments (most of the traffic) have no sample group boxes and are never
    // copied.
    let mut groups: Vec<usize> = Vec::new();
    let mut cursor = 0;
    while cursor < data.len() {
        let (size, kind) = read_box(data, cursor)?;
        if &kind == b"moof" {
            let moof_end = cursor + size;
            let mut pos = cursor + 8;
            while pos < moof_end {
                let (child_size, child_kind) = read_box(data, pos)?;
                if pos + child_size > moof_end {
                    return None;
                }
                if &child_kind == b"traf" {
                    let traf_end = pos + child_size;
                    let mut inner = pos + 8;
                    while inner < traf_end {
                        let (inner_size, inner_kind) = read_box(data, inner)?;
                        if inner + inner_size > traf_end {
                            return None;
                        }
                        if &inner_kind == b"sbgp" || &inner_kind == b"sgpd" {
                            groups.push(inner);
                        }
                        inner += inner_size;
                    }
                } else if &child_kind == b"sbgp" || &child_kind == b"sgpd" {
                    groups.push(pos);
                }
                pos += child_size;
            }
        }
        cursor += size;
    }

    if groups.is_empty() {
        return None;
    }
    let mut output = data.to_vec();
    for offset in groups {
        output
            .get_mut(offset + 4..offset + 8)?
            .copy_from_slice(b"free");
    }
    Some(output)
}

/// Reduces crate errors to one form (they are only logged).
fn hls_err<E: fmt::Debug>(err: E) -> HlsError {
    HlsError::InvalidInput(format!("{err:?}"))
}

/// Converts engine errors **without losing** the diagnostics.
///
/// The `Debug` output of `ContinuousError` shows only the kind and segment slot; the actual cause
/// is in `resource_error()` (resource kind, segment address, HTTP/validation error). Without it the
/// log would say no more than "continuous session Resource".
fn engine_err(err: &ContinuousError) -> HlsError {
    let mut detail = format!("{err:?}");
    if let Some(resource) = err.resource_error() {
        detail.push_str(&format!(" | resource kind: {:?}", resource.kind()));
        if let Some(resource) = resource.resource() {
            detail.push_str(&format!(
                " | position: {}",
                resource.location().diagnostic()
            ));
        }
        if let Some(cause) = resource.raw_cause() {
            detail.push_str(&format!(" | cause: {cause}"));
        }
    }
    if let Some(cause) = err.raw_cause() {
        detail.push_str(&format!(" | cause: {cause}"));
    }
    HlsError::InvalidInput(detail)
}

/// No encryption: Reddit streams are unencrypted, so no key is ever supplied.
struct NoKeys;

impl KeyProvider for NoKeys {
    fn resolve(&self, _request: KeyRequest) -> KeyFuture<KeyResolution> {
        Box::pin(async { KeyResolution::Unavailable })
    }
}

/// Clock for key lifetimes (unused for unencrypted content).
struct Clock;

impl KeyClock for Clock {
    fn now(&self) -> u64 {
        0
    }
}

/// Simple sleeper for the engine's waits (**required** in a multi-track session, otherwise the
/// engine returns `InvalidOptions`).
struct Waiter;

impl ContinuousWait for Waiter {
    fn wait(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// Options of the merge session.
///
/// The queue limit applies to the **sum** of video and audio segments. With 4 s segments the
/// default of 128 made the audio track fail with `WouldBlock` for videos over ~4 minutes, leaving
/// them silent.
fn session_options() -> ContinuousOptions {
    let limits = ContinuousLimits::default().with_queue(MAX_QUEUED_SEGMENTS, 4 * 1024 * 1024);
    // `waiter` is required in a multi-track session (otherwise the engine returns
    // `InvalidOptions`).
    ContinuousOptions::default()
        .with_limits(limits)
        .with_waiter(Arc::new(Waiter), Duration::from_secs(30))
}

/// Merges a Reddit video into a single MP4 **with sound**.
///
/// The futures of `hls-transmux` are **not** `Send`, so merging runs on a permanent thread with its
/// own current-thread Tokio runtime ([`MERGE_WORKER`]) and the result comes back over a channel;
/// the caller (the serenity event loop) stays `Send`.
///
/// Tries the highest → middle → lowest quality and returns the first result that fits Discord's
/// attachment limit (`max_bytes`). Any error returns `None`: the caller falls back to the silent
/// card video (Reddit's video-only mp4).
pub async fn merge(client: &reqwest::Client, video_url: &str, max_bytes: u64) -> Option<MediaFile> {
    let video_id = video_id_from_url(video_url)?;
    // The caller's client is not used: merging runs on its own runtime (a connection pool is tied
    // to its runtime) and needs a redirect policy that allows only v.redd.it.
    let _ = client;
    // Reject overload rather than creating an unbounded queue of merge jobs.
    let permit = MERGE_SLOTS.clone().try_acquire_owned().ok()?;

    let (reply, receiver) = tokio::sync::oneshot::channel();
    let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let _cancel_on_drop = cancel;
    MERGE_WORKER
        .as_ref()?
        .send(MergeJob {
            video_id,
            max_bytes,
            permit,
            cancelled,
            reply,
        })
        .ok()?;

    receiver.await.ok().flatten()
}

/// Job sent to the permanent merge thread.
struct MergeJob {
    video_id: String,
    max_bytes: u64,
    /// Holds a [`MERGE_SLOTS`] slot until the job ends.
    permit: tokio::sync::OwnedSemaphorePermit,
    /// Closed when the caller gives up (card budget exhausted), which cancels the job.
    cancelled: tokio::sync::oneshot::Receiver<()>,
    reply: tokio::sync::oneshot::Sender<Option<MediaFile>>,
}

/// The **single, permanent** thread that runs the merges.
///
/// The futures of `hls-transmux` are not `Send`, so merges run with `spawn_local` on its own
/// current-thread runtime. Runtime and client are permanent, so the v.redd.it connection stays
/// pooled between merges instead of paying for a thread, runtime, client and cold TLS handshake per
/// video. `None` if the thread cannot be created; [`merge`] then falls back to the silent video.
static MERGE_WORKER: LazyLock<Option<tokio::sync::mpsc::UnboundedSender<MergeJob>>> =
    LazyLock::new(spawn_merge_worker);

/// Merge client that does not follow redirects to hosts other than v.redd.it.
fn merge_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .tls_backend_rustls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 3
                || attempt.url().host_str() != Some("v.redd.it")
                || attempt.url().scheme() != "https"
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        // An unresponsive CDN node must not spend the whole 5 s merge budget on connecting.
        .connect_timeout(MERGE_CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .pool_idle_timeout(MERGE_POOL_IDLE_TIMEOUT)
        .tcp_nodelay(true)
        .build()
        .ok()
}

fn spawn_merge_worker() -> Option<tokio::sync::mpsc::UnboundedSender<MergeJob>> {
    let (sender, mut jobs) = tokio::sync::mpsc::unbounded_channel::<MergeJob>();
    std::thread::Builder::new()
        .name("reddit-merge".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                warn!(
                    "Reddit merge runtime could not be created; videos will be sent without sound"
                );
                return;
            };
            let Some(client) = runtime.block_on(async { merge_client() }) else {
                warn!(
                    "Reddit merge client could not be created; videos will be sent without sound"
                );
                return;
            };
            let local = tokio::task::LocalSet::new();
            local.block_on(&runtime, async move {
                while let Some(job) = jobs.recv().await {
                    let client = client.clone();
                    tokio::task::spawn_local(async move {
                        let MergeJob {
                            video_id,
                            max_bytes,
                            permit,
                            cancelled,
                            reply,
                        } = job;
                        let _permit = permit;
                        let merged = cancellable_merge(
                            cancelled,
                            super::render::VIDEO_MERGE_BUDGET,
                            merge_inner(&client, &video_id, max_bytes),
                        )
                        .await;
                        let _ = reply.send(merged);
                    });
                }
            });
        })
        .ok()?;
    Some(sender)
}

async fn cancellable_merge(
    cancelled: tokio::sync::oneshot::Receiver<()>,
    budget: Duration,
    work: impl Future<Output = Option<MediaFile>>,
) -> Option<MediaFile> {
    tokio::select! {
        _ = cancelled => None,
        result = tokio::time::timeout(budget, work) => result.ok().flatten(),
    }
}

/// The actual merge flow (runs on a separate thread, on a current-thread runtime).
async fn merge_inner(
    client: &reqwest::Client,
    video_id: &str,
    max_bytes: u64,
) -> Option<MediaFile> {
    let master_url = Url::parse(&master_playlist_url(video_id)).ok()?;
    let master_text = super::get_text(client, master_url.as_str()).await.ok()?;

    let variants = parse_master_playlist(&master_text);
    let ladder = variant_ladder(&variants);
    if ladder.is_empty() {
        debug!("No variant found in the Reddit master playlist: {video_id}");
        return None;
    }

    let source = Arc::new(ReqwestSource::new(client.clone()));

    let last = ladder.len() - 1;
    for (index, variant) in ladder.into_iter().enumerate() {
        let video_uri = variant.video.clone();
        let audio_uri = variant.audio.clone();
        // `BANDWIDTH` is a peak value and can exaggerate the size, so the last (smallest) variant
        // is tried regardless of the estimate.
        let size_guard = (index < last && variant.bandwidth > 0).then_some(variant.bandwidth);
        let render = render_variant(
            &master_url,
            &video_uri,
            audio_uri.as_deref(),
            source.clone(),
            max_bytes,
            size_guard,
        );
        // If the top quality used up the budget there would be no sound at all: leave time for the
        // smallest variant.
        let rendered = if index < last {
            if let Ok(rendered) = tokio::time::timeout(UPPER_VARIANT_BUDGET, render).await {
                rendered
            } else {
                debug!("Reddit variant ran out of time, trying a smaller one: {video_uri}");
                continue;
            }
        } else {
            render.await
        };
        match rendered {
            Ok(None) => {}
            Ok(Some(bytes)) if bytes.len() as u64 <= max_bytes => {
                debug!(
                    "Reddit video merged into an MP4 with sound ({} bytes): {video_id}",
                    bytes.len()
                );
                return Some(MediaFile {
                    bytes,
                    filename: format!("{video_id}.mp4"),
                    mime: "video/mp4".to_string(),
                });
            }
            Ok(Some(bytes)) => debug!(
                "Reddit video exceeds the attachment limit ({} bytes > {max_bytes}), trying a smaller variant: {video_id}",
                bytes.len()
            ),
            Err(err) => warn!("Reddit video could not be merged ({video_id}): {err:?}"),
        }
    }

    None
}

/// Merges a single variant (video media playlist + audio media playlist, if any) into one MP4.
///
/// If `size_guard` (bps) is given and the estimated size exceeds `max_bytes`, returns `Ok(None)`
/// without downloading segments: the 5 s budget is not wasted on a variant that will not fit.
async fn render_variant(
    master_url: &Url,
    video_uri: &str,
    audio_uri: Option<&str>,
    source: Arc<ReqwestSource>,
    max_bytes: u64,
    size_guard: Option<u64>,
) -> Result<Option<Vec<u8>>, HlsError> {
    let video_url = master_url.join(video_uri).map_err(hls_err)?;
    let audio_url = audio_uri
        .map(|uri| master_url.join(uri))
        .transpose()
        .map_err(hls_err)?;
    // The video and audio lists are requested **at the same time**: one after the other cost an
    // extra round trip of the 5 s merge budget per variant. If the size estimate rules the variant
    // out, only a small text request is wasted.
    let video_location = SourceLocation::Url(video_url.clone());
    let audio_location = audio_url.clone().map(SourceLocation::Url);
    let (video_text, audio_text) = tokio::join!(source.read_text(&video_location), async {
        match &audio_location {
            Some(location) => Some(source.read_text(location).await),
            None => None,
        }
    });
    let video_text = video_text?.content;
    let audio_text = audio_text.transpose()?.map(|text| text.content);

    // A known actual size is checked at every step (including the last): a video that will not fit
    // is skipped without downloading. Otherwise the bandwidth estimate is used, except at the last
    // step.
    let exact = playlist_bytes(&video_text).and_then(|video| match &audio_text {
        Some(audio) => playlist_bytes(audio).map(|audio| video + audio),
        None => Some(video),
    });
    let estimate = exact.or_else(|| {
        size_guard.map(|bandwidth| estimated_bytes(bandwidth, playlist_duration_secs(&video_text)))
    });
    if let Some(estimate) = estimate
        && estimate > max_bytes
    {
        debug!(
            "Reddit variant exceeds the attachment limit ({estimate} bytes > {max_bytes}), skipping: {video_uri}"
        );
        return Ok(None);
    }

    let video_id_input = InputId::new("video").map_err(hls_err)?;
    let video_snapshot = parse_playlist_snapshot(
        &TextResource {
            location: SourceLocation::Url(video_url),
            content: video_text,
        },
        PlaylistContext::new(video_id_input.clone(), 0),
    )
    .map_err(hls_err)?;

    let mut inputs = MultiTrackInputs::new(
        ContinuousInput::new(video_id_input.clone(), source.clone()),
        // The video stream has no audio; audio is added as a separate input.
        EmbeddedAudio::Exclude,
    );
    let mut audio_track = None;

    if let (Some(audio_url), Some(audio_text)) = (audio_url, audio_text) {
        let audio_id_input = InputId::new("audio").map_err(hls_err)?;
        let audio_snapshot = parse_playlist_snapshot(
            &TextResource {
                location: SourceLocation::Url(audio_url),
                content: audio_text,
            },
            PlaylistContext::new(audio_id_input.clone(), 0),
        )
        .map_err(hls_err)?;
        inputs = inputs.with_audio(
            ContinuousInput::new(audio_id_input.clone(), source.clone()),
            TrackMetadata::new("und", "audio"),
        );
        audio_track = Some((audio_id_input, audio_snapshot));
    }

    let keys = KeySession::new(
        "botgek",
        "reddit",
        Arc::new(NoKeys),
        Arc::new(Clock),
        KeySessionOptions::default(),
    )
    .map_err(hls_err)?;
    let session =
        MultiTrackSession::new(inputs, keys, session_options()).map_err(|err| engine_err(&err))?;

    session
        .handle()
        .accept_snapshot(&video_id_input, &video_snapshot)
        .map_err(|err| engine_err(&err))?;
    // Finite (VOD) input: EOF is signalled once the snapshot is accepted; otherwise the session
    // never completes and produces no output.
    session
        .handle()
        .end_input(&video_id_input)
        .map_err(|err| engine_err(&err))?;

    if let Some((audio_id_input, audio_snapshot)) = &audio_track {
        session
            .handle()
            .accept_snapshot(audio_id_input, audio_snapshot)
            .map_err(|err| engine_err(&err))?;
        session
            .handle()
            .end_input(audio_id_input)
            .map_err(|err| engine_err(&err))?;
    }

    let (bytes, report) = session
        .into_bytes(max_bytes as usize, OutputFormat::FragmentedMp4)
        .await
        .map_err(|err| engine_err(&err))?;
    debug!(
        "Reddit merge report: {} bytes, {} tracks",
        bytes.len(),
        report.tracks().len()
    );

    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn mp4_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(&kind);
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn sample_group_boxes_are_neutralized_without_changing_byte_count() {
        let mut trun = 1u32.to_be_bytes().to_vec(); // data-offset-present
        trun.extend_from_slice(&7u32.to_be_bytes()); // sample_count must remain unchanged
        trun.extend_from_slice(&200i32.to_be_bytes()); // data_offset must remain unchanged
        let trun = mp4_box(*b"trun", &trun);
        let group = mp4_box(*b"sbgp", &[0; 4]);
        let track = mp4_box(*b"traf", &[trun.clone(), group].concat());
        let other = mp4_box(*b"traf", &trun);
        let moof = mp4_box(*b"moof", &[track, other].concat());
        let data = [moof.clone(), mp4_box(*b"mdat", &[42; 8])].concat();

        let result = neutralize_sample_group_boxes(&data).unwrap();

        // The engine requires a range requested with `#EXT-X-BYTERANGE` to come back with the
        // **same byte count**; if the box were removed the response would shrink and the merge
        // would fail with `InvalidRange`.
        assert_eq!(result.len(), data.len(), "the byte count must be preserved");
        assert_eq!(
            read_box(&result, 0).unwrap().0,
            moof.len(),
            "moof size unchanged"
        );
        assert!(
            !result.windows(4).any(|s| s == b"sbgp"),
            "no sbgp type may remain"
        );
        assert!(
            result.windows(4).any(|s| s == b"free"),
            "the box must be neutralized as `free`"
        );
        // The `mfhd`/`traf`/`trun` layout and `trun.data_offset` must not shift.
        assert_eq!(read_box(&result, 8).unwrap(), (40, *b"traf"));
        assert_eq!(read_box(&result, 48).unwrap(), (28, *b"traf"));
        for pos in [8, 48] {
            assert_eq!(&result[pos + 20..pos + 24], &7u32.to_be_bytes());
            assert_eq!(&result[pos + 24..pos + 28], &200i32.to_be_bytes());
        }
        assert_eq!(
            &result[result.len() - 8..],
            &[42; 8],
            "the sample data must not change"
        );
    }

    #[test]
    fn malformed_boxes_and_absent_sample_groups_are_safe() {
        assert!(neutralize_sample_group_boxes(&[0; 7]).is_none());
        assert!(read_box(&[0; 8], usize::MAX).is_none());
        // Without a sample group nothing is rewritten: the caller uses the original bytes.
        let plain = [
            mp4_box(*b"moof", &mp4_box(*b"traf", &mp4_box(*b"trun", &[0; 8]))),
            mp4_box(*b"mdat", &[1; 4]),
        ]
        .concat();
        assert!(neutralize_sample_group_boxes(&plain).is_none());
        // A corrupt inner box size is rejected safely (no panic).
        let mut broken = mp4_box(*b"moof", &[0, 0, 0, 99, b't', b'r', b'a', b'f']);
        broken.truncate(16);
        assert!(neutralize_sample_group_boxes(&broken).is_none());
    }

    #[tokio::test]
    async fn cancelling_caller_drops_work_and_overload_does_not_start_downloads() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = Dropped(dropped.clone());
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        let (started, running) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(cancellable_merge(
            cancelled,
            Duration::from_secs(10),
            async move {
                let _guard = guard;
                let _ = started.send(());
                std::future::pending::<Option<MediaFile>>().await
            },
        ));
        running.await.unwrap();
        drop(cancel);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        assert!(dropped.load(Ordering::SeqCst));
        let _full = MERGE_SLOTS.clone().acquire_many_owned(2).await.unwrap();
        assert!(
            merge(
                &reqwest::Client::new(),
                "https://v.redd.it/test/CMAF_720.mp4",
                1024
            )
            .await
            .is_none()
        );
    }

    /// Reddit's real master playlist (shortened): two audio renditions (`GROUP-ID` 5/6) and the
    /// video variants that refer to them with `AUDIO=`.
    const MASTER: &str = r#"#EXTM3U
#EXT-X-VERSION:4
#EXT-X-MEDIA:URI="CMAF_AUDIO_64.m3u8",TYPE=AUDIO,GROUP-ID="5",NAME="audio 0",DEFAULT=YES,AUTOSELECT=YES
#EXT-X-MEDIA:URI="CMAF_AUDIO_128.m3u8",TYPE=AUDIO,GROUP-ID="6",NAME="audio 0",DEFAULT=YES,AUTOSELECT=YES
#EXT-X-STREAM-INF:PROGRAM-ID=0,CLOSED-CAPTIONS=NONE,BANDWIDTH=1401379,RESOLUTION=480x854,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="6"
CMAF_480.m3u8
#EXT-X-STREAM-INF:PROGRAM-ID=0,CLOSED-CAPTIONS=NONE,BANDWIDTH=550641,RESOLUTION=270x480,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="5"
CMAF_270.m3u8
#EXT-X-STREAM-INF:PROGRAM-ID=0,CLOSED-CAPTIONS=NONE,BANDWIDTH=2387007,RESOLUTION=720x1280,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="5"
CMAF_720.m3u8"#;

    #[test]
    fn top_variant_names_the_silent_mp4() {
        assert_eq!(top_video_mp4(MASTER).as_deref(), Some("CMAF_720.mp4"));
        assert_eq!(top_video_mp4("#EXTM3U"), None);
        let foreign = "#EXT-X-STREAM-INF:BANDWIDTH=1\nhttps://evil.example/x.m3u8";
        assert_eq!(top_video_mp4(foreign), None);
    }

    #[test]
    fn video_id_is_extracted_from_url() {
        assert_eq!(
            video_id_from_url("https://v.redd.it/4ilyyn689buh1/CMAF_720.mp4?source=fallback")
                .as_deref(),
            Some("4ilyyn689buh1")
        );
        assert_eq!(
            video_id_from_url("https://v.redd.it/abc123/DASH_480.mp4").as_deref(),
            Some("abc123")
        );
        assert_eq!(
            video_id_from_url("https://v.redd.it/link/1y6quwt/asset/hnvft7osm54i1/CMAF_720.mp4")
                .as_deref(),
            Some("link/1y6quwt/asset/hnvft7osm54i1"),
            "comment video"
        );
        assert_eq!(video_id_from_url("https://example.com/x/y.mp4"), None);
        assert_eq!(video_id_from_url("https://v.redd.it/"), None);
        assert_eq!(
            video_id_from_url("https://v.redd.it/bád-id/x.mp4"),
            None,
            "a character outside the alphabet is rejected"
        );
    }

    #[test]
    fn master_playlist_url_is_built() {
        assert_eq!(
            master_playlist_url("4ilyyn689buh1"),
            "https://v.redd.it/4ilyyn689buh1/HLSPlaylist.m3u8"
        );
    }

    #[test]
    fn master_playlist_parses_variants_and_audio_groups() {
        let variants = parse_master_playlist(MASTER);
        assert_eq!(variants.len(), 3, "there must be three video variants");

        let v480 = variants
            .iter()
            .find(|v| v.video == "CMAF_480.m3u8")
            .unwrap();
        assert_eq!(v480.bandwidth, 1_401_379);
        assert_eq!(
            v480.audio.as_deref(),
            Some("CMAF_AUDIO_128.m3u8"),
            "the AUDIO=6 group must map to the 128k audio rendition"
        );

        let v720 = variants
            .iter()
            .find(|v| v.video == "CMAF_720.m3u8")
            .unwrap();
        assert_eq!(v720.bandwidth, 2_387_007);
        assert_eq!(v720.audio.as_deref(), Some("CMAF_AUDIO_64.m3u8"));

        // Attributes with quoted values are parsed correctly.
        let attributes = parse_attributes(r#"A=1,B="x,y",C="z""#);
        assert_eq!(attributes.get("A").map(String::as_str), Some("1"));
        assert_eq!(attributes.get("B").map(String::as_str), Some("x,y"));
        assert_eq!(attributes.get("C").map(String::as_str), Some("z"));
    }

    #[test]
    fn variant_ladder_is_high_to_low_without_duplicates() {
        let variants = parse_master_playlist(MASTER);
        let ladder = variant_ladder(&variants);
        let uris: Vec<&str> = ladder.iter().map(|v| v.video.as_str()).collect();
        assert_eq!(
            uris,
            vec!["CMAF_720.m3u8", "CMAF_480.m3u8", "CMAF_270.m3u8"]
        );
    }

    #[test]
    fn playlist_bytes_sums_byteranges_including_the_init_segment() {
        let playlist = "#EXTM3U\n#EXT-X-MAP:URI=\"CMAF_220.mp4\",BYTERANGE=\"915@0\"\n#EXTINF:4,\n#EXT-X-BYTERANGE:81286@1943\nCMAF_220.mp4\n#EXTINF:4,\n#EXT-X-BYTERANGE:68800\nCMAF_220.mp4\n";
        assert_eq!(playlist_bytes(playlist), Some(915 + 81_286 + 68_800));
        assert_eq!(playlist_bytes("#EXTM3U\n#EXTINF:4,\nseg0.ts\n"), None);
    }

    /// The lowest step is the same video paired with its lowest audio.
    #[test]
    fn lowest_rung_uses_the_lowest_audio_for_the_smallest_video() {
        let master = "#EXTM3U\n\
#EXT-X-MEDIA:URI=\"CMAF_AUDIO_64.m3u8\",TYPE=AUDIO,GROUP-ID=\"5\"\n\
#EXT-X-MEDIA:URI=\"CMAF_AUDIO_128.m3u8\",TYPE=AUDIO,GROUP-ID=\"6\"\n\
#EXT-X-STREAM-INF:BANDWIDTH=1620788,AUDIO=\"6\"\nCMAF_720.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=302676,AUDIO=\"6\"\nCMAF_220.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=230509,AUDIO=\"5\"\nCMAF_220.m3u8\n";
        let variants = parse_master_playlist(master);
        let ladder = variant_ladder(&variants);
        let last = ladder.last().unwrap();
        assert_eq!(last.video, "CMAF_220.m3u8");
        assert_eq!(last.audio.as_deref(), Some("CMAF_AUDIO_64.m3u8"));
    }

    #[test]
    fn playlist_duration_and_size_estimate() {
        let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.000,\nCMAF_720_0.m4s\n#EXTINF:2.5,\nCMAF_720_1.m4s\n#EXTINF:broken,\nx.m4s\n#EXT-X-ENDLIST";
        assert_eq!(playlist_duration_secs(playlist), 6.5);
        assert_eq!(playlist_duration_secs("#EXTM3U"), 0.0);
        // 2 Mbps × 6,5 sn = 1,625 MB.
        assert_eq!(estimated_bytes(2_000_000, 6.5), 1_625_000);
        assert_eq!(estimated_bytes(0, 6.5), 0);
    }

    /// Video with 67 video + 67 audio segments (~4.5 min): if the audio does not fit the queue the
    /// card is silent.
    #[test]
    fn long_video_fits_both_tracks_in_the_session_queue() {
        let snapshot = |name: &str, input: &InputId| {
            let segments = format!("#EXTINF:4,\n#EXT-X-BYTERANGE:10@0\n{name}.mp4\n").repeat(67);
            parse_playlist_snapshot(
                &TextResource {
                    location: SourceLocation::Url(
                        Url::parse(&format!("https://v.redd.it/x/{name}.m3u8")).unwrap(),
                    ),
                    content: format!(
                        "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:5\n#EXT-X-PLAYLIST-TYPE:VOD\n\
                         #EXT-X-MAP:URI=\"{name}.mp4\",BYTERANGE=\"10@0\"\n{segments}#EXT-X-ENDLIST\n"
                    ),
                },
                PlaylistContext::new(input.clone(), 0),
            )
            .unwrap()
        };
        let source = Arc::new(ReqwestSource::new(reqwest::Client::new()));
        let (video, audio) = (
            InputId::new("video").unwrap(),
            InputId::new("audio").unwrap(),
        );
        let inputs = MultiTrackInputs::new(
            ContinuousInput::new(video.clone(), source.clone()),
            EmbeddedAudio::Exclude,
        )
        .with_audio(
            ContinuousInput::new(audio.clone(), source),
            TrackMetadata::new("und", "audio"),
        );
        let keys = KeySession::new(
            "botgek",
            "reddit",
            Arc::new(NoKeys),
            Arc::new(Clock),
            KeySessionOptions::default(),
        )
        .unwrap();
        let session = MultiTrackSession::new(inputs, keys, session_options()).unwrap();

        session
            .handle()
            .accept_snapshot(&video, &snapshot("v", &video))
            .unwrap();
        session
            .handle()
            .accept_snapshot(&audio, &snapshot("a", &audio))
            .expect("the audio track must fit the queue");
    }

    /// Finds a video post in the live list and returns its id (`None` if there is none).
    async fn live_video_id(client: &reqwest::Client) -> Option<String> {
        let token =
            super::super::reddit::oauth_token(client, super::super::reddit::DEFAULT_CLIENT_ID)
                .await?;
        let listing: serde_json::Value = super::super::reddit::get_json_with_bearer(
            client,
            "https://oauth.reddit.com/r/nextfuckinglevel/hot?limit=25&raw_json=1",
            &token,
        )
        .await
        .ok()?;
        listing["data"]["children"]
            .as_array()?
            .iter()
            .find_map(|child| {
                let url = child["data"]["media"]["reddit_video"]["fallback_url"].as_str()?;
                video_id_from_url(url)
            })
    }

    /// Live test: a Reddit video must be merged into a single MP4 **with an audio track**.
    ///
    /// Skipped silently if the network/upstream is unreachable (e.g. restricted CI).
    #[tokio::test]
    #[ignore = "requires live Reddit video access; run explicitly"]
    async fn live_reddit_video_is_merged_with_audio() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();

        let video_id = live_video_id(&client)
            .await
            .expect("live Reddit video lookup failed");

        let video_url = format!("https://v.redd.it/{video_id}/CMAF_720.mp4");
        let merged = merge(&client, &video_url, 10 * 1024 * 1024)
            .await
            .expect("live video merge failed");
        println!(
            "{video_id}: MP4 with sound merged — {} bytes",
            merged.bytes.len()
        );

        assert_eq!(merged.mime, "video/mp4");
        assert_eq!(merged.filename, format!("{video_id}.mp4"));
        assert!(
            merged.bytes.len() > 64 * 1024,
            "expected an MP4 of reasonable size"
        );
        assert_eq!(
            &merged.bytes[4..8],
            b"ftyp",
            "it must be an MP4 container (ftyp)"
        );

        // Was the audio really added? AAC codec box (`mp4a`) and audio track handler (`soun`).
        let has = |needle: &[u8]| {
            merged
                .bytes
                .windows(needle.len())
                .any(|window| window == needle)
        };
        assert!(
            has(b"mp4a"),
            "the AAC codec box must be present (audio merged)"
        );
        assert!(
            has(b"soun"),
            "the audio track handler (soun) must be present"
        );
    }
}
