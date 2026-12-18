//! Property tests: the SGBD parser must return `Ok` or `Err` for any input,
//! never panic. No ECU files needed.

use proptest::prelude::*;
use sgbd::Sgbd;

/// Magic of an SGBD file (see `MAGIC` in `src/lib.rs`).
const MAGIC: &[u8] = b"@EDIABAS OBJECT";

proptest! {
    #[test]
    fn parse_arbitrary_bytes_never_panics(data in proptest::collection::vec(any::<u8>(), 0..4096)) {
        let _ = Sgbd::parse(data);
    }

    #[test]
    fn parse_valid_magic_with_random_tail_never_panics(
        tail in proptest::collection::vec(any::<u8>(), 0..4096),
    ) {
        let mut data = MAGIC.to_vec();
        data.extend_from_slice(&tail);
        let _ = Sgbd::parse(data);
    }
}
