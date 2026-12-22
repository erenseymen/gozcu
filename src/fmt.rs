use crate::i18n::{comma_decimal, percent_first, t, tf};
use gtk::glib;

fn dec(v: f64, digits: usize) -> String {
    let s = format!("{v:.digits$}");
    if comma_decimal() { s.replace('.', ",") } else { s }
}

pub fn bytes(v: f64) -> String {
    let mut v = v.max(0.0);
    for u in ["B", "KiB", "MiB", "GiB"] {
        if v < 1023.5 {
            return format!("{} {u}", dec(v, if u == "B" || v >= 99.95 { 0 } else { 1 }));
        }
        v /= 1024.0;
    }
    format!("{} TiB", dec(v, if v >= 99.95 { 0 } else { 1 }))
}

pub fn rate(v: f64) -> String {
    format!("{}/s", bytes(v))
}

fn pct(s: String) -> String {
    if percent_first() { format!("%{s}") } else { format!("{s}%") }
}

pub fn percent(v: f32) -> String {
    pct(dec(v as f64, 0))
}

/// One decimal below 10 %, where most processes live.
pub fn percent1(v: f32) -> String {
    pct(dec(v as f64, if v < 9.95 { 1 } else { 0 }))
}

pub fn num(v: f64, digits: usize, unit: &str) -> String {
    format!("{} {unit}", dec(v, digits))
}

pub fn temp(v: f32) -> String {
    num(v as f64, 0, "°C")
}

pub fn duration(secs: f64) -> String {
    let m = (secs / 60.0) as u64;
    let (d, h, m) = (m / 1440, m / 60 % 24, m % 60);
    let s = |v: u64| v.to_string();
    if d > 0 {
        tf("{} d {} h", &[&s(d), &s(h)])
    } else if h > 0 {
        tf("{} h {} min", &[&s(h), &s(m)])
    } else if m > 0 {
        tf("{} min", &[&s(m)])
    } else {
        t("under a minute")
    }
}

pub fn ago(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s < 60 {
        tf("{} s ago", &[&s.to_string()])
    } else {
        tf("{} min {} s ago", &[&(s / 60).to_string(), &(s % 60).to_string()])
    }
}

/// A point in the past given in Unix time, shorter the closer it is.
pub fn moment(unix: f64) -> String {
    let at = glib::DateTime::from_unix_local(unix as i64);
    let (Ok(at), Ok(now)) = (at, glib::DateTime::now_local()) else { return String::new() };
    moment_from(&at, &now)
}

fn moment_from(at: &glib::DateTime, now: &glib::DateTime) -> String {
    // Compares calendar days, not 24-hour spans.
    let on = |days: i32| now.add_days(-days).is_ok_and(|d| d.ymd() == at.ymd());
    let f = if on(0) {
        t("Today %H:%M")
    } else if on(1) {
        t("Yesterday %H:%M")
    } else if (2..7).any(on) {
        t("%a %H:%M")
    } else if at.year() == now.year() {
        t("%b %-d")
    } else {
        t("%b %-d %Y")
    };
    at.format(&f).map(|s| s.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(1023.0), "1023 B");
        assert_eq!(bytes(1023.9), "1.0 KiB");
        assert_eq!(bytes(1536.0), "1.5 KiB");
        assert_eq!(bytes(250.0 * 1048576.0), "250 MiB");
        assert_eq!(bytes(3.0 * 1024f64.powi(4)), "3.0 TiB");
        assert_eq!(percent1(9.96), "10%");
        assert_eq!(percent1(0.04), "0.0%");
    }

    #[test]
    fn moments() {
        let at = |y, m, d, h| glib::DateTime::from_utc(y, m, d, h, 5, 0.0).unwrap();
        let now = at(2026, 1, 8, 1);
        for (then, want) in [
            (at(2026, 1, 8, 0), "Today 00:05"),
            (at(2026, 1, 7, 23), "Yesterday 23:05"),
            (at(2026, 1, 2, 9), "Fri 09:05"),
            (at(2026, 1, 1, 9), "Jan 1"),
            (at(2025, 12, 31, 9), "Dec 31 2025"),
        ] {
            assert_eq!(moment_from(&then, &now), want);
        }
    }
}
