//! Coefficient order, signs and quantization from Contour's Q30Biquad.kt (see NOTICE).

#[derive(Clone, Copy)]
pub(super) enum Shelf {
    Slope,
    Fallback,
    Q,
}

/// The coefficients [b0, b1, b2, -a1, -a2] / a0. The coefficient bytes on the wire use
/// slope shelves even on DACs that play the Q registers. Only a few of those accept a
/// Q shelf as a fallback when a slope has no real solution.
pub(super) fn coefficients(freq: f64, gain_db: f64, q: f64, code: u8, rate_hz: f64, shelf: Shelf) -> Option<[f64; 5]> {
    if !(freq > 0. && freq < rate_hz / 2. && q.is_finite() && q > 0. && gain_db.is_finite()) {
        return None;
    }
    let a = 10_f64.powf(gain_db / 20.).sqrt();
    let (s, c) = (freq * std::f64::consts::TAU / rate_hz).sin_cos();
    let alpha = s / (2. * q);
    let [b0, b1, b2, a0, a1, a2] = match code {
        1 | 3 => {
            let radicand = (a + 1. / a) * (1. / q - 1.) + 2.;
            let sa = match shelf {
                Shelf::Q => alpha,
                Shelf::Fallback if radicand < 0. => alpha,
                _ => s / 2. * radicand.sqrt(),
            };
            let k = 2. * a.sqrt() * sa;
            let sign = if code == 1 { 1. } else { -1. };
            let (sum, diff) = (a + 1., a - 1.);
            let b = sum - sign * diff * c;
            let d = sum + sign * diff * c;
            [a * (b + k), 2. * a * (sign * diff - sum * c), a * (b - k),
             d + k, -2. * (sign * diff + sum * c), d - k]
        }
        2 => [1. + alpha * a, -2. * c, 1. - alpha * a, 1. + alpha / a, -2. * c, 1. - alpha / a],
        4 => [(1. - c) / 2., 1. - c, (1. - c) / 2., 1. + alpha, -2. * c, 1. - alpha],
        5 => [(1. + c) / 2., -(1. + c), (1. + c) / 2., 1. + alpha, -2. * c, 1. - alpha],
        _ => return None,
    };
    let values = [b0, b1, b2, -a1, -a2].map(|v| v / a0);
    values.iter().all(|v| v.is_finite()).then_some(values)
}

pub(crate) fn normalized(freq: f64, gain_db: f64, q: f64, code: u8, rate_hz: f64, q_shelf_fallback: bool) -> Option<[f64; 5]> {
    coefficients(freq, gain_db, q, code, rate_hz, if q_shelf_fallback { Shelf::Fallback } else { Shelf::Slope })
}

pub(crate) fn q30(freq: f64, gain_db: f64, q: f64, code: u8, rate_hz: f64, wrap: bool, q_shelf_fallback: bool) -> Option<[u8; 20]> {
    let values = normalized(freq, gain_db, q, code, rate_hz, wrap && q_shelf_fallback)?;
    let mut bytes = [0; 20];
    for (i, value) in values.iter().enumerate() {
        let v = value * 1073741824.;
        // The vendor quantizer rounds toward +infinity at ties, before negating a1 and a2.
        let n = if i < 3 { (v + 0.5).floor() } else { -(-v + 0.5).floor() };
        if !wrap && !(i32::MIN as f64..=i32::MAX as f64).contains(&n) {
            return None;
        }
        bytes[4 * i..4 * i + 4].copy_from_slice(&(n as i64 as i32).to_le_bytes());
    }
    Some(bytes)
}
