use chrono::{DateTime, Datelike, SecondsFormat, Utc};

pub const DAY: i64 = 86_400;

pub fn now_ts() -> i64 {
    Utc::now().timestamp()
}

fn dt(ts: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(ts, 0)
        .unwrap_or_else(|| DateTime::from_timestamp(0, 0).expect("epoch"))
}

/// `YYYY-MM` bucket for a unix timestamp (UTC).
pub fn month_key(ts: i64) -> String {
    let d = dt(ts);
    format!("{:04}-{:02}", d.year(), d.month())
}

/// `YYYY-MM` key shifted by `delta` months relative to `ts`.
pub fn shift_month(ts: i64, delta: i32) -> String {
    let d = dt(ts);
    let total = d.year() * 12 + (d.month() as i32 - 1) + delta;
    let year = total.div_euclid(12);
    let month = total.rem_euclid(12) + 1;
    format!("{year:04}-{month:02}")
}

pub fn fmt_date(ts: i64) -> String {
    dt(ts).format("%d %b %Y").to_string()
}

pub fn fmt_datetime(ts: i64) -> String {
    dt(ts).format("%d %b %Y, %I:%M %p").to_string()
}

pub fn fmt_short(ts: i64) -> String {
    dt(ts).format("%d %b").to_string()
}

pub fn fmt_month_label(ts: i64) -> String {
    dt(ts).format("%B %Y").to_string()
}

/// RFC 3339 timestamp for JSON APIs.
pub fn iso(ts: i64) -> String {
    dt(ts).to_rfc3339_opts(SecondsFormat::Secs, true)
}
