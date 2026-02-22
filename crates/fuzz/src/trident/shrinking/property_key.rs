//! Property key extraction — stable deduplication keys for invariant violations.
//!
//! Precedence:
//!   1. Explicit `[property_id]` anywhere in message → sanitize + return
//!   2. fnv1a(location + "\0" + normalized_message) → "inv_{hash:016x}"
//!   3. fnv1a(normalized_message) → "inv_{hash:016x}"
//!
//! Message normalization strips three token classes to prevent key fragmentation
//! from runtime values (pubkeys, amounts, addresses).

/// Extract a stable property key from an invariant message and optional panic location.
///
/// Searches for `[property_id]` anywhere in the message (not just at the start).
/// This handles panic wrappers like `"Invariant violation in {instr}: [PROP] msg"`.
/// Skips array-access brackets like `balances[0]` by requiring `[` to NOT be
/// preceded by an alphanumeric character.
pub fn extract_property_key(message: &str, location: Option<&str>) -> String {
    let trimmed = message.trim_start();

    // Precedence 1: explicit [property_id] anywhere in message
    if let Some(id) = find_property_id(trimmed) {
        return sanitize_for_filename(id);
    }

    // Precedence 2/3: hash-based key
    let normalized = normalize_message(trimmed);
    let hash = match location {
        Some(loc) if !loc.is_empty() && loc != "unknown" => {
            let combined = format!("{}\0{}", loc, normalized);
            fnv1a_hash(&combined)
        }
        _ => fnv1a_hash(&normalized),
    };

    format!("inv_{:016x}", hash)
}

/// Find an explicit `[property_id]` tag anywhere in the message.
///
/// Skips brackets preceded by alphanumeric characters (array access like `balances[0]`)
/// and purely numeric IDs (also array indices).
fn find_property_id(msg: &str) -> Option<&str> {
    let bytes = msg.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'[' {
            // Skip if preceded by alphanumeric (e.g., "balances[0]")
            if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
                continue;
            }
            // Find closing bracket
            if let Some(end_offset) = msg[i + 1..].find(']') {
                let id = &msg[i + 1..i + 1 + end_offset];
                // Must be non-empty and not purely numeric (skip array indices)
                if !id.is_empty() && !id.bytes().all(|b| b.is_ascii_digit()) {
                    return Some(id);
                }
            }
        }
    }
    None
}

/// FNV-1a 64-bit hash — stable, deterministic, independent of toolchain.
fn fnv1a_hash(data: &str) -> u64 {
    const FNV_OFFSET: u64 = 14695981039346656037;
    const FNV_PRIME: u64 = 1099511628211;

    let mut hash = FNV_OFFSET;
    for byte in data.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Normalize a message by stripping runtime-varying tokens:
/// - Pure digit runs (e.g. "963", "12345")
/// - Hex-like tokens (e.g. "0x1a2b", "0xDEAD")
/// - Long alphanumeric tokens (8+ chars — catches base58 pubkeys, hashes)
///
/// Then collapses whitespace.
fn normalize_message(msg: &str) -> String {
    let mut result = String::with_capacity(msg.len());
    let mut chars = msg.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            // Collapse whitespace
            result.push(' ');
            while chars.peek().map_or(false, |c| c.is_whitespace()) {
                chars.next();
            }
        } else if ch == '0' {
            // Check for hex prefix 0x/0X
            let mut buf = String::new();
            buf.push(ch);
            chars.next();
            if chars.peek().map_or(false, |&c| c == 'x' || c == 'X') {
                buf.push(chars.next().unwrap());
                // Consume hex digits
                while chars.peek().map_or(false, |c| c.is_ascii_hexdigit()) {
                    buf.push(chars.next().unwrap());
                }
                if buf.len() > 2 {
                    // It's a hex token — strip it, push placeholder
                    result.push_str("<H>");
                } else {
                    // Just "0x" with no digits — keep it
                    result.push_str(&buf);
                }
            } else if chars.peek().map_or(false, |c| c.is_ascii_digit()) {
                // Starts with '0' followed by digit — it's a number
                while chars.peek().map_or(false, |c| c.is_ascii_digit()) {
                    chars.next();
                }
                result.push_str("<N>");
            } else if chars.peek().map_or(false, |c| c.is_alphanumeric()) {
                // '0' followed by letter — accumulate as alphanumeric token
                buf.clear();
                buf.push('0');
                while chars.peek().map_or(false, |c| c.is_alphanumeric() || *c == '_') {
                    buf.push(chars.next().unwrap());
                }
                if buf.len() >= 8 {
                    result.push_str("<T>");
                } else {
                    result.push_str(&buf);
                }
            } else {
                // Lone '0' — it's a digit, strip it
                result.push_str("<N>");
            }
        } else if ch.is_ascii_digit() {
            // Pure digit run
            while chars.peek().map_or(false, |c| c.is_ascii_digit()) {
                chars.next();
            }
            result.push_str("<N>");
        } else if ch.is_alphanumeric() {
            // Accumulate alphanumeric token
            let mut token = String::new();
            while chars.peek().map_or(false, |c| c.is_alphanumeric() || *c == '_') {
                token.push(chars.next().unwrap());
            }
            if token.len() >= 8 && token.chars().all(|c| c.is_alphanumeric()) {
                result.push_str("<T>");
            } else {
                result.push_str(&token);
            }
        } else {
            result.push(ch);
            chars.next();
        }
    }

    result
}

/// Sanitize a string for use as a filename.
/// ASCII-only, max 80 chars, hash suffix on truncation.
/// Never returns empty — falls back to "inv_{hash}" if sanitized result is empty.
fn sanitize_for_filename(s: &str) -> String {
    let sanitized: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();

    if sanitized.is_empty() {
        return format!("inv_{:08x}", fnv1a_hash(s) as u32);
    }

    if sanitized.len() <= 80 {
        sanitized
    } else {
        let hash_suffix = format!("_{:08x}", fnv1a_hash(s) as u32);
        let stem_len = 80 - hash_suffix.len();
        let stem = &sanitized[..stem_len];
        format!("{}{}", stem, hash_suffix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ========================================================================
    // extract_property_key — explicit [id] extraction
    // ========================================================================

    #[test]
    fn explicit_property_id_extraction() {
        let key = extract_property_key("[balance_0_limit] balances[0] = 963 exceeds limit", None);
        assert_eq!(key, "balance_0_limit");
    }

    #[test]
    fn explicit_property_id_with_leading_whitespace() {
        let key = extract_property_key("  [my_prop] some message", None);
        assert_eq!(key, "my_prop");
    }

    #[test]
    fn explicit_property_id_with_special_chars() {
        let key = extract_property_key("[prop.with" , None);
        // No closing bracket — falls through to hash
        assert!(key.starts_with("inv_"), "Malformed bracket should fall through: {}", key);
    }

    #[test]
    fn explicit_property_id_in_panic_wrapper() {
        // Panic message wraps the invariant: "Invariant violation in {instr}: [PROP] msg"
        let key = extract_property_key(
            "Invariant violation in vault_deposit: [FAKE-deposit-cap] vault accepted 6 deposits, max allowed is 5",
            Some("postconditions/base.rs:239:13"),
        );
        assert_eq!(key, "FAKE-deposit-cap");
    }

    #[test]
    fn explicit_property_id_not_confused_with_array_access() {
        // Message has both array access balances[0] and property ID [balance_0_limit]
        let key = extract_property_key(
            "[balance_0_limit] balances[0] = 963 exceeds limit of 950",
            None,
        );
        assert_eq!(key, "balance_0_limit");
    }

    #[test]
    fn property_id_after_array_access_still_found() {
        // The property ID comes AFTER an array access
        let key = extract_property_key(
            "Invariant violation: balances[0] exceeded [balance_limit] check failed",
            None,
        );
        assert_eq!(key, "balance_limit");
    }

    #[test]
    fn explicit_property_id_empty_brackets() {
        let key = extract_property_key("[] some message", None);
        // Empty id — falls through to hash
        assert!(key.starts_with("inv_"), "Empty brackets should fall through: {}", key);
    }

    // ========================================================================
    // extract_property_key — hash-based keys
    // ========================================================================

    #[test]
    fn same_invariant_different_numeric_values_same_key() {
        let key1 = extract_property_key("INVARIANT VIOLATED: balances[0] = 963 exceeds limit of 950", None);
        let key2 = extract_property_key("INVARIANT VIOLATED: balances[0] = 12345 exceeds limit of 950", None);
        assert_eq!(key1, key2, "Different numeric values should produce same key");
    }

    #[test]
    fn same_invariant_different_pubkeys_same_key() {
        let key1 = extract_property_key(
            "INVARIANT VIOLATED: owner 7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU mismatch",
            None,
        );
        let key2 = extract_property_key(
            "INVARIANT VIOLATED: owner 9sNHNxFEG7K3eLhBfKJb5qTNawczgVwTMq9mBFGVqXQd mismatch",
            None,
        );
        assert_eq!(key1, key2, "Different base58 pubkeys should produce same key");
    }

    #[test]
    fn same_invariant_different_hex_values_same_key() {
        let key1 = extract_property_key("Error at 0x1a2b3c: overflow", None);
        let key2 = extract_property_key("Error at 0xDEADBEEF: overflow", None);
        assert_eq!(key1, key2, "Different hex values should produce same key");
    }

    #[test]
    fn different_invariants_different_keys() {
        let key1 = extract_property_key("INVARIANT VIOLATED: balances exceed limit", None);
        let key2 = extract_property_key("INVARIANT VIOLATED: sum exceeds total_deposited", None);
        assert_ne!(key1, key2, "Different invariants should produce different keys");
    }

    #[test]
    fn location_contributes_to_key() {
        let key1 = extract_property_key("overflow detected", Some("src/lib.rs:42:5"));
        let key2 = extract_property_key("overflow detected", Some("src/lib.rs:99:5"));
        assert_ne!(key1, key2, "Different locations should produce different keys");
    }

    #[test]
    fn unknown_location_falls_back() {
        let key_no_loc = extract_property_key("overflow detected", None);
        let key_unknown = extract_property_key("overflow detected", Some("unknown"));
        let key_empty = extract_property_key("overflow detected", Some(""));
        assert_eq!(key_no_loc, key_unknown, "None and 'unknown' should be equivalent");
        assert_eq!(key_no_loc, key_empty, "None and empty should be equivalent");
    }

    #[test]
    fn location_with_same_message_differs_from_no_location() {
        let key_with = extract_property_key("overflow detected", Some("src/lib.rs:42:5"));
        let key_without = extract_property_key("overflow detected", None);
        assert_ne!(key_with, key_without, "Location should change the key");
    }

    // ========================================================================
    // sanitize_for_filename
    // ========================================================================

    #[test]
    fn sanitize_short_name_unchanged() {
        assert_eq!(sanitize_for_filename("balance_0_limit"), "balance_0_limit");
    }

    #[test]
    fn sanitize_strips_non_ascii() {
        assert_eq!(sanitize_for_filename("prop.with.dots"), "propwithdots");
    }

    #[test]
    fn sanitize_long_name_truncated_with_hash() {
        let long_name = "a".repeat(100);
        let result = sanitize_for_filename(&long_name);
        assert!(result.len() <= 80, "Should be at most 80 chars: {}", result.len());
        assert!(result.contains('_'), "Should contain hash suffix separator");
    }

    #[test]
    fn sanitize_collision_avoidance() {
        // Two different raw IDs that would have the same 70-char stem
        let name_a = format!("{}X", "a".repeat(90));
        let name_b = format!("{}Y", "a".repeat(90));
        let result_a = sanitize_for_filename(&name_a);
        let result_b = sanitize_for_filename(&name_b);
        assert_ne!(result_a, result_b, "Different inputs should produce different sanitized names");
    }

    #[test]
    fn sanitize_empty_input_uses_hash() {
        let result = sanitize_for_filename("");
        assert!(result.starts_with("inv_"), "Empty input should use hash: {}", result);
    }

    #[test]
    fn sanitize_all_special_chars_uses_hash() {
        let result = sanitize_for_filename("!!!@@@###");
        assert!(result.starts_with("inv_"), "All-special input should use hash: {}", result);
    }

    // ========================================================================
    // normalize_message
    // ========================================================================

    #[test]
    fn normalize_strips_digits() {
        let result = normalize_message("balance = 963 exceeds 950");
        assert!(!result.contains("963"), "Digits should be stripped");
        assert!(!result.contains("950"), "Digits should be stripped");
        assert!(result.contains("<N>"), "Should contain digit placeholder");
    }

    #[test]
    fn normalize_strips_hex_tokens() {
        let result = normalize_message("Error at 0x1a2b3c: overflow");
        assert!(!result.contains("0x1a2b3c"), "Hex should be stripped");
        assert!(result.contains("<H>"), "Should contain hex placeholder");
    }

    #[test]
    fn normalize_strips_long_alphanumeric_tokens() {
        // Base58 pubkey (32+ chars)
        let result = normalize_message("owner 7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU mismatch");
        assert!(!result.contains("7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU"),
            "Long alphanumeric token should be stripped");
        assert!(result.contains("<T>"), "Should contain token placeholder");
    }

    #[test]
    fn normalize_preserves_short_words() {
        let result = normalize_message("sum exceeds limit");
        assert!(result.contains("sum"), "Short word should be preserved");
        assert!(result.contains("exceeds"), "7-char word should be preserved (< 8)");
        assert!(result.contains("limit"), "Short word should be preserved");
    }

    #[test]
    fn normalize_collapses_whitespace() {
        let result = normalize_message("a   b\t\nc");
        assert_eq!(result, "a b c");
    }

    #[test]
    fn normalize_8_char_boundary() {
        // Exactly 8 alphanumeric chars → stripped
        let result = normalize_message("token abcdefgh end");
        assert!(result.contains("<T>"), "8-char token should be stripped");
        // 7 chars → preserved
        let result2 = normalize_message("token abcdefg end");
        assert!(result2.contains("abcdefg"), "7-char token should be preserved");
    }

    // ========================================================================
    // fnv1a_hash
    // ========================================================================

    #[test]
    fn fnv1a_deterministic() {
        assert_eq!(fnv1a_hash("hello"), fnv1a_hash("hello"));
    }

    #[test]
    fn fnv1a_different_inputs_differ() {
        assert_ne!(fnv1a_hash("hello"), fnv1a_hash("world"));
    }

    #[test]
    fn fnv1a_empty_string() {
        // FNV-1a of empty string is the offset basis
        assert_eq!(fnv1a_hash(""), 14695981039346656037);
    }
}
