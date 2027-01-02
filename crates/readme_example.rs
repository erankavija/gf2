//! Check that each README excerpt shows the complete runnable example body.

pub fn assert_matches(label: &str, source: &str) {
    let marker = format!("<!-- {label} -->\n\n```rust\n");
    let (_, block) = include_str!("../README.md").split_once(&marker).unwrap();
    let (snippet, _) = block.split_once("\n```").unwrap();

    let mut lines = source
        .lines()
        .skip_while(|line| line.starts_with("//!") || line.is_empty());
    assert_eq!(
        lines.next(),
        Some("pub(crate) fn main() -> Result<(), Box<dyn std::error::Error>> {")
    );
    for line in snippet.lines() {
        assert_eq!(
            lines.next().map(|s| s.strip_prefix("    ").unwrap_or(s)),
            Some(line),
            "{label}"
        );
    }
    assert!(lines.eq(["    Ok(())", "}"]), "{label}");
}
