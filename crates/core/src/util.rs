//! Small helpers shared by the engine and the store: clock, ids and output capping.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A new unique id: 20 lowercase hex characters that sort by creation time.
///
/// The first 12 characters are the creation time in milliseconds, the rest comes from the
/// process's randomly seeded hasher and a counter, which is plenty for ids that only have to be
/// unique inside one local database.
pub fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    let random = hasher.finish() as u32;
    format!("{:012x}{random:08x}", now_ms().max(0) & 0xffff_ffff_ffff)
}

/// Returns `value` unchanged when its JSON form fits in `max_bytes`, otherwise a small marker
/// object holding the original size and the beginning of the JSON text:
/// `{ "truncated": true, "size": 123456, "preview": "..." }`.
///
/// This is what keeps execution history bounded: full outputs only live in memory while a
/// workflow runs.
pub fn cap_json(value: &Value, max_bytes: usize) -> Value {
    let text = value.to_string();
    if text.len() <= max_bytes {
        return value.clone();
    }
    let mut end = max_bytes.min(text.len()).min(2048);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    json!({ "truncated": true, "size": text.len(), "preview": &text[..end] })
}

/// Truncates `text` to at most `max_bytes` bytes on a character boundary, marking the cut.
pub fn cap_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… [truncated]", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_sortable() {
        let ids: Vec<String> = (0..500).map(|_| new_id()).collect();
        let unique: std::collections::HashSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(ids.iter().all(|id| id.len() == 20));
        assert!(ids[0][..12] <= ids[499][..12]);
    }

    #[test]
    fn cap_json_replaces_large_values() {
        let small = json!({"a": 1});
        assert_eq!(cap_json(&small, 100), small);

        let big = json!({"data": "é".repeat(5000)});
        let capped = cap_json(&big, 1000);
        assert_eq!(capped["truncated"], true);
        assert_eq!(capped["size"], big.to_string().len());
        assert!(capped["preview"].as_str().expect("preview").len() <= 1000);
        assert!(capped.to_string().len() < 2000);
    }

    #[test]
    fn cap_text_cuts_on_char_boundaries() {
        assert_eq!(cap_text("short", 10), "short");
        let cut = cap_text(&"é".repeat(10), 5);
        assert!(cut.starts_with("éé…"));
    }
}
