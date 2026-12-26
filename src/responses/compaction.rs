use serde_json::Value;

pub(crate) struct Compaction<'a> {
    encrypted_content: &'a str,
}

impl<'a> Compaction<'a> {
    pub(crate) fn from_item(item: &'a Value) -> Option<Self> {
        if item["type"] != "compaction" {
            return None;
        }

        let compaction = Self {
            encrypted_content: item["encrypted_content"].as_str()?,
        };
        (!compaction.encrypted_content.is_empty()).then_some(compaction)
    }
}
