//! The fresh-child protocol, driven through real libtest children of this
//! binary.

use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use tuning_campaign_support::transport::{
    child_case, retain_libtest_result_lines, run_libtest_child, write_result_line, FRESH_CASE_VAR,
};

#[derive(Debug, Serialize, Deserialize)]
enum Case {
    Echo(u32),
    Crash,
    Silent,
    Twice,
    BehindText { first: bool },
    NotUtf8,
}

#[test]
fn child() {
    let Some(case) = child_case::<Case>().expect("fresh-process protocol is valid") else {
        return;
    };
    let emit = |value: u32| write_result_line(io::stdout(), &value).unwrap();
    match case {
        Case::Echo(value) => emit(value),
        Case::Crash => {
            emit(0);
            panic!("child crashes after its result");
        }
        Case::Silent => {}
        Case::Twice => {
            emit(1);
            emit(2);
        }
        Case::BehindText { first } => {
            let behind = || println!("noise GF2_TUNING_RESULT=2");
            if first {
                behind();
                emit(1);
            } else {
                emit(1);
                behind();
            }
        }
        Case::NotUtf8 => io::stdout()
            .write_all(b"GF2_TUNING_RESULT=\"a\xffb\"\n")
            .unwrap(),
    }
}

fn run(case: Case, env: &[(&str, String)]) -> Result<u32, String> {
    run_libtest_child(module_path!(), "child", &case, env)
}

/// Under one test thread libtest prints `test NAME ... ` and the child's first
/// line of output follows it on the same line.
fn one_test_thread() -> [(&'static str, String); 1] {
    [("RUST_TEST_THREADS", "1".to_owned())]
}

#[test]
fn the_child_receives_the_exact_case_and_returns_its_result() {
    assert_eq!(run(Case::Echo(7), &[]), Ok(7));
}

#[test]
fn the_result_is_found_behind_the_progress_line_of_one_test_thread() {
    assert_eq!(run(Case::Echo(7), &one_test_thread()), Ok(7));
}

#[test]
fn the_progress_line_is_stripped_and_other_text_is_kept() {
    let line = "GF2_TUNING_RESULT=1";
    assert_eq!(
        retain_libtest_result_lines(&format!("test a::b ... {line}\nok\n")),
        line
    );
    let noisy = format!("noise {line}");
    assert_eq!(retain_libtest_result_lines(&noisy), noisy);
}

#[test]
fn a_crashing_child_fails() {
    let error = run(Case::Crash, &[]).unwrap_err();
    assert!(error.contains("child crashes after its result"), "{error}");
}

#[test]
fn a_child_without_a_result_fails() {
    let error = run(Case::Silent, &[]).unwrap_err();
    assert!(error.contains("0 lines"), "{error}");
}

#[test]
fn a_child_with_two_results_fails() {
    for env in [&[][..], &one_test_thread()] {
        let error = run(Case::Twice, env).unwrap_err();
        assert!(error.contains("2 lines"), "{error}");
    }
}

#[test]
fn a_second_result_behind_other_text_fails() {
    for first in [true, false] {
        for env in [&[][..], &one_test_thread()] {
            let error = run(Case::BehindText { first }, env).unwrap_err();
            assert!(error.contains("2 lines"), "{error}");
        }
    }
}

#[test]
fn a_result_that_is_not_utf8_fails() {
    let outcome: Result<String, String> =
        run_libtest_child(module_path!(), "child", &Case::NotUtf8, &[]);
    let error = outcome.unwrap_err();
    assert!(error.contains("UTF-8"), "{error}");
}

#[test]
fn a_child_refuses_an_invalid_sentinel() {
    let error = run(Case::Echo(7), &[(FRESH_CASE_VAR, "not-child".to_owned())]).unwrap_err();
    assert!(error.contains("invalid fresh tuning sentinel"), "{error}");
}
