//! Bounded stopping reference for a confirmed stationary radar lead.

const DURATION_SCALES: [f64; 7] = [1.0, 0.92, 1.08, 0.84, 1.16, 0.76, 1.24];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StoppedLeadProfile {
    pub velocity: f64,
    pub accel: f64,
    pub jerk: f64,
    pub duration: f64,
}

/// Return velocity, acceleration, jerk and remaining duration, or no reference.
pub fn stopped_lead_profile(
    speed: f64,
    accel: f64,
    distance: f64,
    lookahead: f64,
) -> Option<StoppedLeadProfile> {
    if ![speed, accel, distance, lookahead]
        .iter()
        .all(|v| v.is_finite())
    {
        return None;
    }
    if !((0.12..=8.0).contains(&speed)
        && (-2.0..=0.10).contains(&accel)
        && distance > 0.0
        && lookahead > 0.0
        && lookahead <= 1.0)
    {
        return None;
    }

    // Quintic position with the measured initial state and zero terminal v/a.
    let nominal_duration = 2.0 * distance / speed;
    let initial_accel = accel.min(0.0);
    for scale in DURATION_SCALES {
        let duration = nominal_duration * scale;
        if (0.45..=8.0).contains(&duration) {
            if let Some(profile) =
                sample_profile(speed, initial_accel, distance, duration, lookahead)
            {
                return Some(profile);
            }
        }
    }
    None
}

fn sample_profile(
    speed: f64,
    accel: f64,
    distance: f64,
    duration: f64,
    lookahead: f64,
) -> Option<StoppedLeadProfile> {
    let duration_sq = duration * duration;
    let duration_cu = duration_sq * duration;
    let b = speed * duration;
    let c = accel * duration_sq / 2.0;
    let p = 10.0 * distance - 6.0 * b - 3.0 * c;
    let q = -15.0 * distance + 8.0 * b + 3.0 * c;
    let r = 6.0 * distance - 3.0 * b - c;

    let sample = |u: f64| -> (f64, f64, f64) {
        let v = (b + u * (2.0 * c + u * (3.0 * p + u * (4.0 * q + u * 5.0 * r)))) / duration;
        let a = (2.0 * c + u * (6.0 * p + u * (12.0 * q + u * 20.0 * r))) / duration_sq;
        let j = (6.0 * p + u * (24.0 * q + u * 60.0 * r)) / duration_cu;
        (v, a, j)
    };

    // Check the extrema of acceleration and jerk over the full profile.
    let mut points = [0.0_f64; 5];
    let mut count = 2_usize;
    points[0] = 0.0;
    points[1] = 1.0;
    if r.abs() > 1e-9 {
        points[count] = -q / (5.0 * r);
        count += 1;
        let disc = (24.0 * q).powi(2) - 4.0 * 60.0 * r * 6.0 * p;
        if disc >= 0.0 {
            let root = disc.sqrt();
            points[count] = (-24.0 * q - root) / (120.0 * r);
            points[count + 1] = (-24.0 * q + root) / (120.0 * r);
            count += 2;
        }
    } else if q.abs() > 1e-9 {
        points[count] = -p / (4.0 * q);
        count += 1;
    }

    for &point in &points[..count] {
        if (0.0..=1.0).contains(&point) {
            let (_, a, j) = sample(point);
            if !((-2.0..=1e-6).contains(&a) && j.abs() <= 1.5) {
                return None;
            }
        }
    }

    let (v, a, j) = sample((lookahead / duration).min(1.0));
    Some(StoppedLeadProfile {
        velocity: v.max(0.0),
        accel: a.min(0.0),
        jerk: if lookahead < duration { j } else { 0.0 },
        duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_is_bounded_braking_only() {
        for (speed, accel, distance) in [
            (2.0, 0.0, 6.0),
            (5.0, -0.5, 12.0),
            (8.0, -1.0, 25.0),
            (0.5, 0.0, 0.8),
            (2.0, 0.08, 6.0),
        ] {
            let profile = stopped_lead_profile(speed, accel, distance, 0.2)
                .unwrap_or_else(|| panic!("expected profile for ({speed}, {accel}, {distance})"));
            assert!((0.0..=speed + 1e-6).contains(&profile.velocity));
            assert!((-2.0..=0.0).contains(&profile.accel));
            assert!(profile.jerk.abs() <= 1.5);
            assert!((0.45..=8.0).contains(&profile.duration));
        }
    }

    #[test]
    fn profile_refuses_out_of_envelope_inputs() {
        for (speed, accel, distance, lookahead) in [
            (0.1, 0.0, 5.0, 0.2),
            (9.0, 0.0, 30.0, 0.2),
            (3.0, -2.5, 6.0, 0.2),
            (3.0, 0.5, 6.0, 0.2),
            (3.0, 0.0, 0.0, 0.2),
            (3.0, 0.0, -1.0, 0.2),
            (3.0, 0.0, 6.0, 0.0),
            (3.0, 0.0, 6.0, 1.1),
            (8.0, 0.0, 2.0, 0.2),
            (f64::NAN, 0.0, 6.0, 0.2),
            (3.0, 0.0, f64::INFINITY, 0.2),
        ] {
            assert_eq!(
                stopped_lead_profile(speed, accel, distance, lookahead),
                None,
                "expected None for ({speed}, {accel}, {distance}, {lookahead})"
            );
        }
    }

    #[test]
    fn lookahead_past_duration_reports_stop() {
        let profile = stopped_lead_profile(0.12, 0.0, 0.05, 1.0).unwrap();
        assert!(profile.duration < 1.0);
        assert!(profile.velocity.abs() < 1e-9);
        assert!(profile.accel.abs() < 1e-9);
        assert_eq!(profile.jerk, 0.0);
    }
}
