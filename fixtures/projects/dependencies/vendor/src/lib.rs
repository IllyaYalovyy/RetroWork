mod detail;

pub fn message() -> &'static str {
    detail::message_text()
}

pub use detail::message_text;
