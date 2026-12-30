//! Reads the field names of files Figma wrote before its current schema (seen in 2022 files saved
//! without ZIP) as the current ones, once after decoding, so that no reader needs to know both.

use kiwi_schema::{Fields, Schema, Value};

/// What `textData` held before its layout moved to `derivedTextData`.
const LAYOUT: [&str; 12] = [
    "baselines",
    "blockquotes",
    "decorations",
    "derivedLines",
    "fontMetaData",
    "glyphs",
    "hyperlinkBoxes",
    "layoutSize",
    "logicalIndexToCharacterOffsetMap",
    "mentionBoxes",
    "truncatedHeight",
    "truncationStartIndex",
];

/// Style links by their old name, a bare guid, and their current one, `{guid}`.
const STYLES: [(&str, &str); 5] = [
    ("inheritTextStyleID", "styleIdForText"),
    ("inheritFillStyleID", "styleIdForFill"),
    ("inheritFillStyleIDForStroke", "styleIdForStrokeFill"),
    ("inheritEffectStyleID", "styleIdForEffect"),
    ("inheritGridStyleID", "styleIdForGrid"),
];

/// Marks the `image` of a paint that stores only the reduced copy Figma made of it.
pub(crate) const REDUCED: &str = "reduced";

/// Whether `schema` is from before the current names: its nodes have neither of them.
pub(crate) fn is_old(schema: &Schema) -> bool {
    schema.def("NodeChange").is_some_and(|node| {
        !node
            .fields
            .iter()
            .any(|f| ["derivedTextData", "styleIdForFill"].contains(&f.name.as_str()))
    })
}

/// Renames the old fields of `value` and of every object below it.
pub(crate) fn upgrade(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(upgrade),
        Value::Object(_, fields) => {
            let names: Vec<_> = fields.keys().copied().collect();
            for name in names {
                fields.get_mut(name).into_iter().for_each(upgrade);
            }
            split_text(fields);
            for (old, new) in STYLES {
                if let Some(guid) = fields.remove(old) {
                    fields.insert(
                        new,
                        Value::Object("StyleId", Fields::from([("guid", guid)])),
                    );
                }
            }
            if !fields.contains_key("image")
                && let Some(Value::Object(name, thumbnail)) = fields.get("imageThumbnail")
            {
                let (name, mut image) = (*name, thumbnail.clone());
                image.insert(REDUCED, Value::Bool(true));
                fields.insert("image", Value::Object(name, image));
            }
        }
        _ => {}
    }
}

fn split_text(fields: &mut Fields) {
    let Some(Value::Object(_, text)) = fields.get_mut("textData") else {
        return;
    };
    let layout: Fields = LAYOUT
        .into_iter()
        .filter_map(|name| Some((name, text.remove(name)?)))
        .collect();
    if !layout.is_empty() {
        fields.insert("derivedTextData", Value::Object("DerivedTextData", layout));
    }
}
