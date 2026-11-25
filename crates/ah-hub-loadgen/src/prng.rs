// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A small deterministic PRNG (xorshift64*), so runs are repeatable without a
//! dependency. Not for anything security-related.

/// xorshift64* (Vigna, "An experimental exploration of Marsaglia's xorshift
/// generators, scrambled", <https://arxiv.org/abs/1402.6246>).
#[derive(Debug, Clone)]
pub struct Prng(u64);

impl Prng {
    pub fn new(seed: u64) -> Self {
        // A zero state would stay zero.
        Self(seed.max(1))
    }

    /// A generator derived from this seed and a stream number, so each task
    /// gets an independent, repeatable sequence.
    pub fn fork(seed: u64, stream: u64) -> Self {
        Self::new(seed ^ stream.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform in [0, 1).
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in [lo, hi).
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        if hi <= lo {
            return lo;
        }
        lo + (self.next_u64() % (hi - lo) as u64) as usize
    }

    /// Exponentially distributed with the given mean (Poisson arrivals).
    pub fn exp(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.unit()).ln()
    }

    /// Log-normal with the given median and 90th percentile: the shape of
    /// production recording sizes (p50 0.6 MB, p90 5.5 MB on 2026-11-24).
    pub fn lognormal_p50_p90(&mut self, p50: f64, p90: f64) -> f64 {
        // z(0.9) = 1.2816
        let sigma = (p90 / p50).ln() / 1.2816;
        p50 * (sigma * self.normal()).exp()
    }

    /// Standard normal (Box–Muller).
    pub fn normal(&mut self) -> f64 {
        let u1 = 1.0 - self.unit();
        let u2 = self.unit();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lognormal_median_is_close_to_p50() {
        let mut rng = Prng::new(7);
        let mut v: Vec<f64> = (0..20_000).map(|_| rng.lognormal_p50_p90(1.0, 6.0)).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p50 = v[v.len() / 2];
        let p90 = v[v.len() * 9 / 10];
        assert!((0.9..1.1).contains(&p50), "p50 {p50}");
        assert!((5.0..7.0).contains(&p90), "p90 {p90}");
    }

    #[test]
    fn range_stays_in_bounds() {
        let mut rng = Prng::new(1);
        for _ in 0..10_000 {
            let x = rng.range(3, 9);
            assert!((3..9).contains(&x));
        }
    }
}
