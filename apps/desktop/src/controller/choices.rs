use swiftsay_platform::{Modifier, Shortcut};
use swiftsay_providers::SpeechVendor;
use swiftsay_storage::Settings;

pub const BUILTIN_PROVIDERS: [&str; 4] = ["groq", "openai", "deepgram", "xai"];
pub const ALL_PROVIDERS: [&str; 5] = ["groq", "openai", "deepgram", "xai", "custom"];

pub fn speech_vendor_for(
    provider: &str,
    custom_endpoint: Option<&str>,
) -> Result<SpeechVendor, String> {
    match provider {
        "groq" => Ok(SpeechVendor::Groq),
        "xai" => Ok(SpeechVendor::Xai),
        "openai" => Ok(SpeechVendor::OpenAi),
        "deepgram" => Ok(SpeechVendor::Deepgram),
        "custom" => {
            let origin = custom_endpoint
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or("Enter an HTTPS origin for Custom in Providers.")?;
            swiftsay_providers::https_endpoint(origin, "/v1/audio/transcriptions")
                .map_err(|error| error.to_string())?;
            Ok(SpeechVendor::Custom {
                origin: origin.to_owned(),
            })
        }
        _ => Err("Select a supported speech provider.".into()),
    }
}

pub fn speech_vendor(settings: &Settings) -> Result<SpeechVendor, String> {
    speech_vendor_for(&settings.provider, settings.custom_endpoint.as_deref())
}

pub fn provider_label(provider: &str) -> &'static str {
    match provider {
        "groq" => "Groq",
        "xai" => "xAI",
        "openai" => "OpenAI",
        "deepgram" => "Deepgram",
        _ => "Custom",
    }
}

pub fn provider_tagline(provider: &str) -> &'static str {
    match provider {
        "groq" => "Ultra-fast Whisper v3 transcription",
        "openai" => "GPT Transcribe and Whisper models",
        "deepgram" => "Low-latency Nova-3 speech recognition",
        "xai" => "Grok voice transcription with keyterms",
        _ => "Any OpenAI-compatible HTTPS endpoint",
    }
}

pub fn provider_monogram(provider: &str) -> &'static str {
    match provider {
        "groq" => "G",
        "openai" => "O",
        "deepgram" => "D",
        "xai" => "X",
        _ => "C",
    }
}

fn canonical_key(raw: &str) -> Option<(&'static str, bool)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "space" | " " => Some(("Space", false)),
        "enter" | "return" => Some(("Enter", false)),
        "tab" => Some(("Tab", false)),
        "backspace" => Some(("Backspace", false)),
        "insert" | "ins" => Some(("Insert", true)),
        "delete" | "del" => Some(("Delete", false)),
        "home" => Some(("Home", false)),
        "end" => Some(("End", false)),
        "pageup" | "page_up" => Some(("PageUp", false)),
        "pagedown" | "page_down" => Some(("PageDown", false)),
        "pause" | "break" => Some(("Pause", true)),
        "printscreen" | "print" => Some(("PrintScreen", true)),
        "`" | "grave" | "backquote" => Some(("`", false)),
        "-" | "minus" => Some(("-", false)),
        "=" | "equal" => Some(("=", false)),
        "[" | "bracketleft" => Some(("[", false)),
        "]" | "bracketright" => Some(("]", false)),
        "\\" | "backslash" => Some(("\\", false)),
        ";" | "semicolon" => Some((";", false)),
        "'" | "apostrophe" => Some(("'", false)),
        "," | "comma" => Some((",", false)),
        "." | "period" => Some((".", false)),
        "/" | "slash" => Some(("/", false)),
        _ => None,
    }
}

fn parse_function_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix('f')
        .or_else(|| trimmed.strip_prefix('F'))?;
    let number: u8 = rest.parse().ok()?;
    (1..=24).contains(&number).then(|| format!("F{number}"))
}

pub fn parse_shortcut(value: &str) -> Result<Shortcut, String> {
    let parser = || {
        let trimmed = value.trim();
        let without_prefix = trimmed
            .get(..6)
            .filter(|prefix| prefix.eq_ignore_ascii_case("press "))
            .map(|_| trimmed[6..].trim())
            .filter(|rest| !rest.is_empty())
            .unwrap_or(trimmed);
        let normalized = without_prefix.replace(['<', '>'], "+");
        let mut tokens: Vec<_> = normalized
            .split('+')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .collect();
        let raw_key = tokens.pop()?;

        let (key, allows_standalone) = if let Some((named, standalone)) = canonical_key(raw_key) {
            (named.to_owned(), standalone)
        } else if let Some(function_key) = parse_function_key(raw_key) {
            (function_key, true)
        } else if raw_key.len() == 1 && raw_key.as_bytes()[0].is_ascii_alphanumeric() {
            (raw_key.to_ascii_uppercase(), false)
        } else {
            return None;
        };

        if tokens.is_empty() && !allows_standalone {
            return None;
        }

        let mut modifiers = Vec::new();
        for token in tokens {
            let modifier = match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "primary" => Modifier::Control,
                "alt" => Modifier::Alt,
                "shift" => Modifier::Shift,
                "super" | "win" | "meta" | "cmd" | "command" | "logo" => Modifier::Super,
                _ => return None,
            };
            if modifiers.contains(&modifier) {
                return None;
            }
            modifiers.push(modifier);
        }
        Some(Shortcut { key, modifiers })
    };
    parser().ok_or_else(|| {
        "Add a modifier like Ctrl, Alt, or Super (e.g. Ctrl+Alt+Space) or press a function key like F8."
            .into()
    })
}

pub fn format_shortcut(shortcut: &Shortcut) -> String {
    let mut parts = [
        (Modifier::Control, "Ctrl"),
        (Modifier::Alt, "Alt"),
        (Modifier::Shift, "Shift"),
        (Modifier::Super, "Super"),
    ]
    .into_iter()
    .filter(|(modifier, _)| shortcut.modifiers.contains(modifier))
    .map(|(_, label)| label.to_owned())
    .collect::<Vec<_>>();
    let key = if let Some((named, _)) = canonical_key(&shortcut.key) {
        named.to_owned()
    } else if let Some(function_key) = parse_function_key(&shortcut.key) {
        function_key
    } else {
        shortcut.key.to_ascii_uppercase()
    };
    parts.push(key);
    parts.join("+")
}

pub fn normalize_portal_shortcut(raw: &str) -> String {
    parse_shortcut(raw)
        .map(|parsed| format_shortcut(&parsed))
        .unwrap_or_else(|_| raw.trim().to_owned())
}

pub fn shortcut_keycaps(value: &str) -> Vec<String> {
    let formatted = normalize_portal_shortcut(value);
    formatted
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Returns true when a modifier + typing-key chord (such as `Ctrl+Space` or `Ctrl+Shift+Space`)
/// can leak repeated characters into text editors on Wayland if held past key-repeat delay and
/// the modifier is released slightly before the main key.
pub fn shortcut_can_leak_text_on_hold(value: &str) -> bool {
    let Ok(parsed) = parse_shortcut(value) else {
        return false;
    };
    if parsed.modifiers.is_empty() {
        return false;
    }
    if parse_function_key(&parsed.key).is_some() {
        return false;
    }
    !matches!(
        parsed.key.as_str(),
        "Insert" | "Delete" | "Home" | "End" | "PageUp" | "PageDown" | "Pause" | "PrintScreen"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_chords_and_standalone_function_keys() {
        let chord = parse_shortcut("shift + ctrl + space").unwrap();
        assert_eq!(format_shortcut(&chord), "Ctrl+Shift+Space");

        let f8 = parse_shortcut("f8").unwrap();
        assert!(f8.modifiers.is_empty());
        assert_eq!(format_shortcut(&f8), "F8");

        let meta_d = parse_shortcut("meta+d").unwrap();
        assert_eq!(format_shortcut(&meta_d), "Super+D");

        let gnome = parse_shortcut("<Control><Alt>space").unwrap();
        assert_eq!(format_shortcut(&gnome), "Ctrl+Alt+Space");
        assert_eq!(normalize_portal_shortcut("Press <Control>space"), "Ctrl+Space");
        assert_eq!(
            normalize_portal_shortcut("<Control><Shift>grave"),
            "Ctrl+Shift+`"
        );
        assert_eq!(
            shortcut_keycaps("Ctrl+Alt+Space"),
            vec!["Ctrl", "Alt", "Space"]
        );

        assert!(shortcut_can_leak_text_on_hold("Ctrl+Space"));
        assert!(shortcut_can_leak_text_on_hold("Press <Control>space"));
        assert!(shortcut_can_leak_text_on_hold("Ctrl+Shift+Space"));
        assert!(!shortcut_can_leak_text_on_hold("F8"));
        assert!(!shortcut_can_leak_text_on_hold("Ctrl+F8"));
        assert!(!shortcut_can_leak_text_on_hold("Pause"));

        let punct = parse_shortcut("Ctrl+.").unwrap();
        assert_eq!(format_shortcut(&punct), "Ctrl+.");

        assert!(parse_shortcut("space").is_err());
        assert!(parse_shortcut("a").is_err());
        assert!(parse_shortcut(".").is_err());
        assert!(parse_shortcut("Ctrl+Escape").is_err());
    }
}
