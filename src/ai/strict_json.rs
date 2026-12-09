use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StrictJsonError {
    #[error("Khoá object bị lặp: '{0}'")]
    DuplicateKey(String),

    #[error("Có dữ liệu thừa sau object JSON gốc")]
    TrailingData(String),

    #[error("JSON bị cụt hoặc kết thúc file bất ngờ")]
    TruncatedEof,

    #[error("Sai cú pháp tại dòng {line}, cột {col}: {message}")]
    SyntaxError {
        line: usize,
        col: usize,
        message: String,
    },

    #[error("Không deserialize được: {0}")]
    Deserialization(String),
}

impl StrictJsonError {
    /// Gợi ý sửa lỗi **cụ thể theo biến thể**, chèn vào thông điệp yêu cầu model trả lại.
    ///
    /// Trước bản sửa, model thật gặp `Duplicate object key found: 'type'` rồi lặp lại
    /// đúng lỗi đó suốt 6 vòng vì phản hồi chỉ nói "không phải JSON đúng schema" mà không
    /// chỉ ra khoá nào bị lặp (NHAT-KY 116).
    pub fn repair_hint(&self) -> String {
        match self {
            Self::DuplicateKey(key) => format!(
                "Object của bạn có khoá '{key}' xuất hiện HAI lần. Mỗi object chỉ được có \
                 đúng một khoá '{key}'. Khoá này đã có ở ĐẦU object — hãy XOÁ lần viết lại \
                 ở CUỐI object, không đổi giá trị đầu; không chép lại nguyên phản hồi cũ."
            ),
            Self::TrailingData(rest) => format!(
                "Có ký tự thừa sau object JSON gốc: `{rest}`. Chỉ trả đúng một object JSON, \
                 không thêm lời giải thích hay markdown."
            ),
            Self::TruncatedEof => {
                "JSON bị cụt giữa chừng. Hãy trả lại đầy đủ, tự đóng mọi ngoặc và chuỗi."
                    .to_string()
            }
            Self::SyntaxError { line, col, message } => {
                format!("Sai cú pháp tại dòng {line}, cột {col}: {message}.")
            }
            Self::Deserialization(message) => {
                format!("Object đúng cú pháp nhưng sai schema: {message}.")
            }
        }
    }

    /// Dấu vân tay **ổn định** của loại lỗi, để engine đếm "model lặp lại cùng một lỗi".
    ///
    /// Chỉ dùng để đếm và dừng sớm — không tham gia quyết định chấp nhận/từ chối, nên
    /// không nới lỏng bất biến 5. Trước bản sửa, model thật lặp `Khoá object bị lặp:
    /// 'type'` 4 vòng cho tới khi hết ngân sách token (103 397 token, 0 dòng truyện —
    /// NHAT-KY 136). Lỗi thoáng qua như `TruncatedEof` gộp chung một vân tay, còn
    /// `DuplicateKey`/`Deserialization` giữ tên khoá/trường để lần sai **khác** vẫn
    /// được sửa.
    pub fn defect_signature(&self) -> String {
        match self {
            Self::DuplicateKey(key) => format!("duplicate_key:{key}"),
            Self::TrailingData(_) => "trailing_data".to_string(),
            Self::TruncatedEof => "truncated_eof".to_string(),
            // Dòng/cột đổi mỗi lần model sửa vài chữ, nên chúng không được vào vân tay.
            Self::SyntaxError { .. } => "syntax_error".to_string(),
            Self::Deserialization(message) => format!("deserialization:{message}"),
        }
    }
}

/// Parses JSON strictly according to Bất biến 4:
/// 1. Rejects duplicate object keys at any nesting level.
/// 2. Rejects trailing characters after the main JSON object.
/// 3. Rejects truncated input (unexpected EOF).
pub fn parse_strict_json<T: DeserializeOwned>(input: &str) -> Result<T, StrictJsonError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(StrictJsonError::TruncatedEof);
    }

    // 1. Check for duplicate keys and validate structure
    let mut scanner = JsonKeyScanner::new(trimmed);
    scanner.scan_value()?;

    // 2. Check for trailing data
    scanner.skip_whitespace();
    if !scanner.is_eof() {
        let remaining = &scanner.input[scanner.cursor..];
        return Err(StrictJsonError::TrailingData(remaining.to_string()));
    }

    // 3. Deserialize with serde_json
    serde_json::from_str::<T>(trimmed).map_err(|e| StrictJsonError::Deserialization(e.to_string()))
}

struct JsonKeyScanner<'a> {
    input: &'a str,
    chars: Vec<(usize, char)>,
    cursor: usize,
    char_index: usize,
}

impl<'a> JsonKeyScanner<'a> {
    fn new(input: &'a str) -> Self {
        let chars: Vec<(usize, char)> = input.char_indices().collect();
        Self {
            input,
            chars,
            cursor: 0,
            char_index: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.char_index >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.char_index).map(|(_, c)| *c)
    }

    fn next(&mut self) -> Option<char> {
        if self.char_index < self.chars.len() {
            let (_byte_pos, c) = self.chars[self.char_index];
            self.char_index += 1;
            self.cursor = if self.char_index < self.chars.len() {
                self.chars[self.char_index].0
            } else {
                self.input.len()
            };
            Some(c)
        } else {
            None
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.next();
            } else {
                break;
            }
        }
    }

    fn scan_value(&mut self) -> Result<(), StrictJsonError> {
        self.skip_whitespace();
        let c = self.peek().ok_or(StrictJsonError::TruncatedEof)?;

        match c {
            '{' => self.scan_object(),
            '[' => self.scan_array(),
            '"' => {
                self.scan_string()?;
                Ok(())
            }
            't' | 'f' => self.scan_literal_bool(),
            'n' => self.scan_literal_null(),
            '-' | '0'..='9' => self.scan_number(),
            _ => Err(StrictJsonError::SyntaxError {
                line: 1,
                col: self.cursor,
                message: format!("Unexpected character '{}'", c),
            }),
        }
    }

    fn scan_object(&mut self) -> Result<(), StrictJsonError> {
        // Consume '{'
        self.next();
        let mut keys_seen = BTreeSet::new();

        loop {
            self.skip_whitespace();
            let c = self.peek().ok_or(StrictJsonError::TruncatedEof)?;
            if c == '}' {
                self.next();
                return Ok(());
            }

            if c != '"' {
                return Err(StrictJsonError::SyntaxError {
                    line: 1,
                    col: self.cursor,
                    message: format!("Expected string key, found '{}'", c),
                });
            }

            let key = self.scan_string()?;
            if !keys_seen.insert(key.clone()) {
                return Err(StrictJsonError::DuplicateKey(key));
            }

            self.skip_whitespace();
            let colon = self.next().ok_or(StrictJsonError::TruncatedEof)?;
            if colon != ':' {
                return Err(StrictJsonError::SyntaxError {
                    line: 1,
                    col: self.cursor,
                    message: format!("Expected ':', found '{}'", colon),
                });
            }

            self.scan_value()?;

            self.skip_whitespace();
            let next_c = self.peek().ok_or(StrictJsonError::TruncatedEof)?;
            if next_c == ',' {
                self.next();
            } else if next_c == '}' {
                self.next();
                return Ok(());
            } else {
                return Err(StrictJsonError::SyntaxError {
                    line: 1,
                    col: self.cursor,
                    message: format!("Expected ',' or '}}', found '{}'", next_c),
                });
            }
        }
    }

    fn scan_array(&mut self) -> Result<(), StrictJsonError> {
        // Consume '['
        self.next();

        loop {
            self.skip_whitespace();
            let c = self.peek().ok_or(StrictJsonError::TruncatedEof)?;
            if c == ']' {
                self.next();
                return Ok(());
            }

            self.scan_value()?;

            self.skip_whitespace();
            let next_c = self.peek().ok_or(StrictJsonError::TruncatedEof)?;
            if next_c == ',' {
                self.next();
            } else if next_c == ']' {
                self.next();
                return Ok(());
            } else {
                return Err(StrictJsonError::SyntaxError {
                    line: 1,
                    col: self.cursor,
                    message: format!("Expected ',' or ']', found '{}'", next_c),
                });
            }
        }
    }

    fn scan_string(&mut self) -> Result<String, StrictJsonError> {
        // Consume opening '"'
        self.next();
        let mut s = String::new();

        loop {
            let c = self.next().ok_or(StrictJsonError::TruncatedEof)?;
            if c == '"' {
                return Ok(s);
            } else if c == '\\' {
                let escaped = self.next().ok_or(StrictJsonError::TruncatedEof)?;
                match escaped {
                    '"' => s.push('"'),
                    '\\' => s.push('\\'),
                    '/' => s.push('/'),
                    'b' => s.push('\x08'),
                    'f' => s.push('\x0C'),
                    'n' => s.push('\n'),
                    'r' => s.push('\r'),
                    't' => s.push('\t'),
                    'u' => {
                        let mut hex = String::with_capacity(4);
                        for _ in 0..4 {
                            hex.push(self.next().ok_or(StrictJsonError::TruncatedEof)?);
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16)
                            && let Some(ch) = char::from_u32(code)
                        {
                            s.push(ch);
                        }
                    }
                    other => {
                        s.push('\\');
                        s.push(other);
                    }
                }
            } else {
                s.push(c);
            }
        }
    }

    fn scan_literal_bool(&mut self) -> Result<(), StrictJsonError> {
        let mut word = String::new();
        while let Some(c) = self.peek() {
            if c.is_alphabetic() {
                word.push(c);
                self.next();
            } else {
                break;
            }
        }
        if word == "true" || word == "false" {
            Ok(())
        } else {
            Err(StrictJsonError::SyntaxError {
                line: 1,
                col: self.cursor,
                message: format!("Invalid literal '{}'", word),
            })
        }
    }

    fn scan_literal_null(&mut self) -> Result<(), StrictJsonError> {
        let mut word = String::new();
        while let Some(c) = self.peek() {
            if c.is_alphabetic() {
                word.push(c);
                self.next();
            } else {
                break;
            }
        }
        if word == "null" {
            Ok(())
        } else {
            Err(StrictJsonError::SyntaxError {
                line: 1,
                col: self.cursor,
                message: format!("Invalid literal '{}'", word),
            })
        }
    }

    fn scan_number(&mut self) -> Result<(), StrictJsonError> {
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e' || c == 'E' {
                self.next();
            } else {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_json() {
        let json = r#"{"name": "Hàn Lập", "age": 18, "active": true}"#;
        let val: serde_json::Value = parse_strict_json(json).unwrap();
        assert_eq!(val["name"], "Hàn Lập");
    }

    #[test]
    fn test_duplicate_key_rejected() {
        let json = r#"{"kind": "action", "kind": "scene"}"#;
        let res: Result<serde_json::Value, _> = parse_strict_json(json);
        assert_eq!(res, Err(StrictJsonError::DuplicateKey("kind".to_string())));
    }

    #[test]
    fn test_trailing_data_rejected() {
        let json = r#"{"type": "final_result"} Hy vọng bạn thích!"#;
        let res: Result<serde_json::Value, _> = parse_strict_json(json);
        assert!(matches!(res, Err(StrictJsonError::TrailingData(_))));
    }

    #[test]
    fn test_truncated_eof_rejected() {
        let json = r#"{"type": "final_result", "blocks": ["#;
        let res: Result<serde_json::Value, _> = parse_strict_json(json);
        assert_eq!(res, Err(StrictJsonError::TruncatedEof));
    }

    /// NHAT-KY 116: gợi ý sửa phải nêu **đúng tên khoá bị lặp**, nếu không model chỉ
    /// lặp lại y nguyên phản hồi hỏng cho hết vòng.
    #[test]
    fn duplicate_key_repair_hint_names_the_key() {
        let err = parse_strict_json::<serde_json::Value>(r#"{"type":"a","type":"b"}"#).unwrap_err();
        assert_eq!(err.clone(), StrictJsonError::DuplicateKey("type".into()));
        let hint = err.repair_hint();
        assert!(hint.contains("'type'"), "hint thiếu tên khoá: {hint}");
        // Thông điệp hiển thị cho người dùng cuối bằng tiếng Việt.
        assert!(err.to_string().contains("lặp"), "got {err}");
    }

    /// Vân tay lỗi: ổn định theo loại + khoá, và **không** đổi khi chỉ dòng/cột đổi.
    #[test]
    fn defect_signature_is_stable_and_keyed() {
        assert_eq!(
            StrictJsonError::DuplicateKey("type".into()).defect_signature(),
            "duplicate_key:type"
        );
        // Cùng loại lỗi nhưng khoá khác ⇒ vân tay khác ⇒ vẫn được sửa tiếp.
        assert_ne!(
            StrictJsonError::DuplicateKey("type".into()).defect_signature(),
            StrictJsonError::DuplicateKey("loop_flag".into()).defect_signature()
        );
        // Dòng/cột đổi mỗi lần sửa vài chữ: không được làm vân tay đổi.
        let a = StrictJsonError::SyntaxError {
            line: 3,
            col: 11,
            message: "unexpected ','".into(),
        };
        let b = StrictJsonError::SyntaxError {
            line: 40,
            col: 2,
            message: "unexpected ','".into(),
        };
        assert_eq!(a.defect_signature(), b.defect_signature());
        assert_eq!(a.defect_signature(), "syntax_error");
        assert_eq!(
            StrictJsonError::TruncatedEof.defect_signature(),
            "truncated_eof"
        );
    }

    /// Mọi biến thể đều có gợi ý khác rỗng để thông điệp sửa không bao giờ trống.
    #[test]
    fn every_variant_has_a_non_empty_hint() {
        let variants = [
            StrictJsonError::DuplicateKey("k".into()),
            StrictJsonError::TrailingData("xx".into()),
            StrictJsonError::TruncatedEof,
            StrictJsonError::SyntaxError {
                line: 1,
                col: 2,
                message: "boom".into(),
            },
            StrictJsonError::Deserialization("bad".into()),
        ];
        for v in variants {
            assert!(!v.repair_hint().trim().is_empty(), "thiếu hint cho {v:?}");
        }
    }
}
