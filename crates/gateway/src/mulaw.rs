//! G.711 μ-law codec (8 kHz, 8-bit ↔ PCM i16), std-only, no `unsafe` (T-011).
//!
//! Algorithm is the canonical Sun/G.711 reference: `decode` is bit-exact on
//! all 256 byte values, and `encode(decode(b)) == b` for every byte except
//! the negative-zero code `0x7F` (which encodes back to `0xFF`, i.e. zero).
//! Encoding is idempotent: `encode(decode(encode(s))) == encode(s)` for all
//! `s: i16`.

/// Decodes one μ-law byte to a PCM sample.
pub fn decode(byte: u8) -> i16 {
    let u = !byte;
    let sign = u & 0x80;
    let exponent = u32::from((u >> 4) & 0x07);
    let mantissa = i32::from(u & 0x0F);
    let magnitude = (((mantissa << 3) + 0x84) << exponent) - 0x84;
    let signed = if sign != 0 { -magnitude } else { magnitude };
    i16::try_from(signed).unwrap_or(0)
}

/// Encodes one PCM sample to a μ-law byte.
pub fn encode(sample: i16) -> u8 {
    const CLIP: i32 = 8159;
    const BIAS: i32 = 33;
    const SEG_UEND: [i32; 8] = [0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF, 0x1FFF];

    let mut pcm = i32::from(sample) >> 2;
    let mask: u8 = if pcm < 0 {
        pcm = -pcm;
        0x7F
    } else {
        0xFF
    };
    if pcm > CLIP {
        pcm = CLIP;
    }
    pcm += BIAS;
    match SEG_UEND.iter().position(|&end| pcm <= end) {
        Some(seg) => {
            let seg = i32::try_from(seg).unwrap_or(7);
            let mantissa = (pcm >> (seg + 1)) & 0x0F;
            let level = u8::try_from((seg << 4) | mantissa).unwrap_or(0);
            level ^ mask
        }
        None => 0x7F ^ mask,
    }
}

/// Decodes a μ-law byte slice to PCM samples.
pub fn decode_all(mulaw: &[u8]) -> Vec<i16> {
    mulaw.iter().copied().map(decode).collect()
}

/// Encodes PCM samples to μ-law bytes.
pub fn encode_all(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().copied().map(encode).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_reencode_is_bit_exact_for_all_but_negative_zero() {
        for byte in 0u8..=255 {
            let round = encode(decode(byte));
            if byte == 0x7F {
                assert_eq!(round, 0xFF, "negative zero collapses to zero");
            } else {
                assert_eq!(round, byte, "mismatch for byte {byte:#04x}");
            }
        }
    }

    #[test]
    fn encode_is_idempotent_for_every_sample() {
        for sample in i16::MIN..=i16::MAX {
            let once = encode(sample);
            assert_eq!(encode(decode(once)), once, "not idempotent at {sample}");
        }
    }

    #[test]
    fn known_g711_vectors() {
        assert_eq!(encode(0), 0xFF);
        assert_eq!(decode(0xFF), 0);
        assert_eq!(decode(0x80), 32124);
        assert_eq!(decode(0x00), -32124);
        assert_eq!(encode(32124), 0x80);
        assert_eq!(encode(-32124), 0x00);
        assert_eq!(encode(i16::MIN), 0x00);
        assert_eq!(encode(i16::MAX), 0x80);
    }

    #[test]
    fn slice_helpers_match_scalar_functions() {
        let bytes = [0xFF, 0x80, 0x00, 0x7E, 0x55];
        let pcm = decode_all(&bytes);
        assert_eq!(pcm.len(), bytes.len());
        assert_eq!(pcm[0], decode(0xFF));
        assert_eq!(pcm[4], decode(0x55));
        let re = encode_all(&pcm);
        assert_eq!(re[0], 0xFF);
        assert_eq!(re[1], 0x80);
        assert_eq!(re[2], 0x00);
        assert_eq!(re[3], 0x7E);
    }
}
