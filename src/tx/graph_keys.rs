//! Wire names shared by the graph engine and the isolated S3 benchmark client.
//! Only fixed-width hex IDs are valid under these prefixes.
// Reserved control pages share the fixed-width graph page key format.
// A cut ID with this prefix is never allocated, even for internal bases.
pub(super) const SWEEP_PAGE: &str = "tx-gp-ffffffff";

pub(super) fn is_key(name: &str) -> bool {
    if name == "tx-gb-01" {
        return true;
    }
    let Some((prefix, suffix)) = name.rsplit_once('-') else {
        return false;
    };
    let width = match prefix {
        "tx-gh" | "tx-gf" | "tx-gc" => 16,
        "tx-gp" => 24,
        "tx-gr" => 80,
        "tx-gv" => 112,
        "tx-gm" | "tx-ga" | "tx-gj" | "tx-ge" => 128,
        "tx-gk" => 40,
        "tx-gi" if matches!(suffix.len(), 80 | 82 | 112 | 114 | 128 | 130) => suffix.len(),
        _ => return false,
    };
    suffix.len() == width && suffix.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::is_key;

    #[test]
    fn only_protocol_object_names_are_accepted() {
        for (prefix, width) in [
            ("tx-gh-", 16),
            ("tx-gf-", 16),
            ("tx-gc-", 16),
            ("tx-gp-", 24),
            ("tx-gr-", 80),
            ("tx-gv-", 112),
            ("tx-gm-", 128),
            ("tx-gj-", 128),
            ("tx-ge-", 128),
            ("tx-gk-", 40),
            ("tx-ga-", 128),
            ("tx-gi-", 80),
            ("tx-gi-", 82),
            ("tx-gi-", 112),
            ("tx-gi-", 114),
            ("tx-gi-", 128),
            ("tx-gi-", 130),
        ] {
            let key = format!("{prefix}{}", "a".repeat(width));
            assert!(is_key(&key));
            assert!(!is_key(&key[..key.len() - 1]));
            assert!(!is_key(&format!("{key}a")));
            assert!(!is_key(&format!("../{key}")));
            assert!(!is_key(&key.replacen('a', "/", 1)));
        }
        assert!(!is_key(&format!("tx-unknown-{}", "0".repeat(16))));
    }
}
