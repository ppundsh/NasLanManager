use crate::models::UpsData;

/// Splits one NUT protocol line into words. Double-quoted words may contain spaces and the
/// escapes `\"` and `\\` (NUT network protocol, "quoting" section).
pub fn tokenize(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.trim_end_matches(['\r', '\n']).chars().peekable();
    loop {
        while chars.peek() == Some(&' ') {
            chars.next();
        }
        let Some(&first) = chars.peek() else { break };
        let mut word = String::new();
        if first == '"' {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        if let Some(n) = chars.next() {
                            word.push(n);
                        }
                    }
                    '"' => break,
                    _ => word.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ' ' {
                    break;
                }
                word.push(c);
                chars.next();
            }
        }
        out.push(word);
    }
    out
}

/// The longest variable name and value kept, in characters.
const MAX_NAME: usize = 128;
const MAX_VALUE: usize = 512;
/// The longest error code; the real ones are short words.
const MAX_CODE: usize = 64;
/// Variables kept, and what they may take together. A real UPS has a few hundred short ones.
const MAX_VARS: usize = 512;
const MAX_TOTAL: usize = 256 * 1024;

/// Text of the server without control characters and without the invisible ones that disguise
/// it. They are replaced, not removed: a removal could make a word of two pieces (`O<01>L`
/// is not `OL`), and what a status says must not change.
pub fn clean(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            c if c.is_control() && c.is_whitespace() => ' ',
            c if c.is_control() => '\u{FFFD}',
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{061C}' | '\u{FEFF}' => {
                '\u{FFFD}'
            }
            c => c,
        })
        .collect()
}

/// `ups.status`, cleaned. The shutdown decision reads whole words of it, so it is never just
/// cut: one that is too long keeps every word with a meaning, once, and "…" for the rest.
fn clean_status(s: &str) -> String {
    const WORDS: [&str; 19] = [
        "OL", "OB", "LB", "HB", "RB", "FSD", "WAIT", "CAL", "CHRG", "DISCHRG", "BYPASS", "OFF", "OVER", "TRIM",
        "BOOST", "ALARM", "TEST", "ECO", "COMMBAD",
    ];
    let s = clean(s);
    if s.chars().count() <= MAX_VALUE {
        return s;
    }
    let mut words: Vec<&str> = WORDS
        .into_iter()
        .filter(|w| s.split_whitespace().any(|x| x == *w))
        .collect();
    if s.split_whitespace().any(|w| !WORDS.contains(&w)) {
        words.push("…");
    }
    words.join(" ")
}

/// Returns the server error code if the response is an `ERR <code>` line.
pub fn error_code(response: &str) -> Option<String> {
    let first = response.lines().next()?.trim();
    let rest = first.strip_prefix("ERR")?;
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let code = clean(rest.trim().split(' ').next().unwrap_or("UNKNOWN"));
    Some(code.chars().take(MAX_CODE).collect())
}

/// Parses a `LIST VAR <ups>` response. Only `VAR <ups_name> <key> "<value>"` lines for the
/// requested UPS are accepted, so the parser works for any UPS name (not just `ups`).
/// Texts are cleaned and limited (they go to every client in one frame); numbers and the
/// status are read from what the server sent.
pub fn parse_list_vars(response: &str, ups_name: &str) -> UpsData {
    let mut data = UpsData::default();
    let mut total = 0;

    for line in response.lines() {
        let words = tokenize(line);
        if words.len() < 4 || words[0] != "VAR" || words[1] != ups_name {
            continue;
        }
        let key = words[2].as_str();
        let value = words[3].trim();
        let num = || value.parse::<f64>().ok().filter(|v| v.is_finite());
        let status = (key == "ups.status").then(|| clean_status(value));
        let text = || match &status {
            Some(s) => s.clone(),
            None => clean(value).chars().take(MAX_VALUE).collect(),
        };
        let plain = key.len() <= MAX_NAME && key.bytes().all(|b| b.is_ascii_graphic());
        if plain && data.all_vars.len() < MAX_VARS {
            let v = text();
            if total + key.len() + v.len() <= MAX_TOTAL {
                total += key.len() + v.len();
                data.all_vars.insert(key.to_string(), v);
            }
        }

        match key {
            "battery.charge" => data.battery_charge = num(),
            "battery.runtime" => data.battery_runtime = num(),
            "battery.voltage" => data.battery_voltage = num(),
            "battery.type" => data.battery_type = Some(text()),
            "input.voltage" => data.input_voltage = num(),
            "input.voltage.fault" => data.input_voltage_fault = num(),
            "input.frequency" => data.input_frequency = num(),
            "output.voltage" => data.output_voltage = num(),
            "output.voltage.nominal" => data.output_voltage_nominal = num(),
            "output.frequency" => data.output_frequency = num(),
            "output.frequency.nominal" => data.output_frequency_nominal = num(),
            "ups.load" => data.ups_load = num(),
            "ups.status" => data.status = text(),
            "ups.realpower.nominal" => data.ups_realpower_nominal = num(),
            "ups.mfr" => data.ups_mfr = Some(text()),
            "ups.model" => data.ups_model = Some(text()),
            "ups.serial" => data.ups_serial = Some(text()),
            "ups.firmware" => data.ups_firmware = Some(text()),
            "ups.type" => data.ups_type = Some(text()),
            "ups.beeper.status" => data.ups_beeper_status = Some(text()),
            "driver.name" => data.driver_name = Some(text()),
            "driver.version" => data.driver_version = Some(text()),
            "ambient.temperature" => data.ambient_temp = num(),
            "output.current" => data.output_current = num(),
            "battery.current" => data.battery_current = num(),
            "ups.realpower" => data.ups_realpower = num(),
            _ => {
                if plain && data.extended_vars.len() < MAX_VARS {
                    data.extended_vars.insert(key.to_string(), text());
                }
            }
        }
    }

    // Some UPS drivers report the manufacturer / model only under device.*
    if data.ups_mfr.is_none() {
        data.ups_mfr = data.extended_vars.get("device.mfr").cloned();
    }
    if data.ups_model.is_none() {
        data.ups_model = data.extended_vars.get("device.model").cloned();
    }
    if data.ups_serial.is_none() {
        data.ups_serial = data.extended_vars.get("device.serial").cloned();
    }
    // If input.frequency is missing, show output.frequency instead of nothing.
    if data.input_frequency.is_none() {
        data.input_frequency = data.output_frequency;
    }

    data.calculate_power();
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "BEGIN LIST VAR qnapups\n\
VAR qnapups battery.charge \"100\"\n\
VAR qnapups battery.runtime \"1800\"\n\
VAR qnapups input.voltage \"229.0\"\n\
VAR qnapups output.voltage \"230.0\"\n\
VAR qnapups ups.load \"23\"\n\
VAR qnapups ups.status \"OL CHRG\"\n\
VAR qnapups device.mfr \"American Power Conversion\"\n\
VAR qnapups ups.model \"Back-UPS \\\"XS\\\" 1500G\"\n\
VAR other battery.charge \"5\"\n\
END LIST VAR qnapups\n";

    #[test]
    fn parses_any_ups_name() {
        let d = parse_list_vars(SAMPLE, "qnapups");
        assert_eq!(d.battery_charge, Some(100.0));
        assert_eq!(d.battery_runtime, Some(1800.0));
        assert_eq!(d.input_voltage, Some(229.0));
        assert_eq!(d.output_voltage, Some(230.0));
        assert_eq!(d.ups_load, Some(23.0));
        assert_eq!(d.status, "OL CHRG");
        assert_eq!(d.ups_mfr.as_deref(), Some("American Power Conversion"));
        assert_eq!(d.ups_model.as_deref(), Some("Back-UPS \"XS\" 1500G"));
    }

    #[test]
    fn ignores_other_ups_and_bad_numbers() {
        let d = parse_list_vars("VAR qnapups battery.charge \"NaN\"\nVAR x ups.load \"5\"\n", "qnapups");
        assert_eq!(d.battery_charge, None);
        assert_eq!(d.ups_load, None);
    }

    /// What a hostile server can send at most (4096 lines of 8 KB) stays small.
    #[test]
    fn variables_are_limited() {
        let started = std::time::Instant::now();
        for junk in ["\u{1}", "\u{7f}", "\u{202E}", "字", "a"] {
            let value = junk.repeat(8000 / junk.len());
            let mut text = String::from("BEGIN LIST VAR ups\nVAR ups ups.status \"OB LB\"\n");
            for i in 0..4094 {
                text.push_str(&format!("VAR ups a.{i:04} \"{value}\"\n"));
            }
            text.push_str(&format!("VAR ups ups.model \"{value}\"\n"));
            let d = parse_list_vars(&text, "ups");
            assert_eq!(d.status, "OB LB");
            let total: usize = d.all_vars.iter().map(|(k, v)| k.len() + v.len()).sum();
            assert!(total <= 256 * 1024, "{total}");
            let strings = d.all_vars.values().chain(d.extended_vars.values()).chain(&d.ups_model);
            for v in strings {
                assert!(v.chars().count() <= 512, "{}", v.len());
                assert!(!v.chars().any(|c| c.is_control() || c == '\u{202E}'), "{v:?}");
            }
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }

    /// Limiting `ups.status` never adds or drops a flag: whole words, as the server sent them.
    #[test]
    fn a_cleaned_status_has_the_same_flags() {
        let status = |s: &str| parse_list_vars(&format!("VAR u ups.status \"{s}\"\n"), "u").status;
        let flags = ["OL", "OB", "LB", "FSD", "CAL", "RB", "WAIT", "OFF", "BYPASS"];
        let has = |s: &str, f: &str| s.split_whitespace().any(|w| w == f);
        let long = "X".repeat(3000);
        let many = "OL ".repeat(2000);
        for s in [
            "OL CHRG",
            "O\u{1}L",
            "OL\u{1}",
            "O\u{202E}B",
            "OL\u{1b}[0m OB",
            "OL\tOB",
            "OB\u{85}LB",
            "OL\u{b}FSD",
            "WAIT",
            "FSD WAIT",
            "\u{1}",
            &format!("{long} OB LB"),
            &format!("OB {long} FSD"),
            &format!("{many}OB"),
            &many,
            &long,
        ] {
            let got = status(s);
            assert!(got.chars().count() <= 512 && !got.contains(char::is_control), "{got:?}");
            for f in flags {
                assert_eq!(
                    has(s, f),
                    has(&got, f),
                    "{f} in {:?}",
                    s.chars().take(40).collect::<String>()
                );
            }
            // Whether anything else was said counts too (a status of WAIT alone says nothing).
            let quiet = |s: &str| s.split_whitespace().all(|w| w == "FSD" || w == "WAIT");
            assert_eq!(quiet(s), quiet(&got), "{got:?}");
        }
        assert_eq!(status("OL  CHRG"), "OL  CHRG", "an ordinary one is not touched");
    }

    #[test]
    fn detects_errors() {
        assert_eq!(error_code("ERR UNKNOWN-UPS\n").as_deref(), Some("UNKNOWN-UPS"));
        assert_eq!(
            error_code("ERR ACCESS-DENIED extra\n").as_deref(),
            Some("ACCESS-DENIED")
        );
        assert_eq!(error_code("BEGIN LIST VAR ups\n"), None);
        assert_eq!(error_code("ERRX\n"), None);
        // Shown in the UPS status, so limited like the values.
        let long = error_code(&format!("ERR {}\n", "\u{1}".repeat(8000))).unwrap();
        assert!(
            long.chars().count() <= 64 && !long.contains(char::is_control),
            "{long:?}"
        );
    }
}
