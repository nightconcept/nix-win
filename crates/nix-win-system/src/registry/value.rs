use std::fmt;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const TYPES: [&str; 12] = [
    "REG_NONE",
    "REG_SZ",
    "REG_EXPAND_SZ",
    "REG_BINARY",
    "REG_DWORD",
    "REG_DWORD_BIG_ENDIAN",
    "REG_LINK",
    "REG_MULTI_SZ",
    "REG_RESOURCE_LIST",
    "REG_FULL_RESOURCE_DESCRIPTOR",
    "REG_RESOURCE_REQUIREMENTS_LIST",
    "REG_QWORD",
];

pub(crate) const REG_SZ: u32 = 1;
pub(crate) const REG_EXPAND_SZ: u32 = 2;
pub(crate) const REG_BINARY: u32 = 3;
pub(crate) const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;
const REG_QWORD: u32 = 11;

/// A registry value's type and bytes, as Windows has them. Any type can be recorded and written
/// back, also one that Windows doesn't define.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Recorded", into = "Recorded")]
pub struct RawValue {
    pub kind: u32,
    pub bytes: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recorded {
    #[serde(rename = "type")]
    kind: String,
    hex: String,
}

impl TryFrom<Recorded> for RawValue {
    type Error = anyhow::Error;

    fn try_from(recorded: Recorded) -> Result<Self> {
        let kind = match TYPES.iter().position(|name| *name == recorded.kind) {
            Some(known) => known as u32,
            None => recorded
                .kind
                .strip_prefix("0x")
                .and_then(|digits| u32::from_str_radix(digits, 16).ok())
                .with_context(|| format!("unknown registry type '{}'", recorded.kind))?,
        };
        Ok(Self {
            kind,
            bytes: from_hex(&recorded.hex)?,
        })
    }
}

impl From<RawValue> for Recorded {
    fn from(value: RawValue) -> Self {
        Self {
            kind: value.type_name(),
            hex: to_hex(&value.bytes),
        }
    }
}

pub(crate) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Result<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("not pairs of hex digits: {text:?}");
    }
    (0..text.len())
        .step_by(2)
        .map(|at| Ok(u8::from_str_radix(&text[at..at + 2], 16)?))
        .collect()
}

pub(crate) fn wide_bytes(units: impl IntoIterator<Item = u16>) -> Vec<u8> {
    units.into_iter().flat_map(u16::to_le_bytes).collect()
}

fn text_bytes(text: &str) -> Vec<u8> {
    wide_bytes(text.encode_utf16().chain([0]))
}

impl RawValue {
    pub fn text(text: &str) -> Self {
        Self {
            kind: REG_SZ,
            bytes: text_bytes(text),
        }
    }

    pub fn dword(number: u32) -> Self {
        Self {
            kind: REG_DWORD,
            bytes: number.to_le_bytes().to_vec(),
        }
    }

    pub fn binary(bytes: &[u8]) -> Self {
        Self {
            kind: REG_BINARY,
            bytes: bytes.to_vec(),
        }
    }

    pub(crate) fn is_text(&self) -> bool {
        matches!(self.kind, REG_SZ | REG_EXPAND_SZ)
    }

    /// The UTF-16 units, without the NULs at the end.
    pub(crate) fn units(&self) -> Vec<u16> {
        let mut units: Vec<u16> = self
            .bytes
            .as_chunks()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        while units.last() == Some(&0) {
            units.pop();
        }
        units
    }

    /// The text of a string value, up to its first NUL, as programs read it.
    pub fn as_text(&self) -> Option<String> {
        let units = self.is_text().then(|| self.units())?;
        let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    }

    pub fn as_dword(&self) -> Option<u32> {
        let bytes = self.bytes.as_slice().try_into().ok()?;
        (self.kind == REG_DWORD).then(|| u32::from_le_bytes(bytes))
    }

    /// Whether a program reads the same from both. Some programs leave out the NUL at the end of a
    /// string.
    pub(crate) fn reads_as(&self, other: &RawValue) -> bool {
        self.kind == other.kind
            && (self.bytes == other.bytes || (self.is_text() && self.units() == other.units()))
    }

    fn type_name(&self) -> String {
        match TYPES.get(self.kind as usize) {
            Some(name) => name.to_string(),
            None => format!("0x{:x}", self.kind),
        }
    }
}

impl fmt::Display for RawValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(number) = self.as_dword() {
            return write!(f, "{number}");
        }
        if let Some(text) = self.as_text() {
            return write!(f, "{text:?}");
        }
        write!(f, "{} {}", self.type_name(), to_hex(&self.bytes))
    }
}

/// The data a config asks for.
///
/// In JSON it is `{ "type": "dword", "value": 1 }`, with the types `dword`, `qword`, `string`,
/// `expandString`, `multiString`, `binary` (hex digits) and `absent` (no `value`). A bare number or
/// Boolean is a dword, a bare string a string, and a bare list of strings a multiString.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "Value")]
pub enum Data {
    Dword(u32),
    Qword(u64),
    String(String),
    ExpandString(String),
    MultiString(Vec<String>),
    Binary(Vec<u8>),
    Absent,
}

impl Data {
    /// Text that Windows fills the variables into when it names any, like `%SystemRoot%\\x`.
    pub(crate) fn text(text: &str) -> Self {
        if text.matches('%').count() > 1 {
            Data::ExpandString(text.to_string())
        } else {
            Data::String(text.to_string())
        }
    }

    /// `None` for "absent".
    pub fn to_raw(&self) -> Option<RawValue> {
        let (kind, bytes) = match self {
            Data::Dword(number) => (REG_DWORD, number.to_le_bytes().to_vec()),
            Data::Qword(number) => (REG_QWORD, number.to_le_bytes().to_vec()),
            Data::String(text) => (REG_SZ, text_bytes(text)),
            Data::ExpandString(text) => (REG_EXPAND_SZ, text_bytes(text)),
            Data::MultiString(items) => {
                let mut bytes: Vec<u8> = items.iter().flat_map(|item| text_bytes(item)).collect();
                bytes.extend([0, 0]);
                (REG_MULTI_SZ, bytes)
            }
            Data::Binary(bytes) => (REG_BINARY, bytes.clone()),
            Data::Absent => return None,
        };
        Some(RawValue { kind, bytes })
    }
}

fn dword(value: &Value) -> Result<u32> {
    let number = value.as_i64().context("a dword is a whole number")?;
    u32::try_from(number)
        .or_else(|_| i32::try_from(number).map(|n| n as u32))
        .with_context(|| format!("{number} doesn't fit a dword; use {{ type = \"qword\"; }}"))
}

fn string(value: &Value) -> Result<String> {
    let text = value.as_str().context("the value has to be a string")?;
    if text.contains('\0') {
        bail!("a registry string can't hold a NUL");
    }
    Ok(text.to_string())
}

fn strings(value: &Value) -> Result<Vec<String>> {
    let items = value.as_array().context("a multiString is a list")?;
    let items: Vec<String> = items.iter().map(string).collect::<Result<_>>()?;
    if items.iter().any(String::is_empty) {
        bail!("a multiString can't hold an empty string: Windows ends the list there");
    }
    Ok(items)
}

impl TryFrom<Value> for Data {
    type Error = anyhow::Error;

    fn try_from(value: Value) -> Result<Self> {
        let fields = match &value {
            Value::Number(_) => return Ok(Data::Dword(dword(&value)?)),
            Value::Bool(on) => return Ok(Data::Dword(u32::from(*on))),
            Value::String(_) => return Ok(Data::String(string(&value)?)),
            Value::Array(_) => return Ok(Data::MultiString(strings(&value)?)),
            Value::Null => {
                bail!("null isn't registry data; {{ type = \"absent\"; }} removes the value")
            }
            Value::Object(fields) => fields,
        };
        if let Some(other) = fields.keys().find(|k| *k != "type" && *k != "value") {
            bail!("registry data has 'type' and 'value', not '{other}'");
        }
        let data = fields.get("value");
        let kind = fields
            .get("type")
            .and_then(Value::as_str)
            .context("registry data needs a 'type'")?;
        if kind == "absent" {
            if data.is_some() {
                bail!("'absent' takes no value");
            }
            return Ok(Data::Absent);
        }
        let data = data.with_context(|| format!("the {kind} has no 'value'"))?;
        Ok(match kind {
            "dword" => Data::Dword(dword(data)?),
            "qword" => Data::Qword(match data.as_u64() {
                Some(number) => number,
                None => data.as_i64().context("a qword is a whole number")? as u64,
            }),
            "string" => Data::String(string(data)?),
            "expandString" => Data::ExpandString(string(data)?),
            "multiString" => Data::MultiString(strings(data)?),
            "binary" => Data::Binary(from_hex(&string(data)?)?),
            other => bail!(
                "unknown registry type '{other}'; use dword, qword, string, expandString, \
                 multiString, binary or absent"
            ),
        })
    }
}

impl From<Data> for Value {
    fn from(data: Data) -> Self {
        match data {
            Data::Dword(n) => json!({ "type": "dword", "value": n }),
            Data::Qword(n) => json!({ "type": "qword", "value": n }),
            Data::String(s) => json!({ "type": "string", "value": s }),
            Data::ExpandString(s) => json!({ "type": "expandString", "value": s }),
            Data::MultiString(items) => json!({ "type": "multiString", "value": items }),
            Data::Binary(bytes) => json!({ "type": "binary", "value": to_hex(&bytes) }),
            Data::Absent => json!({ "type": "absent" }),
        }
    }
}
