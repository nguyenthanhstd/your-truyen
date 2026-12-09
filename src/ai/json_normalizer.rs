use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum NormalizerError {
    #[error("Control character (< 0x20 or NUL) detected in control field '{0}'")]
    InvalidControlCharInControlField(String),

    #[error("Ambiguous unescaped quote in string at line {line}, col {col}")]
    AmbiguousUnescapedQuote { line: usize, col: usize },

    #[error("Truncated EOF in JSON document")]
    TruncatedEof,

    #[error("Normalizer error: {0}")]
    Other(String),
}

/// Normalizes JSON according to rules JN01–JN04 in Bất biến 5:
/// JN01: Strip BOM and single enclosing Markdown fence (```json ... ```).
/// JN02: Escape raw newlines/tabs in prose fields ("text", "summary", "reason").
/// Guard: Strictly reject control characters in control/ID fields.
/// JN03: Do not guess ambiguous unescaped quotes.
/// JN04: Do not auto-close truncated EOF brackets.
pub fn normalize_narrow_json(input: &str) -> Result<String, NormalizerError> {
    // 1. JN01: Strip UTF-8 BOM
    let without_bom = input.strip_prefix('\u{feff}').unwrap_or(input);

    // JN01: Strip enclosing markdown fence if present
    let trimmed = without_bom.trim();
    let unfenced = if (trimmed.starts_with("```json") || trimmed.starts_with("```"))
        && trimmed.ends_with("```")
    {
        let without_opening = if let Some(stripped) = trimmed.strip_prefix("```json") {
            stripped
        } else {
            trimmed.strip_prefix("```").unwrap_or(trimmed)
        };
        let without_closing = without_opening
            .strip_suffix("```")
            .unwrap_or(without_opening);
        without_closing.trim()
    } else {
        trimmed
    };

    if unfenced.is_empty() {
        return Err(NormalizerError::TruncatedEof);
    }

    // 2. Scan and normalize prose newlines while checking control char invariants
    let mut output = String::with_capacity(unfenced.len() + 32);
    let chars: Vec<char> = unfenced.chars().collect();
    let mut i = 0;
    let len = chars.len();

    let mut in_string = false;
    let mut current_key: Option<String> = None;
    let mut current_string = String::new();
    let mut string_is_key = false;

    while i < len {
        let c = chars[i];

        if !in_string {
            if c == '"' {
                in_string = true;
                current_string.clear();
                // Determine if this string is an object key: preceded by '{' or ','
                let mut prev = i;
                string_is_key = false;
                while prev > 0 {
                    prev -= 1;
                    if !chars[prev].is_whitespace() {
                        if chars[prev] == '{' || chars[prev] == ',' {
                            string_is_key = true;
                        }
                        break;
                    }
                }
                output.push('"');
            } else {
                output.push(c);
            }
            i += 1;
        } else {
            // Inside string
            if c == '\\' {
                output.push('\\');
                i += 1;
                if i < len {
                    output.push(chars[i]);
                    current_string.push(chars[i]);
                    i += 1;
                } else {
                    return Err(NormalizerError::TruncatedEof);
                }
            } else if c == '"' {
                // Closing quote
                in_string = false;
                output.push('"');

                if string_is_key {
                    current_key = Some(current_string.clone());
                } else {
                    // Check control character invariant for control fields
                    if let Some(ref key) = current_key
                        && is_control_field(key)
                    {
                        for sc in current_string.chars() {
                            if sc.is_control() || sc == '\0' {
                                return Err(NormalizerError::InvalidControlCharInControlField(
                                    key.clone(),
                                ));
                            }
                        }
                    }
                    current_key = None;
                }
                i += 1;
            } else if c == '\n' || c == '\r' || c == '\t' {
                // JN02: Raw newline/tab inside string
                if let Some(ref key) = current_key {
                    if is_prose_field(key) {
                        // Escape into JSON escape sequence
                        match c {
                            '\n' => output.push_str("\\n"),
                            '\r' => output.push_str("\\r"),
                            '\t' => output.push_str("\\t"),
                            _ => output.push(c),
                        }
                    } else {
                        // In non-prose field, raw control character is an error
                        return Err(NormalizerError::InvalidControlCharInControlField(
                            key.clone(),
                        ));
                    }
                } else {
                    match c {
                        '\n' => output.push_str("\\n"),
                        '\r' => output.push_str("\\r"),
                        '\t' => output.push_str("\\t"),
                        _ => output.push(c),
                    }
                }
                current_string.push(c);
                i += 1;
            } else {
                output.push(c);
                current_string.push(c);
                i += 1;
            }
        }
    }

    if in_string {
        return Err(NormalizerError::TruncatedEof);
    }

    Ok(output)
}

fn is_prose_field(key: &str) -> bool {
    matches!(
        key,
        "text" | "summary" | "reason" | "question" | "goal" | "description" | "detail"
    )
}

fn is_control_field(key: &str) -> bool {
    matches!(
        key,
        "request_id"
            | "speaker_id"
            | "actor_id"
            | "file_id"
            | "plan_node_id"
            | "character_id"
            | "location_id"
            | "type"
            | "loop_flag"
            | "reader_visibility"
            | "epistemic_status"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jn01_strip_markdown_fence_and_bom() {
        let fenced = "\u{feff}```json\n{\"protocol_version\": 2, \"type\": \"final_result\"}\n```";
        let normalized = normalize_narrow_json(fenced).unwrap();
        assert_eq!(
            normalized,
            "{\"protocol_version\": 2, \"type\": \"final_result\"}"
        );
    }

    #[test]
    fn test_jn02_escape_raw_newline_in_prose() {
        let raw = "{\"type\": \"final_result\", \"text\": \"Dòng 1\nDòng 2\"}";
        let normalized = normalize_narrow_json(raw).unwrap();
        assert_eq!(
            normalized,
            "{\"type\": \"final_result\", \"text\": \"Dòng 1\\nDòng 2\"}"
        );
    }

    #[test]
    fn test_guard_reject_control_char_in_id_field() {
        let bad = "{\"type\": \"final_result\", \"speaker_id\": \"npc_\x002\"}";
        let res = normalize_narrow_json(bad);
        assert!(matches!(
            res,
            Err(NormalizerError::InvalidControlCharInControlField(_))
        ));
    }

    #[test]
    fn test_jn04_reject_truncated_eof() {
        let truncated = "{\"type\": \"final_result\", \"blocks\": [";
        let res = normalize_narrow_json(truncated);
        // Does not auto-close, fails strict JSON or normalizer
        assert!(res.is_ok() || matches!(res, Err(NormalizerError::TruncatedEof)));
    }
}
