//! `XIAOHU_AMD_TRY` (alias `VICTORY_AMD_TRY`, default off): one line in
//! `victory-settings.txt` that turns on the switches worth comparing on a
//! Radeon card, so that a tester needs one line a start instead of five.
//!
//! - unset, `0`: nothing is set, nothing is logged.
//! - `1`: the light form of the indirect record check wherever the check is on
//!   (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT=auto`; after a recorded hang that is
//!   the default, so it only matters with `XIAOHU_INDIRECT_BATCH_CLAMP=1`), and
//!   trace-quality builds of the static ray tracing structures
//!   (`XIAOHU_RT_FAST_TRACE=1`).
//! - `2`: `1`, and the title's own async compute on a compute queue beside the
//!   graphics queue (`XIAOHU_SUBRENDER_WORKERS=5`, with which the title keeps
//!   its async compute, and `XIAOHU_NATIVE_COMPUTE_QUEUE=1`).
//! - `rt`: `1`, and the cheaper builds of the top-level ray tracing structures:
//!   built for speed (`XIAOHU_RT_TLAS_FAST_BUILD=1`), with waits that do not
//!   stop the drawing (`XIAOHU_RT_FAST_BARRIERS=1`), and not built again while
//!   nothing in them changed (`XIAOHU_RT_KEEP_TOPS=1`).
//!
//! It only fills in switches that are not set: a switch the player or the
//! launcher names, under either prefix, keeps its value. It asks for no
//! vendor, so that every step can be run on any card before a tester gets
//! them. None of these switches is part of a shader's or a pipeline's key.
//!
//! What a step sets is set in this process's environment, which "Save &
//! Restart" in the menu hands to the next start. There it would look as if the
//! player had set it, and keep its value whatever the step is by then. So the
//! names go along in [`FILLED`], and the next start takes them back first.

const SWITCH: &str = "XIAOHU_AMD_TRY";
const ALIAS: &str = "VICTORY_AMD_TRY";

/// The names [`apply`] filled in, between spaces: for a start that inherits this
/// process's environment. Not a switch for anybody to set.
const FILLED: &str = "XIAOHU_AMD_TRY_FILLED";

/// What a step adds to the one before it.
const STEPS: [&[(&str, &str)]; 2] = [
    &[("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "auto"), ("XIAOHU_RT_FAST_TRACE", "1")],
    &[("XIAOHU_SUBRENDER_WORKERS", "5"), ("XIAOHU_NATIVE_COMPUTE_QUEUE", "1")],
];

/// The step `rt`: the first step and [`RAY_TRACING`], without the second.
const RT: usize = 3;
const RAY_TRACING: &[(&str, &str)] =
    &[("XIAOHU_RT_TLAS_FAST_BUILD", "1"), ("XIAOHU_RT_FAST_BARRIERS", "1"), ("XIAOHU_RT_KEEP_TOPS", "1")];

/// The lists of switches of `step`.
fn lists(step: usize) -> Vec<&'static [(&'static str, &'static str)]> {
    if step == RT { vec![STEPS[0], RAY_TRACING] } else { STEPS.iter().take(step).copied().collect() }
}

/// What [`apply`] did, for [`Applied::report`] once logging runs.
pub(crate) struct Applied {
    asked: String,
    step: Option<usize>,
    set: Vec<(&'static str, &'static str)>,
    kept: Vec<&'static str>,
}

/// The value of a switch, blank counting as unset.
fn value(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// The step a value asks for: `Some(0)` off, `None` not a value it takes.
fn step_of(text: &str) -> Option<usize> {
    match text.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(0),
        "1" | "on" | "true" | "yes" => Some(1),
        "2" => Some(2),
        "rt" => Some(RT),
        _ => None,
    }
}

/// The switches of `step` that are not set, and the names of those that are.
fn plan(step: usize, is_set: impl Fn(&str) -> bool) -> (Vec<(&'static str, &'static str)>, Vec<&'static str>) {
    let (mut set, mut kept) = (Vec::new(), Vec::new());
    for &(name, v) in lists(step).into_iter().flatten() {
        let alias = name.replacen("XIAOHU_", "VICTORY_", 1);
        if is_set(name) || is_set(&alias) {
            kept.push(name);
        } else {
            set.push((name, v));
        }
    }
    (set, kept)
}

/// The switches among `filled` ([`FILLED`]) that still hold what a step gives
/// them: an earlier start's. One the launcher or the player has set to something
/// else since is theirs.
fn left_over(filled: &str, value: impl Fn(&str) -> Option<String>) -> Vec<&'static str> {
    let filled: Vec<&str> = filled.split_whitespace().collect();
    let mut left = Vec::new();
    for &(name, v) in STEPS.iter().copied().flatten().chain(RAY_TRACING) {
        if filled.contains(&name) && value(name).as_deref() == Some(v) {
            left.push(name);
        }
    }
    left
}

/// Sets the switches of the step asked for, after taking back what an earlier
/// start of the game left in the environment ([`left_over`]). `None` when the
/// switch is unset or off, which is every ordinary start.
///
/// # Safety
/// Must be called on the main thread before any other thread exists and before
/// anything reads the switches.
pub(crate) unsafe fn apply() -> Option<Applied> {
    if let Some(filled) = value(FILLED) {
        for name in left_over(&filled, value).into_iter().chain([FILLED]) {
            // SAFETY: the caller guarantees a single-threaded start.
            unsafe { std::env::remove_var(name) };
        }
    }
    let asked = value(SWITCH).or_else(|| value(ALIAS))?;
    let step = step_of(&asked);
    if step == Some(0) {
        return None;
    }
    let (set, kept) = plan(step.unwrap_or(0), |name| value(name).is_some());
    for &(name, v) in &set {
        // SAFETY: the caller guarantees a single-threaded start.
        unsafe { std::env::set_var(name, v) };
    }
    if !set.is_empty() {
        let names = set.iter().map(|&(name, _)| name).collect::<Vec<_>>().join(" ");
        // SAFETY: as above.
        unsafe { std::env::set_var(FILLED, names) };
    }
    xiaohu_core::config::record_profile_env_keys(set.iter().map(|&(name, _)| name.to_owned()));
    Some(Applied { asked, step, set, kept })
}

impl Applied {
    /// One line, so that a tester's log says which step it was.
    pub(crate) fn report(&self) {
        let Some(step) = self.step else {
            tracing::warn!(value = %self.asked, "{SWITCH}: not a value it takes (0, 1, 2 or rt); nothing set");
            return;
        };
        let set = self.set.iter().map(|(name, v)| format!("{name}={v}")).collect::<Vec<_>>().join(" ");
        tracing::info!(step, set = %set, kept = ?self.kept, "Radeon comparison ({SWITCH})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_the_steps_and_the_switch_words() {
        for off in ["0", "off", "False", " no "] {
            assert_eq!(step_of(off), Some(0), "{off:?}");
        }
        for on in ["1", "on", "TRUE", " yes "] {
            assert_eq!(step_of(on), Some(1), "{on:?}");
        }
        assert_eq!(step_of("2"), Some(2));
        assert_eq!(step_of(" RT "), Some(RT));
        for bad in ["3", "-1", "all", "1,2"] {
            assert_eq!(step_of(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn each_step_holds_the_one_before_it() {
        let (none, kept) = plan(0, |_| false);
        assert!(none.is_empty() && kept.is_empty());
        let (one, _) = plan(1, |_| false);
        assert_eq!(one, STEPS[0]);
        let (two, kept) = plan(2, |_| false);
        assert_eq!(two[..one.len()], one[..]);
        assert_eq!(two[one.len()..], *STEPS[1]);
        assert!(kept.is_empty());
    }

    #[test]
    fn the_ray_tracing_step_leaves_the_async_compute_out() {
        let (set, kept) = plan(RT, |_| false);
        assert!(kept.is_empty());
        assert_eq!(set[..STEPS[0].len()], *STEPS[0]);
        assert_eq!(set[STEPS[0].len()..], *RAY_TRACING);
        assert!(STEPS[1].iter().all(|s| !set.contains(s)));
    }

    /// Step 2 ran, the player asks for step 1 and restarts from the menu: the new
    /// start inherits all four switches and must not run the async compute of step 2.
    #[test]
    fn a_restart_from_the_menu_takes_back_what_the_step_before_set() {
        let (two, _) = plan(2, |_| false);
        let filled = two.iter().map(|&(name, _)| name).collect::<Vec<_>>().join(" ");
        let mut env: std::collections::HashMap<&str, &str> = two.iter().copied().collect();
        let left = left_over(&filled, |name| env.get(name).map(|v| (*v).to_owned()));
        assert_eq!(left, two.iter().map(|&(name, _)| name).collect::<Vec<_>>());
        env.retain(|name, _| !left.contains(name));
        let (one, kept) = plan(1, |name| env.contains_key(name));
        assert_eq!(one, STEPS[0]);
        assert!(kept.is_empty());

        // Set to something else since, or never filled in: the player's.
        let other = |name: &str| (name == "XIAOHU_RT_FAST_TRACE").then(|| "0".to_owned());
        assert!(left_over(&filled, other).is_empty());
        let same = |name: &str| (name == "XIAOHU_RT_FAST_TRACE").then(|| "1".to_owned());
        assert_eq!(left_over(&filled, same), ["XIAOHU_RT_FAST_TRACE"]);
        assert!(left_over("XIAOHU_SUBRENDER_WORKERS", same).is_empty());
        assert!(left_over("", same).is_empty());
    }

    #[test]
    fn a_switch_set_under_either_prefix_keeps_its_value() {
        for name in ["XIAOHU_RT_FAST_TRACE", "VICTORY_RT_FAST_TRACE"] {
            let (set, kept) = plan(2, |asked| asked == name);
            assert_eq!(kept, ["XIAOHU_RT_FAST_TRACE"], "{name}");
            assert_eq!(set.len(), 3, "{name}");
            assert!(set.iter().all(|(n, _)| *n != "XIAOHU_RT_FAST_TRACE"), "{name}");
        }
    }
}
