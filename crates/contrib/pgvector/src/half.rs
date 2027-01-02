//! IEEE 754 half precision as pgvector's halfutils.h keeps it: a u16.

#[inline]
pub fn half_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exponent = ((h & 0x7C00) >> 10) as u32;
    let mantissa = (h & 0x03FF) as u32;
    f32::from_bits(match (exponent, mantissa) {
        (31, 0) => sign | 0x7F80_0000,
        (31, m) => sign | 0x7FC0_0000 | (m << 13),
        (0, 0) => sign,
        (0, m) => {
            // Subnormal: the value is m * 2^-24, exact in single precision.
            let v = m as f32 * f32::from_bits((127 - 24) << 23);
            sign | v.to_bits()
        }
        (e, m) => sign | ((e + 127 - 15) << 23) | (m << 13),
    })
}

/// Float4ToHalfUnchecked: to the nearest, ties to even; what is too large becomes infinite.
#[inline]
pub fn f32_to_half(num: f32) -> u16 {
    let bin = num.to_bits();
    let sign = ((bin & 0x8000_0000) >> 16) as u16;
    let exponent = ((bin & 0x7F80_0000) >> 23) as i32 - 127;
    let mantissa = bin & 0x007F_FFFF;
    if num.is_nan() {
        return sign | 0x7E00 | (mantissa >> 13) as u16;
    }
    if exponent > 15 {
        return sign | 0x7C00;
    }
    if exponent < -25 {
        return sign;
    }
    // The significand with the bits below the half's last place, 13 of them for a normal number.
    let (significand, drop, biased) = if exponent < -14 {
        (mantissa | 0x0080_0000, (13 - 14 - exponent) as u32, 0)
    } else {
        (mantissa, 13, ((exponent + 15) as u32) << 10)
    };
    let kept = significand >> drop;
    let rest = significand & ((1 << drop) - 1);
    let middle = 1 << (drop - 1);
    let up = rest > middle || (rest == middle && kept & 1 == 1);
    // A carry out of the mantissa raises the exponent, up to infinity.
    sign | (biased + kept + up as u32) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_half_survives_the_way_through_single_precision() {
        for h in 0..=u16::MAX {
            let f = half_to_f32(h);
            if f.is_nan() {
                assert!(half_to_f32(f32_to_half(f)).is_nan());
            } else {
                assert_eq!(f32_to_half(f), h, "{h:#x} is {f}");
            }
        }
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(half_to_f32(0x7BFF), 65504.0);
    }

    // Between two neighbours the middle goes to the even one, and its own neighbours to the nearer.
    #[test]
    fn the_middle_goes_to_the_even_neighbour() {
        for h in 0..0x7BFFu16 {
            let middle = (half_to_f32(h) + half_to_f32(h + 1)) / 2.0;
            assert_eq!(f32_to_half(middle), h + (h & 1), "{h:#x}");
            assert_eq!(
                f32_to_half(f32::from_bits(middle.to_bits() - 1)),
                h,
                "{h:#x}"
            );
            assert_eq!(
                f32_to_half(f32::from_bits(middle.to_bits() + 1)),
                h + 1,
                "{h:#x}"
            );
        }
        assert_eq!(f32_to_half(65519.996), 0x7BFF);
        assert_eq!(f32_to_half(65520.0), 0x7C00);
        assert_eq!(f32_to_half(-f32::MAX), 0xFC00);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_processor_converts_alike() {
        use core::arch::x86_64::*;
        #[target_feature(enable = "avx,f16c")]
        fn both(h: u16) -> (f32, u16) {
            let f = _mm_cvtss_f32(_mm_cvtph_ps(_mm_cvtsi32_si128(h as i32)));
            let back = _mm_cvtps_ph::<0>(_mm_set_ss(f * 1.0003));
            (f, _mm_extract_epi16::<0>(back) as u16)
        }
        if !std::arch::is_x86_feature_detected!("f16c") {
            return;
        }
        for h in 0..=u16::MAX {
            // SAFETY: the feature was asked for just above.
            let (f, back) = unsafe { both(h) };
            if !f.is_nan() {
                assert_eq!(half_to_f32(h), f);
                assert_eq!(f32_to_half(f * 1.0003), back, "{h:#x}");
            }
        }
    }
}
