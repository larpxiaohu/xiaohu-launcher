//! `XIAOHU_QUEUE_BESIDE` (alias `VICTORY_QUEUE_BESIDE`), off by default: the
//! title's async compute on a compute queue of the card, beside its draws.
//! Read by the program (the title's async compute is kept on, as with
//! `XIAOHU_TITLE_ASYNC_COMPUTE=1`) and by the layer (the queue and its waits).

use std::sync::OnceLock;

/// The priority the compute queue is made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    High,
    Normal,
}

fn read(value: &str) -> Option<Priority> {
    if value.trim().eq_ignore_ascii_case("normal") {
        return Some(Priority::Normal);
    }
    let on = crate::switch::asked_in("XIAOHU_QUEUE_BESIDE", Some(value.as_ref())) == Some(true);
    on.then_some(Priority::High)
}

/// `XIAOHU_ONE_QUEUE=1` and `XIAOHU_NATIVE_COMPUTE_QUEUE=0` win: without that
/// queue the title's async compute is not kept on for it either.
fn overruled(one: Option<bool>, native: Option<bool>) -> bool {
    one == Some(true) || native == Some(false)
}

/// What is asked for; `None`: off.
pub fn asked() -> Option<Priority> {
    static ASKED: OnceLock<Option<Priority>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let one = crate::switch::asked_in("XIAOHU_ONE_QUEUE", std::env::var_os("XIAOHU_ONE_QUEUE").as_deref());
        let native = crate::switch::asked_either("XIAOHU_NATIVE_COMPUTE_QUEUE", "VICTORY_NATIVE_COMPUTE_QUEUE");
        if overruled(one, native) {
            return None;
        }
        ["XIAOHU_QUEUE_BESIDE", "VICTORY_QUEUE_BESIDE"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
            .and_then(|value| read(&value))
    })
}

#[cfg(test)]
mod tests {
    use super::{Priority, overruled, read};

    #[test]
    fn one_queue_or_no_compute_queue_wins_over_it() {
        for (one, native, off) in [
            (None, None, false),
            (Some(true), None, true),
            (Some(false), Some(true), false),
            (None, Some(false), true),
        ] {
            assert_eq!(overruled(one, native), off, "{one:?} {native:?}");
        }
    }

    #[test]
    fn on_words_take_the_high_priority_and_anything_else_is_off() {
        for (value, want) in [
            ("1", Some(Priority::High)),
            ("on", Some(Priority::High)),
            (" Normal ", Some(Priority::Normal)),
            ("0", None),
            ("off", None),
            ("", None),
            ("beside", None),
        ] {
            assert_eq!(read(value), want, "{value:?}");
        }
    }
}
