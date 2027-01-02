//! Text for the size, date and type columns.

use std::path::Path;
use std::time::SystemTime;

pub fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = "KB";
    for next in ["MB", "GB", "TB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    let digits = match value {
        v if v < 10.0 => 2,
        v if v < 100.0 => 1,
        _ => 0,
    };
    format!("{value:.digits$} {unit}")
}

/// Recent times as an age, older ones as a local date.
pub fn date(time: SystemTime, now: SystemTime) -> String {
    let age = now.duration_since(time).map(|a| a.as_secs());
    match age {
        Ok(0..60) => "Just now".into(),
        Ok(s @ 60..3600) => format!("{} min ago", s / 60),
        Ok(s @ 3600..86400) => format!("{} h ago", s / 3600),
        Ok(s @ 86400..604800) => format!("{} d ago", s / 86400),
        _ => local(time),
    }
}

fn local(time: SystemTime) -> String {
    let Ok(since) = time.duration_since(SystemTime::UNIX_EPOCH) else {
        return String::new();
    };
    let seconds = since.as_secs() as libc::time_t;
    // SAFETY: `tm` is plain data that localtime_r fills in.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    if unsafe { libc::localtime_r(&seconds, &mut tm) }.is_null() {
        return String::new();
    }
    format!(
        "{}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

pub fn kind(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "File folder".into();
    }
    match Path::new(name).extension() {
        Some(ext) => format!("{} File", ext.to_string_lossy().to_uppercase()),
        None => "File".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn sizes_ages_and_types_read_naturally() {
        assert_eq!(size(689), "689 bytes");
        assert_eq!(size(2765), "2.70 KB");
        assert_eq!(size(239 * 1024), "239 KB");
        assert_eq!(size(3 << 30), "3.00 GB");
        let now = SystemTime::now();
        assert_eq!(date(now - Duration::from_secs(17 * 60), now), "17 min ago");
        assert_eq!(date(now - Duration::from_secs(30 * 86400), now).len(), 16);
        assert_eq!(kind("a.toml", false), "TOML File");
        assert_eq!(kind(".bashrc", false), "File");
    }
}
