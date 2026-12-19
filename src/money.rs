//! Money helpers. All amounts are integer paise (1 rupee = 100 paise).

/// `1234567` -> `₹12,345.67`, with Indian digit grouping (`₹1,23,456.78`).
pub fn format_paise(paise: i64) -> String {
    let neg = paise < 0;
    let abs = (paise as i128).abs();
    let rupees = abs / 100;
    let fraction = abs % 100;
    let grouped = indian_group(&rupees.to_string());
    format!("{}₹{}.{:02}", if neg { "-" } else { "" }, grouped, fraction)
}

/// Signed variant used in ledger views: `+₹120.00` / `−₹50.00`.
pub fn format_signed(paise: i64) -> String {
    if paise > 0 {
        format!("+{}", format_paise(paise))
    } else if paise < 0 {
        format!("-{}", format_paise(paise.abs()))
    } else {
        format_paise(0)
    }
}

/// `1250` -> `12.50` (for prefilling rupee input boxes).
pub fn input_value(paise: i64) -> String {
    let abs = (paise as i128).abs();
    let sign = if paise < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

/// `1000` (basis points) -> `"10"`, `750` -> `"7.5"` — for percent input boxes.
pub fn percent_input(bps: i64) -> String {
    let whole = bps / 100;
    let frac = bps % 100;
    if frac == 0 {
        format!("{whole}")
    } else if frac % 10 == 0 {
        format!("{whole}.{}", frac / 10)
    } else {
        format!("{whole}.{frac:02}")
    }
}

/// `1000` (basis points) -> `"10%"`, `750` -> `"7.5%"`.
pub fn format_percent(bps: i64) -> String {
    format!("{}%", percent_input(bps))
}

/// Parse `"10"`, `"7.5"`, `"2.25"` (percent) into basis points.
pub fn parse_percent_bps(input: &str) -> Result<i64, String> {
    // parse_rupees yields hundredths, which is exactly basis points for percentages.
    let bps = parse_rupees(input)?;
    if bps > 10_000 {
        return Err("Percentage cannot exceed 100%".to_string());
    }
    Ok(bps)
}

fn indian_group(digits: &str) -> String {
    let n = digits.len();
    if n <= 3 {
        return digits.to_string();
    }
    let last3 = &digits[n - 3..];
    let mut rest = &digits[..n - 3];
    let mut groups: Vec<&str> = Vec::new();
    while rest.len() > 2 {
        let split = rest.len() - 2;
        groups.push(&rest[split..]);
        rest = &rest[..split];
    }
    groups.push(rest);
    groups.reverse();
    format!("{},{}", groups.join(","), last3)
}

/// Parse a rupee amount typed by a human (`"1,250"`, `"₹99.5"`, `"12.50"`) into paise.
pub fn parse_rupees(input: &str) -> Result<i64, String> {
    let cleaned: String = input
        .chars()
        .filter(|c| !matches!(c, '₹' | ',' | ' ' | '\u{a0}'))
        .collect();
    let s = cleaned.trim();
    if s.is_empty() {
        return Err("Enter an amount".to_string());
    }
    if s.starts_with('-') {
        return Err("Amount cannot be negative".to_string());
    }
    let (int_part, frac_part) = match s.split_once('.') {
        Some((a, b)) => (a, b),
        None => (s, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return Err("Enter a valid amount".to_string());
    }
    if !int_part.chars().all(|c| c.is_ascii_digit())
        || !frac_part.chars().all(|c| c.is_ascii_digit())
    {
        return Err("Enter a valid amount".to_string());
    }
    if frac_part.len() > 2 {
        return Err("Use at most 2 decimal places".to_string());
    }
    let rupees: i64 = if int_part.is_empty() {
        0
    } else {
        int_part
            .parse()
            .map_err(|_| "Amount is too large".to_string())?
    };
    let frac: i64 = match frac_part.len() {
        0 => 0,
        1 => frac_part.parse::<i64>().unwrap_or(0) * 10,
        _ => frac_part.parse::<i64>().unwrap_or(0),
    };
    rupees
        .checked_mul(100)
        .and_then(|v| v.checked_add(frac))
        .ok_or_else(|| "Amount is too large".to_string())
}

/// Platform fee on a reward, floored to the paise.
pub fn fee_paise(reward_paise: i64, fee_bps: i64) -> i64 {
    reward_paise * fee_bps / 10_000
}
