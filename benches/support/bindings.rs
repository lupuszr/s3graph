use anyhow::Result;
use sha2::{Digest, Sha256};
// Match the reference serializer's row separators and ASCII-only escapes.
pub fn digest(rows: &[Vec<Option<String>>]) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(b"[");
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            hash.update(b", ")
        }
        hash.update(b"[");
        for (j, v) in row.iter().enumerate() {
            if j > 0 {
                hash.update(b", ")
            }
            for c in serde_json::to_string(v)?.encode_utf16() {
                if c >= 127 {
                    hash.update(format!("\\u{c:04x}"))
                } else {
                    hash.update([c as u8])
                }
            }
        }
        hash.update(b"]");
    }
    hash.update(b"]");
    Ok(hex::encode(hash.finalize()))
}
