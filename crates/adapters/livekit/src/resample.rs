//! PCM16 mono sample-rate conversion between the call path and the LiveKit room.
//!
//! The canonical call-path frame is 8 kHz mono PCM16 (Exotel AgentStream); the
//! LiveKit room runs Opus at 48 kHz. Resampling is linear interpolation on the
//! way up and block averaging on the way down, both stateless per frame.

/// Call-path sample rate (matches `ports::voice_room::SAMPLE_RATE_HZ`).
pub const PORT_RATE_HZ: u32 = 8_000;
/// LiveKit / Opus native sample rate used on the room side.
pub const ROOM_RATE_HZ: u32 = 48_000;
/// Integer conversion factor `ROOM_RATE_HZ / PORT_RATE_HZ`.
pub const FACTOR: usize = 6;
const FACTOR_I32: i32 = 6;

/// Upsamples mono 8 kHz PCM16 samples to 48 kHz (x6) with linear interpolation.
///
/// Output length is exactly `samples.len() * FACTOR`.
pub fn upsample_8k_to_48k(samples: &[i16]) -> Vec<i16> {
    let mut out = Vec::with_capacity(samples.len().saturating_mul(FACTOR));
    for (index, &start) in samples.iter().enumerate() {
        let next = samples.get(index + 1).copied().unwrap_or(start);
        let start_i = i32::from(start);
        let delta = i32::from(next) - start_i;
        for step in 0..FACTOR {
            let step_i = i32::try_from(step).unwrap_or(0);
            out.push(to_i16(start_i + delta * step_i / FACTOR_I32));
        }
    }
    out
}

/// Downsamples mono 48 kHz PCM16 samples to 8 kHz (÷6) by block averaging.
///
/// Output length is `samples.len().div_ceil(FACTOR)`; a multiple-of-6 input
/// round-trips to the exact original length.
pub fn downsample_48k_to_8k(samples: &[i16]) -> Vec<i16> {
    let mut out = Vec::with_capacity(samples.len().div_ceil(FACTOR));
    for block in samples.chunks(FACTOR) {
        let sum: i32 = block.iter().map(|&sample| i32::from(sample)).sum();
        let count = i32::try_from(block.len()).unwrap_or(1);
        out.push(to_i16(sum / count));
    }
    out
}

fn to_i16(value: i32) -> i16 {
    i16::try_from(value).unwrap_or(if value < 0 { i16::MIN } else { i16::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 kHz triangle wave at 8 kHz: 8 samples per period.
    const TRIANGLE: [i16; 8] = [0, 2000, 4000, 6000, 8000, 6000, 4000, 2000];

    fn energy(samples: &[i16]) -> f64 {
        samples
            .iter()
            .map(|&sample| {
                let value = f64::from(sample);
                value * value
            })
            .sum()
    }

    #[test]
    fn rates_are_consistent() {
        assert_eq!(PORT_RATE_HZ, ports::voice_room::SAMPLE_RATE_HZ);
        assert_eq!(
            u32::try_from(FACTOR).unwrap_or(0) * PORT_RATE_HZ,
            ROOM_RATE_HZ
        );
        assert_eq!(FACTOR % 2, 0);
    }

    #[test]
    fn upsample_preserves_frame_duration() {
        let frame8k: Vec<i16> = (0..160).map(|i| TRIANGLE[i % 8]).collect();
        let up = upsample_8k_to_48k(&frame8k);
        assert_eq!(up.len(), 960);
    }

    #[test]
    fn downsample_preserves_frame_duration() {
        let frame48k = vec![5000i16; 960];
        let down = downsample_48k_to_8k(&frame48k);
        assert_eq!(down.len(), 160);
        assert!(down.iter().all(|&sample| sample == 5000));
    }

    #[test]
    fn downsample_handles_partial_tail_block() {
        let down = downsample_48k_to_8k(&[6000i16; 7]);
        assert_eq!(down, vec![6000, 6000]);
        assert!(downsample_48k_to_8k(&[]).is_empty());
    }

    #[test]
    fn round_trip_length_and_energy() {
        let frame8k: Vec<i16> = (0..160).map(|i| TRIANGLE[i % 8]).collect();
        let up = upsample_8k_to_48k(&frame8k);
        let back = downsample_48k_to_8k(&up);
        assert_eq!(back.len(), frame8k.len());

        let input_energy = energy(&frame8k);
        let output_energy = energy(&back);
        let ratio = output_energy / input_energy;
        assert!(
            (ratio - 1.0).abs() < 0.10,
            "energy ratio {ratio} outside 10% tolerance"
        );
    }

    #[test]
    fn silence_stays_silent() {
        let up = upsample_8k_to_48k(&[0i16; 160]);
        assert!(up.iter().all(|&sample| sample == 0));
        let down = downsample_48k_to_8k(&up);
        assert!(down.iter().all(|&sample| sample == 0));
    }
}
