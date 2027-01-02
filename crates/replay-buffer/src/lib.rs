//! # replay-buffer
//! Compressed, GOP-aligned ring of encoded MP4 **segments** (each a short MF Sink
//! Writer session). Supports `Ram` (zero disk wear), `Disk` (temp files) and
//! `Hybrid` (RAM up to a cap, then spill oldest to disk). A rolling window of
//! 10 s-10 m is kept; **bookmarks pin their segments against eviction**. Export
//! stitches the ring **losslessly** (no re-encode) into one continuous, playable
//! MP4 with monotonic timestamps and no frame gap at segment boundaries.
//!
//! Slice 2c: a segment may also carry **per-track audio sidecars** (one AAC-LC
//! `mp4a` MP4 per audio source per GOP). Export merges the video track and every
//! audio track into one multi-track faststart MP4 (video track 1, audio tracks
//! 2..N+1) without re-encoding anything.

pub mod mp4;

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use core_types::BufferMode;
use mp4::{AudioParams, Sample, VideoParams, demux, demux_audio_tracks};

#[derive(Debug, thiserror::Error)]
pub enum BufferError {
    #[error("requested range is older than the buffer")]
    Evicted,
    #[error("no segments buffered")]
    Empty,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("mp4 error: {0}")]
    Mp4(#[from] mp4::Mp4Error),
    #[error("audio track count mismatch: ring has {expected}, segment has {got}")]
    TrackMismatch { expected: usize, got: usize },
}

/// Ring configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct BufferConfig {
    pub mode: BufferMode,
    /// Rolling window length in seconds (10s..=600s).
    pub window_seconds: u32,
    /// Absolute byte budget before forced eviction of unpinned segments.
    pub max_bytes: usize,
    /// Hybrid: RAM cap before spilling oldest segments to disk. Min 256 MB.
    pub hybrid_ram_cap_bytes: usize,
    /// Directory for Disk/Hybrid segment files.
    pub disk_dir: PathBuf,
}

impl Default for BufferConfig {
    fn default() -> Self {
        Self {
            mode: BufferMode::Ram,
            window_seconds: 120,
            max_bytes: 512 * 1024 * 1024,
            hybrid_ram_cap_bytes: 256 * 1024 * 1024,
            disk_dir: PathBuf::from("."),
        }
    }
}

#[derive(Debug, Clone)]
enum SegmentData {
    Ram(Vec<u8>),
    Disk(PathBuf),
}

impl SegmentData {
    fn bytes(&self) -> Result<Vec<u8>, std::io::Error> {
        match self {
            SegmentData::Ram(b) => Ok(b.clone()),
            SegmentData::Disk(p) => std::fs::read(p),
        }
    }
    fn ram_len(&self) -> usize {
        match self {
            SegmentData::Ram(b) => b.len(),
            SegmentData::Disk(_) => 0,
        }
    }
    fn remove(&self) {
        if let SegmentData::Disk(p) = self {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// One GOP-aligned encoded segment: the video MP4 plus zero or more per-track
/// audio sidecars (AAC-LC `mp4a` MP4s, one per audio source, same order).
#[derive(Debug, Clone)]
pub struct Segment {
    pub id: u64,
    pub start_us: i64,
    pub duration_us: i64,
    pub pinned: bool,
    data: SegmentData,
    audio: Vec<SegmentData>,
}

impl Segment {
    /// Number of audio tracks carried by this segment.
    pub fn audio_tracks(&self) -> usize {
        self.audio.len()
    }
}

/// Statistics returned by [`ReplayRing::export`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportStats {
    pub segments: usize,
    pub total_samples: usize,
    pub keyframes: usize,
    pub total_duration_us: i64,
    /// Number of audio tracks merged into the exported MP4.
    pub audio_tracks: usize,
    /// Total audio frames (AAC access units) across all tracks.
    pub audio_samples: usize,
    /// Video frame width / height (from the first exported segment's `stsd`).
    pub width: u32,
    pub height: u32,
}

pub struct ReplayRing {
    cfg: BufferConfig,
    segments: VecDeque<Segment>,
    next_id: u64,
    /// Wall/mono time the next segment starts at (set by the daemon clock).
    next_start_us: i64,
    ram_bytes: usize,
    pinned: HashSet<u64>,
}

// --- streaming save path (Stage 1: single-pass export) ----------------------

/// One ring segment's bytes: RAM is borrowed straight from the ring (no copy);
/// Disk is read on demand per sample.
enum PieceBuf<'a> {
    Ram(&'a [u8]),
    Disk(PathBuf),
}

struct RingPiece<'a> {
    buf: PieceBuf<'a>,
    samples: Vec<mp4::SampleRef>,
}

#[derive(Default)]
struct ScratchReader {
    piece: usize,
    file: Option<File>,
    buf: Vec<u8>,
}

/// [`mp4::SampleSource`] over the segments of one ring track. Holds only
/// metadata (per-sample ranges + rescaled durations); payload bytes are
/// streamed straight from the RAM segments or read piece-wise from disk files.
struct RingTrackSource<'a> {
    pieces: Vec<RingPiece<'a>>,
    /// Global sample index -> (piece index, local sample index).
    map: Vec<(u32, u32)>,
    durations: Vec<u32>,
    sizes: Vec<u32>,
    syncs: Vec<bool>,
    scratch: RefCell<ScratchReader>,
}

impl RingTrackSource<'_> {
    /// Release the reusable disk read buffer so it does not linger after a save.
    fn release_scratch(&self) {
        let mut s = self.scratch.borrow_mut();
        s.file = None;
        s.buf.clear();
        s.buf.shrink_to_fit();
    }
}

impl mp4::SampleSource for RingTrackSource<'_> {
    fn sample_count(&self) -> usize {
        self.map.len()
    }
    fn duration(&self, i: usize) -> u32 {
        self.durations[i]
    }
    fn size(&self, i: usize) -> usize {
        self.sizes[i] as usize
    }
    fn is_sync(&self, i: usize) -> bool {
        self.syncs[i]
    }
    fn write_sample(&self, i: usize, out: &mut dyn Write) -> std::io::Result<()> {
        let (pi, li) = self.map[i];
        let piece = &self.pieces[pi as usize];
        let r = piece.samples[li as usize];
        match &piece.buf {
            PieceBuf::Ram(bytes) => out.write_all(&bytes[r.offset..r.offset + r.size]),
            PieceBuf::Disk(path) => {
                let mut scr = self.scratch.borrow_mut();
                if scr.file.is_none() || scr.piece != pi as usize {
                    scr.file = Some(File::open(path)?);
                    scr.piece = pi as usize;
                }
                let ScratchReader { file, buf, .. } = &mut *scr;
                let f = file.as_mut().expect("file opened above");
                f.seek(SeekFrom::Start(r.offset as u64))?;
                buf.resize(r.size, 0);
                f.read_exact(&mut buf[..r.size])?;
                out.write_all(&buf[..r.size])
            }
        }
    }
}

/// Copy-freely collect the ring's video segments from `start_idx` on.
impl ReplayRing {
    fn build_video_source(
        &self,
        start_idx: usize,
    ) -> Result<(RingVideoMeta, RingTrackSource<'_>), BufferError> {
        let mut pieces: Vec<RingPiece<'_>> = Vec::new();
        let mut map: Vec<(u32, u32)> = Vec::new();
        let mut durations: Vec<u32> = Vec::new();
        let mut sizes: Vec<u32> = Vec::new();
        let mut syncs: Vec<bool> = Vec::new();
        let mut meta: Option<RingVideoMeta> = None;
        let mut common = 1u32;
        for seg in self.segments.iter().skip(start_idx) {
            let (buf, index) = match &seg.data {
                SegmentData::Ram(bytes) => {
                    let idx = mp4::demux_video_index(bytes)?;
                    (PieceBuf::Ram(bytes.as_slice()), idx)
                }
                SegmentData::Disk(path) => {
                    // Read one segment at a time just to parse its tiny index,
                    // then drop the bytes before reading the next segment.
                    let bytes = std::fs::read(path)?;
                    let idx = mp4::demux_video_index(&bytes)?;
                    (PieceBuf::Disk(path.clone()), idx)
                }
            };
            let scale = index.timescale.max(1);
            if meta.is_none() {
                common = scale;
                meta = Some(RingVideoMeta {
                    timescale: scale,
                    width: index.width,
                    height: index.height,
                    entry_type: index.entry_type,
                    avcc: index.avcc,
                });
            }
            let pi = pieces.len() as u32;
            for (li, r) in index.samples.iter().enumerate() {
                map.push((pi, li as u32));
                durations.push(((r.duration as u64 * common as u64) / scale as u64).max(1) as u32);
                sizes.push(r.size as u32);
                syncs.push(r.is_sync);
            }
            pieces.push(RingPiece {
                buf,
                samples: index.samples,
            });
        }
        let meta = meta.ok_or(BufferError::Empty)?;
        Ok((
            meta,
            RingTrackSource {
                pieces,
                map,
                durations,
                sizes,
                syncs,
                scratch: RefCell::new(ScratchReader::default()),
            },
        ))
    }

    fn build_audio_sources(
        &self,
        start_idx: usize,
    ) -> Result<Vec<(Vec<u8>, u32, RingTrackSource<'_>)>, BufferError> {
        let n_tracks = self.segments[start_idx].audio.len();
        if n_tracks == 0 {
            return Ok(Vec::new());
        }
        for seg in self.segments.iter().skip(start_idx) {
            if seg.audio.len() != n_tracks {
                return Err(BufferError::TrackMismatch {
                    expected: n_tracks,
                    got: seg.audio.len(),
                });
            }
        }
        let mut tracks = Vec::with_capacity(n_tracks);
        for k in 0..n_tracks {
            let mut pieces: Vec<RingPiece<'_>> = Vec::new();
            let mut map: Vec<(u32, u32)> = Vec::new();
            let mut durations: Vec<u32> = Vec::new();
            let mut sizes: Vec<u32> = Vec::new();
            let mut syncs: Vec<bool> = Vec::new();
            let mut entry: Option<Vec<u8>> = None;
            let mut common = 1u32;
            for seg in self.segments.iter().skip(start_idx) {
                let (buf, index) = match &seg.audio[k] {
                    SegmentData::Ram(bytes) => {
                        let mut idxs = mp4::demux_audio_index(bytes)?.into_iter();
                        let idx = idxs.next().ok_or_else(|| {
                            BufferError::Mp4(mp4::Mp4Error::Unsupported(
                                "audio sidecar has no soun track".into(),
                            ))
                        })?;
                        (PieceBuf::Ram(bytes.as_slice()), idx)
                    }
                    SegmentData::Disk(path) => {
                        let bytes = std::fs::read(path)?;
                        let mut idxs = mp4::demux_audio_index(&bytes)?.into_iter();
                        let idx = idxs.next().ok_or_else(|| {
                            BufferError::Mp4(mp4::Mp4Error::Unsupported(
                                "audio sidecar has no soun track".into(),
                            ))
                        })?;
                        (PieceBuf::Disk(path.clone()), idx)
                    }
                };
                match &entry {
                    None => {
                        common = index.timescale.max(1);
                        entry = Some(index.entry.clone());
                    }
                    Some(e) if e != &index.entry => {
                        return Err(BufferError::Mp4(mp4::Mp4Error::Unsupported(format!(
                            "audio track {k}: mp4a/esds entry changes across segments"
                        ))));
                    }
                    _ => {}
                }
                let scale = index.timescale.max(1);
                let pi = pieces.len() as u32;
                for (li, r) in index.samples.iter().enumerate() {
                    map.push((pi, li as u32));
                    durations
                        .push(((r.duration as u64 * common as u64) / scale as u64).max(1) as u32);
                    sizes.push(r.size as u32);
                    syncs.push(r.is_sync);
                }
                pieces.push(RingPiece {
                    buf,
                    samples: index.samples,
                });
            }
            tracks.push((
                entry.unwrap_or_default(),
                common.max(1),
                RingTrackSource {
                    pieces,
                    map,
                    durations,
                    sizes,
                    syncs,
                    scratch: RefCell::new(ScratchReader::default()),
                },
            ));
        }
        Ok(tracks)
    }

    /// Stream the ring window `[start_idx..]` straight into a faststart MP4 at
    /// `out_path` (single pass in memory; RAM segments are written in place and
    /// disk segments read sample-by-sample). Writes a sibling `.tmp` first and
    /// renames it into place, so a partial file is never visible to the UI.
    fn export_range(&self, start_idx: usize, out_path: &Path) -> Result<ExportStats, BufferError> {
        if self.segments.is_empty() || start_idx >= self.segments.len() {
            return Err(BufferError::Empty);
        }
        let (vmeta, v_src) = self.build_video_source(start_idx)?;
        let audio_tracks = self.build_audio_sources(start_idx)?;

        // Statistics derived from the metadata (identical to the old merge path).
        let video_dur_units: u64 = v_src.durations.iter().map(|&d| d as u64).sum();
        let total_samples = v_src.map.len();
        let keyframes = v_src.syncs.iter().filter(|&&s| s).count();
        let total_duration_us =
            (video_dur_units * 1_000_000 / vmeta.timescale.max(1) as u64) as i64;
        let audio_tracks_meta = audio_tracks
            .iter()
            .filter(|(_, _, src)| !src.map.is_empty())
            .count();
        let audio_samples: usize = audio_tracks.iter().map(|(_, _, src)| src.map.len()).sum();
        let video_width = vmeta.width as u32;
        let video_height = vmeta.height as u32;

        let v = mp4::StreamVideo {
            timescale: vmeta.timescale,
            width: vmeta.width,
            height: vmeta.height,
            entry_type: vmeta.entry_type,
            avcc: &vmeta.avcc,
            samples: &v_src,
        };
        let a: Vec<mp4::StreamAudio<'_>> = audio_tracks
            .iter()
            .map(|(entry, ts, src)| mp4::StreamAudio {
                timescale: *ts,
                entry,
                samples: src,
            })
            .collect();

        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp_os = out_path.as_os_str().to_owned();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);

        let file = File::create(&tmp)?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let stats = match mp4::write_multitrack_stream(&mut writer, &v, &a) {
            Ok(s) => s,
            Err(e) => {
                drop(writer);
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        };
        if let Err(e) = writer.flush() {
            drop(writer);
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        drop(writer);

        // Explicitly drop transient metadata + scratch buffers before rename so
        // the heap can be reclaimed right after Save Clip returns.
        v_src.release_scratch();
        for (_, _, src) in &audio_tracks {
            src.release_scratch();
        }
        drop(a);
        drop(audio_tracks);
        drop(v_src);
        drop(vmeta);
        let _ = stats.video_samples;

        if let Err(e) = std::fs::rename(&tmp, out_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(ExportStats {
            segments: self.segments.len() - start_idx,
            total_samples,
            keyframes,
            total_duration_us,
            audio_tracks: audio_tracks_meta,
            audio_samples,
            width: video_width,
            height: video_height,
        })
    }
}

struct RingVideoMeta {
    timescale: u32,
    width: u16,
    height: u16,
    entry_type: [u8; 4],
    avcc: Vec<u8>,
}

impl ReplayRing {
    pub fn new(cfg: BufferConfig) -> Self {
        Self {
            cfg,
            segments: VecDeque::new(),
            next_id: 0,
            next_start_us: 0,
            ram_bytes: 0,
            pinned: HashSet::new(),
        }
    }

    pub fn set_clock(&mut self, start_us: i64) {
        self.next_start_us = start_us;
    }

    /// Change the rolling window (seconds) and byte budget live (Slice 3c quick
    /// panel / config): immediately re-applies eviction with the new limits.
    /// Pinned segments are still never evicted.
    pub fn set_window(&mut self, window_seconds: u32, max_bytes: usize) {
        self.cfg.window_seconds = window_seconds;
        self.cfg.max_bytes = max_bytes;
        self.enforce_limits();
    }

    /// Switch where **subsequent** segments are stored (RAM / Disk / Hybrid).
    /// Existing segments keep their current placement; limits are re-applied.
    pub fn set_mode(&mut self, mode: BufferMode) {
        self.cfg.mode = mode;
        self.enforce_limits();
    }

    /// Current ring limits (window seconds, max bytes).
    pub fn config(&self) -> &BufferConfig {
        &self.cfg
    }

    /// Clear every bookmark pin (e.g. after the bookmarked window was exported
    /// as a clip, or when a bookmark-protected buffer hits its cap) and
    /// re-apply eviction limits so the ring rolls again.
    pub fn unpin_all(&mut self) {
        self.pinned.clear();
        for s in self.segments.iter_mut() {
            s.pinned = false;
        }
        self.enforce_limits();
    }

    pub fn len(&self) -> usize {
        self.segments.len()
    }
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    pub fn total_duration_us(&self) -> i64 {
        self.segments.iter().map(|s| s.duration_us).sum()
    }
    pub fn total_bytes(&self) -> usize {
        self.segments
            .iter()
            .map(|s| s.data.ram_len() + s.audio.iter().map(|a| a.ram_len()).sum::<usize>())
            .sum()
    }

    /// Number of audio sidecars per segment carried by the ring (0 = video only).
    pub fn audio_track_count(&self) -> usize {
        self.segments.front().map(|s| s.audio.len()).unwrap_or(0)
    }

    /// Add a freshly encoded video-only segment (its MP4 bytes). Applies mode
    /// placement, hybrid spill, and window/byte eviction (never evicting pinned
    /// segments).
    pub fn push(&mut self, mp4: Vec<u8>, duration_us: i64) -> Result<u64, BufferError> {
        self.push_multitrack(mp4, Vec::new(), duration_us)
    }

    /// Add a freshly encoded segment with per-track AAC audio sidecars (each a
    /// small `mp4a` MP4, one per audio source, in final track order). Every
    /// segment in a ring must carry the same number of audio tracks.
    pub fn push_multitrack(
        &mut self,
        mp4: Vec<u8>,
        audio_sidecars: Vec<Vec<u8>>,
        duration_us: i64,
    ) -> Result<u64, BufferError> {
        if let Some(front) = self.segments.front() {
            let expected = front.audio.len();
            if expected != audio_sidecars.len() {
                return Err(BufferError::TrackMismatch {
                    expected,
                    got: audio_sidecars.len(),
                });
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let start = self.next_start_us;
        self.next_start_us += duration_us;

        let data = self.store(id, None, &mp4)?;
        let mut audio = Vec::with_capacity(audio_sidecars.len());
        for (k, sidecar) in audio_sidecars.iter().enumerate() {
            audio.push(self.store(id, Some(k), sidecar)?);
        }
        self.ram_bytes += data.ram_len() + audio.iter().map(|a| a.ram_len()).sum::<usize>();
        self.segments.push_back(Segment {
            id,
            start_us: start,
            duration_us,
            pinned: false,
            data,
            audio,
        });
        self.enforce_limits();
        Ok(id)
    }

    /// Place bytes in RAM or on disk per the ring mode (`None` = video payload,
    /// `Some(k)` = audio sidecar track k).
    fn store(
        &self,
        id: u64,
        track: Option<usize>,
        bytes: &[u8],
    ) -> Result<SegmentData, std::io::Error> {
        let to_disk = match self.cfg.mode {
            BufferMode::Ram => false,
            BufferMode::Disk => true,
            BufferMode::Hybrid => self.ram_bytes + bytes.len() > self.cfg.hybrid_ram_cap_bytes,
        };
        if to_disk {
            Ok(SegmentData::Disk(self.write_disk_file(id, track, bytes)?))
        } else {
            Ok(SegmentData::Ram(bytes.to_vec()))
        }
    }

    fn write_disk_file(
        &self,
        id: u64,
        track: Option<usize>,
        mp4: &[u8],
    ) -> Result<PathBuf, std::io::Error> {
        std::fs::create_dir_all(&self.cfg.disk_dir)?;
        let name = match track {
            None => format!("leapa_seg_{id}.mp4"),
            Some(k) => format!("leapa_seg_{id}_a{k}.mp4"),
        };
        let path = self.cfg.disk_dir.join(name);
        std::fs::write(&path, mp4)?;
        Ok(path)
    }

    /// Pin a segment so it is never evicted (bookmark marker).
    pub fn pin(&mut self, id: u64) {
        self.pinned.insert(id);
        if let Some(s) = self.segments.iter_mut().find(|s| s.id == id) {
            s.pinned = true;
        }
    }

    /// Pin every segment overlapping `[from_us, to_us]`.
    pub fn pin_range(&mut self, from_us: i64, to_us: i64) {
        for s in self.segments.iter_mut() {
            if s.start_us < to_us && s.start_us + s.duration_us > from_us {
                s.pinned = true;
                self.pinned.insert(s.id);
            }
        }
    }

    fn remove_front(&mut self, idx: usize) {
        if let Some(s) = self.segments.remove(idx) {
            self.ram_bytes = self.ram_bytes.saturating_sub(
                s.data.ram_len() + s.audio.iter().map(|a| a.ram_len()).sum::<usize>(),
            );
            s.data.remove();
            for a in &s.audio {
                a.remove();
            }
        }
    }

    /// Evict oldest **unpinned** segments until inside the window and byte budget.
    pub fn enforce_limits(&mut self) {
        let window_us = self.cfg.window_seconds as i64 * 1_000_000;
        // First, spill RAM to disk in Hybrid mode if over cap.
        if self.cfg.mode == BufferMode::Hybrid {
            let mut i = 0;
            while self.ram_bytes > self.cfg.hybrid_ram_cap_bytes && i < self.segments.len() {
                if self.segments[i].pinned {
                    i += 1;
                    continue;
                }
                if let SegmentData::Ram(b) = &self.segments[i].data {
                    let bytes = b.clone();
                    let id = self.segments[i].id;
                    if let Ok(path) = self.write_disk_file(id, None, &bytes) {
                        self.ram_bytes -= bytes.len();
                        self.segments[i].data = SegmentData::Disk(path);
                    }
                }
                for k in 0..self.segments[i].audio.len() {
                    if let SegmentData::Ram(b) = &self.segments[i].audio[k] {
                        let bytes = b.clone();
                        let id = self.segments[i].id;
                        if let Ok(path) = self.write_disk_file(id, Some(k), &bytes) {
                            self.ram_bytes -= bytes.len();
                            self.segments[i].audio[k] = SegmentData::Disk(path);
                        }
                    }
                }
                i += 1;
            }
        }
        // Then drop oldest unpinned until within window and byte budget.
        while (self.total_duration_us() > window_us || self.total_bytes() > self.cfg.max_bytes)
            && self.segments.len() > 1
        {
            match self.segments.front() {
                Some(s) if s.pinned => break, // never evict a pinned head
                Some(_) => self.remove_front(0),
                None => break,
            }
        }
    }

    /// Losslessly stitch all buffered segments into one playable MP4 at `out_path`
    /// (multi-track when the segments carry audio sidecars; faststart in both cases).
    pub fn export(&self, out_path: &Path) -> Result<ExportStats, BufferError> {
        self.export_range(0, out_path)
    }

    /// Export only the newest segments that fit inside `window_seconds`
    /// (always at least the newest segment). Save Clip uses this so a shrunken
    /// replay window can never export older footage that is still pinned or
    /// pending eviction.
    pub fn export_windowed(
        &self,
        out_path: &Path,
        window_seconds: u32,
    ) -> Result<ExportStats, BufferError> {
        self.export_range(self.window_start_index(window_seconds), out_path)
    }

    /// Index of the oldest segment contained in the newest `window_seconds`.
    pub fn window_start_index(&self, window_seconds: u32) -> usize {
        if self.segments.is_empty() {
            return 0;
        }
        let window_us = window_seconds.max(1) as i64 * 1_000_000;
        let mut acc = 0i64;
        let mut start = self.segments.len() - 1;
        for i in (0..self.segments.len()).rev() {
            let d = self.segments[i].duration_us.max(0);
            if acc > 0 && acc + d > window_us {
                break;
            }
            acc += d;
            start = i;
        }
        start
    }

    /// Demux + merge all segments into one continuous [`VideoParams`] (pure core of
    /// [`ReplayRing::export`]). Rescales per-segment durations onto a common
    /// timescale and asserts no frame gap at boundaries.
    pub fn merge(&self) -> Result<VideoParams, BufferError> {
        self.merge_from(0)
    }

    /// Merge segments from `start_idx` to the newest one.
    pub fn merge_from(&self, start_idx: usize) -> Result<VideoParams, BufferError> {
        if self.segments.is_empty() || start_idx >= self.segments.len() {
            return Err(BufferError::Empty);
        }
        let mut merged: Option<VideoParams> = None;
        for seg in self.segments.iter().skip(start_idx) {
            let bytes = seg.data.bytes()?;
            let vp = demux(&bytes)?;
            match &mut merged {
                None => merged = Some(vp),
                Some(acc) => {
                    let scale = vp.timescale.max(1);
                    let common = acc.timescale.max(1);
                    for s in vp.samples {
                        let d = (s.duration as u64 * common as u64 / scale as u64).max(1) as u32;
                        acc.samples.push(Sample {
                            data: s.data,
                            duration: d,
                            is_sync: s.is_sync,
                        });
                    }
                }
            }
        }
        let params = merged.unwrap();
        Ok(params)
    }

    /// Demux + merge the audio sidecars of every segment, one [`AudioParams`] per
    /// audio track (in track order). Returns an empty vec for a video-only ring.
    /// Each track's `entry` (`mp4a` + `esds`) is taken from the first segment and
    /// must match in later segments; samples are appended in segment order with
    /// durations rescaled onto the track's common timescale.
    pub fn merge_audio(&self) -> Result<Vec<AudioParams>, BufferError> {
        self.merge_audio_from(0)
    }

    /// Merge audio sidecars from `start_idx` to the newest segment.
    pub fn merge_audio_from(&self, start_idx: usize) -> Result<Vec<AudioParams>, BufferError> {
        if self.segments.is_empty() || start_idx >= self.segments.len() {
            return Err(BufferError::Empty);
        }
        let n_tracks = self.segments[start_idx].audio.len();
        if n_tracks == 0 {
            return Ok(Vec::new());
        }
        let mut merged: Vec<AudioParams> = Vec::with_capacity(n_tracks);
        for seg in self.segments.iter().skip(start_idx) {
            if seg.audio.len() != n_tracks {
                return Err(BufferError::TrackMismatch {
                    expected: n_tracks,
                    got: seg.audio.len(),
                });
            }
            for k in 0..n_tracks {
                let bytes = seg.audio[k].bytes()?;
                let tracks = demux_audio_tracks(&bytes)?;
                let ap = tracks.into_iter().next().ok_or_else(|| {
                    BufferError::Mp4(mp4::Mp4Error::Unsupported(
                        "audio sidecar has no soun track".into(),
                    ))
                })?;
                if merged.len() == k {
                    merged.push(ap);
                    continue;
                }
                let acc = &mut merged[k];
                if acc.entry != ap.entry {
                    return Err(BufferError::Mp4(mp4::Mp4Error::Unsupported(format!(
                        "audio track {k}: mp4a/esds entry changes across segments"
                    ))));
                }
                let scale = ap.timescale.max(1);
                let common = acc.timescale.max(1);
                for s in ap.samples {
                    let d = (s.duration as u64 * common as u64 / scale as u64).max(1) as u32;
                    acc.samples.push(Sample {
                        data: s.data,
                        duration: d,
                        is_sync: s.is_sync,
                    });
                }
            }
        }
        Ok(merged)
    }
}

/// Verify a merged sample stream has monotonic, gap-free presentation timing.
/// Returns the cumulative duration in timescale units.
pub fn assert_continuous_timing(samples: &[Sample]) -> Result<u64, BufferError> {
    let mut acc = 0u64;
    for s in samples {
        if s.duration == 0 {
            return Err(BufferError::Mp4(mp4::Mp4Error::Unsupported(
                "zero-duration sample".into(),
            )));
        }
        acc += s.duration as u64;
    }
    Ok(acc)
}

/// Number of segments needed to cover `window_seconds` given a GOP length.
pub fn segments_for_window(window_seconds: u32, gop_seconds: f32) -> usize {
    if gop_seconds <= 0.0 {
        return 1;
    }
    ((window_seconds as f32 / gop_seconds).ceil() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::mux_multitrack;

    fn seg_bytes(dur: u32) -> Vec<u8> {
        // Build a tiny valid MP4 via the muxer so the ring can demux it.
        let params = VideoParams {
            timescale: 30,
            width: 64,
            height: 64,
            entry_type: *b"avc1",
            avcc: mp4::box_of(
                b"avcC",
                &[0x01, 0x42, 0x00, 0x1e, 0xff, 0xe1, 0x00, 0x02, 0x67, 0x42],
            ),
            samples: (0..dur)
                .map(|i| Sample {
                    data: vec![0, 0, 0, 2, 0x65, i as u8],
                    duration: 1,
                    is_sync: i == 0,
                })
                .collect(),
        };
        mux_multitrack(&params, &[])
    }

    /// Build an audio-sidecar MP4 (one mp4a track) via the multi-track muxer with
    /// a throwaway video track; `demux_audio_tracks` ignores non-`soun` tracks.
    fn audio_sidecar(tag: u8, frames: usize, seq_base: u8) -> Vec<u8> {
        let dummy_video = VideoParams {
            timescale: 30,
            width: 16,
            height: 16,
            entry_type: *b"avc1",
            avcc: mp4::box_of(
                b"avcC",
                &[0x01, 0x42, 0x00, 0x1e, 0xff, 0xe1, 0x00, 0x02, 0x67, 0x42],
            ),
            samples: vec![Sample {
                data: vec![0, 0, 0, 2, 0x65, 0],
                duration: 1,
                is_sync: true,
            }],
        };
        let mut entry_body = vec![0u8; 28];
        entry_body[0] = tag;
        let audio = AudioParams {
            timescale: 48_000,
            entry: mp4::box_of(b"mp4a", &entry_body),
            samples: (0..frames)
                .map(|i| Sample {
                    data: vec![tag, seq_base, i as u8, 0x00],
                    duration: 1024,
                    is_sync: true,
                })
                .collect(),
        };
        mux_multitrack(&dummy_video, &[audio])
    }

    fn ram_ring() -> ReplayRing {
        ReplayRing::new(BufferConfig {
            mode: BufferMode::Ram,
            window_seconds: 600,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: std::env::temp_dir(),
        })
    }

    #[test]
    fn segment_count() {
        assert_eq!(segments_for_window(120, 2.0), 60);
    }

    #[test]
    fn window_eviction_respects_pinning() {
        let mut ring = ReplayRing::new(BufferConfig {
            mode: BufferMode::Ram,
            window_seconds: 2, // 2s window
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: PathBuf::from("."),
        });
        // Each segment is ~1s (30 frames @30fps timescale=30, dur=1 each => 30/30=1s).
        let id0 = ring.push(seg_bytes(30), 1_000_000).unwrap();
        // Pin the head BEFORE pushing past the window: it must survive eviction.
        ring.pin(id0);
        let _id1 = ring.push(seg_bytes(30), 1_000_000).unwrap();
        let _id2 = ring.push(seg_bytes(30), 1_000_000).unwrap(); // 3s > 2s window
        // The pinned head blocks eviction, so it is still present and pinned.
        assert!(ring.segments.iter().any(|s| s.id == id0 && s.pinned));
        // An unpinned ring (fresh) DOES evict to the window.
        let mut open = ReplayRing::new(BufferConfig {
            mode: BufferMode::Ram,
            window_seconds: 2,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: PathBuf::from("."),
        });
        let first = open.push(seg_bytes(30), 1_000_000).unwrap();
        open.push(seg_bytes(30), 1_000_000).unwrap();
        open.push(seg_bytes(30), 1_000_000).unwrap();
        assert!(open.total_duration_us() <= 2_000_000 + 1);
        assert!(!open.segments.iter().any(|s| s.id == first));
    }

    #[test]
    fn windowed_export_never_exceeds_shrunk_window_even_when_pinned() {
        let mut ring = ram_ring();
        for _ in 0..6 {
            ring.push(seg_bytes(30), 1_000_000).unwrap(); // 6 x 1s
        }
        assert_eq!(ring.window_start_index(4), 2);
        assert_eq!(ring.window_start_index(60), 0);
        assert_eq!(ring.window_start_index(1), 5);
        // Pin everything (bookmark), shrink window: eviction is blocked by the
        // pinned head, but the windowed export still reports only the newest 3 s.
        ring.pin_range(0, ring.total_duration_us());
        ring.set_window(3, usize::MAX);
        ring.enforce_limits();
        assert_eq!(ring.len(), 6, "pinned segments survive eviction");
        let dir = std::env::temp_dir().join("leapa_ring_windowed_export_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("windowed.mp4");
        let stats = ring.export_windowed(&out, 3).unwrap();
        assert_eq!(stats.segments, 3);
        assert!(
            stats.total_duration_us <= 3_000_000,
            "export capped at the configured window, got {} us",
            stats.total_duration_us
        );
        let bytes = std::fs::read(&out).unwrap();
        let v = demux(&bytes).unwrap();
        let total: u64 = v.samples.iter().map(|s| s.duration as u64).sum();
        assert!(total * 1_000_000 / v.timescale as u64 <= 3_000_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_stitches_losslessly_and_continuous() {
        let dir = std::env::temp_dir();
        let mut ring = ReplayRing::new(BufferConfig {
            mode: BufferMode::Ram,
            window_seconds: 600,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: dir.clone(),
        });
        ring.push(seg_bytes(30), 1_000_000).unwrap();
        ring.push(seg_bytes(30), 1_000_000).unwrap();
        let merged = ring.merge().unwrap();
        assert_eq!(merged.samples.len(), 60);
        assert_continuous_timing(&merged.samples).unwrap();

        let out = dir.join("leapa_ring_test.mp4");
        let stats = ring.export(&out).unwrap();
        assert_eq!(stats.total_samples, 60);
        assert_eq!(stats.segments, 2);
        assert_eq!(stats.audio_tracks, 0);
        // Re-demux the stitched file to confirm it is a valid single MP4.
        let back = demux(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(back.samples.len(), 60);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn multitrack_export_merges_audio_sidecars_in_track_and_segment_order() {
        let dir = std::env::temp_dir();
        let mut ring = ram_ring();
        // 2 segments, each with 30 video frames and 2 audio tracks (2 and 1 AAC frames).
        ring.push_multitrack(
            seg_bytes(30),
            vec![audio_sidecar(0xA0, 2, 0x10), audio_sidecar(0xB0, 1, 0x20)],
            1_000_000,
        )
        .unwrap();
        ring.push_multitrack(
            seg_bytes(30),
            vec![audio_sidecar(0xA0, 2, 0x30), audio_sidecar(0xB0, 1, 0x40)],
            1_000_000,
        )
        .unwrap();
        assert_eq!(ring.audio_track_count(), 2);

        let merged_audio = ring.merge_audio().unwrap();
        assert_eq!(merged_audio.len(), 2);
        assert_eq!(merged_audio[0].samples.len(), 4);
        assert_eq!(merged_audio[1].samples.len(), 2);
        // Track 0 segment 1 samples follow segment 0 samples without a gap.
        assert_eq!(merged_audio[0].samples[0].data, vec![0xA0, 0x10, 0, 0]);
        assert_eq!(merged_audio[0].samples[3].data, vec![0xA0, 0x30, 1, 0]);
        assert_eq!(merged_audio[1].samples[1].data, vec![0xB0, 0x40, 0, 0]);
        // Durations are continuous (all 1024 here).
        let total: u64 = merged_audio[0]
            .samples
            .iter()
            .map(|s| s.duration as u64)
            .sum();
        assert_eq!(total, 4 * 1024);

        let out = dir.join("leapa_ring_multitrack_test.mp4");
        let stats = ring.export(&out).unwrap();
        assert_eq!(stats.segments, 2);
        assert_eq!(stats.total_samples, 60);
        assert_eq!(stats.audio_tracks, 2);
        assert_eq!(stats.audio_samples, 6);

        let bytes = std::fs::read(&out).unwrap();
        let txt = String::from_utf8_lossy(&bytes);
        assert!(
            txt.find("moov").unwrap() < txt.find("mdat").unwrap(),
            "faststart"
        );
        let v = demux(&bytes).unwrap();
        assert_eq!(v.samples.len(), 60);
        let tracks = demux_audio_tracks(&bytes).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].samples.len(), 4);
        assert_eq!(tracks[1].samples.len(), 2);
        assert_eq!(tracks[0].samples[0].data, merged_audio[0].samples[0].data);
        assert_eq!(tracks[1].samples[1].data, merged_audio[1].samples[1].data);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn push_multitrack_rejects_track_count_mismatch() {
        let mut ring = ram_ring();
        ring.push_multitrack(seg_bytes(30), vec![audio_sidecar(1, 1, 0)], 1_000_000)
            .unwrap();
        let err = ring.push_multitrack(seg_bytes(30), Vec::new(), 1_000_000);
        assert!(matches!(
            err,
            Err(BufferError::TrackMismatch {
                expected: 1,
                got: 0
            })
        ));
    }

    #[test]
    fn disk_mode_keeps_audio_sidecars_on_disk_and_cleans_up() {
        let dir = std::env::temp_dir().join("leapa_ring_disk_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut ring = ReplayRing::new(BufferConfig {
            mode: BufferMode::Disk,
            window_seconds: 2,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: dir.clone(),
        });
        ring.push_multitrack(seg_bytes(30), vec![audio_sidecar(1, 1, 0)], 1_000_000)
            .unwrap();
        assert_eq!(ring.total_bytes(), 0, "disk segments do not count as RAM");
        let merged_audio = ring.merge_audio().unwrap();
        assert_eq!(merged_audio[0].samples.len(), 1);
        // evict: push 3 x 1s into a 2s window -> oldest segment (id 0) removed with files
        ring.push_multitrack(seg_bytes(30), vec![audio_sidecar(1, 1, 0)], 1_000_000)
            .unwrap();
        ring.push_multitrack(seg_bytes(30), vec![audio_sidecar(1, 1, 0)], 1_000_000)
            .unwrap();
        assert!(!dir.join("leapa_seg_0.mp4").exists());
        assert!(!dir.join("leapa_seg_0_a0.mp4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unpin_all_releases_bookmark_protection_and_restores_eviction() {
        let mut ring = ReplayRing::new(BufferConfig {
            mode: BufferMode::Ram,
            window_seconds: 2,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: std::path::PathBuf::from("."),
        });
        ring.push(seg_bytes(30), 1_000_000).unwrap();
        ring.pin_range(0, 1_000_000); // bookmark everything buffered
        ring.push(seg_bytes(30), 1_000_000).unwrap();
        ring.push(seg_bytes(30), 1_000_000).unwrap();
        // Pinned head blocks eviction: the ring grows past the 2 s window.
        assert_eq!(ring.len(), 3);
        ring.unpin_all();
        // Protection released: the ring rolls back to the 2 s window.
        assert_eq!(ring.len(), 2);
        assert!(ring.total_duration_us() <= 2_000_000);
    }

    #[test]
    fn set_window_evicts_live_and_set_mode_applies_to_new_segments() {
        let dir = std::env::temp_dir().join("leapa_ring_setwindow_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut ring = ReplayRing::new(BufferConfig {
            mode: BufferMode::Ram,
            window_seconds: 600,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: dir.clone(),
        });
        for _ in 0..4 {
            ring.push(seg_bytes(30), 1_000_000).unwrap(); // 4 x 1s
        }
        assert_eq!(ring.len(), 4);
        // Shrink the window to 2 s: the two oldest segments are evicted at once.
        ring.set_window(2, usize::MAX);
        assert_eq!(ring.len(), 2);
        assert!(ring.total_duration_us() <= 2_000_000);
        assert_eq!(ring.config().window_seconds, 2);
        // Switch to Disk: subsequent segments go to disk, older RAM ones stay in RAM.
        ring.set_mode(BufferMode::Disk);
        ring.push(seg_bytes(30), 1_000_000).unwrap();
        assert_eq!(ring.config().mode, BufferMode::Disk);
        assert!(
            dir.join("leapa_seg_4.mp4").exists(),
            "new segment written to disk"
        );
        // Window is 2 s, so pushing the 5th second evicts the oldest again.
        assert_eq!(ring.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_export_matches_in_memory_merge_bytes() {
        let dir = std::env::temp_dir().join("leapa_ring_stream_ram_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut ring = ReplayRing::new(BufferConfig {
            mode: BufferMode::Ram,
            window_seconds: 600,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: dir.clone(),
        });
        for seq in 0..2u8 {
            ring.push_multitrack(
                seg_bytes(30),
                vec![audio_sidecar(1, 2, seq), audio_sidecar(2, 1, seq)],
                1_000_000,
            )
            .unwrap();
        }
        let merged_v = ring.merge().unwrap();
        let merged_a = ring.merge_audio().unwrap();
        let expected = mux_multitrack(&merged_v, &merged_a);

        let out = dir.join("leapa_stream_ram.mp4");
        let stats = ring.export(&out).unwrap();
        assert_eq!(stats.segments, 2);
        assert_eq!(stats.total_samples, 60);
        assert_eq!(stats.keyframes, 2);
        assert_eq!(stats.audio_tracks, 2);
        assert_eq!(stats.audio_samples, 6);
        assert_eq!(stats.total_duration_us, 2_000_000);

        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(
            bytes, expected,
            "streaming export must be byte-identical to the in-memory mux"
        );
        let mut tmp_os = out.as_os_str().to_owned();
        tmp_os.push(".tmp");
        assert!(
            !PathBuf::from(tmp_os).exists(),
            "no .tmp leftovers after rename"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_mode_streaming_export_matches_in_memory_and_leaves_no_tmp() {
        let dir = std::env::temp_dir().join("leapa_ring_stream_disk_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut ring = ReplayRing::new(BufferConfig {
            mode: BufferMode::Disk,
            window_seconds: 600,
            max_bytes: usize::MAX,
            hybrid_ram_cap_bytes: usize::MAX,
            disk_dir: dir.clone(),
        });
        for seq in 0..3u8 {
            ring.push_multitrack(
                seg_bytes(30),
                vec![audio_sidecar(1, 2, seq), audio_sidecar(2, 1, seq)],
                1_000_000,
            )
            .unwrap();
        }
        let merged_v = ring.merge().unwrap();
        let merged_a = ring.merge_audio().unwrap();
        let expected = mux_multitrack(&merged_v, &merged_a);

        let out = dir.join("nested").join("leapa_stream_disk.mp4");
        let stats = ring.export(&out).unwrap();
        assert_eq!(stats.segments, 3);
        assert_eq!(stats.total_samples, 90);
        assert_eq!(stats.keyframes, 3);
        assert_eq!(stats.audio_tracks, 2);
        assert_eq!(stats.audio_samples, 9);
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(
            bytes, expected,
            "disk-segment streaming export must match the in-memory mux"
        );
        // Re-demux the streamed file to be sure the faststart layout is valid.
        let v = demux(&bytes).unwrap();
        assert_eq!(v.samples.len(), 90);
        assert_eq!(demux_audio_tracks(&bytes).unwrap().len(), 2);
        let mut tmp_os = out.as_os_str().to_owned();
        tmp_os.push(".tmp");
        assert!(
            !PathBuf::from(tmp_os).exists(),
            "no .tmp leftovers after rename"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
