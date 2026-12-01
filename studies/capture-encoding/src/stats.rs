//! Exact nearest-rank percentiles over raw samples.

#[derive(Clone, Copy, Debug)]
pub struct Summary {
    pub samples: usize,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
    pub p999: u64,
    pub max: u64,
    pub mean: f64,
}

pub fn summarize(samples: &mut [u64]) -> Summary {
    assert!(!samples.is_empty(), "no samples");
    samples.sort_unstable();
    let n = samples.len();
    // Nearest rank, with the quantile given in tenths of a percent.
    let at = |permille: usize| samples[(permille * n).div_ceil(1_000).saturating_sub(1)];
    Summary {
        samples: n,
        p50: at(500),
        p95: at(950),
        p99: at(990),
        p999: at(999),
        max: samples[n - 1],
        mean: samples.iter().map(|&v| v as f64).sum::<f64>() / n as f64,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn nearest_rank() {
        let mut values: Vec<u64> = (1..=1_000).rev().collect();
        let s = super::summarize(&mut values);
        assert_eq!(
            (s.p50, s.p95, s.p99, s.p999, s.max),
            (500, 950, 990, 999, 1_000)
        );
    }
}
