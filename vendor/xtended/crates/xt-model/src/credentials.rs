const REDACTED: &str = "[redacted]";

/// The value. No Serialize, no Display; Debug prints "[redacted]".
#[derive(Clone)]
pub struct Secret {
    value: String,
}

impl Secret {
    pub fn new(value: String) -> Secret {
        Secret { value }
    }

    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(REDACTED)
    }
}
