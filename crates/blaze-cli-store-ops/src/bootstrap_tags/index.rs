//! Strict serde schema for the bootstrap tag index.

#[cfg(unix)]
use serde::Serialize;
use serde::{Deserialize, Deserializer};

use super::{BOOTSTRAP_TAGS_SCHEMA, BootstrapTagError, Index, TaggedBootstrapBin};

pub(super) fn required_nullable<'de, D: Deserializer<'de>>(
    decoder: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(decoder)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexDecode {
    schema: String,
    #[serde(deserialize_with = "required_nullable")]
    latest: Option<String>,
    entries: Vec<TaggedBootstrapBin>,
}

#[cfg(unix)]
#[derive(Serialize)]
struct IndexEncode<'a> {
    entries: &'a [TaggedBootstrapBin],
    latest: &'a Option<String>,
    schema: &'static str,
}

pub(super) fn decode(bytes: &[u8]) -> Result<Index, BootstrapTagError> {
    if bytes.is_empty() {
        return Err(BootstrapTagError::InvalidIndex("empty index.json".into()));
    }
    let document: IndexDecode = serde_json::from_slice(bytes)
        .map_err(|error| BootstrapTagError::InvalidIndex(error.to_string()))?;
    if document.schema != BOOTSTRAP_TAGS_SCHEMA {
        return Err(BootstrapTagError::InvalidIndex(String::from("missing or unsupported schema")));
    }
    for entry in &document.entries {
        entry.validate().map_err(|error| BootstrapTagError::InvalidIndex(error.to_string()))?;
    }
    Ok(Index { latest: document.latest, entries: document.entries })
}

#[cfg(unix)]
pub(super) fn encode(index: &Index) -> Result<String, BootstrapTagError> {
    let document = IndexEncode {
        entries: &index.entries,
        latest: &index.latest,
        schema: BOOTSTRAP_TAGS_SCHEMA,
    };
    let json = serde_json::to_string(&document)
        .map_err(|error| BootstrapTagError::Json(error.to_string()))?;
    Ok(json)
}

#[cfg(test)]
mod tests {
    use super::{IndexDecode, TaggedBootstrapBin};

    #[test]
    fn missing_nullable_fields_and_unknown_keys_are_refused() {
        let mut row = serde_json::json!({
            "version": "1", "git_commit": "a", "git_commit_short": "a",
            "tree_digest": "b", "binary_digest": "c",
            "launcher_digest": null, "fact_shim_digest": null,
            "target_triple": "x", "provenance": {"kind": "from_scratch"},
            "published_at_epoch_s": 0
        });
        assert!(serde_json::from_value::<TaggedBootstrapBin>(row.clone()).is_ok());
        row.as_object_mut().expect("object").remove("launcher_digest");
        assert!(serde_json::from_value::<TaggedBootstrapBin>(row.clone()).is_err());
        row.as_object_mut()
            .expect("object")
            .insert("launcher_digest".into(), serde_json::Value::Null);
        row.as_object_mut()
            .expect("object")
            .insert("unexpected".into(), serde_json::Value::Bool(true));
        assert!(serde_json::from_value::<TaggedBootstrapBin>(row).is_err());
        assert!(
            serde_json::from_str::<IndexDecode>(
                r#"{"schema":"blaze-bootstrap-tags/v1","entries":[]}"#
            )
            .is_err()
        );
    }
}
