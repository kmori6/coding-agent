use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct Message {
    #[serde(rename = "type")]
    kind: &'static str,
    role: &'static str,
    content: String,
}

impl Message {
    pub(crate) fn user(content: String) -> Self {
        Self {
            kind: "message",
            role: "user",
            content,
        }
    }
}
