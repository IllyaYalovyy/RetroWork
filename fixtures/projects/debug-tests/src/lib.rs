#[cfg(test)]
mod tests {
    #[test]
    fn selected() {
        std::fs::write("selected-ran", "selected").unwrap();
    }

    #[test]
    fn selected_sibling() {
        std::fs::write("sibling-ran", "sibling").unwrap();
    }
}
