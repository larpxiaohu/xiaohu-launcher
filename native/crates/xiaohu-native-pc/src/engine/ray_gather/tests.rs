//! What is put in place, and when it is not.
use super::*;

#[test]
fn the_calls_are_the_ones_that_were_found() {
    // (As EngineHook has them, byte for byte.)
    assert_eq!(WALKS.code(), [0xE8, 0x15, 0x25, 0xB7, 0x01]);
    assert_eq!(JOB.code(), [0xE8, 0xEF, 0x24, 0xDB, 0x00]);
    let of = |of: Of| CALLS.iter().find(|(is, _)| *is == of).unwrap().1.code();
    assert_eq!(of(Of::Geometry), [0xE8, 0xCA, 0x6A, 0x02, 0xFD]);
    assert_eq!(of(Of::Instance), [0xE8, 0x0F, 0x8A, 0xC2, 0x01]);
    assert_eq!(of(Of::Within), [0xE8, 0x62, 0xE5, 0xC2, 0x01]);
    assert_eq!(of(Of::Given(1)), [0xE8, 0xE6, 0x5E, 0x44, 0xFD]);
    assert_eq!(of(Of::Given(4)), [0xE8, 0x76, 0x78, 0x10, 0x02]);
    assert_eq!(of(Of::Part), [0xE8, 0x6B, 0xA1, 0x10, 0x02]);
    assert_eq!(of(Of::Tagged), [0xE8, 0x62, 0x4F, 0x44, 0xFD]);
}

#[test]
fn each_call_is_there_once_and_inside_the_code_whose_bytes_are_looked_at() {
    for (n, (of, call)) in CALLS.iter().enumerate() {
        assert!(CALLS[..n].iter().all(|(other, at)| other != of && at.0 != call.0), "{of:?}");
        assert!(SAME.iter().any(|(at, len, _)| (*at..at + len - 5).contains(&call.0)), "{of:?}");
    }
    // Every function that does whole entries has its call.
    assert!((0..ARMS.len()).all(|which| CALLS.iter().any(|(of, call)| *of == Of::Given(which) && call.1 == place::GIVEN[which])));
}

#[test]
fn the_kinds_functions_are_in_the_order_both_sides_have() {
    assert!(ARMS.iter().enumerate().all(|(at, (arm, _))| *arm as usize == at && given(*arm) == place::GIVEN[at]));
    assert_eq!(given(Unported::Composite), 0x6A_8870);
    assert_eq!(given(Unported::SimpleModel), 0x536_D5F0);
}

/// Another program at the same place, by one byte: nothing is put in.
#[test]
fn one_other_byte_is_seen() {
    assert_eq!(sum(b""), 0xCBF2_9CE4_8422_2325);
    assert_eq!(sum(b"a"), 0xAF63_DC4C_8601_EC8C);
    let code: Vec<u8> = (0..0x408Bu32).map(|n| (n * 7) as u8).collect();
    let is = sum(&code);
    for at in [0, 1, 0x2000, code.len() - 1] {
        let mut other = code.clone();
        other[at] ^= 0x10;
        assert_ne!(sum(&other), is, "{at}");
    }
}

#[test]
fn a_word_says_which_walk() {
    assert_eq!([None, Some("1"), Some("on"), Some("2"), Some(" 2 "), Some("3")].map(mode), [Mode::Ours, Mode::Ours, Mode::Ours, Mode::Check, Mode::Check, Mode::Alone]);
}

#[test]
fn the_line_is_for_a_frames_job() {
    let line = said("by our walk", [600, 900_000_000, 1_200_000, 900_000, 60_000], [300, 1_350_000_000]).unwrap();
    assert_eq!(line, "by our walk: 3.00 of the job's 4.50 ms, 2.0 scenes with 4000 things, 3000.0 instances and 200.0 materials made");
    assert_eq!(said("by the engine's", [0; 5], [0; 2]), None);
}

/// On by itself, and in place only once it has been put there.
#[test]
fn everybody_has_it_without_a_word() {
    if [SWITCH, "XIAOHU_NATIVE_PC_PARTS"].iter().all(|name| std::env::var_os(name).is_none()) {
        assert!(RAY_GATHER.wanted());
    }
    assert!(!RAY_GATHER.is_in_place());
}

#[test]
fn simpler_ray_threshold_parses_and_formats_log_line() {
    assert_eq!(parse_simpler_from(None), SIMPLER_FROM_DEFAULT);
    assert_eq!(parse_simpler_from(Some("")), SIMPLER_FROM_DEFAULT);
    assert_eq!(parse_simpler_from(Some("12.5")), 12.5);
    assert_eq!(parse_simpler_from(Some("-4")), SIMPLER_FROM_MIN);
    assert_eq!(parse_simpler_from(Some("500")), SIMPLER_FROM_MAX);
    assert_eq!(parse_simpler_from(Some("NaN")), SIMPLER_FROM_DEFAULT);
    assert_eq!(simpler_said([0; 7], 8.0, true), None);
    let line = simpler_said([10, 2, 40, 15, 25, 30, 12], 8.0, true).unwrap();
    assert!(line.contains("80 stepped [composites=40 simple=15 general=25]") && line.contains("ray_simpler: active"), "{line}");
}
