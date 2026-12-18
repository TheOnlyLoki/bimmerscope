//! Property tests for the telegram log parser. It reads files that may be
//! damaged or edited by hand, so it must return `Ok` or `Err` for any text,
//! never panic.
//!
//! No round trip test: `obd::tlog` has no public writer (only `to_sim`, which
//! writes the EdiabasLib `.sim` format, not `.tlog`).

use obd::tlog::{HEADER, Tlog};
use proptest::prelude::*;

proptest! {
    #[test]
    fn parse_arbitrary_text_never_panics(text in any::<String>()) {
        let _ = Tlog::parse(&text);
    }

    #[test]
    fn parse_header_then_arbitrary_lines_never_panics(
        lines in proptest::collection::vec(any::<String>(), 0..32),
    ) {
        let mut text = format!("{HEADER}\n");
        for l in &lines {
            text.push_str(l);
            text.push('\n');
        }
        let _ = Tlog::parse(&text);
    }

    #[test]
    fn from_lines_arbitrary_lines_never_panics(
        lines in proptest::collection::vec(any::<String>(), 0..32),
    ) {
        let _ = Tlog::from_lines(&lines);
    }
}
