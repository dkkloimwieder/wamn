//! Length-prefixed digests for control logins.

use sha2::{Digest as _, Sha256};

/// Hex width every identity digest is truncated to (160 bits).
pub(crate) const IDENTITY_HASH_HEX_LEN: usize = 40;

/// Length-prefix a field into a digest preimage.
///
/// An 8-byte big-endian length distinguishes fields that concatenate to the same bytes.
pub(crate) fn frame(output: &mut Vec<u8>, value: &[u8]) {
    let length = u64::try_from(value.len()).expect("identity field length fits u64");
    output.extend_from_slice(&length.to_be_bytes());
    output.extend_from_slice(value);
}

/// The control login hash used by SQL's `registry.login_org()`.
pub fn control_identity_hash(org: &crate::OrgId, database: &str) -> String {
    identity_hash(
        b"wamn.control.identity.v0.1",
        [("org", org.as_str()), ("database", database)],
    )
}

fn identity_hash(domain: &[u8], fields: [(&str, &str); 2]) -> String {
    let mut preimage = Vec::new();
    frame(&mut preimage, domain);
    for (tag, value) in fields {
        frame(&mut preimage, tag.as_bytes());
        frame(&mut preimage, value.as_bytes());
    }
    let digest = hex::encode(Sha256::digest(preimage));
    digest[..IDENTITY_HASH_HEX_LEN].to_string()
}

#[cfg(test)]
mod tests {
    use super::control_identity_hash;

    #[test]
    fn framing_separates_fields_that_concatenate_alike() {
        // Without length prefixes, both inputs write the same bytes with the field tags.
        let first = "adatabaseb".parse().unwrap();
        let second = "a".parse().unwrap();
        assert_ne!(
            control_identity_hash(&first, "c"),
            control_identity_hash(&second, "bdatabasec")
        );
    }
}
