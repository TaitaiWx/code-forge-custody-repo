mod entities;
mod files;

pub use entities::EntityHit;
pub use files::IndexedCodeHit;

use anyhow::{Result, ensure};

pub const MAX_SEARCH_QUERY_BYTES: usize = 512;

pub(crate) fn search_input(input: &str) -> Result<&str> {
    let input = input.trim();
    ensure!(
        input.len() <= MAX_SEARCH_QUERY_BYTES && !input.contains('\0'),
        "invalid search query"
    );
    Ok(input)
}

fn fts5_query(input: &str) -> String {
    input
        .split_whitespace()
        .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn ts_query(input: &str) -> Option<String> {
    let query = input
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|term| !term.is_empty())
        .map(|term| format!("'{term}':*"))
        .collect::<Vec<_>>()
        .join(" & ");
    (!query.is_empty()).then_some(query)
}
