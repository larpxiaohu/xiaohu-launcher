use std::process::Command;
use std::thread;

// Each child has a fresh flag cell and an isolated process environment.
pub(super) fn check(name: &str, init: fn(), enabled: fn() -> bool) {
    check_cases(name, init, enabled, [(None, false), (Some("yes"), true)]);
}

pub(super) fn check_default_on(name: &str, init: fn(), enabled: fn() -> bool) {
    check_cases(name, init, enabled, [(None, true), (Some("0"), false)]);
}

fn check_cases(name: &str, init: fn(), enabled: fn() -> bool, cases: [(Option<&str>, bool); 2]) {
    const CHILD: &str = "XIAOHU_TEST_STARTUP_FLAG";
    const EXPECT: &str = "XIAOHU_TEST_STARTUP_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok(name) {
        let current = thread::current();
        let test = current.name().unwrap();
        for (value, expect) in cases {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", test])
                .env(CHILD, name)
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove(name);
            if let Some(value) = value {
                child.env(name, value);
            }
            assert!(child.status().unwrap().success());
        }
        return;
    }

    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    let startup = thread::current().id();
    let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = writes.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || {
            assert_eq!(thread::current().id(), startup);
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            thread::sleep(std::time::Duration::from_millis(10));
            std::io::sink()
        })
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    assert!(!thread::spawn(enabled).join().unwrap());
    init();
    assert_eq!(thread::spawn(enabled).join().unwrap(), expect);
    init();
    assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 1);
}
