fn main() {
    println!("{}", banner());
}

fn banner() -> &'static str {
    "lanarchyx-panel 0.1.0"
}

#[cfg(test)]
mod tests {
    #[test]
    fn banner_names_the_window() {
        assert!(super::banner().starts_with("lanarchyx-panel "));
    }
}
