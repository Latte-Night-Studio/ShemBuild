use std::sync::OnceLock;

static IS_ENGLISH: OnceLock<bool> = OnceLock::new();

pub fn is_english() -> bool {
    *IS_ENGLISH.get_or_init(|| {
        // The app ships Ukrainian and English. System locales outside those two
        // fall back to English rather than to an unrelated translation.
        match sys_locale::get_locale() {
            Some(locale) => {
                let lower = locale.to_ascii_lowercase();
                !(lower == "uk" || lower.starts_with("uk-") || lower.starts_with("uk_"))
            }
            None => true,
        }
    })
}

pub fn get<'a>(ukrainian: &'a str, english: &'a str) -> &'a str {
    if is_english() { english } else { ukrainian }
}

pub fn format_thousands(value: u64) -> String {
    let sep = if is_english() { "," } else { "\u{00A0}" };
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push_str(sep);
        }
        out.push(ch);
    }
    out
}
