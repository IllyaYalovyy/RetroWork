include!(concat!(env!("OUT_DIR"), "/generated.rs"));
generated_macro::generate!();

pub fn generated_total() -> u32 {
    from_script() + from_macro()
}

pub fn nonempty(items: &[u8]) -> bool {
    items.len() > 0
}
