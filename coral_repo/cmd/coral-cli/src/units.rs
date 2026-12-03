//! Human-readable CLI value parsers (`4G`, `512m`, `128`), `--pull` policy helpers and the
//! shared port-display formatter used by `coral ps` / `coral port`.

use clap::ValueEnum;

/// Image pull policy for `coral run` (matches Docker/Podman `--pull`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PullPolicy {
    /// Pull image from registry only if not already present locally (default).
    Missing,
    /// Always pull image before creating the container.
    Always,
    /// Never pull; fail immediately if the image is not installed locally.
    Never,
}

/// Parses memory strings like `0`, `128`, `128m`, `4G`, `1.5GiB` into MiB.
pub fn parse_memory_mb(raw: &str) -> Result<i64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("memory value must not be empty".into());
    }
    if s == "0" {
        return Ok(0);
    }

    let split_idx = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num_part, unit_part) = s.split_at(split_idx);
    if num_part.is_empty() {
        return Err(format!("invalid memory value '{raw}'"));
    }

    let val: f64 = num_part
        .parse()
        .map_err(|_| format!("invalid memory number '{num_part}' in '{raw}'"))?;
    if !val.is_finite() || val < 0.0 {
        return Err(format!("memory must be non-negative: '{raw}'"));
    }
    if val == 0.0 {
        return Ok(0);
    }

    let unit = unit_part.trim().to_ascii_lowercase();
    let mb = match unit.as_str() {
        "" | "m" | "mb" | "mib" => val,
        "k" | "kb" | "kib" => (val / 1024.0).ceil().max(1.0),
        "g" | "gb" | "gib" => val * 1024.0,
        "t" | "tb" | "tib" => val * 1024.0 * 1024.0,
        other => {
            return Err(format!(
                "unsupported memory unit '{other}' in '{raw}' (use k, m, g, or t)"
            ));
        }
    };

    if mb > i64::MAX as f64 {
        return Err(format!("memory limit too large: '{raw}'"));
    }
    Ok(mb.round() as i64)
}

/// Docker-style `PORTS` cell for `coral ps`: `0.0.0.0:8080->80/tcp`.
///
/// Ranges expand, and long lists are truncated to two entries plus a `+N` remainder so a wide
/// publish range cannot blow up the table.
pub fn ports_label(specs: &[String]) -> String {
    let mut rendered: Vec<String> = Vec::new();
    for raw in specs {
        match coral_net::PortMapping::parse_many(raw) {
            Ok(list) => rendered.extend(list.iter().map(ToString::to_string)),
            // Keep an unparsable spec visible instead of hiding it.
            Err(_) => rendered.push(raw.clone()),
        }
    }
    match rendered.len() {
        0 => "-".to_string(),
        n if n <= 2 => rendered.join(","),
        n => format!("{},+{}", rendered[..2].join(","), n - 2),
    }
}

/// Splits a stored `coral.ports` annotation (`"8080:80,9000:9000/udp"`) into specs.
pub fn split_port_specs(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_memory_mb;

    #[test]
    fn parses_plain_and_unit_memory_strings() {
        assert_eq!(parse_memory_mb("0").unwrap(), 0);
        assert_eq!(parse_memory_mb("128").unwrap(), 128);
        assert_eq!(parse_memory_mb("64m").unwrap(), 64);
        assert_eq!(parse_memory_mb("512MB").unwrap(), 512);
        assert_eq!(parse_memory_mb("4G").unwrap(), 4096);
        assert_eq!(parse_memory_mb("1.5gib").unwrap(), 1536);
        assert_eq!(parse_memory_mb("2048k").unwrap(), 2);
        assert_eq!(parse_memory_mb("512k").unwrap(), 1);
        assert_eq!(parse_memory_mb("1t").unwrap(), 1048576);
        assert!(parse_memory_mb("-5").is_err());
        assert!(parse_memory_mb("4x").is_err());
        assert!(parse_memory_mb("").is_err());
    }

    #[test]
    fn renders_and_truncates_the_ports_cell() {
        assert_eq!(super::ports_label(&[]), "-");
        assert_eq!(super::ports_label(&["8080:80".into()]), "0.0.0.0:8080->80/tcp");
        // A range expands; three or more entries collapse to two plus a remainder.
        assert_eq!(
            super::ports_label(&["7777-7778:7777-7778/udp".into()]),
            "0.0.0.0:7777->7777/udp,0.0.0.0:7778->7778/udp"
        );
        assert_eq!(
            super::ports_label(&["7777-7779:7777-7779/udp".into()]),
            "0.0.0.0:7777->7777/udp,0.0.0.0:7778->7778/udp,+1"
        );
        // An unparsable spec stays visible.
        assert_eq!(super::ports_label(&["nonsense".into()]), "nonsense");
    }

    #[test]
    fn splits_annotation_specs() {
        assert_eq!(
            super::split_port_specs("8080:80, 9000:9000/udp,"),
            vec!["8080:80".to_string(), "9000:9000/udp".to_string()]
        );
        assert!(super::split_port_specs("").is_empty());
    }
}
