//! Writes the data Home Manager gives as TOML, JSON and YAML files.
//!
//! Every file nix-win writes is UTF-8 without a byte order mark and keeps the line endings it was
//! declared with, which is LF for generated ones: the same bytes Home Manager writes elsewhere.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Toml,
    Json,
    Yaml,
}

/// Render `json`, whose keys are in the order the file is to have.
pub fn render(format: Format, json: &str) -> Result<String> {
    let value: Value = serde_json::from_str(json).context("its data isn't JSON")?;
    match format {
        Format::Json => Ok(format!("{}\n", serde_json::to_string_pretty(&value)?)),
        Format::Yaml => {
            let mut text = String::new();
            write_yaml(&value, 0, &mut text)?;
            Ok(text)
        }
        Format::Toml => {
            if !value.is_object() {
                bail!("a TOML file needs keys at its top");
            }
            refuse_null(&value, &mut Vec::new())?;
            toml::to_string_pretty(&value).context("its data can't be written as TOML")
        }
    }
}

fn is_nested(value: &Value) -> bool {
    match value {
        Value::Object(map) => !map.is_empty(),
        Value::Array(list) => !list.is_empty(),
        _ => false,
    }
}

fn write_yaml(value: &Value, depth: usize, out: &mut String) -> Result<()> {
    if !is_nested(value) {
        out.push_str(&yaml_scalar(value)?);
        out.push('\n');
        return Ok(());
    }
    let items: Vec<(String, &Value)> = match value {
        Value::Object(map) => map
            .iter()
            .map(|(name, item)| Ok((format!("{}:", yaml_scalar(&name.as_str().into())?), item)))
            .collect::<Result<_>>()?,
        Value::Array(list) => list.iter().map(|item| ("-".to_string(), item)).collect(),
        _ => Vec::new(),
    };
    for (start, item) in items {
        out.push_str(&"  ".repeat(depth));
        out.push_str(&start);
        out.push(if is_nested(item) { '\n' } else { ' ' });
        write_yaml(item, depth + 1, out)?;
    }
    Ok(())
}

/// Quoted as in JSON, so that no version of YAML takes a text such as `no` or `1.10` for
/// something else.
fn yaml_scalar(value: &Value) -> Result<String> {
    let text = serde_json::to_string(value)?;
    if value.is_f64()
        && let Some((digits, exponent)) = text.split_once('e')
    {
        // YAML 1.1 reads `1e16` as a text.
        let point = if digits.contains('.') { "" } else { ".0" };
        let sign = if exponent.starts_with(['-', '+']) {
            ""
        } else {
            "+"
        };
        return Ok(format!("{digits}{point}e{sign}{exponent}"));
    }
    // YAML refuses these or takes them for the end of a line, and JSON doesn't escape them.
    let is_special = |c| {
        matches!(
            c,
            '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
        )
    };
    let mut escaped = String::new();
    for c in text.chars() {
        if is_special(c) {
            escaped.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    Ok(escaped)
}

fn refuse_null(value: &Value, at: &mut Vec<String>) -> Result<()> {
    let mut inside = |name: String, value: &Value| {
        at.push(name);
        refuse_null(value, at)?;
        at.pop();
        Ok(())
    };
    match value {
        Value::Null => bail!("'{}' is null, which TOML doesn't have", at.join(".")),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| inside(k.clone(), v)),
        Value::Array(list) => list
            .iter()
            .enumerate()
            .try_for_each(|(i, v)| inside(i.to_string(), v)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_keeps_the_order_and_puts_tables_last() {
        let json =
            r#"{"z":true,"tab":{"symbol":"❯ é","n":[1,2]},"a":1.5,"list":[{"x":1},{"x":2}]}"#;
        let text = render(Format::Toml, json).unwrap();
        let expected = "z = true\na = 1.5\n\n[tab]\nsymbol = \"❯ é\"\nn = [\n    1,\n    2,\n]\n\n[[list]]\nx = 1\n\n[[list]]\nx = 2\n";
        assert_eq!(text, expected);
        let back: Value = toml::from_str(&text).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(json).unwrap());
    }

    #[test]
    fn toml_text_survives_quotes_backslashes_and_lines() {
        let json = r#"{"path":"C:\\a\\b","quote":"say \"hi\" 'x'","lines":"one\ntwo\r\nthree"}"#;
        let back: Value = toml::from_str(&render(Format::Toml, json).unwrap()).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(json).unwrap());
    }

    #[test]
    fn null_in_toml_names_the_key() {
        let err = render(Format::Toml, r#"{"a":{"b":[1,null]}}"#).unwrap_err();
        assert!(err.to_string().contains("'a.b.1'"), "{err}");
        assert!(render(Format::Toml, "[1]").is_err());
    }

    #[test]
    fn json_is_as_jq_writes_it() {
        let text = render(Format::Json, r#"{"b":[1,{}],"a":"é","none":null,"e":[]}"#).unwrap();
        assert_eq!(
            text,
            "{\n  \"b\": [\n    1,\n    {}\n  ],\n  \"a\": \"é\",\n  \"none\": null,\n  \"e\": []\n}\n"
        );
    }

    #[test]
    fn yaml_is_nested_by_lines_and_quoted() {
        let json = r#"{"git_protocol":"ssh","aliases":{"co":"pr checkout","e":{}},"list":[1,[true,null],{"a":[]}]}"#;
        assert_eq!(
            render(Format::Yaml, json).unwrap(),
            "\"git_protocol\": \"ssh\"\n\"aliases\":\n  \"co\": \"pr checkout\"\n  \"e\": {}\n\"list\":\n  - 1\n  -\n    - true\n    - null\n  -\n    \"a\": []\n"
        );
        assert_eq!(render(Format::Yaml, "{}").unwrap(), "{}\n");
        assert_eq!(render(Format::Yaml, "null").unwrap(), "null\n");
    }

    #[test]
    fn yaml_values_keep_their_type_in_every_version() {
        let yaml = |json| render(Format::Yaml, json).unwrap();
        assert_eq!(
            yaml(r#"["no","1.10","<<","a\nb: #"]"#),
            "- \"no\"\n- \"1.10\"\n- \"<<\"\n- \"a\\nb: #\"\n"
        );
        assert_eq!(
            yaml("[1e16,2.5e300,1e-7,1.0,3]"),
            "- 1.0e+16\n- 2.5e+300\n- 1.0e-7\n- 1.0\n- 3\n"
        );
        assert_eq!(
            yaml("\"a\u{7f}\u{85}\u{2028}\u{feff}❯\""),
            "\"a\\u007f\\u0085\\u2028\\ufeff❯\"\n"
        );
    }

    #[test]
    fn output_has_no_byte_order_mark_and_no_carriage_return() {
        for format in [Format::Toml, Format::Json, Format::Yaml] {
            let text = render(format, r#"{"a":{"b":1}}"#).unwrap();
            assert!(!text.contains('\r') && !text.starts_with('\u{feff}'));
            assert!(text.ends_with('\n'));
        }
    }
}
