//! Writes the data Home Manager gives as TOML and JSON files.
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
}

/// Render `json`, whose keys are in the order the file is to have.
pub fn render(format: Format, json: &str) -> Result<String> {
    let value: Value = serde_json::from_str(json).context("its data isn't JSON")?;
    match format {
        Format::Json => Ok(format!("{}\n", serde_json::to_string_pretty(&value)?)),
        Format::Toml => {
            if !value.is_object() {
                bail!("a TOML file needs keys at its top");
            }
            refuse_null(&value, &mut Vec::new())?;
            toml::to_string_pretty(&value).context("its data can't be written as TOML")
        }
    }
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
    fn output_has_no_byte_order_mark_and_no_carriage_return() {
        for format in [Format::Toml, Format::Json] {
            let text = render(format, r#"{"a":{"b":1}}"#).unwrap();
            assert!(!text.contains('\r') && !text.starts_with('\u{feff}'));
            assert!(text.ends_with('\n'));
        }
    }
}
