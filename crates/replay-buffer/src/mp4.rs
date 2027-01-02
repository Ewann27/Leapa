//! Minimal ISO-BMFF (MP4) reader/writer for **lossless segment stitching**.
//!
//! Two things live here:
//! - the single-video-track path (`demux` / `mux`): `avc1`/`avcC` (H.264) or
//!   `hvc1`/`hvcC` (HEVC) exactly as the MF Sink Writer produces it;
//! - the multi-track path (`demux_audio_tracks` / `mux_multitrack`): one video
//!   track plus **N `mp4a` audio tracks** (AAC-LC, one per audio source). Each
//!   audio track's sample entry (`mp4a` + `esds`) is carried verbatim from the
//!   per-track sidecar MP4s produced by the MF AAC sink writer, and every
//!   track's samples are concatenated in segment order so the result plays with
//!   continuous, monotonic timestamps and a faststart (`moov` before `mdat`)
//!   layout.
//!
//! **No re-encoding** happens, so quality is preserved bit-for-bit.

use std::collections::HashSet;
use std::io::Write;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Mp4Error {
    #[error("no moov/mdat found")]
    NotMp4,
    #[error("unsupported mp4 structure: {0}")]
    Unsupported(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// One access unit (video AU or audio frame) in its file-native form
/// (H.264/HEVC: 4-byte big-endian length prefix + NALs; AAC: one raw frame).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub data: Vec<u8>,
    /// Duration in timescale units.
    pub duration: u32,
    pub is_sync: bool,
}

/// Decoded video parameters extracted from an MP4 segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoParams {
    pub timescale: u32,
    pub width: u16,
    pub height: u16,
    /// Sample-entry fourcc actually used (`avc1`/`avc3`/`h264` or `hvc1`/`hev1`).
    pub entry_type: [u8; 4],
    /// Raw codec-config box bytes kept verbatim (`avcC` or `hvcC`).
    pub avcc: Vec<u8>,
    pub samples: Vec<Sample>,
}

/// One audio track (`mp4a` sample entry + its samples) extracted from an MP4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioParams {
    /// Media timescale (typically the sample rate, e.g. 48000).
    pub timescale: u32,
    /// The complete `mp4a` sample-entry box (size + `mp4a` + fields + `esds`),
    /// kept verbatim so any AAC-LC configuration / `esds` descriptor survives.
    pub entry: Vec<u8>,
    pub samples: Vec<Sample>,
}

/// Metadata of one sample: byte range inside the source MP4 buffer plus timing
/// and sync flag. No payload bytes are copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleRef {
    pub offset: usize,
    pub size: usize,
    pub duration: u32,
    pub is_sync: bool,
}

/// Zero-copy demux result for the video track of an MP4 buffer.
#[derive(Debug, Clone)]
pub struct VideoIndex {
    pub timescale: u32,
    pub width: u16,
    pub height: u16,
    pub entry_type: [u8; 4],
    /// Codec config box (incl. header), copied from the (small) `stsd`.
    pub avcc: Vec<u8>,
    pub samples: Vec<SampleRef>,
}

/// Zero-copy demux result for one `mp4a` track of an MP4 buffer.
#[derive(Debug, Clone)]
pub struct AudioIndex {
    pub timescale: u32,
    /// Complete `mp4a` sample-entry box, copied from the (small) `stsd`.
    pub entry: Vec<u8>,
    pub samples: Vec<SampleRef>,
}

// --- little helpers -------------------------------------------------------

fn be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn be64(b: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
fn be16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}
fn fourcc(b: &[u8], off: usize) -> [u8; 4] {
    [b[off], b[off + 1], b[off + 2], b[off + 3]]
}

/// Parse an ISO-BMFF box header at `p`: returns `(payload_start, box_end, type)`.
/// Handles 32-bit sizes, 64-bit `largesize` (`size == 1`) and size 0 ("to end").
fn box_at(buf: &[u8], p: usize, end: usize) -> Option<(usize, usize, [u8; 4])> {
    if p + 8 > end {
        return None;
    }
    let size32 = be32(buf, p) as u64;
    let ty = fourcc(buf, p + 4);
    let (header, size) = if size32 == 1 {
        if p + 16 > end {
            return None;
        }
        (16usize, be64(buf, p + 8))
    } else if size32 == 0 {
        (8usize, (end - p) as u64)
    } else {
        (8usize, size32)
    };
    if size < header as u64 {
        return None;
    }
    let box_end = p.checked_add(usize::try_from(size).ok()?)?;
    if box_end > end {
        return None;
    }
    Some((p + header, box_end, ty))
}

/// Scan a byte range for a box by type (works even mid-structure, e.g. finding
/// `avcC` after the fixed VisualSampleEntry header). Returns (size_field_off, box_end).
fn scan_box(buf: &[u8], start: usize, end: usize, ty: &[u8; 4]) -> Option<(usize, usize)> {
    let mut p = start;
    while p + 8 <= end {
        if &buf[p + 4..p + 8] == ty {
            let size32 = be32(buf, p) as u64;
            let (header, size) = if size32 == 1 && p + 16 <= end {
                (16u64, be64(buf, p + 8))
            } else {
                (8u64, size32)
            };
            if size >= header && size <= (end - p) as u64 {
                return Some((p, p + size as usize));
            }
        }
        p += 1;
    }
    None
}

/// A box in `buf[start..end]` located by type; returns (body_start, body_end).
/// For `fullbox` containers the caller skips the 4-byte version/flags itself.
fn find_box(buf: &[u8], start: usize, end: usize, ty: &[u8; 4]) -> Option<(usize, usize)> {
    let mut p = start;
    while p + 8 <= end {
        let (body_s, box_e, bt) = box_at(buf, p, end)?;
        if &bt == ty {
            return Some((body_s, box_e));
        }
        p = box_e;
    }
    None
}

/// Direct child boxes of `buf[start..end]` whose type is `ty`; each returned
/// range is the box body, matching [`find_box`].
fn find_boxes(buf: &[u8], start: usize, end: usize, ty: &[u8; 4]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut p = start;
    while p + 8 <= end {
        let Some((body_s, box_e, bt)) = box_at(buf, p, end) else {
            break;
        };
        if &bt == ty {
            out.push((body_s, box_e));
        }
        p = box_e;
    }
    out
}

/// Locate `moov` and `mdat`; returns (moov body range, mdat body end).
fn locate(buf: &[u8]) -> Result<((usize, usize), usize), Mp4Error> {
    let (moov_s, moov_e) = find_box(buf, 0, buf.len(), b"moov").ok_or(Mp4Error::NotMp4)?;
    let (_mdat_s, mdat_e) = find_box(buf, 0, buf.len(), b"mdat").ok_or(Mp4Error::NotMp4)?;
    Ok(((moov_s, moov_e), mdat_e))
}

struct TrakInfo {
    mdia_s: usize,
    mdia_e: usize,
    timescale: u32,
    handler: [u8; 4],
}

fn trak_info(buf: &[u8], trak_s: usize, trak_e: usize) -> Result<TrakInfo, Mp4Error> {
    let (mdia_s, mdia_e) = find_box(buf, trak_s, trak_e, b"mdia").ok_or(Mp4Error::NotMp4)?;
    let (mdhd_s, _mdhd_e) = find_box(buf, mdia_s, mdia_e, b"mdhd").ok_or(Mp4Error::NotMp4)?;
    // `mdhd` is a fullbox: v0 -> timescale at +12, v1 -> at +20.
    let timescale = if buf[mdhd_s] == 1 {
        be32(buf, mdhd_s + 20)
    } else {
        be32(buf, mdhd_s + 12)
    };
    let (hdlr_s, _hdlr_e) = find_box(buf, mdia_s, mdia_e, b"hdlr").ok_or(Mp4Error::NotMp4)?;
    // `hdlr` fullbox: version/flags(4) + pre_defined(4) + handler_type(4).
    let handler = fourcc(buf, hdlr_s + 8);
    Ok(TrakInfo {
        mdia_s,
        mdia_e,
        timescale: timescale.max(1),
        handler,
    })
}

/// Look up `stbl` for a track: `mdia -> minf -> stbl`.
fn track_stbl(buf: &[u8], info: &TrakInfo) -> Result<(usize, usize), Mp4Error> {
    let (minf_s, minf_e) =
        find_box(buf, info.mdia_s, info.mdia_e, b"minf").ok_or(Mp4Error::NotMp4)?;
    find_box(buf, minf_s, minf_e, b"stbl").ok_or(Mp4Error::NotMp4)
}

/// Read `stsz` + `stts` + `stsc` + `stco`/`co64` (+ optional `stss`) from the
/// sample table and materialize every sample's bytes.
fn read_sample_table(
    buf: &[u8],
    stbl_s: usize,
    stbl_e: usize,
    mdat_e: usize,
    use_stss: bool,
) -> Result<Vec<Sample>, Mp4Error> {
    // stsz -> sample sizes.
    let (stsz_s, _stsz_e) = find_box(buf, stbl_s, stbl_e, b"stsz").ok_or(Mp4Error::NotMp4)?;
    let uniform = be32(buf, stsz_s + 4);
    let count = be32(buf, stsz_s + 8) as usize;
    let mut sizes = Vec::with_capacity(count);
    if uniform == 0 {
        for i in 0..count {
            sizes.push(be32(buf, stsz_s + 12 + i * 4) as usize);
        }
    } else {
        sizes = vec![uniform as usize; count];
    }

    // stts -> per-sample durations.
    let (stts_s, _stts_e) = find_box(buf, stbl_s, stbl_e, b"stts").ok_or(Mp4Error::NotMp4)?;
    let n_entries = be32(buf, stts_s + 4) as usize;
    let mut durations: Vec<u32> = Vec::with_capacity(count);
    for e in 0..n_entries {
        let c = be32(buf, stts_s + 8 + e * 8) as usize;
        let d = be32(buf, stts_s + 8 + e * 8 + 4);
        for _ in 0..c {
            durations.push(d);
        }
    }

    // stss -> sync sample indices (1-based). Absent => all sync.
    let sync_set: HashSet<u32> = if use_stss {
        match find_box(buf, stbl_s, stbl_e, b"stss") {
            Some((s, _)) => {
                let n = be32(buf, s + 4) as usize;
                (0..n).map(|i| be32(buf, s + 8 + i * 4)).collect()
            }
            None => (1..=count as u32).collect(),
        }
    } else {
        (1..=count as u32).collect()
    };

    // stco (32-bit) or co64 (64-bit) -> chunk file offsets.
    let chunk_offsets: Vec<usize> =
        if let Some((stco_s, _)) = find_box(buf, stbl_s, stbl_e, b"stco") {
            let n_chunks = be32(buf, stco_s + 4) as usize;
            (0..n_chunks)
                .map(|i| be32(buf, stco_s + 8 + i * 4) as usize)
                .collect()
        } else if let Some((co64_s, _)) = find_box(buf, stbl_s, stbl_e, b"co64") {
            let n_chunks = be32(buf, co64_s + 4) as usize;
            (0..n_chunks)
                .map(|i| be64(buf, co64_s + 8 + i * 8) as usize)
                .collect()
        } else {
            return Err(Mp4Error::NotMp4);
        };

    // stsc -> (first_chunk, samples_per_chunk, sample_description_index).
    let (stsc_s, _stsc_e) = find_box(buf, stbl_s, stbl_e, b"stsc").ok_or(Mp4Error::NotMp4)?;
    let n_sc = be32(buf, stsc_s + 4) as usize;
    let mut sc: Vec<(u32, u32)> = Vec::new();
    for i in 0..n_sc {
        let fc = be32(buf, stsc_s + 8 + i * 12);
        let spc = be32(buf, stsc_s + 8 + i * 12 + 4);
        sc.push((fc, spc));
    }

    // Build per-sample (offset,size).
    let mut samples = Vec::with_capacity(count);
    let mut sample_idx = 0usize; // 0-based
    for (ci, &coff) in chunk_offsets.iter().enumerate() {
        let chunk_no = ci as u32 + 1;
        let spc = samples_per_chunk(&sc, chunk_no);
        let mut off = coff;
        for _ in 0..spc {
            if sample_idx >= count {
                break;
            }
            let size = sizes[sample_idx];
            if off + size > mdat_e {
                return Err(Mp4Error::Unsupported("sample beyond mdat".into()));
            }
            let data = buf[off..off + size].to_vec();
            samples.push(Sample {
                data,
                duration: durations.get(sample_idx).copied().unwrap_or(1),
                is_sync: sync_set.contains(&(sample_idx as u32 + 1)),
            });
            off += size;
            sample_idx += 1;
        }
    }
    if sample_idx != count {
        return Err(Mp4Error::Unsupported(format!(
            "sample count mismatch: got {sample_idx} expected {count}"
        )));
    }
    Ok(samples)
}

/// Like [`read_sample_table`] but returns [`SampleRef`] byte ranges instead of
/// copying the sample payloads (zero-copy index for the streaming save path).
fn read_sample_refs(
    buf: &[u8],
    stbl_s: usize,
    stbl_e: usize,
    mdat_e: usize,
    use_stss: bool,
) -> Result<Vec<SampleRef>, Mp4Error> {
    // stsz -> sample sizes.
    let (stsz_s, _stsz_e) = find_box(buf, stbl_s, stbl_e, b"stsz").ok_or(Mp4Error::NotMp4)?;
    let uniform = be32(buf, stsz_s + 4);
    let count = be32(buf, stsz_s + 8) as usize;
    let mut sizes = Vec::with_capacity(count);
    if uniform == 0 {
        for i in 0..count {
            sizes.push(be32(buf, stsz_s + 12 + i * 4) as usize);
        }
    } else {
        sizes = vec![uniform as usize; count];
    }

    // stts -> per-sample durations.
    let (stts_s, _stts_e) = find_box(buf, stbl_s, stbl_e, b"stts").ok_or(Mp4Error::NotMp4)?;
    let n_entries = be32(buf, stts_s + 4) as usize;
    let mut durations: Vec<u32> = Vec::with_capacity(count);
    for e in 0..n_entries {
        let c = be32(buf, stts_s + 8 + e * 8) as usize;
        let d = be32(buf, stts_s + 8 + e * 8 + 4);
        for _ in 0..c {
            durations.push(d);
        }
    }

    // stss -> sync sample indices (1-based). Absent => all sync.
    let sync_set: HashSet<u32> = if use_stss {
        match find_box(buf, stbl_s, stbl_e, b"stss") {
            Some((s, _)) => {
                let n = be32(buf, s + 4) as usize;
                (0..n).map(|i| be32(buf, s + 8 + i * 4)).collect()
            }
            None => (1..=count as u32).collect(),
        }
    } else {
        (1..=count as u32).collect()
    };

    // stco (32-bit) or co64 (64-bit) -> chunk file offsets.
    let chunk_offsets: Vec<usize> =
        if let Some((stco_s, _)) = find_box(buf, stbl_s, stbl_e, b"stco") {
            let n_chunks = be32(buf, stco_s + 4) as usize;
            (0..n_chunks)
                .map(|i| be32(buf, stco_s + 8 + i * 4) as usize)
                .collect()
        } else if let Some((co64_s, _)) = find_box(buf, stbl_s, stbl_e, b"co64") {
            let n_chunks = be32(buf, co64_s + 4) as usize;
            (0..n_chunks)
                .map(|i| be64(buf, co64_s + 8 + i * 8) as usize)
                .collect()
        } else {
            return Err(Mp4Error::NotMp4);
        };

    // stsc -> (first_chunk, samples_per_chunk, sample_description_index).
    let (stsc_s, _stsc_e) = find_box(buf, stbl_s, stbl_e, b"stsc").ok_or(Mp4Error::NotMp4)?;
    let n_sc = be32(buf, stsc_s + 4) as usize;
    let mut sc: Vec<(u32, u32)> = Vec::new();
    for i in 0..n_sc {
        let fc = be32(buf, stsc_s + 8 + i * 12);
        let spc = be32(buf, stsc_s + 8 + i * 12 + 4);
        sc.push((fc, spc));
    }

    // Build per-sample (offset,size,duration,sync).
    let mut refs = Vec::with_capacity(count);
    let mut sample_idx = 0usize; // 0-based
    for (ci, &coff) in chunk_offsets.iter().enumerate() {
        let chunk_no = ci as u32 + 1;
        let spc = samples_per_chunk(&sc, chunk_no);
        let mut off = coff;
        for _ in 0..spc {
            if sample_idx >= count {
                break;
            }
            let size = sizes[sample_idx];
            let end = off
                .checked_add(size)
                .ok_or_else(|| Mp4Error::Unsupported("sample offset overflow".into()))?;
            if end > mdat_e {
                return Err(Mp4Error::Unsupported("sample beyond mdat".into()));
            }
            refs.push(SampleRef {
                offset: off,
                size,
                duration: durations.get(sample_idx).copied().unwrap_or(1),
                is_sync: sync_set.contains(&(sample_idx as u32 + 1)),
            });
            off = end;
            sample_idx += 1;
        }
    }
    if sample_idx != count {
        return Err(Mp4Error::Unsupported(format!(
            "sample count mismatch: got {sample_idx} expected {count}"
        )));
    }
    Ok(refs)
}

fn samples_per_chunk(sc: &[(u32, u32)], chunk: u32) -> u32 {
    let mut spc = sc.first().map(|x| x.1).unwrap_or(1);
    for &(fc, s) in sc {
        if chunk >= fc {
            spc = s;
        } else {
            break;
        }
    }
    spc
}

// --- demux ----------------------------------------------------------------

/// Demux the **video** track of an MP4 file (first `vide` track; falls back to
/// the first track when no handler is present).
pub fn demux(buf: &[u8]) -> Result<VideoParams, Mp4Error> {
    let ((moov_s, moov_e), mdat_e) = locate(buf)?;
    let traks = find_boxes(buf, moov_s, moov_e, b"trak");
    if traks.is_empty() {
        return Err(Mp4Error::NotMp4);
    }
    let mut chosen: Option<TrakInfo> = None;
    for &(ts, te) in &traks {
        let info = trak_info(buf, ts, te)?;
        if &info.handler == b"vide" {
            chosen = Some(info);
            break;
        }
    }
    let info = match chosen {
        Some(i) => i,
        None => {
            let (ts, te) = traks[0];
            trak_info(buf, ts, te)?
        }
    };
    let (stbl_s, stbl_e) = track_stbl(buf, &info)?;

    // stsd -> first sample entry (H.264 or HEVC): width/height + config box.
    let (stsd_s, stsd_e) = find_box(buf, stbl_s, stbl_e, b"stsd").ok_or(Mp4Error::NotMp4)?;
    let entry_types: [&[u8; 4]; 5] = [b"avc1", b"avc3", b"h264", b"hvc1", b"hev1"];
    let mut found = None;
    let mut entry_type = *b"avc1";
    for t in entry_types {
        if let Some(e) = scan_box(buf, stsd_s, stsd_e, t) {
            found = Some(e);
            entry_type = *t;
            break;
        }
    }
    let entry = found.ok_or_else(|| Mp4Error::Unsupported("no sample entry".into()))?;
    let entry_body = entry.0 + 8; // skip entry size + type
    // VisualSampleEntry as emitted by MF: 6 reserved + 2 dref + 16 pre_defined/reserved,
    // then width(u16) at entry_body+24 and height(u16) at +26.
    let width = be16(buf, entry_body + 24);
    let height = be16(buf, entry_body + 26);
    // Config box (avcC for H.264, hvcC for HEVC) is a child near the end; scan for it.
    let (avcc_off, avcc_end) = scan_box(buf, entry_body, entry.1, b"avcC")
        .or_else(|| scan_box(buf, entry_body, entry.1, b"hvcC"))
        .ok_or_else(|| Mp4Error::Unsupported("no codec config".into()))?;
    let avcc = buf[avcc_off..avcc_end].to_vec(); // include the config box header

    let samples = read_sample_table(buf, stbl_s, stbl_e, mdat_e, true)?;

    Ok(VideoParams {
        timescale: info.timescale,
        width,
        height,
        entry_type,
        avcc,
        samples,
    })
}

/// Demux **every `soun` (audio) track** of an MP4 file, in `trak` order.
/// Only the `mp4a` sample entry bytes + samples are extracted (kept verbatim).
pub fn demux_audio_tracks(buf: &[u8]) -> Result<Vec<AudioParams>, Mp4Error> {
    let ((moov_s, moov_e), mdat_e) = locate(buf)?;
    let mut out = Vec::new();
    for (ts, te) in find_boxes(buf, moov_s, moov_e, b"trak") {
        let info = trak_info(buf, ts, te)?;
        if &info.handler != b"soun" {
            continue;
        }
        let (stbl_s, stbl_e) = track_stbl(buf, &info)?;
        let (stsd_s, stsd_e) = find_box(buf, stbl_s, stbl_e, b"stsd").ok_or(Mp4Error::NotMp4)?;
        let entry_count = be32(buf, stsd_s + 4) as usize;
        if entry_count == 0 || stsd_s + 12 > stsd_e {
            return Err(Mp4Error::Unsupported("empty audio stsd".into()));
        }
        let esz = be32(buf, stsd_s + 8) as usize;
        if esz < 8 || stsd_s + 8 + esz > stsd_e {
            return Err(Mp4Error::Unsupported("bad audio sample entry".into()));
        }
        let entry = buf[stsd_s + 8..stsd_s + 8 + esz].to_vec();
        let samples = read_sample_table(buf, stbl_s, stbl_e, mdat_e, false)?;
        out.push(AudioParams {
            timescale: info.timescale,
            entry,
            samples,
        });
    }
    if out.is_empty() {
        return Err(Mp4Error::Unsupported("no audio track".into()));
    }
    Ok(out)
}

/// Demux the first audio track of an MP4 file (the common single-track sidecar case).
pub fn demux_audio(buf: &[u8]) -> Result<AudioParams, Mp4Error> {
    demux_audio_tracks(buf)?
        .into_iter()
        .next()
        .ok_or_else(|| Mp4Error::Unsupported("no audio track".into()))
}

/// Zero-copy variant of [`demux`]: returns the video track metadata plus
/// per-sample byte ranges into `buf` (no payload copies).
pub fn demux_video_index(buf: &[u8]) -> Result<VideoIndex, Mp4Error> {
    let ((moov_s, moov_e), mdat_e) = locate(buf)?;
    let traks = find_boxes(buf, moov_s, moov_e, b"trak");
    if traks.is_empty() {
        return Err(Mp4Error::NotMp4);
    }
    let mut chosen: Option<TrakInfo> = None;
    for &(ts, te) in &traks {
        let info = trak_info(buf, ts, te)?;
        if &info.handler == b"vide" {
            chosen = Some(info);
            break;
        }
    }
    let info = match chosen {
        Some(i) => i,
        None => {
            let (ts, te) = traks[0];
            trak_info(buf, ts, te)?
        }
    };
    let (stbl_s, stbl_e) = track_stbl(buf, &info)?;
    let (stsd_s, stsd_e) = find_box(buf, stbl_s, stbl_e, b"stsd").ok_or(Mp4Error::NotMp4)?;
    let entry_types: [&[u8; 4]; 5] = [b"avc1", b"avc3", b"h264", b"hvc1", b"hev1"];
    let mut found = None;
    let mut entry_type = *b"avc1";
    for t in entry_types {
        if let Some(e) = scan_box(buf, stsd_s, stsd_e, t) {
            found = Some(e);
            entry_type = *t;
            break;
        }
    }
    let entry = found.ok_or_else(|| Mp4Error::Unsupported("no sample entry".into()))?;
    let entry_body = entry.0 + 8;
    let width = be16(buf, entry_body + 24);
    let height = be16(buf, entry_body + 26);
    let (avcc_off, avcc_end) = scan_box(buf, entry_body, entry.1, b"avcC")
        .or_else(|| scan_box(buf, entry_body, entry.1, b"hvcC"))
        .ok_or_else(|| Mp4Error::Unsupported("no codec config".into()))?;
    let avcc = buf[avcc_off..avcc_end].to_vec();
    let samples = read_sample_refs(buf, stbl_s, stbl_e, mdat_e, true)?;
    Ok(VideoIndex {
        timescale: info.timescale,
        width,
        height,
        entry_type,
        avcc,
        samples,
    })
}

/// Zero-copy variant of [`demux_audio_tracks`]: per `soun` track, metadata plus
/// per-sample byte ranges into `buf`.
pub fn demux_audio_index(buf: &[u8]) -> Result<Vec<AudioIndex>, Mp4Error> {
    let ((moov_s, moov_e), mdat_e) = locate(buf)?;
    let mut out = Vec::new();
    for (ts, te) in find_boxes(buf, moov_s, moov_e, b"trak") {
        let info = trak_info(buf, ts, te)?;
        if &info.handler != b"soun" {
            continue;
        }
        let (stbl_s, stbl_e) = track_stbl(buf, &info)?;
        let (stsd_s, stsd_e) = find_box(buf, stbl_s, stbl_e, b"stsd").ok_or(Mp4Error::NotMp4)?;
        let entry_count = be32(buf, stsd_s + 4) as usize;
        if entry_count == 0 || stsd_s + 12 > stsd_e {
            return Err(Mp4Error::Unsupported("empty audio stsd".into()));
        }
        let esz = be32(buf, stsd_s + 8) as usize;
        if esz < 8 || stsd_s + 8 + esz > stsd_e {
            return Err(Mp4Error::Unsupported("bad audio sample entry".into()));
        }
        let entry = buf[stsd_s + 8..stsd_s + 8 + esz].to_vec();
        let samples = read_sample_refs(buf, stbl_s, stbl_e, mdat_e, false)?;
        out.push(AudioIndex {
            timescale: info.timescale,
            entry,
            samples,
        });
    }
    if out.is_empty() {
        return Err(Mp4Error::Unsupported("no audio track".into()));
    }
    Ok(out)
}

// --- mux ------------------------------------------------------------------

fn push_u32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}
fn push_u16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_be_bytes());
}

pub(crate) fn box_of(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    push_u32(&mut out, (8 + body.len()) as u32);
    out.extend_from_slice(ty);
    out.extend_from_slice(body);
    out
}

fn fullbox(ty: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..]);
    body.extend_from_slice(payload);
    box_of(ty, &body)
}

const IDENTITY_MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// `stts` fullbox (run-length encoded) for a sample list.
fn stts_box(samples: &[Sample]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut entries: Vec<(u32, u32)> = Vec::new();
    for s in samples {
        if let Some(last) = entries.last_mut()
            && last.1 == s.duration
        {
            last.0 += 1;
            continue;
        }
        entries.push((1, s.duration));
    }
    push_u32(&mut body, entries.len() as u32);
    for (c, d) in &entries {
        push_u32(&mut body, *c);
        push_u32(&mut body, *d);
    }
    fullbox(b"stts", 0, 0, &body)
}

/// `stsz` fullbox from per-sample sizes.
fn stsz_box(sizes: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    push_u32(&mut body, 0); // uniform=0
    push_u32(&mut body, sizes.len() as u32);
    for &sz in sizes {
        push_u32(&mut body, sz);
    }
    fullbox(b"stsz", 0, 0, &body)
}

/// `stsc` fullbox: a single chunk holding every sample of the track.
fn single_chunk_stsc(n_samples: usize) -> Vec<u8> {
    let mut body = Vec::new();
    push_u32(&mut body, 1);
    push_u32(&mut body, 1); // first_chunk
    push_u32(&mut body, n_samples as u32); // samples_per_chunk
    push_u32(&mut body, 1); // sample_description_index
    fullbox(b"stsc", 0, 0, &body)
}

/// `stco` (32-bit) or `co64` (64-bit, for files > 4 GiB) fullbox with one chunk offset.
fn single_chunk_stco(offset: u64, use_co64: bool) -> Vec<u8> {
    let mut body = Vec::new();
    push_u32(&mut body, 1);
    if use_co64 {
        body.extend_from_slice(&offset.to_be_bytes());
        fullbox(b"co64", 0, 0, &body)
    } else {
        push_u32(&mut body, offset as u32);
        fullbox(b"stco", 0, 0, &body)
    }
}

fn dinf_box() -> Vec<u8> {
    let url = fullbox(b"url ", 0, 1, &[]);
    let mut b = Vec::new();
    push_u32(&mut b, 1);
    b.extend_from_slice(&url);
    let dref = fullbox(b"dref", 0, 0, &b);
    box_of(b"dinf", &dref)
}

/// Build the `trak` box for the video track (track_id = 1).
fn video_trak_box(
    params: &VideoParams,
    sizes: &[u32],
    movie_ts: u32,
    mdat_data_off: u64,
    use_co64: bool,
) -> Vec<u8> {
    let ts = params.timescale.max(1);
    let total_dur: u64 = params.samples.iter().map(|s| s.duration as u64).sum();

    // --- stbl ---
    // stsd (avc1/hvc1 entry + config box)
    let mut entry = Vec::new();
    entry.extend_from_slice(&[0u8; 6]); // reserved
    push_u16(&mut entry, 1); // data_reference_index
    entry.extend_from_slice(&[0u8; 16]); // pre_defined/reserved (matches MF's 16-byte layout)
    push_u16(&mut entry, params.width);
    push_u16(&mut entry, params.height);
    push_u32(&mut entry, 0x0048_0000); // horiz 72dpi
    push_u32(&mut entry, 0x0048_0000); // vert 72dpi
    push_u32(&mut entry, 0); // reserved
    push_u16(&mut entry, 1); // frame_count
    let mut name = [0u8; 32];
    name[0] = 5;
    name[1..6].copy_from_slice(b"Leapa");
    entry.extend_from_slice(&name);
    push_u16(&mut entry, 0x0018); // depth
    push_u16(&mut entry, 0xFFFF); // pre_defined = -1
    entry.extend_from_slice(&params.avcc);
    let avc1_box = box_of(&params.entry_type, &entry);

    let mut stsd = Vec::new();
    push_u32(&mut stsd, 1); // entry_count
    stsd.extend_from_slice(&avc1_box);
    let stsd = fullbox(b"stsd", 0, 0, &stsd);

    let stts = stts_box(&params.samples);

    // stss (sync samples, 1-based)
    let syncs: Vec<u32> = params
        .samples
        .iter()
        .enumerate()
        .filter(|(_, s)| s.is_sync)
        .map(|(i, _)| i as u32 + 1)
        .collect();
    let stss = if syncs.len() == params.samples.len() {
        Vec::new() // all sync => omit
    } else {
        let mut b = Vec::new();
        push_u32(&mut b, syncs.len() as u32);
        for s in &syncs {
            push_u32(&mut b, *s);
        }
        fullbox(b"stss", 0, 0, &b)
    };

    let stsz = stsz_box(sizes);
    let stsc = single_chunk_stsc(params.samples.len());
    let stco = single_chunk_stco(mdat_data_off, use_co64);

    let mut stbl: Vec<u8> = Vec::new();
    stbl.extend_from_slice(&stsd);
    stbl.extend_from_slice(&stts);
    if !stss.is_empty() {
        stbl.extend_from_slice(&stss);
    }
    stbl.extend_from_slice(&stsz);
    stbl.extend_from_slice(&stsc);
    stbl.extend_from_slice(&stco);
    let stbl = box_of(b"stbl", &stbl);

    // --- minf ---
    let vmhd = fullbox(b"vmhd", 0, 1, &[0u8; 8]);
    let dinf = dinf_box();
    let minf = {
        let mut b = Vec::new();
        b.extend_from_slice(&vmhd);
        b.extend_from_slice(&dinf);
        b.extend_from_slice(&stbl);
        box_of(b"minf", &b)
    };

    // --- mdia ---
    let mut mdhd = Vec::new();
    push_u32(&mut mdhd, 0); // creation
    push_u32(&mut mdhd, 0); // modification
    push_u32(&mut mdhd, ts); // timescale
    push_u32(&mut mdhd, total_dur.min(u32::MAX as u64) as u32);
    push_u16(&mut mdhd, 0x55C4); // language 'und'
    push_u16(&mut mdhd, 0);
    let mdhd = fullbox(b"mdhd", 0, 0, &mdhd);
    let hdlr = {
        let mut b = Vec::new();
        push_u32(&mut b, 0); // pre_defined
        b.extend_from_slice(b"vide");
        b.extend_from_slice(&[0u8; 12]);
        b.extend_from_slice(b"VideoHandler\0");
        fullbox(b"hdlr", 0, 0, &b)
    };
    let mdia = {
        let mut b = Vec::new();
        b.extend_from_slice(&mdhd);
        b.extend_from_slice(&hdlr);
        b.extend_from_slice(&minf);
        box_of(b"mdia", &b)
    };

    // --- trak ---
    let mut tkhd = Vec::new();
    push_u32(&mut tkhd, 0); // creation
    push_u32(&mut tkhd, 0); // modification
    push_u32(&mut tkhd, 1); // track_id
    push_u32(&mut tkhd, 0); // reserved
    push_u32(&mut tkhd, total_dur.min(u32::MAX as u64) as u32);
    push_u32(&mut tkhd, 0);
    push_u32(&mut tkhd, 0);
    push_u16(&mut tkhd, 0); // layer
    push_u16(&mut tkhd, 0xFFFF); // alt group
    push_u32(&mut tkhd, 0); // volume (video=0)
    push_u16(&mut tkhd, 0); // reserved
    for m in IDENTITY_MATRIX {
        push_u32(&mut tkhd, m);
    }
    push_u32(&mut tkhd, (params.width as u32) << 16);
    push_u32(&mut tkhd, (params.height as u32) << 16);
    let tkhd = fullbox(b"tkhd", 0, 3, &tkhd); // flags 3 = enabled|in_movie
    let _ = movie_ts;
    let mut b = Vec::new();
    b.extend_from_slice(&tkhd);
    b.extend_from_slice(&mdia);
    box_of(b"trak", &b)
}

/// Build the `trak` box for one `mp4a` audio track (`track_id` >= 2). The
/// sample entry (`mp4a` + `esds`) is copied verbatim from `params.entry`.
fn audio_trak_box(
    params: &AudioParams,
    sizes: &[u32],
    track_id: u32,
    movie_ts: u32,
    mdat_data_off: u64,
    use_co64: bool,
) -> Vec<u8> {
    let ts = params.timescale.max(1);
    let total_dur: u64 = params.samples.iter().map(|s| s.duration as u64).sum();
    // tkhd duration is expressed in the movie timescale.
    let tkhd_dur = ((total_dur * movie_ts as u64) / ts as u64).min(u32::MAX as u64) as u32;

    // --- stbl ---
    let mut stsd = Vec::new();
    push_u32(&mut stsd, 1); // entry_count
    stsd.extend_from_slice(&params.entry); // verbatim mp4a box (size+type+esds)
    let stsd = fullbox(b"stsd", 0, 0, &stsd);
    let stts = stts_box(&params.samples);
    let stsz = stsz_box(sizes);
    let stsc = single_chunk_stsc(params.samples.len());
    let stco = single_chunk_stco(mdat_data_off, use_co64);
    let mut stbl: Vec<u8> = Vec::new();
    stbl.extend_from_slice(&stsd);
    stbl.extend_from_slice(&stts);
    stbl.extend_from_slice(&stsz);
    stbl.extend_from_slice(&stsc);
    stbl.extend_from_slice(&stco);
    let stbl = box_of(b"stbl", &stbl);

    // --- minf (smhd instead of vmhd) ---
    let smhd = fullbox(b"smhd", 0, 0, &[0u8; 4]); // balance=0, reserved=0
    let dinf = dinf_box();
    let minf = {
        let mut b = Vec::new();
        b.extend_from_slice(&smhd);
        b.extend_from_slice(&dinf);
        b.extend_from_slice(&stbl);
        box_of(b"minf", &b)
    };

    // --- mdia ---
    let mut mdhd = Vec::new();
    push_u32(&mut mdhd, 0);
    push_u32(&mut mdhd, 0);
    push_u32(&mut mdhd, ts);
    push_u32(&mut mdhd, total_dur.min(u32::MAX as u64) as u32);
    push_u16(&mut mdhd, 0x55C4); // 'und'
    push_u16(&mut mdhd, 0);
    let mdhd = fullbox(b"mdhd", 0, 0, &mdhd);
    let hdlr = {
        let mut b = Vec::new();
        push_u32(&mut b, 0);
        b.extend_from_slice(b"soun");
        b.extend_from_slice(&[0u8; 12]);
        b.extend_from_slice(b"SoundHandler\0");
        fullbox(b"hdlr", 0, 0, &b)
    };
    let mdia = {
        let mut b = Vec::new();
        b.extend_from_slice(&mdhd);
        b.extend_from_slice(&hdlr);
        b.extend_from_slice(&minf);
        box_of(b"mdia", &b)
    };

    // --- trak (volume 1.0, 16.16) ---
    let mut tkhd = Vec::new();
    push_u32(&mut tkhd, 0); // creation
    push_u32(&mut tkhd, 0); // modification
    push_u32(&mut tkhd, track_id);
    push_u32(&mut tkhd, 0); // reserved
    push_u32(&mut tkhd, tkhd_dur);
    push_u32(&mut tkhd, 0);
    push_u32(&mut tkhd, 0);
    push_u16(&mut tkhd, 0); // layer
    push_u16(&mut tkhd, 0); // alternate_group: 0 = independent, always selectable
    push_u32(&mut tkhd, 0x0001_0000); // volume 1.0
    push_u16(&mut tkhd, 0); // reserved
    for m in IDENTITY_MATRIX {
        push_u32(&mut tkhd, m);
    }
    push_u32(&mut tkhd, 0); // width
    push_u32(&mut tkhd, 0); // height
    let tkhd = fullbox(b"tkhd", 0, 3, &tkhd);
    let mut b = Vec::new();
    b.extend_from_slice(&tkhd);
    b.extend_from_slice(&mdia);
    box_of(b"trak", &b)
}

// --- streaming mux ---------------------------------------------------------

/// Random-access metadata + streaming payload access for one track.
///
/// Implementations must not copy the whole track into memory: `write_sample`
/// streams one sample at a time into the writer.
pub trait SampleSource {
    fn sample_count(&self) -> usize;
    fn duration(&self, i: usize) -> u32;
    fn size(&self, i: usize) -> usize;
    fn is_sync(&self, i: usize) -> bool;
    fn write_sample(&self, i: usize, out: &mut dyn Write) -> std::io::Result<()>;
}

/// In-memory `[Sample]` adapter (used by [`mux_multitrack_to_writer`]).
pub struct SliceSamples<'a>(pub &'a [Sample]);

impl SampleSource for SliceSamples<'_> {
    fn sample_count(&self) -> usize {
        self.0.len()
    }
    fn duration(&self, i: usize) -> u32 {
        self.0[i].duration
    }
    fn size(&self, i: usize) -> usize {
        self.0[i].data.len()
    }
    fn is_sync(&self, i: usize) -> bool {
        self.0[i].is_sync
    }
    fn write_sample(&self, i: usize, out: &mut dyn Write) -> std::io::Result<()> {
        out.write_all(&self.0[i].data)
    }
}

/// Video track metadata for the streaming muxer.
pub struct StreamVideo<'a> {
    pub timescale: u32,
    pub width: u16,
    pub height: u16,
    pub entry_type: [u8; 4],
    pub avcc: &'a [u8],
    pub samples: &'a dyn SampleSource,
}

/// Audio track metadata for the streaming muxer.
pub struct StreamAudio<'a> {
    pub timescale: u32,
    pub entry: &'a [u8],
    pub samples: &'a dyn SampleSource,
}

/// What [`write_multitrack_stream`] produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriteStats {
    pub bytes_written: u64,
    pub mdat_payload_bytes: u64,
    pub video_samples: usize,
    /// Total audio samples across emitted (non-empty) audio tracks.
    pub audio_samples: usize,
    /// True when `co64` + 64-bit `largesize` `mdat` header were used.
    pub uses_co64: bool,
}

/// Pass-1 metadata of one track (sizes / durations / sync flags; no payload).
struct TrackIndex {
    sizes: Vec<u32>,
    durations: Vec<u32>,
    is_sync: Vec<bool>,
    payload_bytes: u64,
}

impl TrackIndex {
    fn build(src: &dyn SampleSource) -> Self {
        let n = src.sample_count();
        let mut sizes = Vec::with_capacity(n);
        let mut durations = Vec::with_capacity(n);
        let mut is_sync = Vec::with_capacity(n);
        let mut payload = 0u64;
        for i in 0..n {
            let sz = src.size(i);
            sizes.push(sz as u32);
            durations.push(src.duration(i));
            is_sync.push(src.is_sync(i));
            payload += sz as u64;
        }
        Self {
            sizes,
            durations,
            is_sync,
            payload_bytes: payload,
        }
    }
    /// Metadata-only `Sample` list (empty payload) so `stts` / `stss` builders
    /// can be reused unchanged; `stsz` is fed from `sizes`.
    fn meta_samples(&self) -> Vec<Sample> {
        self.durations
            .iter()
            .zip(self.is_sync.iter())
            .map(|(&duration, &is_sync)| Sample {
                data: Vec::new(),
                duration,
                is_sync,
            })
            .collect()
    }
}

const FTYP_BYTES: &[u8] = b"isomiso2avc1mp41";

fn ftyp_box() -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"isom");
    push_u32(&mut body, 0x200);
    body.extend_from_slice(FTYP_BYTES);
    box_of(b"ftyp", &body)
}

fn write_multitrack_stream_inner<W: Write>(
    out: &mut W,
    video: &StreamVideo<'_>,
    audio: &[StreamAudio<'_>],
    force64: bool,
) -> Result<WriteStats, Mp4Error> {
    let ts = video.timescale.max(1);

    // ---- Pass 1: metadata only (no payload bytes copied) -------------------
    let v_idx = TrackIndex::build(video.samples);
    let emitted_audio: Vec<&StreamAudio<'_>> = audio
        .iter()
        .filter(|a| a.samples.sample_count() > 0)
        .collect();
    let a_idx: Vec<TrackIndex> = emitted_audio
        .iter()
        .map(|a| TrackIndex::build(a.samples))
        .collect();
    let mut audio_bases: Vec<u64> = Vec::with_capacity(a_idx.len());
    let mut payload_total = v_idx.payload_bytes;
    for idx in &a_idx {
        audio_bases.push(payload_total);
        payload_total = payload_total
            .checked_add(idx.payload_bytes)
            .ok_or_else(|| Mp4Error::Unsupported("mdat size overflow".into()))?;
    }
    let video_dur: u64 = v_idx.durations.iter().map(|&d| d as u64).sum();

    let v_meta = VideoParams {
        timescale: ts,
        width: video.width,
        height: video.height,
        entry_type: video.entry_type,
        avcc: video.avcc.to_vec(),
        samples: v_idx.meta_samples(),
    };
    let a_meta: Vec<AudioParams> = emitted_audio
        .iter()
        .zip(a_idx.iter())
        .map(|(a, idx)| AudioParams {
            timescale: a.timescale.max(1),
            entry: a.entry.to_vec(),
            samples: idx.meta_samples(),
        })
        .collect();

    let ftyp = ftyp_box();
    let build_moov = |mdat_off: u64, use_co64: bool| -> Vec<u8> {
        let mut traks: Vec<u8> = Vec::new();
        traks.extend_from_slice(&video_trak_box(
            &v_meta,
            &v_idx.sizes,
            ts,
            mdat_off,
            use_co64,
        ));
        for (i, a) in a_meta.iter().enumerate() {
            traks.extend_from_slice(&audio_trak_box(
                a,
                &a_idx[i].sizes,
                2 + i as u32,
                ts,
                mdat_off + audio_bases[i],
                use_co64,
            ));
        }
        let mut mvhd = Vec::new();
        push_u32(&mut mvhd, 0);
        push_u32(&mut mvhd, 0);
        push_u32(&mut mvhd, ts);
        push_u32(&mut mvhd, video_dur.min(u32::MAX as u64) as u32);
        push_u32(&mut mvhd, 0x0001_0000); // rate 1.0
        push_u16(&mut mvhd, 0x0100); // volume 1.0
        push_u16(&mut mvhd, 0);
        push_u32(&mut mvhd, 0);
        push_u32(&mut mvhd, 0);
        for m in IDENTITY_MATRIX {
            push_u32(&mut mvhd, m);
        }
        mvhd.extend_from_slice(&[0u8; 24]); // pre_defined
        push_u32(&mut mvhd, 2 + emitted_audio.len() as u32); // next_track_ID
        let mvhd = fullbox(b"mvhd", 0, 0, &mvhd);
        let mut b = Vec::new();
        b.extend_from_slice(&mvhd);
        b.extend_from_slice(&traks);
        box_of(b"moov", &b)
    };

    // 64-bit `co64` + `largesize` mdat only when the payload / offsets can
    // exceed 32 bits (or when forced by tests).
    let mut use64 = force64 || payload_total >= 0x8000_0000;
    let mut probe = build_moov(0, use64);
    let mut mdat_data_off = ftyp.len() as u64 + probe.len() as u64 + if use64 { 16 } else { 8 };
    if !use64 && mdat_data_off + payload_total > u32::MAX as u64 {
        use64 = true;
        probe = build_moov(0, use64);
        mdat_data_off = ftyp.len() as u64 + probe.len() as u64 + 16;
    }
    let moov = build_moov(mdat_data_off, use64);
    debug_assert_eq!(
        moov.len(),
        probe.len(),
        "moov size must not depend on stco/co64 values"
    );

    // ---- Pass 2: stream ftyp -> moov -> mdat header -> samples --------------
    let mut written: u64 = 0;
    out.write_all(&ftyp)?;
    written += ftyp.len() as u64;
    out.write_all(&moov)?;
    written += moov.len() as u64;
    if use64 {
        let mut hdr = [0u8; 16];
        hdr[..4].copy_from_slice(&1u32.to_be_bytes());
        hdr[4..8].copy_from_slice(b"mdat");
        hdr[8..16].copy_from_slice(&(16u64 + payload_total).to_be_bytes());
        out.write_all(&hdr)?;
        written += 16;
    } else {
        let mut hdr = [0u8; 8];
        hdr[..4].copy_from_slice(&((8u64 + payload_total) as u32).to_be_bytes());
        hdr[4..8].copy_from_slice(b"mdat");
        out.write_all(&hdr)?;
        written += 8;
    }

    let mut payload_written: u64 = 0;
    for i in 0..video.samples.sample_count() {
        video.samples.write_sample(i, out)?;
        payload_written += video.samples.size(i) as u64;
    }
    let mut audio_samples = 0usize;
    for a in &emitted_audio {
        for i in 0..a.samples.sample_count() {
            a.samples.write_sample(i, out)?;
            payload_written += a.samples.size(i) as u64;
        }
        audio_samples += a.samples.sample_count();
    }
    debug_assert_eq!(payload_written, payload_total);
    out.flush()?;
    written += payload_written;

    Ok(WriteStats {
        bytes_written: written,
        mdat_payload_bytes: payload_total,
        video_samples: video.samples.sample_count(),
        audio_samples,
        uses_co64: use64,
    })
}

/// Stream one video track + zero or more audio tracks into a **faststart** MP4
/// (`ftyp` -> `moov` -> `mdat`) without ever materialising the `mdat` payload
/// in memory. Layout matches [`mux_multitrack`] byte for byte: all video samples
/// first, then each non-empty audio track contiguously; track ids: video = 1,
/// audio = 2, 3, ...
pub fn write_multitrack_stream<W: Write>(
    out: &mut W,
    video: &StreamVideo<'_>,
    audio: &[StreamAudio<'_>],
) -> Result<WriteStats, Mp4Error> {
    write_multitrack_stream_inner(out, video, audio, false)
}

/// Streaming muxer for already-demuxed in-memory params. Writes directly to
/// `writer` (no `mdat` Vec is built).
pub fn mux_multitrack_to_writer<W: Write>(
    writer: &mut W,
    video: &VideoParams,
    audio: &[AudioParams],
) -> Result<WriteStats, Mp4Error> {
    let v_src = SliceSamples(&video.samples);
    let v = StreamVideo {
        timescale: video.timescale.max(1),
        width: video.width,
        height: video.height,
        entry_type: video.entry_type,
        avcc: &video.avcc,
        samples: &v_src,
    };
    let a_src: Vec<SliceSamples<'_>> = audio.iter().map(|a| SliceSamples(&a.samples)).collect();
    let a: Vec<StreamAudio<'_>> = audio
        .iter()
        .zip(a_src.iter())
        .map(|(meta, src)| StreamAudio {
            timescale: meta.timescale.max(1),
            entry: &meta.entry,
            samples: src,
        })
        .collect();
    write_multitrack_stream(writer, &v, &a)
}

/// Remux one video track (and zero or more `mp4a` audio tracks) into one
/// continuous, playable, **faststart** MP4 (`ftyp` -> `moov` -> `mdat`).
///
/// Layout inside `mdat`: all video samples first, then each audio track's
/// samples contiguously; every track's `stco` points at its own chunk. Empty
/// audio tracks are skipped. Track ids: video = 1, audio = 2, 3, ...
///
/// Convenience wrapper around [`mux_multitrack_to_writer`] collecting into a
/// `Vec<u8>`; the ring save path uses the streaming writer directly.
pub fn mux_multitrack(video: &VideoParams, audio: &[AudioParams]) -> Vec<u8> {
    let mut out = Vec::new();
    mux_multitrack_to_writer(&mut out, video, audio).expect("writing to a Vec cannot fail");
    out
}

/// Remux a single video track into one continuous, playable, **faststart** MP4
/// (`ftyp` -> `moov` -> `mdat`, so the sample table precedes the media data and
/// the file scrubs/streams without a full download).
pub fn mux(params: &VideoParams) -> Vec<u8> {
    mux_multitrack(params, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake `mp4a` sample entry (box header + 28 bytes of AudioSampleEntry body).
    fn fake_mp4a(tag: u8) -> Vec<u8> {
        let mut body = vec![0u8; 28];
        body[0] = tag;
        box_of(b"mp4a", &body)
    }

    fn audio_params(tag: u8, frames: usize) -> AudioParams {
        AudioParams {
            timescale: 48_000,
            entry: fake_mp4a(tag),
            samples: (0..frames)
                .map(|i| Sample {
                    data: vec![tag, 0xAA, i as u8, 0x55],
                    duration: 1024,
                    is_sync: true,
                })
                .collect(),
        }
    }

    #[test]
    fn mux_demux_roundtrip_is_lossless() {
        let params = VideoParams {
            timescale: 30,
            width: 1280,
            height: 720,
            entry_type: *b"avc1",
            avcc: box_of(
                b"avcC",
                &[0x01, 0x64, 0x00, 0x1e, 0xff, 0xe1, 0x00, 0x02, 0x67, 0x64],
            ),
            samples: (0..10)
                .map(|i| Sample {
                    data: vec![0, 0, 0, 2, 0x65, i as u8],
                    duration: 1,
                    is_sync: i == 0,
                })
                .collect(),
        };
        let bytes = mux(&params);
        let back = demux(&bytes).expect("demux of own mux output");
        assert_eq!(back.timescale, 30);
        assert_eq!(back.width, 1280);
        assert_eq!(back.height, 720);
        assert_eq!(back.samples.len(), 10);
        assert!(back.samples[0].is_sync);
        assert!(!back.samples[1].is_sync);
        for (a, b) in params.samples.iter().zip(back.samples.iter()) {
            assert_eq!(a.data, b.data);
        }
        // Video-only file has no audio tracks.
        assert!(demux_audio_tracks(&bytes).is_err());
    }

    fn sample_params(n: usize) -> VideoParams {
        VideoParams {
            timescale: 30,
            width: 640,
            height: 360,
            entry_type: *b"avc1",
            avcc: box_of(
                b"avcC",
                &[0x01, 0x64, 0x00, 0x1e, 0xff, 0xe1, 0x00, 0x02, 0x67, 0x64],
            ),
            samples: (0..n)
                .map(|i| Sample {
                    data: vec![0, 0, 0, 3, 0x41, i as u8, 0x00],
                    duration: 1,
                    is_sync: i == 0,
                })
                .collect(),
        }
    }

    #[test]
    fn mux_is_faststart_moov_before_mdat() {
        let bytes = mux(&sample_params(20));
        let txt = String::from_utf8_lossy(&bytes);
        let moov = txt.find("moov").expect("moov present");
        let mdat = txt.find("mdat").expect("mdat present");
        assert!(
            moov < mdat,
            "faststart: moov ({moov}) must precede mdat ({mdat})"
        );
        // The single stco chunk offset must point at the mdat payload.
        let back = demux(&bytes).expect("demux of faststart output");
        assert_eq!(back.samples.len(), 20);
        assert_eq!(back.samples[0].data, vec![0, 0, 0, 3, 0x41, 0, 0x00]);
    }

    #[test]
    fn multitrack_roundtrip_keeps_every_audio_track_intact() {
        let video = sample_params(60);
        let a0 = audio_params(0x11, 94);
        let a1 = audio_params(0x22, 47);
        let bytes = mux_multitrack(&video, &[a0.clone(), a1.clone()]);

        // faststart
        let txt = String::from_utf8_lossy(&bytes);
        assert!(txt.find("moov").unwrap() < txt.find("mdat").unwrap());

        // video track round-trips unchanged
        let v = demux(&bytes).unwrap();
        assert_eq!(v.samples.len(), 60);
        assert_eq!(v.samples[0].data, video.samples[0].data);
        assert!(v.samples[0].is_sync);
        assert!(!v.samples[1].is_sync);

        // both audio tracks round-trip with entry bytes + samples intact
        let tracks = demux_audio_tracks(&bytes).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0], a0);
        assert_eq!(tracks[1], a1);

        // tkhd durations for audio are in movie timescale (30): 94*1024/48000 s -> 2.0053s -> 60.16 ticks
        // (just assert each audio trak has the soun handler and the mp4a entry type)
        let ((moov_s, moov_e), _) = locate(&bytes).unwrap();
        let traks = find_boxes(&bytes, moov_s, moov_e, b"trak");
        assert_eq!(traks.len(), 3, "1 video + 2 audio traks");
        let count = |needle: &[u8; 4]| bytes.windows(4).filter(|w| *w == needle).count();
        assert_eq!(count(b"smhd"), 2, "two audio media headers");
        assert_eq!(count(b"vmhd"), 1, "one video media header");
    }

    #[test]
    fn multitrack_skips_empty_audio_tracks_and_handles_video_only() {
        let video = sample_params(10);
        let empty = AudioParams {
            timescale: 48_000,
            entry: fake_mp4a(1),
            samples: Vec::new(),
        };
        let bytes = mux_multitrack(&video, &[empty]);
        assert!(demux_audio_tracks(&bytes).is_err());
        let v = demux(&bytes).unwrap();
        assert_eq!(v.samples.len(), 10);
    }

    #[test]
    fn multitrack_audio_totals_are_continuous() {
        let video = sample_params(60); // 2.0 s at timescale 30
        let a0 = audio_params(1, 94); // 94 * 1024 = 96256 samples @48k = 2.0053 s
        let bytes = mux_multitrack(&video, &[a0]);
        let tracks = demux_audio_tracks(&bytes).unwrap();
        let total: u64 = tracks[0].samples.iter().map(|s| s.duration as u64).sum();
        assert_eq!(total, 94 * 1024);
        // durations are all 1024 so stts compresses to a single run
        assert!(
            tracks[0]
                .samples
                .iter()
                .all(|s| s.duration == 1024 && s.is_sync)
        );
    }

    #[test]
    fn streaming_mux_matches_in_memory_bytes_and_roundtrips() {
        let mut video = sample_params(60);
        // Non-uniform durations exercise stts run encoding.
        video.samples[0].duration = 2;
        let a0 = audio_params(1, 94);
        let a1 = audio_params(2, 40);
        let legacy = mux_multitrack(&video, &[a0.clone(), a1.clone()]);

        let mut streamed = Vec::new();
        let stats = mux_multitrack_to_writer(&mut streamed, &video, &[a0.clone(), a1.clone()])
            .expect("streaming mux into Vec");
        assert_eq!(streamed, legacy, "streaming output must be byte-identical");
        assert_eq!(stats.video_samples, 60);
        assert_eq!(stats.audio_samples, 94 + 40);
        assert!(!stats.uses_co64);
        assert_eq!(stats.bytes_written as usize, streamed.len());
        let payload: u64 = video
            .samples
            .iter()
            .map(|s| s.data.len() as u64)
            .sum::<u64>()
            + a0.samples.iter().map(|s| s.data.len() as u64).sum::<u64>()
            + a1.samples.iter().map(|s| s.data.len() as u64).sum::<u64>();
        assert_eq!(stats.mdat_payload_bytes, payload);

        // File is still a valid faststart MP4 with both audio tracks intact.
        let txt = String::from_utf8_lossy(&streamed);
        assert!(txt.find("moov").unwrap() < txt.find("mdat").unwrap());
        let v = demux(&streamed).unwrap();
        assert_eq!(v, video);
        let tracks = demux_audio_tracks(&streamed).unwrap();
        assert_eq!(tracks, vec![a0, a1]);
    }

    #[test]
    fn streaming_mux_64bit_mode_uses_co64_and_largesize_mdat() {
        let video = sample_params(45);
        let a0 = audio_params(1, 30);
        let v_src = SliceSamples(&video.samples);
        let a_src = SliceSamples(&a0.samples);
        let v = StreamVideo {
            timescale: video.timescale,
            width: video.width,
            height: video.height,
            entry_type: video.entry_type,
            avcc: &video.avcc,
            samples: &v_src,
        };
        let a = [StreamAudio {
            timescale: a0.timescale,
            entry: &a0.entry,
            samples: &a_src,
        }];
        let mut bytes = Vec::new();
        let stats = write_multitrack_stream_inner(&mut bytes, &v, &a, true).unwrap();
        assert!(stats.uses_co64);
        let has = |needle: &[u8; 4]| bytes.windows(4).any(|w| w == needle);
        assert!(has(b"co64"), "64-bit chunk offset table");
        assert!(!has(b"stco"), "no 32-bit stco in 64-bit mode");
        // mdat header: size==1 marker followed by 'mdat' and a 64-bit largesize.
        let mpos = bytes.windows(4).position(|w| w == b"mdat").unwrap();
        assert_eq!(&bytes[mpos - 4..mpos], &[0, 0, 0, 1]);
        let largesize = be64(&bytes, mpos + 4);
        assert_eq!(
            largesize as usize,
            bytes.len() - (mpos - 4),
            "largesize covers header + payload"
        );
        assert_eq!(largesize - 16, stats.mdat_payload_bytes);
        // Still re-demuxable by our reader (co64 + largesize aware).
        let vd = demux(&bytes).unwrap();
        assert_eq!(vd, video);
        let tracks = demux_audio_tracks(&bytes).unwrap();
        assert_eq!(tracks, vec![a0]);
    }

    #[test]
    fn index_demuxers_are_zero_copy_and_match_full_demux() {
        let video = sample_params(60);
        let a0 = audio_params(1, 94);
        let bytes = mux_multitrack(&video, std::slice::from_ref(&a0));
        let idx = demux_video_index(&bytes).unwrap();
        assert_eq!(idx.timescale, video.timescale);
        assert_eq!((idx.width, idx.height), (video.width, video.height));
        assert_eq!(idx.entry_type, video.entry_type);
        assert_eq!(idx.avcc, video.avcc);
        assert_eq!(idx.samples.len(), video.samples.len());
        for (r, s) in idx.samples.iter().zip(video.samples.iter()) {
            assert_eq!(&bytes[r.offset..r.offset + r.size], s.data.as_slice());
            assert_eq!(r.size, s.data.len());
            assert_eq!(r.duration, s.duration);
            assert_eq!(r.is_sync, s.is_sync);
        }
        let aidx = demux_audio_index(&bytes).unwrap();
        assert_eq!(aidx.len(), 1);
        assert_eq!(aidx[0].entry, a0.entry);
        assert_eq!(aidx[0].timescale, a0.timescale);
        assert_eq!(aidx[0].samples.len(), a0.samples.len());
        for (r, s) in aidx[0].samples.iter().zip(a0.samples.iter()) {
            assert_eq!(&bytes[r.offset..r.offset + r.size], s.data.as_slice());
            assert_eq!(r.duration, s.duration);
        }
    }
}
