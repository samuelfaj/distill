// Modified for Distill by Samuel Fajreldines, 2026.
//! Exact numbers for small samples (upstream `lib/eval/stats.mjs`).

const BASE: u64 = 1_000_000_000;

/// A non-negative integer in base 1e9, enough for the exact binomial sum.
#[derive(Clone)]
struct Big(Vec<u32>);

impl Big {
    fn one() -> Self {
        Self(vec![1])
    }

    fn add(&mut self, other: &Self) {
        let mut carry = 0u64;
        for index in 0..self.0.len().max(other.0.len()) {
            let sum = u64::from(*self.0.get(index).unwrap_or(&0))
                + u64::from(*other.0.get(index).unwrap_or(&0))
                + carry;
            if index >= self.0.len() {
                self.0.push(0);
            }
            self.0[index] = (sum % BASE) as u32;
            carry = sum / BASE;
        }
        if carry > 0 {
            self.0.push(carry as u32);
        }
    }

    fn times(&mut self, factor: u64) {
        let mut carry = 0u64;
        for limb in &mut self.0 {
            let value = u64::from(*limb) * factor + carry;
            *limb = (value % BASE) as u32;
            carry = value / BASE;
        }
        while carry > 0 {
            self.0.push((carry % BASE) as u32);
            carry /= BASE;
        }
    }

    fn divide(&mut self, divisor: u64) {
        let mut remainder = 0u64;
        for limb in self.0.iter_mut().rev() {
            let value = remainder * BASE + u64::from(*limb);
            *limb = (value / divisor) as u32;
            remainder = value % divisor;
        }
        while self.0.len() > 1 && self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    fn to_f64(&self) -> f64 {
        let mut value = 0.0;
        for limb in self.0.iter().rev() {
            value = value * BASE as f64 + f64::from(*limb);
        }
        value
    }
}

/// Two-sided sign test: the chance of a split at least this uneven in either
/// direction, from the exact binomial sum.
pub fn sign_test(wins: u64, losses: u64) -> f64 {
    let n = wins + losses;
    if n == 0 {
        return 1.0;
    }
    assert!(
        n <= 1000,
        "the sign test here is exact up to 1000 decisive pairs"
    );
    let mut tail = Big(vec![0]);
    let mut term = Big::one();
    for k in 0..=wins.min(losses) {
        tail.add(&term);
        term.times(n - k);
        term.divide(k + 1);
    }
    let total = 2f64.powi(n as i32);
    (2.0 * tail.to_f64() / total).min(1.0)
}

/// Wilson score interval for k of n at 95%. It stays inside 0 to 1 and does
/// not collapse to a point at 6 of 6.
pub fn wilson(k: u64, n: u64) -> Option<(f64, f64)> {
    if n == 0 {
        return None;
    }
    let z = 1.96;
    let share = k as f64 / n as f64;
    let denominator = 1.0 + (z * z) / n as f64;
    let center = (share + (z * z) / (2.0 * n as f64)) / denominator;
    let half = (z * ((share * (1.0 - share)) / n as f64 + (z * z) / (4.0 * (n * n) as f64)).sqrt())
        / denominator;
    let low = if k == 0 {
        0.0
    } else {
        (center - half).max(0.0)
    };
    let high = if k == n {
        1.0
    } else {
        (center + half).min(1.0)
    };
    Some((low, high))
}

pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = sorted.len() / 2;
    Some(if sorted.len() % 2 == 1 {
        sorted[middle]
    } else {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_test_matches_the_numbers_the_report_quotes() {
        assert_eq!(sign_test(6, 0), 0.03125);
        assert_eq!(sign_test(5, 0), 0.0625);
        assert_eq!(sign_test(5, 1), 0.21875);
        assert_eq!(sign_test(7, 1), 0.0703125);
        assert_eq!(sign_test(8, 0), 0.0078125);
        assert_eq!(sign_test(0, 0), 1.0);
    }

    #[test]
    fn the_wilson_interval_holds_its_ends_and_median_matches() {
        let (low, high) = wilson(6, 6).expect("interval");
        assert!((low - 0.6097).abs() < 1e-4);
        assert_eq!(high, 1.0);
        let (low, _) = wilson(0, 6).expect("interval");
        assert_eq!(low, 0.0);
        assert_eq!(median(&[10.0, 20.0, 30.0]), Some(20.0));
        assert_eq!(median(&[5.25, 10.25, 15.25]), Some(10.25));
        assert_eq!(median(&[]), None);
    }
}
