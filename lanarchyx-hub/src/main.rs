fn main() {
    println!("{}", banner());
}

fn banner() -> &'static str {
    "lanarchyx-hub 0.1.0"
}

#[cfg(test)]
mod tests {
    #[test]
    fn banner_names_the_service() {
        assert!(super::banner().starts_with("lanarchyx-hub "));
    }
}
