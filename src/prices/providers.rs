//! Extracts the sorted non-empty provider names from a models.dev catalog JSON string.
//!
//! Shared by `build.rs`, which embeds the bundled provider list at compile time so `--prices-file`
//! and `Catalog::revision` never parse the 2.3 MiB bundled snapshot at runtime, and by unit tests.

/// Valid catalog label, matching `crate::safe::label`.
fn is_valid_label(text: &str) -> bool {
    (1..=160).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:/@<>+-".contains(&b))
}

/// Extract sorted, deduplicated provider names that contain at least one valid model key under
/// `"models"`, matching `prices::parse_catalog`'s top-level keys.
pub fn extract(json: &str) -> Result<Vec<String>, String> {
    let mut reader = Reader::new(json);
    reader.ws();
    reader.expect(b'{')?;
    let mut providers = Vec::new();
    reader.ws();
    if !reader.eat(b'}') {
        loop {
            reader.ws();
            let provider = reader.string()?;
            reader.ws();
            reader.expect(b':')?;
            reader.ws();
            let has_models = if is_valid_label(&provider) && reader.peek() == Some(b'{') {
                reader.provider_has_models()?
            } else {
                reader.skip_value()?;
                false
            };
            if has_models {
                providers.push(provider);
            }
            reader.ws();
            if reader.eat(b',') {
                continue;
            }
            reader.expect(b'}')?;
            break;
        }
    }
    reader.ws();
    if reader.pos != reader.bytes.len() {
        return Err(format!("trailing JSON bytes at offset {}", reader.pos));
    }
    if providers.is_empty() {
        return Err("price catalog contains no providers".into());
    }
    providers.sort();
    providers.dedup();
    Ok(providers)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.eat(byte) {
            Ok(())
        } else {
            Err(format!(
                "expected '{}' at offset {}",
                byte as char, self.pos
            ))
        }
    }

    fn provider_has_models(&mut self) -> Result<bool, String> {
        self.expect(b'{')?;
        let mut found = false;
        self.ws();
        if self.eat(b'}') {
            return Ok(false);
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.ws();
            self.expect(b':')?;
            self.ws();
            if key == "models" && self.peek() == Some(b'{') {
                if self.models_has_valid_entry()? {
                    found = true;
                }
            } else {
                self.skip_value()?;
            }
            self.ws();
            if self.eat(b',') {
                continue;
            }
            self.expect(b'}')?;
            break;
        }
        Ok(found)
    }

    fn models_has_valid_entry(&mut self) -> Result<bool, String> {
        self.expect(b'{')?;
        let mut found = false;
        self.ws();
        if self.eat(b'}') {
            return Ok(false);
        }
        loop {
            self.ws();
            let model = self.string()?;
            self.ws();
            self.expect(b':')?;
            self.ws();
            self.skip_value()?;
            if is_valid_label(&model) {
                found = true;
            }
            self.ws();
            if self.eat(b',') {
                continue;
            }
            self.expect(b'}')?;
            break;
        }
        Ok(found)
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let start = self.pos;
        let mut out: Option<String> = None;
        let mut chunk_start = start;
        while let Some(&byte) = self.bytes.get(self.pos) {
            match byte {
                b'"' => {
                    let tail = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                        .map_err(|_| format!("invalid UTF-8 at offset {}", self.pos))?;
                    self.pos += 1;
                    return Ok(match out {
                        Some(mut s) => {
                            s.push_str(tail);
                            s
                        }
                        None => tail.to_string(),
                    });
                }
                b'\\' => {
                    let prefix = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                        .map_err(|_| format!("invalid UTF-8 at offset {}", self.pos))?;
                    let buf = out.get_or_insert_with(String::new);
                    buf.push_str(prefix);
                    self.pos += 1;
                    let esc = self
                        .peek()
                        .ok_or_else(|| format!("unterminated escape at offset {}", self.pos))?;
                    self.pos += 1;
                    match esc {
                        b'"' => buf.push('"'),
                        b'\\' => buf.push('\\'),
                        b'/' => buf.push('/'),
                        b'b' => buf.push('\u{0008}'),
                        b'f' => buf.push('\u{000C}'),
                        b'n' => buf.push('\n'),
                        b'r' => buf.push('\r'),
                        b't' => buf.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&code) {
                                self.expect(b'\\')?;
                                self.expect(b'u')?;
                                let low = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(format!(
                                        "invalid surrogate at offset {}",
                                        self.pos
                                    ));
                                }
                                let scalar = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                char::from_u32(scalar).ok_or_else(|| {
                                    format!("invalid unicode scalar at offset {}", self.pos)
                                })?
                            } else {
                                char::from_u32(u32::from(code)).ok_or_else(|| {
                                    format!("invalid unicode scalar at offset {}", self.pos)
                                })?
                            };
                            buf.push(ch);
                        }
                        _ => return Err(format!("invalid escape at offset {}", self.pos)),
                    }
                    chunk_start = self.pos;
                }
                0x00..=0x1F => {
                    return Err(format!("control byte in string at offset {}", self.pos));
                }
                _ => self.pos += 1,
            }
        }
        Err(format!("unterminated string starting at offset {start}"))
    }

    fn hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| format!("truncated unicode escape at offset {}", self.pos))?;
        let text = std::str::from_utf8(slice)
            .map_err(|_| format!("invalid unicode escape at offset {}", self.pos))?;
        let value = u16::from_str_radix(text, 16)
            .map_err(|_| format!("invalid unicode escape at offset {}", self.pos))?;
        self.pos += 4;
        Ok(value)
    }

    fn skip_string(&mut self) -> Result<(), String> {
        self.expect(b'"')?;
        while let Some(&byte) = self.bytes.get(self.pos) {
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(());
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self
                        .peek()
                        .ok_or_else(|| format!("unterminated escape at offset {}", self.pos))?;
                    self.pos += 1;
                    match esc {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                        b'u' => {
                            let _ = self.hex4()?;
                        }
                        _ => return Err(format!("invalid escape at offset {}", self.pos)),
                    }
                }
                0x00..=0x1F => {
                    return Err(format!("control byte in string at offset {}", self.pos));
                }
                _ => self.pos += 1,
            }
        }
        Err(format!("unterminated string at offset {}", self.pos))
    }

    fn skip_value(&mut self) -> Result<(), String> {
        self.ws();
        match self.peek() {
            Some(b'"') => self.skip_string(),
            Some(b'{') => {
                self.pos += 1;
                self.ws();
                if self.eat(b'}') {
                    return Ok(());
                }
                loop {
                    self.ws();
                    self.skip_string()?;
                    self.ws();
                    self.expect(b':')?;
                    self.skip_value()?;
                    self.ws();
                    if self.eat(b',') {
                        continue;
                    }
                    self.expect(b'}')?;
                    break;
                }
                Ok(())
            }
            Some(b'[') => {
                self.pos += 1;
                self.ws();
                if self.eat(b']') {
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    self.ws();
                    if self.eat(b',') {
                        continue;
                    }
                    self.expect(b']')?;
                    break;
                }
                Ok(())
            }
            Some(b't') => self.expect_literal(b"true"),
            Some(b'f') => self.expect_literal(b"false"),
            Some(b'n') => self.expect_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.skip_number(),
            _ => Err(format!("unexpected JSON token at offset {}", self.pos)),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("invalid literal at offset {}", self.pos))
        }
    }

    fn skip_number(&mut self) -> Result<(), String> {
        self.eat(b'-');
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at offset {}", self.pos)),
        }
        if self.eat(b'.') {
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }
}
