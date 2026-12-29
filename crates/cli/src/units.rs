//! Sizes and speeds as people write them.

const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];

pub fn bytes(value: u64) -> String {
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// Reads `500K`, `2M`, `1.5MiB/s` or plain bytes.
pub fn parse_speed(text: &str) -> Result<u64, String> {
    let bad = || format!("'{text}' isn't a speed; try 500K or 2M");
    let lower = text.trim().to_ascii_lowercase();
    let lower = lower.strip_suffix("/s").unwrap_or(&lower);
    let split = lower
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(lower.len());
    let (number, unit) = lower.split_at(split);
    let factor: u64 = match unit.trim() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        _ => return Err(bad()),
    };
    let number: f64 = number.parse().map_err(|_| bad())?;
    let speed = (number * factor as f64) as u64;
    // A tiny limit must not turn into "no limit".
    Ok(if number > 0.0 { speed.max(1) } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_speeds() {
        assert_eq!(parse_speed("500"), Ok(500));
        assert_eq!(parse_speed("500K"), Ok(512_000));
        assert_eq!(parse_speed("1.5 MiB/s"), Ok(1_572_864));
        assert_eq!(parse_speed("0"), Ok(0));
        assert_eq!(parse_speed("0.1"), Ok(1));
        for bad in ["", "fast", "-5", "5X", "1.2.3"] {
            assert!(parse_speed(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn writes_sizes() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(5 << 30), "5.0 GiB");
    }
}
