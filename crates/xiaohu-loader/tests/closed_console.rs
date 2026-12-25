//! A crash and a dump of the threads' stacks after the console is gone.
//!
//! The launcher reads the game's standard error through a pipe. When its
//! window is closed the pipe is broken, and the standard library's
//! `eprintln!` panics. The loader says its lines through macros of its own
//! that do not (`src/lib.rs`); its unit tests are built with the standard
//! ones, so this looks at the crate as the game has it: in a process of its
//! own, whose standard error nobody reads any more.
#![cfg(windows)]

use std::io::{Read, Write};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_POINTERS, EXCEPTION_RECORD, RtlCaptureContext,
};

const LOG: &str = "XIAOHU_CLOSED_CONSOLE_TEST_LOG";

/// `RtlCaptureContext` stores with 16-byte aligned moves.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

fn crash_and_dump(log: std::path::PathBuf) {
    // Goes on once the parent has closed its end of standard error.
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    assert!(
        writeln!(std::io::stderr(), "gone").is_err(),
        "the console is still there"
    );

    xiaohu_loader::log_crashes_to(log);
    xiaohu_loader::dump_stacks();
    // SAFETY: null pointers are allowed, and are reported as such.
    unsafe { xiaohu_loader::report_unhandled(std::ptr::null()) };

    // SAFETY: C records, for which all zeros is a value.
    let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
    record.ExceptionCode = 0xE042_0001_u32 as i32;
    record.ExceptionAddress =
        crash_and_dump as fn(std::path::PathBuf) as usize as *mut std::ffi::c_void;
    // SAFETY: as above.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    // SAFETY: writes the aligned context.
    unsafe { RtlCaptureContext(&mut context.0) };
    let info = EXCEPTION_POINTERS {
        ExceptionRecord: &mut record,
        ContextRecord: &mut context.0,
    };
    // SAFETY: both records are live, the context is this thread's.
    unsafe { xiaohu_loader::report_unhandled(&info) };
}

#[test]
fn a_crash_is_written_down_when_the_console_is_gone() {
    if let Some(log) = std::env::var_os(LOG) {
        return crash_and_dump(log.into());
    }
    let log =
        std::env::temp_dir().join(format!("xiaohu-closed-console-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_crash_is_written_down_when_the_console_is_gone",
        ])
        .env(LOG, &log)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take());
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    let written = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    assert!(status.success(), "{status}: {written}");
    assert_eq!(written.matches("unix time ").count(), 2, "{written}");
    assert!(!written.contains("panic on thread"), "{written}");
    assert!(
        written.contains("xiaohu: unhandled exception: null exception pointers"),
        "{written}"
    );
    let crash = written
        .split("xiaohu: unhandled exception 0xe0420001 at ")
        .nth(1);
    assert!(
        crash.is_some_and(|c| c.contains("\n  rax ") && c.contains("\n  #0 ")),
        "{written}"
    );
}
