#![no_main]
use libfuzzer_sys::fuzz_target;
// Answers of a NUT server (upsd) to LIST VAR / LIST CMD / errors.
fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = nlm_nut::parser::tokenize(&text);
    let _ = nlm_nut::parser::error_code(&text);
    let d = nlm_nut::parser::parse_list_vars(&text, "qnapups");
    let _ = nlm_core::ups::status_words(&text, true);
    let _ = nlm_core::ups::parse_nut_date(&text);
    let _ = d;
});
