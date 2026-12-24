/// Verifies that `surrounding_before_cursor` ends with `expected_word` on a valid word boundary
/// (or start of text), rejecting control delimiters (`\r`, `\n`, `\t`).
pub fn verify_pre_cursor_utf8(surrounding_before_cursor: &str, expected_word: &str) -> bool {
    if expected_word.is_empty() {
        return true;
    }
    if expected_word.chars().any(|c| matches!(c, '\r' | '\n' | '\t')) {
        return false;
    }
    let Some(prefix) = surrounding_before_cursor.strip_suffix(expected_word) else {
        return false;
    };
    is_valid_left_boundary(prefix.chars().next_back())
}

/// Validates a pre-cursor UTF-16 buffer against `expected_word` with strict unpaired-surrogate
/// rejection and left word-boundary checking.
pub fn verify_pre_cursor_utf16(surrounding_utf16: &[u16], expected_word: &str) -> bool {
    let mut decoded_utf8 = String::with_capacity(surrounding_utf16.len());
    for item in char::decode_utf16(surrounding_utf16.iter().copied()) {
        let Ok(ch) = item else {
            return false;
        };
        decoded_utf8.push(ch);
    }
    verify_pre_cursor_utf8(&decoded_utf8, expected_word)
}

/// Validates the pre-caret UTF-16 buffer against `delete_chars` and optional `expected_suffix`,
/// returning the exact UTF-16 `WCHAR` count to replace (drop-in for `windows-smartkey`).
pub fn verify_pre_cursor_utf16_len(
    pre_utf16: &[u16],
    delete_chars: u32,
    expected_suffix: Option<&str>,
) -> Option<usize> {
    if delete_chars == 0 {
        return Some(0);
    }
    let need = delete_chars as usize;
    let mut scalars: Vec<char> = Vec::with_capacity(pre_utf16.len());
    for decoded in char::decode_utf16(pre_utf16.iter().copied()) {
        scalars.push(decoded.ok()?);
    }
    if scalars.len() < need {
        return None;
    }
    let tail = &scalars[scalars.len() - need..];
    if tail.iter().any(|&c| matches!(c, '\r' | '\n' | '\t')) {
        return None;
    }
    if let Some(expected) = expected_suffix {
        if !expected.is_empty() {
            let expected_chars: Vec<char> = expected.chars().collect();
            if tail != expected_chars.as_slice() {
                return None;
            }
        }
    }
    Some(tail.iter().map(|c| c.len_utf16()).sum())
}

#[inline]
fn is_valid_left_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(ch) => !ch.is_alphanumeric() && ch != '_',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_utf8_checks_suffix_and_word_boundary() {
        assert!(verify_pre_cursor_utf8("teh", "teh"));
        assert!(verify_pre_cursor_utf8("hello teh", "teh"));
        assert!(verify_pre_cursor_utf8("(teh", "teh"));
        assert!(!verify_pre_cursor_utf8("fteh", "teh"));
        assert!(!verify_pre_cursor_utf8("my_teh", "teh"));
        assert!(!verify_pre_cursor_utf8("hello foo", "teh"));
        assert!(!verify_pre_cursor_utf8("a\nb", "a\nb"));
    }

    #[test]
    fn verify_utf16_rejects_unpaired_surrogates_and_matches_astral() {
        let astral: Vec<u16> = "hi 😀b".encode_utf16().collect();
        assert!(verify_pre_cursor_utf16(&astral, "😀b"));
        assert!(verify_pre_cursor_utf16(&astral, "b"));
        let word_mid: Vec<u16> = "hi ab".encode_utf16().collect();
        assert!(!verify_pre_cursor_utf16(&word_mid, "b"));
        assert_eq!(verify_pre_cursor_utf16_len(&astral, 2, Some("😀b")), Some(3));

        let unpaired = [0xD83D, b't' as u16, b'e' as u16, b'h' as u16];
        assert!(!verify_pre_cursor_utf16(&unpaired, "teh"));
        assert_eq!(verify_pre_cursor_utf16_len(&unpaired, 3, Some("teh")), None);

        let newline_before: Vec<u16> = "a\nb".encode_utf16().collect();
        assert_eq!(verify_pre_cursor_utf16_len(&newline_before, 2, None), None);
    }
}
