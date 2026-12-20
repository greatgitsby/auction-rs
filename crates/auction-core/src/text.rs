use std::borrow::Cow;

pub fn decode_html_entities(input: &str) -> Cow<'_, str> {
    if !input.contains('&') {
        return Cow::Borrowed(input);
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(semi_rel) = bytes[i + 1..].iter().take(12).position(|&b| b == b';')
        {
            let entity = &input[i + 1..i + 1 + semi_rel];
            if let Some(ch) = decode_entity(entity) {
                out.push(ch);
                i += semi_rel + 2;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    Cow::Owned(out)
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "ndash" => Some('–'),
        "mdash" => Some('—'),
        "lsquo" => Some('‘'),
        "rsquo" => Some('’'),
        "ldquo" => Some('“'),
        "rdquo" => Some('”'),
        "deg" => Some('°'),
        "times" => Some('×'),
        "frac12" => Some('½'),
        "frac14" => Some('¼'),
        "frac34" => Some('¾'),
        "reg" => Some('®'),
        "trade" => Some('™'),
        "copy" => Some('©'),
        _ => {
            if let Some(num) = entity.strip_prefix('#') {
                let code =
                    if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                        u32::from_str_radix(hex, 16).ok()?
                    } else {
                        num.parse::<u32>().ok()?
                    };
                char::from_u32(code)
            } else {
                None
            }
        }
    }
}

pub fn clean_text(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let stripped = if trimmed.contains('<') {
        strip_html_tags(trimmed)
    } else {
        trimmed.to_string()
    };
    let decoded = decode_html_entities(&stripped);

    collapse_whitespace(&decoded)
}

fn strip_html_tags(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(&next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?'))
            && let Some(rel) = bytes[i + 1..].iter().position(|&b| b == b'>')
        {
            out.push(' ');
            i += 1 + rel + 1;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bidrl_entities() {
        assert_eq!(
            clean_text("Lutec - 13&#34; Outdoor Wall Light, Pack Of 2 (Retail $129)"),
            "Lutec - 13\" Outdoor Wall Light, Pack Of 2 (Retail $129)"
        );
        assert_eq!(
            clean_text("World&#39;s Largest &amp; Best&nbsp;Auction"),
            "World's Largest & Best Auction"
        );
        assert_eq!(
            clean_text("<p>Good <b>condition</b><br/>Tested</p>"),
            "Good condition Tested"
        );
    }
}
