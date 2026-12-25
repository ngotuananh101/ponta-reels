extern crate self as ponta_studio;

pub fn crate_ready() -> bool {
    true
}

pub fn run() {}

#[cfg(test)]
mod tests {
    #[test]
    fn crate_is_ready() {
        assert!(ponta_studio::crate_ready());
    }
}
