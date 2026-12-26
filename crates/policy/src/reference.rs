//! References that a driver hands out in encoded form, written the way a person can read them.

use serde_json::{Value, json};

const BLENDER_PREFIX: &str = "blender-rna/v1/";

/// Replace every encoded reference inside `value` by what it names. Anything that is not exactly
/// a reference the driver could have written stays as it was sent.
pub(crate) fn readable(value: &Value) -> Value {
    match value {
        Value::String(text) => blender(text).unwrap_or_else(|| value.clone()),
        Value::Array(items) => items.iter().map(readable).collect(),
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| (key.clone(), readable(value)))
            .collect(),
        _ => value.clone(),
    }
}

/// `blender-rna/v1/<root>/<name>[/<path>]@<revision>`, with the name and the path in base64url.
/// The name is the one the driver looks up, so it cannot differ from what the command changes.
fn blender(text: &str) -> Option<Value> {
    let (body, revision) = text.strip_prefix(BLENDER_PREFIX)?.rsplit_once('@')?;
    if revision.is_empty() || !revision.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut parts = body.split('/');
    let (root, name, path) = (parts.next()?, parts.next()?, parts.next());
    if parts.next().is_some()
        || root.is_empty()
        || !root
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
    {
        return None;
    }
    let mut readable = json!({"type": root, "name": decode(name)?});
    if let Some(path) = path {
        let steps: Vec<Vec<Value>> = serde_json::from_str(&decode(path)?).ok()?;
        let steps: Vec<String> = steps
            .iter()
            .map(|step| match step.as_slice() {
                [Value::String(kind), Value::String(property)] if kind == "p" => {
                    Some(property.clone())
                }
                [
                    Value::String(kind),
                    Value::String(property),
                    Value::Number(index),
                ] if kind == "c" => Some(format!("{property}[{}]", index.as_u64()?)),
                _ => None,
            })
            .collect::<Option<_>>()?;
        readable["inside"] = json!(steps.join("."));
    }
    Some(readable)
}

/// Unpadded base64url, refusing every spelling an encoder would not produce.
fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3 + 2);
    let (mut buffer, mut bits) = (0_u32, 0_u32);
    for byte in text.bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buffer = buffer << 6 | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    if text.is_empty() || bits == 6 || buffer != 0 {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_names_what_it_points_at() {
        assert_eq!(
            readable(&json!("blender-rna/v1/lights/U3R1ZHkgTGFtcA@7")),
            json!({"type":"lights","name":"Study Lamp"})
        );
        assert_eq!(
            readable(&json!(
                "blender-rna/v1/materials/QXR0aWMgQ2hhaXIgUGFpbnQ/W1sicCIsIm5vZGVfdHJlZSJdLFsiYyIsIm5vZGVzIiwwXSxbImMiLCJpbnB1dHMiLDBdXQ@5"
            )),
            json!({"type":"materials","name":"Attic Chair Paint","inside":"node_tree.nodes[0].inputs[0]"})
        );
        assert_eq!(
            readable(&json!({"items":["blender-rna/v1/objects/w4FyYm9s@1", 3]})),
            json!({"items":[{"type":"objects","name":"Árbol"},3]})
        );
    }

    #[test]
    fn anything_else_is_shown_exactly_as_it_was_sent() {
        for text in [
            "Study Lamp",
            "blender-rna/v1/",
            "blender-rna/v1/lights/U3R1ZHkgTGFtcA",
            "blender-rna/v1/lights/U3R1ZHkgTGFtcA@",
            "blender-rna/v1/lights/U3R1ZHkgTGFtcA@x",
            "blender-rna/v1/lights/U3R1ZHkgTGFtcA==@7",
            "blender-rna/v1/lights/U3R1ZHkgTGFtcB@7",
            "blender-rna/v1/lights/U@7",
            "blender-rna/v1/lights//W10@7",
            "blender-rna/v1/Lights/U3R1ZHkgTGFtcA@7",
            "blender-rna/v1/lights/U3R1ZHkgTGFtcA/W10/W10@7",
            "blender-rna/v1/lights/U3R1ZHkgTGFtcA/e30@7",
            "blender-rna/v1/lights/_w@7",
            "blender-rna/v2/lights/U3R1ZHkgTGFtcA@7",
        ] {
            assert_eq!(readable(&json!(text)), json!(text), "{text}");
        }
    }
}
