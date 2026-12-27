use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

const ABSENT: &str = "absent";

/// Something the PC has, or `None`, which a generation records as `"absent"`. A record that lost
/// it, or that says `null`, isn't read as absent: undoing would delete what was there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    transparent,
    bound(serialize = "T: Serialize", deserialize = "T: DeserializeOwned")
)]
pub struct Found<T>(#[serde(with = "self")] pub Option<T>);

pub(crate) fn serialize<T: Serialize, S: Serializer>(
    found: &Option<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match found {
        Some(found) => found.serialize(serializer),
        None => serializer.serialize_str(ABSENT),
    }
}

pub(crate) fn deserialize<'de, T: DeserializeOwned, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::Null => Err(D::Error::custom("null instead of a state or \"absent\"")),
        Value::String(text) if text == ABSENT => Ok(None),
        found => serde_json::from_value(found)
            .map(Some)
            .map_err(D::Error::custom),
    }
}
