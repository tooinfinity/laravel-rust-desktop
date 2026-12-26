pub fn greet(name: &str) -> String {
    format!("Hello, {name}!")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greets_user() {
        assert_eq!(greet("Laravel"), "Hello, Laravel!");
    }
}
