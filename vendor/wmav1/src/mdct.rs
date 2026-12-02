// SPDX-License-Identifier: LGPL-2.1-or-later
// Independent FFT implementation of the forward MDCT used by the WMA1 port.

use std::f32::consts::PI;

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f32,
    im: f32,
}

impl Complex {
    fn phase(angle: f32) -> Self {
        let (im, re) = angle.sin_cos();
        Self { re, im }
    }

    fn mul(self, rhs: Self) -> Self {
        Self {
            re: self.re * rhs.re - self.im * rhs.im,
            im: self.re * rhs.im + self.im * rhs.re,
        }
    }
}

pub struct Mdct {
    window: Vec<f32>,
    input_phase: Vec<Complex>,
    output_phase: Vec<Complex>,
    roots: Vec<Complex>,
    bit_rev: Vec<usize>,
    work: Vec<Complex>,
}

impl Mdct {
    pub fn new(n: usize) -> Self {
        let theta = PI / n as f32;
        Self {
            window: (0..2 * n)
                .map(|i| (theta * 0.5 * (i as f32 + 0.5)).sin())
                .collect(),
            input_phase: (0..n)
                .map(|i| Complex::phase(-theta * 0.5 * i as f32))
                .collect(),
            output_phase: (0..n)
                .map(|k| Complex::phase(-theta * 0.5 * (k as f32 + 0.5)))
                .collect(),
            roots: (0..n / 2)
                .map(|k| Complex::phase(-2.0 * theta * k as f32))
                .collect(),
            bit_rev: (0..n)
                .map(|i| i.reverse_bits() >> (usize::BITS - n.ilog2()))
                .collect(),
            work: vec![Complex::default(); n],
        }
    }

    pub fn transform(&mut self, previous: &[f32], current: &[f32], output: &mut [f32]) {
        let size = self.work.len();
        let half = size / 2;
        let (previous_window, current_window) = self.window.split_at(size);
        // Fold the two windowed halves into a length-N DCT-IV.
        for i in 0..size {
            let phase = self.input_phase[i];
            let value = if i < half {
                let lo = half - 1 - i;
                let hi = half + i;
                -(current[lo] * current_window[lo] + current[hi] * current_window[hi])
            } else {
                let lo = i - half;
                let hi = size - 1 - lo;
                previous[lo] * previous_window[lo] - previous[hi] * previous_window[hi]
            };
            self.work[self.bit_rev[i]] = Complex {
                re: value * phase.re,
                im: value * phase.im,
            };
        }
        let mut width = 2;
        while width <= size {
            let half = width / 2;
            for block in self.work.chunks_exact_mut(width) {
                let (left, right) = block.split_at_mut(half);
                for (j, (x, y)) in left.iter_mut().zip(right).enumerate() {
                    let a = *x;
                    let b = y.mul(self.roots[j * (size / width)]);
                    *x = Complex {
                        re: a.re + b.re,
                        im: a.im + b.im,
                    };
                    *y = Complex {
                        re: a.re - b.re,
                        im: a.im - b.im,
                    };
                }
            }
            width *= 2;
        }
        // Even DCT bins use the lower FFT half. Odd bins use the complex
        // conjugates of the upper half in reverse order.
        for (i, pair) in output.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let even = self.work[i];
            let odd = self.work[size - 1 - i];
            pair[0] = even.mul(self.output_phase[2 * i]).re;
            pair[1] = Complex {
                re: odd.re,
                im: -odd.im,
            }
            .mul(self.output_phase[2 * i + 1])
            .re;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_form_matches_mdct_definition() {
        const N: usize = 16;
        let mut m = Mdct::new(N);
        let x: Vec<_> = (0..2 * N).map(|i| (i as f32 * 1.7).sin()).collect();
        let mut actual = [0.0; N];
        m.transform(&x[..N], &x[N..], &mut actual);
        for (k, value) in actual.into_iter().enumerate() {
            let expected: f32 = x
                .iter()
                .zip(&m.window)
                .enumerate()
                .map(|(i, (x, w))| {
                    x * w
                        * (PI / N as f32 * (i as f32 + 0.5 + N as f32 / 2.) * (k as f32 + 0.5))
                            .cos()
                })
                .sum();
            assert!(
                (value - expected).abs() < 0.0001,
                "{k}: {value} != {expected}"
            );
        }
    }
}
