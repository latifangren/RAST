//! Bounded YAML-to-JSON parser tailored for CasaOS `docker-compose.yml`
//! templates (block mappings/sequences, multiline `|`/`>` scalars, flow
//! collections `[...]`/`{...}`, single/double quotes, comments, and simple
//! `&anchor` / `*alias` / `<<:` merge keys).

use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

const MAX_YAML_BYTES: usize = 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_ALIAS_EXPANSION_NODES: usize = 100_000;

#[derive(Default)]
struct ParseState {
    anchors: BTreeMap<String, Value>,
    expanded_nodes: usize,
}

impl ParseState {
    fn insert_anchor(&mut self, name: String, value: &Value) {
        self.anchors.insert(name, value.clone());
    }

    fn charge(&mut self, nodes: usize) -> Result<(), String> {
        self.expanded_nodes = self
            .expanded_nodes
            .checked_add(nodes)
            .filter(|count| *count <= MAX_ALIAS_EXPANSION_NODES)
            .ok_or_else(|| format!("YAML expansion exceeds {MAX_ALIAS_EXPANSION_NODES} nodes"))?;
        Ok(())
    }

    fn alias(&mut self, name: &str) -> Result<Value, String> {
        let nodes = self.anchors.get(name).map(count_value_nodes).unwrap_or(1);
        self.expanded_nodes = self
            .expanded_nodes
            .checked_add(nodes)
            .filter(|count| *count <= MAX_ALIAS_EXPANSION_NODES)
            .ok_or_else(|| {
                format!("YAML alias expansion exceeds {MAX_ALIAS_EXPANSION_NODES} nodes")
            })?;
        Ok(self.anchors.get(name).cloned().unwrap_or(Value::Null))
    }
}

fn count_value_nodes(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1usize.saturating_add(
            items
                .iter()
                .map(count_value_nodes)
                .fold(0usize, usize::saturating_add),
        ),
        Value::Object(map) => 1usize.saturating_add(
            map.values()
                .map(count_value_nodes)
                .fold(0usize, usize::saturating_add),
        ),
        _ => 1,
    }
}

#[derive(Debug, Clone)]
struct Line<'a> {
    indent: usize,
    text: &'a str,
    raw: &'a str,
}

/// Parse a YAML document into a `serde_json::Value`.
pub fn parse_yaml(input: &str) -> Result<Value, String> {
    if input.len() > MAX_YAML_BYTES {
        return Err(format!("YAML exceeds {MAX_YAML_BYTES} bytes"));
    }
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let raw_lines: Vec<&str> = input.lines().collect();
    let mut anchors = ParseState::default();
    let mut idx = 0usize;
    skip_non_content(&raw_lines, &mut idx);
    if idx >= raw_lines.len() {
        return Ok(Value::Object(Map::new()));
    }
    let val = parse_node(&raw_lines, &mut idx, 0, &mut anchors, 0)?;
    anchors.charge(count_value_nodes(&val))?;
    Ok(val)
}

fn count_indent(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ').count()
}

fn is_blank_or_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed == "---"
        || trimmed == "..."
        || trimmed.starts_with("--- ")
}

fn skip_non_content(lines: &[&str], idx: &mut usize) {
    while *idx < lines.len() && is_blank_or_comment(lines[*idx]) {
        *idx += 1;
    }
}

fn line_info<'a>(raw: &'a str) -> Line<'a> {
    let indent = count_indent(raw);
    Line {
        indent,
        text: raw[indent..].trim_end(),
        raw,
    }
}

fn parse_node(
    lines: &[&str],
    idx: &mut usize,
    min_indent: usize,
    anchors: &mut ParseState,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err("YAML nesting depth exceeded".into());
    }
    skip_non_content(lines, idx);
    if *idx >= lines.len() {
        return Ok(Value::Null);
    }
    let info = line_info(lines[*idx]);
    if info.indent < min_indent {
        return Ok(Value::Null);
    }
    if is_sequence_item(info.text) {
        parse_sequence(lines, idx, info.indent, anchors, depth + 1)
    } else if split_mapping_key(info.text).is_some() {
        parse_mapping(lines, idx, info.indent, anchors, depth + 1)
    } else {
        let val = parse_inline_value(lines, idx, info.indent, info.text, anchors, depth + 1)?;
        Ok(val)
    }
}

fn is_sequence_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ") || text.starts_with("-\t")
}

fn parse_sequence(
    lines: &[&str],
    idx: &mut usize,
    seq_indent: usize,
    anchors: &mut ParseState,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err("YAML nesting depth exceeded".into());
    }
    let mut items = Vec::new();
    while *idx < lines.len() {
        skip_non_content(lines, idx);
        if *idx >= lines.len() {
            break;
        }
        let info = line_info(lines[*idx]);
        if info.indent != seq_indent || !is_sequence_item(info.text) {
            break;
        }

        let after_dash = info.text[1..].trim_start();
        let (anchor, rest) = extract_anchor_and_tag(after_dash);

        let value = if rest.is_empty() {
            *idx += 1;
            skip_non_content(lines, idx);
            if *idx < lines.len() {
                let next = line_info(lines[*idx]);
                if next.indent > seq_indent
                    || (next.indent == seq_indent && is_sequence_item(next.text))
                {
                    parse_node(lines, idx, next.indent, anchors, depth + 1)?
                } else {
                    Value::Null
                }
            } else {
                Value::Null
            }
        } else if let Some((k, v_rest)) = split_mapping_key(rest) {
            // Inline mapping inside sequence item: `- key: val` followed by indented keys.
            let item_indent = info.raw.len() - info.text.len() + 2;
            let mut map = Map::new();
            let first_val =
                parse_value_after_colon(lines, idx, item_indent, v_rest, anchors, depth + 1)?;
            insert_mapping_entry(&mut map, &k, first_val, anchors)?;
            // Continue reading sibling keys at >= seq_indent + 1 (usually item_indent).
            skip_non_content(lines, idx);
            if *idx < lines.len() {
                let next = line_info(lines[*idx]);
                if next.indent > seq_indent && !is_sequence_item(next.text) {
                    if let Value::Object(more) =
                        parse_mapping(lines, idx, next.indent, anchors, depth + 1)?
                    {
                        for (mk, mv) in more {
                            insert_mapping_entry(&mut map, &mk, mv, anchors)?;
                        }
                    }
                }
            }
            Value::Object(map)
        } else {
            parse_inline_value(lines, idx, seq_indent, rest, anchors, depth + 1)?
        };

        if let Some(name) = anchor {
            anchors.insert_anchor(name, &value);
        }
        items.push(value);
    }
    Ok(Value::Array(items))
}

fn parse_mapping(
    lines: &[&str],
    idx: &mut usize,
    map_indent: usize,
    anchors: &mut ParseState,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err("YAML nesting depth exceeded".into());
    }
    let mut map = Map::new();
    while *idx < lines.len() {
        skip_non_content(lines, idx);
        if *idx >= lines.len() {
            break;
        }
        let info = line_info(lines[*idx]);
        if info.indent != map_indent || is_sequence_item(info.text) {
            break;
        }
        let Some((key, rest)) = split_mapping_key(info.text) else {
            break;
        };
        let value = parse_value_after_colon(lines, idx, map_indent, rest, anchors, depth + 1)?;
        insert_mapping_entry(&mut map, &key, value, anchors)?;
    }
    Ok(Value::Object(map))
}

fn insert_mapping_entry(
    map: &mut Map<String, Value>,
    key: &str,
    value: Value,
    _anchors: &mut ParseState,
) -> Result<(), String> {
    if key == "<<" {
        match value {
            Value::Object(src) => {
                let copied_nodes = src.values().map(count_value_nodes).sum();
                _anchors.charge(copied_nodes)?;
                for (k, v) in src {
                    map.entry(k).or_insert(v);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    if let Value::Object(src) = item {
                        let copied_nodes = src.values().map(count_value_nodes).sum();
                        _anchors.charge(copied_nodes)?;
                        for (k, v) in src {
                            map.entry(k).or_insert(v);
                        }
                    }
                }
            }
            _ => {}
        }
    } else {
        map.insert(key.to_string(), value);
    }
    Ok(())
}

fn parse_value_after_colon(
    lines: &[&str],
    idx: &mut usize,
    key_indent: usize,
    rest: &str,
    anchors: &mut ParseState,
    depth: usize,
) -> Result<Value, String> {
    let (anchor, clean) = extract_anchor_and_tag(rest);
    let val = if clean.is_empty() {
        *idx += 1;
        skip_non_content(lines, idx);
        if *idx < lines.len() {
            let next = line_info(lines[*idx]);
            if next.indent > key_indent
                || (next.indent == key_indent && is_sequence_item(next.text))
            {
                parse_node(lines, idx, next.indent, anchors, depth + 1)?
            } else {
                Value::Null
            }
        } else {
            Value::Null
        }
    } else {
        parse_inline_value(lines, idx, key_indent, clean, anchors, depth + 1)?
    };
    if let Some(name) = anchor {
        anchors.insert_anchor(name, &val);
    }
    Ok(val)
}

fn parse_inline_value(
    lines: &[&str],
    idx: &mut usize,
    parent_indent: usize,
    raw_val: &str,
    anchors: &mut ParseState,
    depth: usize,
) -> Result<Value, String> {
    let trimmed = strip_inline_comment(raw_val).trim();
    if trimmed.is_empty() {
        *idx += 1;
        return Ok(Value::Null);
    }
    if let Some(alias) = trimmed.strip_prefix('*') {
        let name = alias.trim();
        *idx += 1;
        return anchors.alias(name);
    }
    // Multiline block scalar `|` or `>`
    if trimmed.starts_with('|') || trimmed.starts_with('>') {
        let style = trimmed.as_bytes()[0] as char;
        let header_rest = trimmed[1..].trim();
        if header_rest
            .chars()
            .all(|c| matches!(c, '-' | '+' | '0'..='9'))
        {
            return parse_block_scalar(lines, idx, parent_indent, style, header_rest);
        }
    }
    // Flow array / object (possibly multiline until balanced)
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        let mut combined = trimmed.to_string();
        let mut cur = *idx;
        while !flow_balanced(&combined) {
            cur += 1;
            if cur >= lines.len() {
                return Err("unterminated flow collection in YAML".into());
            }
            let next_line = strip_inline_comment(lines[cur]).trim();
            if !next_line.is_empty() {
                combined.push(' ');
                combined.push_str(next_line);
            }
        }
        *idx = cur + 1;
        return parse_flow_value(&combined, anchors, depth + 1);
    }

    // Quoted string (handle multiline double/single quoted if needed)
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let quote = trimmed.as_bytes()[0] as char;
        let mut combined = trimmed.to_string();
        let mut cur = *idx;
        while !quoted_complete(&combined, quote) {
            cur += 1;
            if cur >= lines.len() {
                return Err("unterminated quoted string in YAML".into());
            }
            combined.push('\n');
            combined.push_str(lines[cur].trim_start());
        }
        *idx = cur + 1;
        return Ok(Value::String(unquote_scalar(&combined)?));
    }

    *idx += 1;
    Ok(parse_plain_scalar(trimmed))
}

fn parse_block_scalar(
    lines: &[&str],
    idx: &mut usize,
    parent_indent: usize,
    style: char,
    modifiers: &str,
) -> Result<Value, String> {
    let chomp = if modifiers.contains('-') {
        '-'
    } else if modifiers.contains('+') {
        '+'
    } else {
        'c'
    };
    *idx += 1;
    let mut block_indent: Option<usize> = None;
    let mut raw_block: Vec<String> = Vec::new();
    while *idx < lines.len() {
        let line = lines[*idx];
        if line.trim().is_empty() {
            raw_block.push(String::new());
            *idx += 1;
            continue;
        }
        let indent = count_indent(line);
        if indent <= parent_indent {
            break;
        }
        let bi = match block_indent {
            Some(existing) => existing,
            None => {
                block_indent = Some(indent);
                indent
            }
        };
        if indent < bi {
            break;
        }
        raw_block.push(line[bi..].to_string());
        *idx += 1;
    }

    // Trim trailing empty lines according to chomp mode.
    let mut trailing_empty = 0usize;
    while raw_block.last().map(|s| s.is_empty()).unwrap_or(false) {
        raw_block.pop();
        trailing_empty += 1;
    }

    let mut out = if style == '|' {
        raw_block.join("\n")
    } else {
        // Folded `>`: join non-empty consecutive lines with space, keep blank lines as newlines.
        let mut folded = String::new();
        for (i, line) in raw_block.iter().enumerate() {
            if i > 0 {
                if line.is_empty() || raw_block[i - 1].is_empty() {
                    folded.push('\n');
                } else {
                    folded.push(' ');
                }
            }
            folded.push_str(line);
        }
        folded
    };

    match chomp {
        '-' => {}
        '+' => {
            if !out.is_empty() || trailing_empty > 0 {
                out.push('\n');
                for _ in 0..trailing_empty {
                    out.push('\n');
                }
            }
        }
        _ => {
            if !out.is_empty() {
                out.push('\n');
            }
        }
    }
    Ok(Value::String(out))
}

fn extract_anchor_and_tag(input: &str) -> (Option<String>, &str) {
    let mut s = input.trim_start();
    let mut anchor = None;
    for _ in 0..2 {
        if let Some(rest) = s.strip_prefix('&') {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if end > 0 {
                anchor = Some(rest[..end].to_string());
                s = rest[end..].trim_start();
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix("!!") {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            s = rest[end..].trim_start();
            continue;
        }
        break;
    }
    (anchor, s)
}

fn split_mapping_key(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => return None,
            b':' if brace_depth == 0 && bracket_depth == 0 => {
                let next_is_sep = i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace();
                if next_is_sep {
                    let raw_key = text[..i].trim();
                    if raw_key.is_empty() {
                        return None;
                    }
                    let key = unquote_scalar(raw_key).ok()?;
                    let rest = text[i + 1..].trim_start();
                    return Some((key, rest));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn strip_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => return &s[..i],
            _ => {}
        }
        i += 1;
    }
    s
}

fn flow_balanced(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    !in_single && !in_double && depth <= 0
}

fn quoted_complete(s: &str, quote: char) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let mut i = 1usize;
    while i < bytes.len() {
        let b = bytes[i] as char;
        if quote == '"' {
            if b == '\\' {
                i += 2;
                continue;
            }
            if b == '"' {
                return i == bytes.len() - 1;
            }
        } else if b == '\'' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                i += 2;
                continue;
            }
            return i == bytes.len() - 1;
        }
        i += 1;
    }
    false
}

fn parse_flow_value(s: &str, anchors: &mut ParseState, depth: usize) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err("YAML flow nesting depth exceeded".into());
    }
    let s = s.trim();
    if s.starts_with('[') && s.ends_with(']') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        let parts = split_flow_items(inner);
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            out.push(parse_flow_atom(trimmed, anchors, depth + 1)?);
        }
        return Ok(Value::Array(out));
    }
    if s.starts_with('{') && s.ends_with('}') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Ok(Value::Object(Map::new()));
        }
        let parts = split_flow_items(inner);
        let mut map = Map::new();
        for part in parts {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (k, v) = split_mapping_key(trimmed)
                .ok_or_else(|| format!("invalid flow mapping entry: {trimmed}"))?;
            let val = if v.is_empty() {
                Value::Null
            } else {
                parse_flow_atom(v, anchors, depth + 1)?
            };
            insert_mapping_entry(&mut map, &k, val, anchors)?;
        }
        return Ok(Value::Object(map));
    }
    parse_flow_atom(s, anchors, depth + 1)
}

fn parse_flow_atom(s: &str, anchors: &mut ParseState, depth: usize) -> Result<Value, String> {
    let s = s.trim();
    if s.starts_with('[') || s.starts_with('{') {
        return parse_flow_value(s, anchors, depth + 1);
    }
    if let Some(alias) = s.strip_prefix('*') {
        return anchors.alias(alias.trim());
    }
    if (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')) {
        return Ok(Value::String(unquote_scalar(s)?));
    }
    Ok(parse_plain_scalar(s))
}

fn split_flow_items(inner: &str) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escape {
            escape = false;
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start <= inner.len() {
        parts.push(&inner[start..]);
    }
    parts
}

fn unquote_scalar(s: &str) -> Result<String, String> {
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('/') => out.push('/'),
                    Some('0') => out.push('\0'),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                    }
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return Ok(out);
    }
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return Ok(s[1..s.len() - 1].replace("''", "'"));
    }
    Ok(s.to_string())
}

fn parse_plain_scalar(s: &str) -> Value {
    match s {
        "null" | "Null" | "NULL" | "~" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        _ => {
            if let Ok(n) = s.parse::<i64>() {
                return Value::Number(Number::from(n));
            }
            if let Ok(f) = s.parse::<f64>() {
                if f.is_finite() && (s.contains('.') || s.contains('e') || s.contains('E')) {
                    if let Some(num) = Number::from_f64(f) {
                        return Value::Number(num);
                    }
                }
            }
            Value::String(s.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_casaos_compose_sample() {
        let sample = r#"
name: alist
services:
  alist:
    image: xhofe/alist:v3.28.0
    ports:
      - target: 5244
        published: "5244"
        protocol: tcp
    volumes:
      - type: bind
        source: /DATA/AppData/$AppID/data
        target: /opt/alist/data
    environment:
      - PUID=1000
      - PGID=1000
    x-casaos:
      ports:
        - container: "5244"
          description:
            en_us: WebUI HTTP Port
x-casaos:
  architectures: [amd64, arm64]
  category: Cloud
  port_map: "5244"
  scheme: http
  tips:
    before_install:
      en_us: |
        Line one
        Line two
  title:
    en_us: Alist
"#;
        let v = parse_yaml(sample).expect("parse sample");
        assert_eq!(v["name"], "alist");
        assert_eq!(v["services"]["alist"]["ports"][0]["published"], "5244");
        assert_eq!(v["x-casaos"]["title"]["en_us"], "Alist");
        assert_eq!(v["x-casaos"]["architectures"][1], "arm64");
        assert_eq!(
            v["x-casaos"]["tips"]["before_install"]["en_us"],
            "Line one\nLine two\n"
        );
    }

    #[test]
    fn parses_anchors_and_flow_maps() {
        let sample = r#"
x-common: &common
  restart: unless-stopped
  env: {TZ: "UTC", PUID: 1000}
services:
  app:
    <<: *common
    image: alpine:latest
"#;
        let v = parse_yaml(sample).expect("parse anchors");
        assert_eq!(v["services"]["app"]["restart"], "unless-stopped");
        assert_eq!(v["services"]["app"]["env"]["TZ"], "UTC");
        assert_eq!(v["services"]["app"]["env"]["PUID"], 1000);
    }

    #[test]
    fn alias_expansion_has_a_total_node_budget() {
        let mut yaml =
            String::from("x0: &x0 [value, value, value, value, value, value, value, value]\n");
        for level in 1..=8 {
            yaml.push_str(&format!("x{level}: &x{level} ["));
            for index in 0..8 {
                if index > 0 {
                    yaml.push_str(", ");
                }
                yaml.push_str(&format!("*x{}", level - 1));
            }
            yaml.push_str("]\n");
        }
        assert!(parse_yaml(&yaml).unwrap_err().contains("expansion exceeds"));
    }

    #[test]
    #[ignore = "reads host /var/lib/casaos/appstore if present"]
    fn parses_local_casaos_store_if_present() {
        let root = std::path::Path::new("/var/lib/casaos/appstore");
        if !root.exists() {
            return;
        }
        let mut total = 0usize;
        let mut failures = Vec::new();
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            let name = entry.file_name().to_string_lossy();
            if name == "docker-compose.yml" || name == "docker-compose.yaml" {
                total += 1;
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    if let Err(err) = parse_yaml(&text) {
                        failures.push(format!("{}: {err}", entry.path().display()));
                    }
                }
            }
        }
        println!("Parsed {total} compose files, failures: {}", failures.len());
        for f in failures.iter().take(20) {
            println!("FAIL: {f}");
        }
        assert!(
            failures.is_empty(),
            "some real compose files failed to parse"
        );
    }
}
