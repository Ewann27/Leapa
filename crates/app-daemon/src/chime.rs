//! Optional soft confirmation chime (Slice 3c) for Exclusive Fullscreen users
//! who cannot see the toast. A short, quiet two-note sine WAV is synthesized in
//! memory and played with `PlaySoundW(SND_MEMORY | SND_ASYNC)`.

/// Build a small PCM WAV in memory: 48 kHz mono 16-bit, soft attack/release.
/// Two gentle notes (A5 then D6) with a short gap — calm, not an alarm.
pub fn chime_wav() -> Vec<u8> {
    let rate = 48_000u32;
    let amp = 0.16f32;
    let mut samples: Vec<f32> = Vec::new();
    // (frequency Hz, duration ms)
    let notes = [(880.0f32, 90u32), (0.0, 20), (1174.66, 140)];
    for (freq, ms) in notes {
        let n = (rate as u64 * ms as u64 / 1000) as usize;
        for i in 0..n {
            if freq <= 0.0 {
                samples.push(0.0);
                continue;
            }
            let t = i as f32 / rate as f32;
            // sin^2 attack/release envelope (6 ms each) keeps clicks out.
            let edge = 0.006f32;
            let dur = n as f32 / rate as f32;
            let env = (t / edge).min(1.0).min((dur - t) / edge).clamp(0.0, 1.0);
            let env = env * env;
            samples.push(amp * env * (std::f32::consts::TAU * freq * t).sin());
        }
    }
    encode_wav_mono16(&samples, rate)
}

/// Encode f32 mono samples as a canonical 44-byte-header PCM WAV.
pub fn encode_wav_mono16(samples: &[f32], rate: u32) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut wav = Vec::with_capacity(44 + data_len);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        wav.extend_from_slice(&v.to_le_bytes());
    }
    wav
}

/// Play the chime asynchronously on the default audio device. Best effort:
/// returns false when the sound could not be started.
pub fn play_chime(wav: &[u8]) -> bool {
    if wav.len() < 44 {
        return false;
    }
    unsafe {
        windows::Win32::Media::Audio::PlaySoundW(
            windows::core::PCWSTR(wav.as_ptr() as *const u16),
            None,
            windows::Win32::Media::Audio::SND_MEMORY
                | windows::Win32::Media::Audio::SND_ASYNC
                | windows::Win32::Media::Audio::SND_NODEFAULT,
        )
        .as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chime_wav_is_a_valid_pcm_wav() {
        let wav = chime_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        let riff_size = u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]);
        assert_eq!(riff_size as usize, wav.len() - 8);
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(data_len as usize, wav.len() - 44);
        let channels = u16::from_le_bytes([wav[22], wav[23]]);
        let rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
        let bits = u16::from_le_bytes([wav[34], wav[35]]);
        assert_eq!((channels, rate, bits), (1, 48_000, 16));
        // ~250 ms total (90 + 20 + 140), quiet peak (amp 0.16 ≈ 5242 LSB).
        let frames = data_len as usize / 2;
        assert!((frames as i64 - 12_000).abs() < 50, "frames={frames}");
        let peak = wav[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| (i16::from_le_bytes([c[0], c[1]]) as i32).abs())
            .max()
            .unwrap();
        assert!(peak > 4000 && peak < 6000, "peak={peak}");
        // The middle gap (samples 90..110 ms) is silence.
        let gap = i16::from_le_bytes([
            wav[44 + 2 * (48_000 * 9 / 100 + 500)],
            wav[44 + 2 * (48_000 * 9 / 100 + 500) + 1],
        ]);
        assert_eq!(gap, 0);
    }
}
