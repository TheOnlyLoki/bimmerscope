//! Property tests for the decoders: roundtrips, and no panic on any input.

use generic::kline::{Telegram, build_request, parse_telegram};
use generic::kwp::parse_faults;
use generic::obd2::{
    Dtc, PIDS, decode_pid, mask_vin, parse_dtc_answers, parse_mil_status, parse_supported,
    parse_vin_answers,
};
use proptest::prelude::*;

proptest! {
    #[test]
    fn dtc_code_roundtrip(raw in any::<u16>()) {
        let dtc = Dtc(raw);
        let code = dtc.code();
        prop_assert_eq!(code.len(), 5);
        prop_assert!("PCBU".contains(&code[..1]));
        prop_assert_eq!(Dtc::parse(&code), Some(dtc));
        prop_assert_eq!(Dtc::from_bytes(dtc.to_bytes()[0], dtc.to_bytes()[1]), dtc);
    }

    #[test]
    fn dtc_parse_then_code_is_identity_for_valid_text(
        sys in prop::sample::select(vec!['P', 'C', 'B', 'U']),
        digit in 0u8..4,
        rest in 0u16..0x1000,
    ) {
        let text = format!("{sys}{digit}{rest:03X}");
        prop_assert_eq!(Dtc::parse(&text).unwrap().code(), text);
    }

    #[test]
    fn dtc_parse_never_panics(s in ".{0,12}") {
        let _ = Dtc::parse(&s);
    }

    #[test]
    fn mask_keeps_length_and_last_four(vin in "[A-Z0-9]{0,24}") {
        let m = mask_vin(&vin);
        prop_assert_eq!(m.chars().count(), vin.chars().count());
        if vin.len() > 4 {
            prop_assert!(m.ends_with(&vin[vin.len() - 4..]));
            prop_assert!(m[..m.len() - 4].chars().all(|c| c == '*'));
        } else {
            prop_assert!(m.chars().all(|c| c == '*'));
        }
    }

    #[test]
    fn supported_bitmap_roundtrip(base in 0u8..=0xE0, word in any::<u32>()) {
        let pids = parse_supported(base, &word.to_be_bytes()).unwrap();
        // Every flagged bit gives its PID, in ascending order.
        let mut want = Vec::new();
        for i in 0..32u32 {
            if word & (1 << (31 - i)) != 0
                && let Ok(p) = u8::try_from(base as u32 + 1 + i)
            {
                want.push(p);
            }
        }
        prop_assert_eq!(pids, want);
    }

    #[test]
    fn decoders_never_panic(data in proptest::collection::vec(any::<u8>(), 0..24)) {
        for p in PIDS {
            let _ = decode_pid(p.id, &data);
        }
        let _ = parse_mil_status(&data);
        let _ = parse_supported(0, &data);
        let _ = parse_telegram(&data);
        let f = parse_faults(&[0x18], &data);
        prop_assert_eq!(f.raw, data.clone());
        let t = Telegram { target: 0xF1, source: 0x11, data };
        let _ = parse_dtc_answers(0x03, std::slice::from_ref(&t));
        let _ = parse_vin_answers(std::slice::from_ref(&t));
    }

    #[test]
    fn parse_faults_counts_complete_triplets(n in 0usize..6, extra in 0usize..3) {
        let mut raw = vec![0x58, n as u8];
        for i in 0..n {
            raw.extend_from_slice(&[i as u8, 0x10, 0x20]);
        }
        raw.extend(std::iter::repeat_n(0xEE, extra));
        let f = parse_faults(&[0x18], &raw);
        prop_assert_eq!(f.entries.len(), n);
        prop_assert_eq!(f.parse_error.is_some(), extra != 0);
    }

    #[test]
    fn request_framing_roundtrip(
        target in any::<u8>(),
        functional in any::<bool>(),
        data in proptest::collection::vec(any::<u8>(), 1..=200),
    ) {
        let tel = build_request(target, functional, &data);
        let back = parse_telegram(&tel).unwrap();
        prop_assert_eq!(back.data, data);
        prop_assert_eq!(back.target, target);
        prop_assert_eq!(tel[0] & 0xC0, if functional { 0xC0 } else { 0x80 });
    }
}
