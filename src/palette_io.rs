#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Palette {
    pub name: String,
    pub colors: Vec<[u8; 3]>,
}

const DEFAULT_NAME: &str = "Untitled";

pub fn parse_gpl(text: &str) -> Result<Palette, String> {
    let mut lines = text.lines();
    let header = lines.next().unwrap_or("");
    if header.trim_start_matches('\u{feff}').trim() != "GIMP Palette" {
        return Err("not a GIMP palette".to_string());
    }

    let mut name = String::new();
    let mut colors = Vec::new();
    for (index, raw) in lines.enumerate() {
        let line_no = index + 2;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphabetic()) {
                if key == "Name" {
                    name = value.trim().to_string();
                }
                continue;
            }
        }
        colors.push(parse_colour_line(line, line_no)?);
    }

    if name.is_empty() {
        name = DEFAULT_NAME.to_string();
    }
    Ok(Palette { name, colors })
}

fn parse_colour_line(line: &str, line_no: usize) -> Result<[u8; 3], String> {
    let mut values = [0u8; 3];
    let mut tokens = line.split_whitespace();
    for slot in values.iter_mut() {
        let token = tokens
            .next()
            .ok_or_else(|| format!("line {line_no}: expected 3 colour values"))?;
        let n: i64 = token
            .parse()
            .map_err(|_| format!("line {line_no}: '{token}' is not a number"))?;
        *slot = u8::try_from(n)
            .map_err(|_| format!("line {line_no}: value {n} is outside 0..=255"))?;
    }
    Ok(values)
}

pub fn to_gpl(palette: &Palette) -> String {
    let name: String = palette
        .name
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let mut out = format!("GIMP Palette\nName: {name}\nColumns: 0\n#\n");
    for (index, [r, g, b]) in palette.colors.iter().enumerate() {
        out.push_str(&format!("{r:>3} {g:>3} {b:>3}\tColor {}\n", index + 1));
    }
    out
}

pub fn hex_string(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let trimmed = s.trim();
    let body = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match body.len() {
        3 => {
            let digit = |i: usize| u8::from_str_radix(&body[i..i + 1], 16).ok();
            Some([digit(0)? * 17, digit(1)? * 17, digit(2)? * 17])
        }
        6 => {
            let pair = |i: usize| u8::from_str_radix(&body[i..i + 2], 16).ok();
            Some([pair(0)?, pair(2)?, pair(4)?])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sample_with_header_comments_tabs_and_names() {
        let text = "GIMP Palette\nName: Sunset\nColumns: 4\n# a comment\n\n\
                    255 128 0\tOrange\n10\t20\t30 Dark Blue Thing\n  0 0 0\n";
        let palette = parse_gpl(text).unwrap();
        assert_eq!(palette.name, "Sunset");
        assert_eq!(palette.colors, vec![[255, 128, 0], [10, 20, 30], [0, 0, 0]]);
    }

    #[test]
    fn rejects_missing_header() {
        assert_eq!(
            parse_gpl("Name: x\n1 2 3\n"),
            Err("not a GIMP palette".to_string())
        );
        assert!(parse_gpl("").is_err());
    }

    #[test]
    fn rejects_out_of_range_value() {
        let err = parse_gpl("GIMP Palette\n256 0 0\n").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn rejects_line_with_two_numbers() {
        let err = parse_gpl("GIMP Palette\nName: x\n1 2 Red\n").unwrap_err();
        assert!(err.contains("line 3"), "{err}");
    }

    #[test]
    fn round_trip_preserves_name_and_colours() {
        let palette = Palette {
            name: "My Pal".to_string(),
            colors: vec![[1, 2, 3], [255, 0, 128]],
        };
        assert_eq!(parse_gpl(&to_gpl(&palette)).unwrap(), palette);

        let empty = Palette {
            name: "E".to_string(),
            colors: Vec::new(),
        };
        assert_eq!(parse_gpl(&to_gpl(&empty)).unwrap(), empty);
    }

    #[test]
    fn newlines_in_name_become_spaces() {
        let palette = Palette {
            name: "a\nb\r".to_string(),
            colors: vec![[9, 9, 9]],
        };
        let parsed = parse_gpl(&to_gpl(&palette)).unwrap();
        assert_eq!(parsed.name, "a b");
        assert_eq!(parsed.colors, palette.colors);
    }

    #[test]
    fn accepts_bom_and_surrounding_whitespace_on_header() {
        let palette = parse_gpl("\u{feff}  GIMP Palette  \r\n1 2 3\r\n").unwrap();
        assert_eq!(palette.colors, vec![[1, 2, 3]]);
        assert_eq!(palette.name, "Untitled");
    }

    #[test]
    fn empty_or_missing_name_defaults_to_untitled() {
        assert_eq!(parse_gpl("GIMP Palette\nName:\n0 0 0\n").unwrap().name, "Untitled");
        assert_eq!(parse_gpl("GIMP Palette\n0 0 0\n").unwrap().name, "Untitled");
    }

    #[test]
    fn header_without_colours_is_empty_palette() {
        let palette = parse_gpl("GIMP Palette\nName: Nothing\n").unwrap();
        assert_eq!(palette.name, "Nothing");
        assert!(palette.colors.is_empty());
    }

    #[test]
    fn hex_string_is_uppercase_with_hash() {
        assert_eq!(hex_string([255, 171, 0]), "#FFAB00");
        assert_eq!(hex_string([0, 0, 0]), "#000000");
    }

    #[test]
    fn hex_round_trip() {
        for c in [[0, 0, 0], [255, 255, 255], [18, 52, 86], [171, 205, 239]] {
            assert_eq!(parse_hex(&hex_string(c)), Some(c));
        }
    }

    #[test]
    fn parse_hex_accepts_variants() {
        assert_eq!(parse_hex("#abc"), Some([0xAA, 0xBB, 0xCC]));
        assert_eq!(parse_hex("FFAB00"), Some([0xFF, 0xAB, 0x00]));
        assert_eq!(parse_hex("  #ffab00 \n"), Some([0xFF, 0xAB, 0x00]));
        assert_eq!(parse_hex("f0f"), Some([0xFF, 0x00, 0xFF]));
    }

    #[test]
    fn parse_hex_rejects_invalid_input() {
        for bad in ["", "#", "#ab", "#abcd", "#abcdeg", "##abc", "+FF0000", "#12 456", "héllo"] {
            assert_eq!(parse_hex(bad), None, "input {bad:?}");
        }
    }
}
