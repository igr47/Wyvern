//! Calendar maths and number formatting (no chrono dependency).

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYY-MM-DD[ T]HH:MM[:SS[.f]]` -> seconds since the Unix epoch (UTC).
pub fn parse_iso(s: &str) -> Option<f64> {
    let s = s.trim();
    let (date, time) = match s.split_once(|c| c == ' ' || c == 'T') {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let mut it = date.split('-');
    let (y, m, d): (i64, i64, i64) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    let mut secs = days_from_civil(y, m, d) as f64 * 86_400.0;
    if let Some(t) = time {
        let mut p = t.trim_end_matches('Z').split(':');
        let h: f64 = p.next()?.parse().ok()?;
        let mi: f64 = p.next().map_or(Some(0.0), |v| v.parse().ok())?;
        let sec: f64 = p.next().map_or(Some(0.0), |v| v.parse().ok())?;
        secs += h * 3600.0 + mi * 60.0 + sec;
    }
    Some(secs)
}

pub fn fmt_time(t: f64) -> String {
    if !t.is_finite() {
        return String::new();
    }
    let days = (t / 86_400.0).floor();
    let rem = t - days * 86_400.0;
    let (y, m, d) = civil_from_days(days as i64);
    if rem < 0.5 {
        format!("{y:04}-{m:02}-{d:02}")
    } else {
        let s = rem.round() as i64;
        format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    }
}

pub fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    let a = v.abs();
    if a != 0.0 && !(1e-3..1e7).contains(&a) {
        return format!("{v:.2e}");
    }
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Smallest positive gap between consecutive values (bar / candle width). Assumes
/// roughly sorted input; O(n).
pub fn min_step(xs: &[f64]) -> f64 {
    let m = xs.windows(2).map(|w| (w[1] - w[0]).abs()).filter(|d| *d > 0.0).fold(f64::INFINITY, f64::min);
    if m.is_finite() { m } else { 1.0 }
}

/// Time label sized to the visible span: dates for long ranges, clock times for short ones.
pub fn fmt_time_span(t: f64, span: f64) -> String {
    if span >= 2.0 * 86_400.0 {
        return fmt_time(t).chars().take(10).collect();
    }
    let full = fmt_time(t);
    let clock = full.get(11..).unwrap_or("00:00:00");
    if span >= 600.0 { format!("{} {}", full.get(5..10).unwrap_or(""), &clock[..5.min(clock.len())]) } else { clock.to_string() }
}



/// `v` with about `sig` significant digits and no trailing zeros (labels, bin edges).
pub fn fmt_sig(v: f64, sig: usize) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if v == 0.0 {
        return "0".into();
    }
    let mag = v.abs().log10().floor() as i32;
    if !(-4..9).contains(&mag) {
        return format!("{v:.*e}", sig.saturating_sub(1));
    }
    let dec = (sig as i32 - 1 - mag).max(0) as usize;
    let s = format!("{v:.dec$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn significant_digits() {
        assert_eq!(fmt_sig(154.76432, 3), "155");
        assert_eq!(fmt_sig(0.123456, 3), "0.123");
        assert_eq!(fmt_sig(2.5, 3), "2.5");
        assert_eq!(fmt_sig(0.0, 3), "0");
        assert_eq!(fmt_sig(-1.2345, 2), "-1.2");
        assert_eq!(fmt_sig(12345678901.0, 3), "1.23e10");
    }
}

