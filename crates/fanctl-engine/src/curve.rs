//! Graph-curve normalisation and interpolation, ported from CoolerControl's
//! `daemon/src/engine/utils.rs` (`normalize_profile`, `interpolate_profile`; commit `0d73fb9`,
//! GPL-3.0-or-later). The offset-profile helpers are not ported: this app has no offset profiles.

use std::cmp::Ordering;

/// Ensures that:
///   - the profile is a monotonically increasing function
///   - the profile is sorted
///   - a (`critical_temp`, 100%) failsafe is enforced
///   - only the first profile step with duty=100% is kept
pub(crate) fn normalize_profile(
    profile: &[(f32, u8)],
    critical_temp: f64,
    max_duty_value: u8,
) -> Vec<(f64, u8)> {
    // Every step is capped, the first included: the loop below only compares later steps.
    let mut sorted_profile: Vec<(f64, u8)> = profile
        .iter()
        .map(|&(temp, duty)| (f64::from(temp), duty.min(max_duty_value)))
        .collect();
    sorted_profile.push((critical_temp, max_duty_value));
    sorted_profile.sort_by(|(temp_a, duty_a), (temp_b, duty_b)| {
        // reverse ordering for duty so that the largest given duty value is used
        temp_a
            .partial_cmp(temp_b)
            .unwrap_or(Ordering::Equal)
            .then(duty_b.cmp(duty_a))
    });
    let mut normalized_profile = Vec::with_capacity(sorted_profile.len());
    let Some(&(first_temp, first_duty)) = sorted_profile.first() else {
        return normalized_profile;
    };
    normalized_profile.push((first_temp, first_duty));
    let (mut previous_temp, mut previous_duty) = (first_temp, first_duty);
    for &(temp, duty) in sorted_profile[1..].iter() {
        // Strict comparison is fine here: it is compared against its own previous value.
        if temp == previous_temp {
            continue;
        }
        let adjusted_duty = duty.max(previous_duty);
        normalized_profile.push((temp, adjusted_duty));
        if adjusted_duty == max_duty_value {
            break;
        }
        previous_temp = temp;
        previous_duty = adjusted_duty;
    }
    debug_assert!(
        !normalized_profile.is_empty(),
        "normalized profile must not be empty"
    );
    debug_assert!(
        normalized_profile.windows(2).all(|w| w[0].1 <= w[1].1),
        "normalized profile duty must be monotonically increasing"
    );
    normalized_profile
}

/// The profile must be normalized first (Temp always increasing).
pub(crate) fn interpolate_profile(normalized_profile: &[(f64, u8)], temp: f64) -> u8 {
    if normalized_profile.is_empty() {
        return 0;
    }
    if normalized_profile.len() == 1 {
        return normalized_profile[0].1;
    }

    let idx = normalized_profile
        .binary_search_by(|(t, _)| t.partial_cmp(&temp).unwrap_or(Ordering::Equal))
        .unwrap_or_else(|i| i);

    if idx == 0 {
        return normalized_profile[0].1;
    }
    if idx >= normalized_profile.len() {
        return normalized_profile.last().expect("checked non-empty").1;
    }

    let (step_below_temp, step_below_duty) = normalized_profile[idx - 1];
    let (step_above_temp, step_above_duty) = normalized_profile[idx];

    if step_below_temp == step_above_temp {
        return step_below_duty;
    }

    let step_below_duty = f64::from(step_below_duty);
    let step_above_duty = f64::from(step_above_duty);
    (step_below_duty
        + (temp - step_below_temp) / (step_above_temp - step_below_temp)
            * (step_above_duty - step_below_duty))
        .round() as u8
}

#[cfg(test)]
mod tests {
    use super::{interpolate_profile, normalize_profile};

    #[test]
    fn test_normalize_profile() {
        let given_expected = vec![
            (
                (
                    vec![
                        (30f32, 40u8),
                        (25.0, 25),
                        (35.0, 30),
                        (40.0, 35),
                        (40.0, 80),
                    ],
                    60.0,
                    100,
                ),
                vec![
                    (25.0, 25u8),
                    (30.0, 40),
                    (35.0, 40),
                    (40.0, 80),
                    (60.0, 100),
                ],
            ),
            (
                (
                    vec![(30.0, 40), (25.0, 25), (35.0, 30), (40.0, 100)],
                    60.0,
                    100,
                ),
                vec![(25.0, 25), (30.0, 40), (35.0, 40), (40.0, 100)],
            ),
            (
                (
                    vec![(30.0, 40), (25.0, 25), (35.0, 100), (40.0, 100)],
                    60.0,
                    100,
                ),
                vec![(25.0, 25), (30.0, 40), (35.0, 100)],
            ),
            ((vec![(25.0, 30)], 60.0, 100), vec![(25.0, 30), (60.0, 100)]),
            ((vec![], 60.0, 100), vec![(60.0, 100)]),
        ];

        for (given, expected) in given_expected {
            assert_eq!(normalize_profile(&given.0, given.1, given.2), expected);
        }
    }

    #[test]
    fn test_interpolate_profile() {
        let given_expected = vec![
            ((vec![(20.0, 50u8), (50.0, 70), (60.0, 100)], 33.0), 59u8),
            ((vec![(20.0, 50), (50.0, 70)], 19.0), 50),
            ((vec![(20.0, 50), (50.0, 70)], 51.0), 70),
        ];
        for (given, expected) in given_expected {
            assert_eq!(interpolate_profile(&given.0, given.1), expected);
        }
    }

    #[test]
    fn test_interpolate_negative_profile() {
        let given_expected = vec![
            ((vec![(20.0, 50u8), (50.0, 70), (60.0, 20)], 33.0), 59u8),
            ((vec![(10.0, 50), (20.0, 30), (30.0, 80)], 20.0), 30),
            ((vec![(20.0, 50), (50.0, 30)], 51.0), 30),
        ];
        for (given, expected) in given_expected {
            assert_eq!(interpolate_profile(&given.0, given.1), expected);
        }
    }

    #[test]
    fn test_interpolate_single_profile() {
        let given_expected = vec![
            ((vec![(20.0, 50u8)], 20.0), 50),
            ((vec![(20.0, 50)], 0.0), 50),
            ((vec![(20.0, 50)], 80.0), 50),
            ((vec![(20.0, 70)], 80.0), 70),
            ((vec![(20.0, 10)], 80.0), 10),
        ];
        for (given, expected) in given_expected {
            assert_eq!(interpolate_profile(&given.0, given.1), expected);
        }
    }
}
