//! Compare paired measurements. Do not use workstation wall times as CI limits.
use anyhow::{Result, ensure};
use std::fmt::Write;

pub const PAIRS: usize = 7;

fn median(samples: &[f64; PAIRS]) -> f64 {
    let mut copy = *samples;
    copy.sort_by(f64::total_cmp);
    copy[PAIRS / 2]
}

#[derive(Clone, Copy)]
pub enum Metric {
    Time,
    Memory,
    Reads,
    Bytes,
}

impl Metric {
    // Fractional change and an absolute noise floor. A zero RDF-read
    // baseline is special: even one additional read is a regression.
    fn limits(self) -> (f64, f64) {
        match self {
            Self::Time => (0.20, 5.0),
            Self::Memory => (0.15, 8.0),
            Self::Reads => (0.10, 0.0),
            Self::Bytes => (0.10, 0.0),
        }
    }

    fn regression(self, pairs: &[[f64; 2]; PAIRS]) -> bool {
        let (fraction, floor) = self.limits();
        let exceeded = |[base, next]: [f64; 2]| next - base > (fraction * base).max(floor);
        if matches!(self, Self::Time | Self::Memory) {
            // A single slow runner sample must not veto a change.
            pairs.iter().copied().filter(|p| exceeded(*p)).count() >= 5
                && exceeded([median(&pairs.map(|p| p[0])), median(&pairs.map(|p| p[1]))])
        } else {
            pairs.iter().copied().any(exceeded)
        }
    }
}

pub fn compare(
    report: &mut String,
    label: &str,
    metric: Metric,
    pairs: [[f64; 2]; PAIRS],
) -> Result<bool> {
    ensure!(pairs.iter().flatten().all(|x| x.is_finite() && *x >= 0.0));
    let base = median(&pairs.map(|p| p[0]));
    let next = median(&pairs.map(|p| p[1]));
    let failed = metric.regression(&pairs);
    let change = if base > 0.0 {
        format!("{:+.1}%", 100.0 * (next / base - 1.0))
    } else {
        format!("{:+.2}", next - base)
    };
    let exceeded = if failed { "FAIL" } else { "pass" };
    writeln!(
        report,
        "| {label} | {base:.2} | {next:.2} | {change} | {exceeded} |"
    )?;
    Ok(failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_outlier_or_measurement_noise_does_not_block() {
        let mut p = [[100., 119.]; PAIRS];
        p[1][1] = 1000.;
        assert!(!Metric::Time.regression(&p));
        assert!(!Metric::Time.regression(&[[2., 6.]; PAIRS]));
        assert!(!Metric::Memory.regression(&[[24., 29.]; PAIRS]));
    }
    #[test]
    fn sustained_slowdown_and_extra_reads_block() {
        let mut p = [[100., 126.]; PAIRS];
        p[0][1] = 80.;
        p[1][1] = 90.;
        assert!(Metric::Time.regression(&p));
        assert!(Metric::Memory.regression(&p));
        p[2][1] = 100.;
        assert!(!Metric::Time.regression(&p));
        let mut warm = [[0., 0.]; PAIRS];
        warm[5][1] = 1.;
        assert!(Metric::Reads.regression(&warm));
        assert!(Metric::Bytes.regression(&[[1000., 1101.]; PAIRS]));
    }
}
