//! Minimal ISO-BMFF (MP4) reader/writer for **lossless H.264 segment stitching**.
//!
//! Scope: single video track with an `avc1`/`avcC` (H.264) sample entry — exactly
//! what the MF Sink Writer produces. We demux each segment's length-prefixed AVCC
//! samples + per-sample durations + sync flags, then remux one continuous MP4.
//! **No re-encoding** happens, so quality is preserved bit-for-bit.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Mp4Error {
    #[error("no moov/mdat found")]
    NotMp4,
    #[error("unsupported mp4 structure: {0}")]
    Unsupported(String),
}

/// One H.264 access unit in AVCC form (4-byte big-endian length prefix + NALs).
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

// --- little helpers -------------------------------------------------------

fn be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn be16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}
fn fourcc(b: &[u8], off: usize) -> [u8; 4] {
    [b[off], b[off + 1], b[off + 2], b[off + 3]]
}

/// Scan a byte range for a box by type (works even mid-structure, e.g. finding
/// `avcC` after the fixed VisualSampleEntry header). Returns (size_field_off, box_end).
fn scan_box(buf: &[u8], start: usize, end: usize, ty: &[u8; 4]) -> Option<(usize, usize)> {
    let mut p = start;
    while p + 8 <= end {
        if &buf[p + 4..p + 8] == ty {
            let size = be32(buf, p) as usize;
            if size >= 8 && p + size <= end {
                return Some((p, p + size));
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
        let size = be32(buf, p) as usize;
        let bt = fourcc(buf, p + 4);
        if size < 8 || p + size > end {
            break;
        }
        if &bt == ty {
            return Some((p + 8, p + size));
        }
        p += size;
    }
    None
}

// --- demux ----------------------------------------------------------------

pub fn demux(buf: &[u8]) -> Result<VideoParams, Mp4Error> {
    let (moov_s, moov_e) = find_box(buf, 0, buf.len(), b"moov").ok_or(Mp4Error::NotMp4)?;
    let (mdat_s, mdat_e) = find_box(buf, 0, buf.len(), b"mdat").ok_or(Mp4Error::NotMp4)?;

    // Locate stbl via trak -> mdia -> minf -> stbl.
    let (trak_s, trak_e) = find_box(buf, moov_s, moov_e, b"trak").ok_or(Mp4Error::NotMp4)?;
    let (mdia_s, mdia_e) = find_box(buf, trak_s, trak_e, b"mdia").ok_or(Mp4Error::NotMp4)?;
    let (mdhd_s, mdhd_e) = find_box(buf, mdia_s, mdia_e, b"mdhd").ok_or(Mp4Error::NotMp4)?;
    let timescale = be32(buf, mdhd_s + 12); // v0: ver/flags(4) ctime(4) mtime(4) timescale(4)
    let _ = mdhd_e;
    let (minf_s, minf_e) = find_box(buf, mdia_s, mdia_e, b"minf").ok_or(Mp4Error::NotMp4)?;
    let (stbl_s, stbl_e) = find_box(buf, minf_s, minf_e, b"stbl").ok_or(Mp4Error::NotMp4)?;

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

    // stsz -> sample sizes.
    let (stsz_s, stsz_e) = find_box(buf, stbl_s, stbl_e, b"stsz").ok_or(Mp4Error::NotMp4)?;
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
    let _ = stsz_e;

    // stts -> per-sample durations.
    let (stts_s, stts_e) = find_box(buf, stbl_s, stbl_e, b"stts").ok_or(Mp4Error::NotMp4)?;
    let n_entries = be32(buf, stts_s + 4) as usize;
    let mut durations: Vec<u32> = Vec::with_capacity(count);
    for e in 0..n_entries {
        let c = be32(buf, stts_s + 8 + e * 8) as usize;
        let d = be32(buf, stts_s + 8 + e * 8 + 4);
        for _ in 0..c {
            durations.push(d);
        }
    }
    let _ = stts_e;

    // stss -> sync sample indices (1-based). Absent => all sync.
    let sync: Vec<u32> = match find_box(buf, stbl_s, stbl_e, b"stss") {
        Some((s, _)) => {
            let n = be32(buf, s + 4) as usize;
            (0..n).map(|i| be32(buf, s + 8 + i * 4)).collect()
        }
        None => (1..=count as u32).collect(),
    };
    let sync_set: std::collections::HashSet<u32> = sync.into_iter().collect();

    // stsc + stco -> sample file offsets.
    let (stco_s, _stco_e) = find_box(buf, stbl_s, stbl_e, b"stco").ok_or(Mp4Error::NotMp4)?;
    let n_chunks = be32(buf, stco_s + 4) as usize;
    let chunk_offsets: Vec<usize> = (0..n_chunks)
        .map(|i| be32(buf, stco_s + 8 + i * 4) as usize)
        .collect();
    let (stsc_s, _stsc_e) = find_box(buf, stbl_s, stbl_e, b"stsc").ok_or(Mp4Error::NotMp4)?;
    let n_sc = be32(buf, stsc_s + 4) as usize;
    let mut sc: Vec<(u32, u32)> = Vec::new(); // (first_chunk, samples_per_chunk)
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
    let _ = mdat_s;

    Ok(VideoParams {
        timescale,
        width,
        height,
        entry_type,
        avcc,
        samples,
    })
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

/// Remux H.264 samples into one continuous, playable, **faststart** MP4
/// (`ftyp` → `moov` → `mdat`, so the sample table precedes the media data and
/// the file scrubs/streams without a full download).
pub fn mux(params: &VideoParams) -> Vec<u8> {
    let ts = params.timescale.max(1);
    let total_dur: u64 = params.samples.iter().map(|s| s.duration as u64).sum();

    // mdat
    let mdat_data: Vec<u8> = params.samples.iter().flat_map(|s| s.data.clone()).collect();
    let mdat = box_of(b"mdat", &mdat_data);

    // ftyp
    let mut ftyp_body = Vec::new();
    ftyp_body.extend_from_slice(b"isom");
    push_u32(&mut ftyp_body, 0x200);
    ftyp_body.extend_from_slice(b"isomiso2avc1mp41");
    let ftyp = box_of(b"ftyp", &ftyp_body);

    // Build `moov` as a function of the final mdat-data offset so `stco` is
    // correct. The `stco` entry is a fixed 4-byte value, so `moov`'s length is
    // identical regardless of the offset value — build once to measure, then
    // rebuild with the real offset.
    let build_moov = |mdat_off: usize| -> Vec<u8> {
        // --- stbl ---
        // stsd (avc1 entry + avcC)
        let mut avc1 = Vec::new();
        avc1.extend_from_slice(&[0u8; 6]); // reserved
        push_u16(&mut avc1, 1); // data_reference_index
        avc1.extend_from_slice(&[0u8; 16]); // pre_defined/reserved (matches MF's 16-byte layout)
        push_u16(&mut avc1, params.width);
        push_u16(&mut avc1, params.height);
        push_u32(&mut avc1, 0x0048_0000); // horiz 72dpi
        push_u32(&mut avc1, 0x0048_0000); // vert 72dpi
        push_u32(&mut avc1, 0); // reserved
        push_u16(&mut avc1, 1); // frame_count
        let mut name = [0u8; 32];
        name[0] = 5;
        name[1..6].copy_from_slice(b"Leapa");
        avc1.extend_from_slice(&name);
        push_u16(&mut avc1, 0x0018); // depth
        push_u16(&mut avc1, 0xFFFF); // pre_defined = -1
        avc1.extend_from_slice(&params.avcc);
        let avc1_box = box_of(&params.entry_type, &avc1);

        let mut stsd = Vec::new();
        push_u32(&mut stsd, 1); // entry_count
        stsd.extend_from_slice(&avc1_box);
        let stsd = fullbox(b"stsd", 0, 0, &stsd);

        // stts (run-length)
        let mut stts_body = Vec::new();
        let mut entries: Vec<(u32, u32)> = Vec::new();
        for s in &params.samples {
            if let Some(last) = entries.last_mut()
                && last.1 == s.duration
            {
                last.0 += 1;
                continue;
            }
            entries.push((1, s.duration));
        }
        push_u32(&mut stts_body, entries.len() as u32);
        for (c, d) in &entries {
            push_u32(&mut stts_body, *c);
            push_u32(&mut stts_body, *d);
        }
        let stts = fullbox(b"stts", 0, 0, &stts_body);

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

        // stsz
        let mut stsz_body = Vec::new();
        push_u32(&mut stsz_body, 0); // uniform=0
        push_u32(&mut stsz_body, params.samples.len() as u32);
        for s in &params.samples {
            push_u32(&mut stsz_body, s.data.len() as u32);
        }
        let stsz = fullbox(b"stsz", 0, 0, &stsz_body);

        // stsc (single chunk holding all samples)
        let mut stsc_body = Vec::new();
        push_u32(&mut stsc_body, 1);
        push_u32(&mut stsc_body, 1); // first_chunk
        push_u32(&mut stsc_body, params.samples.len() as u32); // samples_per_chunk
        push_u32(&mut stsc_body, 1); // sample_description_index
        let stsc = fullbox(b"stsc", 0, 0, &stsc_body);

        // stco (one chunk offset -> into mdat)
        let mut stco_body = Vec::new();
        push_u32(&mut stco_body, 1);
        push_u32(&mut stco_body, mdat_off as u32);
        let stco = fullbox(b"stco", 0, 0, &stco_body);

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
        let dref = {
            let url = fullbox(b"url ", 0, 1, &[]);
            let mut b = Vec::new();
            push_u32(&mut b, 1);
            b.extend_from_slice(&url);
            fullbox(b"dref", 0, 0, &b)
        };
        let dinf = box_of(b"dinf", &dref);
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
        let matrix: [u32; 9] = [0x00010000, 0, 0, 0, 0x00010000, 0, 0, 0, 0x40000000];
        for m in matrix {
            push_u32(&mut tkhd, m);
        }
        push_u32(&mut tkhd, (params.width as u32) << 16);
        push_u32(&mut tkhd, (params.height as u32) << 16);
        let tkhd = fullbox(b"tkhd", 0, 3, &tkhd); // flags 3 = enabled|in_movie
        let trak = {
            let mut b = Vec::new();
            b.extend_from_slice(&tkhd);
            b.extend_from_slice(&mdia);
            box_of(b"trak", &b)
        };

        // --- moov ---
        let mut mvhd = Vec::new();
        push_u32(&mut mvhd, 0);
        push_u32(&mut mvhd, 0);
        push_u32(&mut mvhd, ts);
        push_u32(&mut mvhd, total_dur.min(u32::MAX as u64) as u32);
        push_u32(&mut mvhd, 0x00010000); // rate 1.0
        push_u16(&mut mvhd, 0x0100); // volume 1.0
        push_u16(&mut mvhd, 0);
        push_u32(&mut mvhd, 0);
        push_u32(&mut mvhd, 0);
        let matrix: [u32; 9] = [0x00010000, 0, 0, 0, 0x00010000, 0, 0, 0, 0x40000000];
        for m in matrix {
            push_u32(&mut mvhd, m);
        }
        mvhd.extend_from_slice(&[0u8; 24]); // pre_defined
        push_u32(&mut mvhd, 2); // next_track_ID
        let mvhd = fullbox(b"mvhd", 0, 0, &mvhd);
        let mut b = Vec::new();
        b.extend_from_slice(&mvhd);
        b.extend_from_slice(&trak);
        box_of(b"moov", &b)
    };

    // Two-pass: measure moov size with a placeholder offset, then rebuild with
    // the true mdat-data offset (ftyp + moov + 8-byte mdat header).
    let moov_probe = build_moov(0);
    let mdat_data_off = ftyp.len() + moov_probe.len() + 8;
    let moov = build_moov(mdat_data_off);

    // faststart: moov BEFORE mdat.
    let mut file = Vec::new();
    file.extend_from_slice(&ftyp);
    file.extend_from_slice(&moov);
    file.extend_from_slice(&mdat);
    file
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
