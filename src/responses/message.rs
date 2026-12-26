use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct Message {
    role: &'static str,
    content: String,
}

impl Message {
    pub(crate) fn user(content: String) -> Self {
        Self {
            role: "user",
            content,
        }
    }
}
