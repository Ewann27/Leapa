//! QPC-aligned timeline assembler for WASAPI capture streams.
//!
//! Process loopback (and a sleeping desktop) only delivers packets while the
//! captured tree is actually rendering audio, and the loopback queue holds only
//! about three 10 ms packets. The timeline therefore:
//!
//! - stages incoming float32 frames and slices them into fixed 10 ms blocks
//!   (`BLOCK_FRAMES` = 480 @ 48 kHz) stamped with the QPC time of their first frame;
//! - **gap-fills** a QPC hole between two packets with silence so the block grid
//!   never drifts, no matter how long the hole is (minutes of silence included);
//! - trims (or drops) a packet whose QPC start is behind the already-emitted span,
//!   so late audio never shifts the clock;
//! - synthesizes silence blocks once the stream has been quiet past `SILENCE_HOLD_US`
//!   so a real-time consumer keeps receiving blocks on the QPC grid during silence.

use core_types::AudioConfig;
use std::collections::VecDeque;

use crate::AudioBlock;

/// Canonical block size: 10 ms of audio at 48 kHz (480 frames -> 960 f32 stereo).
pub const BLOCK_FRAMES: usize = 480;

/// A QPC hole up to this size is treated as packet jitter, not a gap: the
/// samples are appended contiguously (no silence insert, no trim).
pub const GAP_EPS_US: i64 = 1_500;

/// How long past a block's end the stream must stay quiet before the block's
/// missing tail is synthesized as silence. Must exceed normal packet delivery
/// latency (packets arrive shortly after the audio they cover was rendered).
pub const SILENCE_HOLD_US: i64 = 40_000;

/// Counters useful for proving the clock never drifted on real hardware.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimelineStats {
    /// Packets handed to the timeline.
    pub packets: u64,
    /// Full 10 ms blocks emitted.
    pub blocks_emitted: u64,
    /// QPC holes bridged with silence (between packets).
    pub gaps_filled: u64,
    /// Frames of silence inserted for holes + idle block completion.
    pub frames_filled: u64,
    /// Frames trimmed from the head of late packets.
    pub frames_trimmed: u64,
    /// Frames dropped because the whole packet was late.
    pub frames_dropped: u64,
}

/// Assembles QPC-stamped canonical blocks from bursty capture packets.
pub struct Timeline {
    config: AudioConfig,
    started: bool,
    /// QPC (us) of the first frame of the next block to emit.
    next_block_qpc_us: i64,
    /// Interleaved f32 samples spanning contiguously from `next_block_qpc_us`.
    staged: VecDeque<f32>,
    stats: TimelineStats,
}

impl Timeline {
    pub fn new(config: AudioConfig) -> Self {
        Self {
            config,
            started: false,
            next_block_qpc_us: 0,
            staged: VecDeque::new(),
            stats: TimelineStats::default(),
        }
    }

    pub fn config(&self) -> &AudioConfig {
        &self.config
    }

    pub fn stats(&self) -> TimelineStats {
        self.stats
    }

    /// True once the first packet anchored the timeline.
    pub fn started(&self) -> bool {
        self.started
    }

    /// QPC (us) of the next block that will be emitted, if started.
    pub fn next_block_qpc_us(&self) -> Option<i64> {
        self.started.then_some(self.next_block_qpc_us)
    }

    /// Frames currently staged but not yet emitted as full blocks.
    pub fn staged_frames(&self) -> usize {
        self.staged.len() / self.channels()
    }

    /// True when the stream has been quiet long enough that the block starting
    /// at `next_block_qpc_us` should be completed with silence (see
    /// `SILENCE_HOLD_US`).
    pub fn silence_due(&self, now_us: i64) -> bool {
        self.started
            && now_us >= self.next_block_qpc_us + self.us_for_frames(BLOCK_FRAMES) + SILENCE_HOLD_US
    }

    /// Feed one captured packet of interleaved stereo frames.
    ///
    /// `qpc_us` is the QPC time of the packet's first frame; when the driver
    /// flagged the timestamp invalid pass `ts_valid = false` and the samples are
    /// appended contiguously.
    pub fn push_packet(&mut self, qpc_us: i64, ts_valid: bool, samples: &[f32]) {
        let ch = self.channels();
        let frames_in = samples.len() / ch;
        if frames_in == 0 {
            return;
        }
        self.stats.packets += 1;
        let trim = self.align(qpc_us, ts_valid, frames_in);
        self.staged.extend(&samples[trim * ch..]);
    }

    /// Feed `frames` of silence stamped at `qpc_us` (e.g. an
    /// `AUDCLNT_BUFFERFLAGS_SILENT` packet, whose data pointer must not be read).
    pub fn push_silence_packet(&mut self, qpc_us: i64, ts_valid: bool, frames: usize) {
        if frames == 0 {
            return;
        }
        self.stats.packets += 1;
        let trim = self.align(qpc_us, ts_valid, frames);
        self.push_zeros(frames - trim);
    }

    /// Close a partially filled block with silence (called when `silence_due`).
    /// A no-op when the staged data already ends on a block boundary or the
    /// timeline has not started.
    pub fn complete_block_with_silence(&mut self) {
        if !self.started {
            return;
        }
        let rem = self.staged_frames() % BLOCK_FRAMES;
        if rem != 0 {
            let fill = BLOCK_FRAMES - rem;
            self.push_zeros(fill);
            self.stats.frames_filled += fill as u64;
            self.stats.gaps_filled += 1;
        }
    }

    /// Pop the next 10 ms block if one is fully staged.
    pub fn pop_block(&mut self) -> Option<AudioBlock> {
        let ch = self.channels();
        if self.staged.len() < BLOCK_FRAMES * ch {
            return None;
        }
        let samples: Vec<f32> = self.staged.drain(..BLOCK_FRAMES * ch).collect();
        let qpc_us = self.next_block_qpc_us;
        self.next_block_qpc_us += self.us_for_frames(BLOCK_FRAMES);
        self.stats.blocks_emitted += 1;
        Some(AudioBlock {
            samples,
            config: self.config.clone(),
            qpc_us,
        })
    }

    /// Anchor / gap-fill / trim for an incoming packet of `frames_in` frames at
    /// `qpc_us`. Returns how many frames of the packet's head to skip (0 when the
    /// whole packet is usable, `frames_in` when it was dropped as fully late).
    fn align(&mut self, qpc_us: i64, ts_valid: bool, frames_in: usize) -> usize {
        if !self.started {
            self.started = true;
            self.next_block_qpc_us = qpc_us;
            return 0;
        }
        if !ts_valid {
            return 0;
        }
        let expected_us = self.next_block_qpc_us + self.us_for_frames(self.staged_frames());
        let diff = qpc_us - expected_us;
        if diff > GAP_EPS_US {
            // Hole in the stream: bridge it with silence up to the packet's QPC.
            let fill = self.frames_for_us(diff);
            self.push_zeros(fill);
            self.stats.frames_filled += fill as u64;
            self.stats.gaps_filled += 1;
            0
        } else if diff < -GAP_EPS_US {
            // Packet starts behind the timeline: trim the overlapped head.
            let trim = self.frames_for_us(-diff);
            if trim >= frames_in {
                self.stats.frames_dropped += frames_in as u64;
                frames_in
            } else {
                self.stats.frames_trimmed += trim as u64;
                trim
            }
        } else {
            0
        }
    }

    fn push_zeros(&mut self, frames: usize) {
        self.staged
            .resize(self.staged.len() + frames * self.channels(), 0.0);
    }

    fn channels(&self) -> usize {
        self.config.channels.max(1) as usize
    }

    fn us_for_frames(&self, frames: usize) -> i64 {
        (frames as i64 * 1_000_000) / self.config.sample_rate.max(1) as i64
    }

    fn frames_for_us(&self, us: i64) -> usize {
        let rate = self.config.sample_rate.max(1) as i64;
        ((us.max(0) * rate + 500_000) / 1_000_000) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AudioConfig {
        AudioConfig::default()
    }

    fn tone(frames: usize, tag: f32) -> Vec<f32> {
        vec![tag; frames * 2]
    }

    fn pop_all(t: &mut Timeline) -> Vec<AudioBlock> {
        let mut out = Vec::new();
        while let Some(b) = t.pop_block() {
            out.push(b);
        }
        out
    }

    #[test]
    fn contiguous_packets_emit_blocks_on_the_qpc_grid() {
        let mut t = Timeline::new(cfg());
        for i in 0..4 {
            t.push_packet(i * 10_000, true, &tone(BLOCK_FRAMES, i as f32 + 1.0));
        }
        let blocks = pop_all(&mut t);
        assert_eq!(blocks.len(), 4);
        for (i, b) in blocks.iter().enumerate() {
            assert_eq!(b.qpc_us, i as i64 * 10_000);
            assert_eq!(b.samples.len(), BLOCK_FRAMES * 2);
            assert!(b.samples.iter().all(|&s| s == i as f32 + 1.0));
        }
        let s = t.stats();
        assert_eq!(s.blocks_emitted, 4);
        assert_eq!(s.packets, 4);
        assert_eq!(s.gaps_filled, 0);
        assert_eq!(s.frames_filled, 0);
        assert_eq!(s.frames_trimmed, 0);
    }

    #[test]
    fn qpc_hole_is_filled_with_silence_and_grid_stays_put() {
        let mut t = Timeline::new(cfg());
        t.push_packet(0, true, &tone(BLOCK_FRAMES, 1.0));
        // 50 ms of silence skipped by the loopback client, then audio again.
        t.push_packet(60_000, true, &tone(BLOCK_FRAMES, 2.0));
        let blocks = pop_all(&mut t);
        // block @0 data, blocks @10ms..@50ms silence (5), block @60ms data.
        assert_eq!(blocks.len(), 7);
        assert_eq!(blocks[0].qpc_us, 0);
        assert!(blocks[0].samples.iter().all(|&s| s == 1.0));
        for (k, b) in blocks[1..6].iter().enumerate() {
            assert_eq!(b.qpc_us, (k as i64 + 1) * 10_000);
            assert!(
                b.samples.iter().all(|&s| s == 0.0),
                "block {k} should be silence"
            );
        }
        assert_eq!(blocks[6].qpc_us, 60_000);
        assert!(blocks[6].samples.iter().all(|&s| s == 2.0));
        let s = t.stats();
        assert_eq!(s.gaps_filled, 1);
        assert_eq!(s.frames_filled, 5 * BLOCK_FRAMES as u64);
        assert_eq!(s.blocks_emitted, 7);
    }

    #[test]
    fn partial_packet_is_completed_with_silence_when_quiet() {
        let mut t = Timeline::new(cfg());
        // 200 frames = 4.166 ms of data, then the stream goes quiet.
        t.push_packet(0, true, &tone(200, 0.5));
        assert!(t.pop_block().is_none());
        assert_eq!(t.staged_frames(), 200);
        assert!(!t.silence_due(10_000 + SILENCE_HOLD_US - 1));
        assert!(t.silence_due(10_000 + SILENCE_HOLD_US));
        t.complete_block_with_silence();
        let b = t.pop_block().expect("completed block");
        assert_eq!(b.qpc_us, 0);
        assert!(b.samples[..400].iter().all(|&s| s == 0.5));
        assert!(b.samples[400..].iter().all(|&s| s == 0.0));
        assert_eq!(t.stats().frames_filled, 280);
        assert_eq!(t.next_block_qpc_us(), Some(10_000));
    }

    #[test]
    fn late_packet_is_trimmed_at_the_head() {
        let mut t = Timeline::new(cfg());
        t.push_packet(0, true, &tone(BLOCK_FRAMES, 1.0));
        assert!(t.pop_block().is_some()); // timeline now at 10 ms
        // A packet stamped at 5 ms (5 ms late): head overlaps emitted span.
        t.push_packet(5_000, true, &tone(BLOCK_FRAMES, 2.0));
        let s = t.stats();
        assert_eq!(s.frames_trimmed, 240);
        assert_eq!(s.frames_dropped, 0);
        assert_eq!(t.staged_frames(), 240);
        assert_eq!(t.next_block_qpc_us(), Some(10_000));
    }

    #[test]
    fn fully_late_packet_is_dropped() {
        let mut t = Timeline::new(cfg());
        t.push_packet(0, true, &tone(BLOCK_FRAMES, 1.0));
        assert!(t.pop_block().is_some());
        t.push_packet(0, true, &tone(BLOCK_FRAMES, 2.0));
        let s = t.stats();
        assert_eq!(s.frames_dropped, BLOCK_FRAMES as u64);
        assert_eq!(t.staged_frames(), 0);
    }

    #[test]
    fn invalid_timestamp_is_treated_as_contiguous() {
        let mut t = Timeline::new(cfg());
        t.push_packet(0, true, &tone(BLOCK_FRAMES, 1.0));
        t.push_packet(999_999, false, &tone(BLOCK_FRAMES, 3.0));
        let blocks = pop_all(&mut t);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].qpc_us, 10_000);
        assert!(blocks[1].samples.iter().all(|&s| s == 3.0));
        assert_eq!(t.stats().gaps_filled, 0);
    }

    #[test]
    fn silence_packet_pushes_zeros_without_reading_data() {
        let mut t = Timeline::new(cfg());
        t.push_packet(0, true, &tone(BLOCK_FRAMES, 1.0));
        t.push_silence_packet(10_000, true, BLOCK_FRAMES);
        let blocks = pop_all(&mut t);
        assert_eq!(blocks.len(), 2);
        assert!(blocks[1].samples.iter().all(|&s| s == 0.0));
        assert_eq!(t.stats().packets, 2);
        assert_eq!(t.stats().frames_filled, 0);
    }

    #[test]
    fn jitter_under_epsilon_is_absorbed() {
        let mut t = Timeline::new(cfg());
        for i in 0..10 {
            // alternate -400 us / +400 us jitter around the 10 ms grid
            let qpc = i * 10_000 + if i % 2 == 0 { 0 } else { 400 };
            t.push_packet(qpc, true, &tone(BLOCK_FRAMES, 1.0));
        }
        let blocks = pop_all(&mut t);
        assert_eq!(blocks.len(), 10);
        let s = t.stats();
        assert_eq!(s.gaps_filled, 0);
        assert_eq!(s.frames_trimmed, 0);
        assert_eq!(s.frames_dropped, 0);
        assert_eq!(s.frames_filled, 0);
    }

    #[test]
    fn thirty_minutes_of_packets_do_not_drift() {
        let mut t = Timeline::new(cfg());
        // 1800 s at 10 ms packets = 180_000 packets / blocks.
        let n = 180_000usize;
        let mut blocks = 0u64;
        let mut last_qpc = 0i64;
        for i in 0..n {
            let qpc = i as i64 * 10_000 + (i % 3) as i64 * 7; // sub-epsilon 100 ns noise
            t.push_packet(qpc, true, &tone(BLOCK_FRAMES, 1.0));
            while let Some(b) = t.pop_block() {
                assert_eq!(b.qpc_us, last_qpc);
                last_qpc += 10_000;
                blocks += 1;
            }
        }
        assert_eq!(blocks, n as u64);
        assert_eq!(last_qpc, n as i64 * 10_000);
        let s = t.stats();
        assert_eq!(s.gaps_filled, 0);
        assert_eq!(s.frames_trimmed, 0);
        assert_eq!(s.frames_dropped, 0);
    }

    #[test]
    fn timeline_does_not_start_before_first_packet() {
        let mut t = Timeline::new(cfg());
        assert!(!t.started());
        assert!(!t.silence_due(i64::MAX));
        t.complete_block_with_silence();
        assert!(t.pop_block().is_none());
        assert_eq!(t.next_block_qpc_us(), None);
    }
}
