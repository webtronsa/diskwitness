//! Prints the text the AI helper would see in a document.
fn main() {
    for f in std::env::args_os().skip(1) {
        let data = std::fs::read(&f).expect("readable file");
        println!(
            "{}",
            rx_ai::text::extract(&data, 100_000).unwrap_or_default()
        );
    }
}
