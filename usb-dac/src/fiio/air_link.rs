//! Air Link firmware 2.x uses its own frequency warp and derives peak widths from the lower
//! half-gain edge. These are Contour's measured conversions (AirLinkLaw.kt, 48 kHz).

use std::f64::consts::PI;

fn centre_hz(hz: f64) -> f64 {
    let x = (hz / 24000.).powi(2);
    let coefficients = [-0.272909, 3.501016, -14.290496, 24.374424, -17.251055, 3.651356];
    hz * (1. + x * coefficients.into_iter().rev().fold(0., |p, c| c + x * p))
}

fn peak_q(hz: u16, hundredths: u16) -> f64 {
    let q = hundredths as f64 / 100.;
    if hz <= 1000 {
        return q;
    }
    let edge = (1. + 0.25 / (q * q)).sqrt() - 0.5 / q;
    let warp = |hz| (PI * centre_hz(hz) / 48000.).tan();
    let ratio = warp(hz as f64 * edge) / warp(hz as f64);
    1. / (1. / ratio - ratio)
}

/// Both conversions are monotonic. Pick the register whose sound comes closest.
fn nearest(mut low: u16, mut high: u16, target: f64, value: impl Fn(u16) -> f64) -> u16 {
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if value(mid) <= target {
            low = mid;
        } else {
            high = mid;
        }
    }
    if (value(high) - target).abs() < (value(low) - target).abs() { high } else { low }
}

/// Prefer whole Hz and hundredths of Q, keeping extra precision where needed for a lossless re-send.
fn display(register: u16, value: f64, mut scale: f64, inverse: impl Fn(f32) -> u16) -> f32 {
    for _ in 0..3 {
        let shown = ((value * scale).round() / scale) as f32;
        if inverse(shown) == register {
            return shown;
        }
        scale *= 10.;
    }
    value as f32
}

pub(super) fn frequency_register(hz: f32) -> u16 {
    nearest(20, 20000, hz as f64, |v| centre_hz(v as f64))
}

pub(super) fn frequency(register: u16) -> f32 {
    let register = register.min(frequency_register(20000.));
    display(register, centre_hz(register as f64), 1., frequency_register)
}

fn nearest_peak(hz: u16, q: f32) -> u16 {
    nearest(25, 1599, q as f64, |v| peak_q(hz, v))
}

pub(super) fn peak_register(hz: u16, q: f32) -> Option<u16> {
    let min = (peak_q(hz, 25) * 100. + 1e-9).floor() as f32 / 100.;
    let max = (peak_q(hz, 1599) * 100. - 1e-9).ceil() as f32 / 100.;
    (min..=max).contains(&q).then(|| nearest_peak(hz, q))
}

pub(super) fn width(hz: u16, register: u16) -> f32 {
    let hz = hz.min(frequency_register(20000.));
    display(register, peak_q(hz, register), 100., |q| nearest_peak(hz, q))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_centers_and_widths() {
        // Tolerances used by Contour against the 48 kHz hardware sweep.
        for (hz, q, center, width) in [(4000, 200, 3980.1, 1.94), (8000, 200, 7972.2, 1.699),
            (12000, 200, 12079., 1.356), (16000, 500, 15928.4, 2.42), (19000, 500, 19000., 1.366)] {
            assert!((centre_hz(hz as f64) - center).abs() < hz as f64 * 0.0006);
            assert!((peak_q(hz, q) / width - 1.).abs() < 0.01);
        }
        assert!(peak_register(16000, 15.).is_none());
    }

    #[test]
    fn displayed_values_map_back_to_the_same_registers() {
        for hz in 20..=frequency_register(20000.) {
            assert_eq!(frequency_register(frequency(hz)), hz);
        }
        for hz in [20, 1000, 1001, 8000, 16000, frequency_register(20000.)] {
            for q in 25..=1599 {
                assert_eq!(peak_register(hz, width(hz, q)), Some(q));
            }
        }
    }
}
