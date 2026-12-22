use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub fn parse_keys(specs: &[String]) -> Result<Vec<KeyEvent>, String> {
    if specs.is_empty() {
        return Err("at least one key is required".to_owned());
    }
    specs.iter().map(|spec| parse_key(spec)).collect()
}

pub fn parse_key(spec: &str) -> Result<KeyEvent, String> {
    let raw = spec.trim();
    if raw.is_empty() {
        return Err("key cannot be empty".to_owned());
    }
    if let Some(event) = parse_legacy_alias(raw)? {
        return Ok(event);
    }
    let mut mods = KeyModifiers::NONE;
    let parts: Vec<&str> = split_key_parts(raw);
    if parts.is_empty() {
        return Err(format!("invalid key: {spec}"));
    }
    for prefix in &parts[..parts.len() - 1] {
        match prefix.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= KeyModifiers::CONTROL,
            "alt" | "meta" => mods |= KeyModifiers::ALT,
            "shift" => mods |= KeyModifiers::SHIFT,
            _ => return Err(format!("unknown modifier '{prefix}' in key '{spec}'")),
        }
    }
    let last = parts[parts.len() - 1];
    let code = parse_key_code(last).ok_or_else(|| format!("invalid key: {spec}"))?;
    if code == KeyCode::Tab && mods.contains(KeyModifiers::SHIFT) {
        return Ok(KeyEvent::new(KeyCode::BackTab, mods - KeyModifiers::SHIFT));
    }
    Ok(KeyEvent::new(code, mods))
}

fn split_key_parts(raw: &str) -> Vec<&str> {
    // Handle trailing literal "+" such as "ctrl++" or "+".
    if raw == "+" {
        return vec!["+"];
    }
    if let Some(prefix) = raw.strip_suffix("++") {
        let mut parts: Vec<&str> = prefix.split('+').filter(|p| !p.is_empty()).collect();
        parts.push("+");
        return parts;
    }
    raw.split('+').collect()
}

fn parse_legacy_alias(raw: &str) -> Result<Option<KeyEvent>, String> {
    let (flag, rest) = if let Some(rest) = raw.strip_prefix("C-").or_else(|| raw.strip_prefix("c-"))
    {
        (KeyModifiers::CONTROL, rest)
    } else if let Some(rest) = raw.strip_prefix("M-").or_else(|| raw.strip_prefix("m-")) {
        (KeyModifiers::ALT, rest)
    } else if let Some(rest) = raw.strip_prefix("S-").or_else(|| raw.strip_prefix("s-")) {
        (KeyModifiers::SHIFT, rest)
    } else {
        return Ok(None);
    };
    if rest.is_empty() {
        return Err(format!("invalid key: {raw}"));
    }
    let code = parse_key_code(rest).ok_or_else(|| format!("invalid key: {raw}"))?;
    if code == KeyCode::Tab && flag == KeyModifiers::SHIFT {
        return Ok(Some(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)));
    }
    Ok(Some(KeyEvent::new(code, flag)))
}

fn parse_key_code(name: &str) -> Option<KeyCode> {
    let mut chars = name.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return Some(KeyCode::Char(ch));
    }
    let lower = name.to_ascii_lowercase();
    if let Some(num) = lower.strip_prefix('f')
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit())
    {
        let n: u8 = num.parse().ok()?;
        return (1..=24).contains(&n).then_some(KeyCode::F(n));
    }
    Some(match lower.as_str() {
        "enter" | "return" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "esc" | "escape" => KeyCode::Esc,
        "backspace" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "insert" | "ins" => KeyCode::Insert,
        "space" => KeyCode::Char(' '),
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "minus" => KeyCode::Char('-'),
        "plus" => KeyCode::Char('+'),
        "equal" | "equals" => KeyCode::Char('='),
        "backtick" | "grave" => KeyCode::Char('`'),
        "comma" => KeyCode::Char(','),
        "period" | "dot" => KeyCode::Char('.'),
        "slash" => KeyCode::Char('/'),
        "backslash" => KeyCode::Char('\\'),
        "semicolon" => KeyCode::Char(';'),
        "quote" | "apostrophe" => KeyCode::Char('\''),
        "lbracket" => KeyCode::Char('['),
        "rbracket" => KeyCode::Char(']'),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_printable_special_function_and_punctuation_keys() {
        assert_eq!(parse_key("a").unwrap().code, KeyCode::Char('a'));
        assert_eq!(parse_key("Z").unwrap().code, KeyCode::Char('Z'));
        assert_eq!(parse_key("enter").unwrap().code, KeyCode::Enter);
        assert_eq!(parse_key("escape").unwrap().code, KeyCode::Esc);
        assert_eq!(parse_key("ESC").unwrap().code, KeyCode::Esc);
        assert_eq!(parse_key("space").unwrap().code, KeyCode::Char(' '));
        assert_eq!(parse_key("f1").unwrap().code, KeyCode::F(1));
        assert_eq!(parse_key("F24").unwrap().code, KeyCode::F(24));
        assert!(parse_key("f25").is_err());
        assert!(parse_key("f0").is_err());
        assert_eq!(parse_key("minus").unwrap().code, KeyCode::Char('-'));
        assert_eq!(parse_key("lbracket").unwrap().code, KeyCode::Char('['));
        assert_eq!(parse_key("period").unwrap().code, KeyCode::Char('.'));
        assert_eq!(parse_key(".").unwrap().code, KeyCode::Char('.'));
    }

    #[test]
    fn parses_modifiers_and_legacy_aliases() {
        let ev = parse_key("ctrl+h").unwrap();
        assert_eq!(ev.code, KeyCode::Char('h'));
        assert_eq!(ev.modifiers, KeyModifiers::CONTROL);

        let ev = parse_key("control+j").unwrap();
        assert_eq!(ev.code, KeyCode::Char('j'));
        assert_eq!(ev.modifiers, KeyModifiers::CONTROL);

        let ev = parse_key("meta+alt+x").unwrap();
        assert_eq!(ev.code, KeyCode::Char('x'));
        assert_eq!(ev.modifiers, KeyModifiers::ALT);

        assert_eq!(
            parse_key("shift+tab").unwrap(),
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)
        );
        assert_eq!(
            parse_key("S-tab").unwrap(),
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)
        );
        assert_eq!(
            parse_key("C-c").unwrap(),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
        );
        assert_eq!(
            parse_key("M-x").unwrap(),
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT)
        );
        assert_eq!(
            parse_key("ctrl++").unwrap(),
            KeyEvent::new(KeyCode::Char('+'), KeyModifiers::CONTROL)
        );
    }

    #[test]
    fn parse_keys_is_atomic_on_error() {
        assert!(parse_keys(&[]).is_err());
        assert!(parse_keys(&["enter".into(), "boguskey".into()]).is_err());
        assert!(parse_key("").is_err());
        assert!(parse_key("super+a").is_err());
        assert!(parse_key("C-").is_err());
    }
}
