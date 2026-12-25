//! The hour and the weather of a bench scene: set through the title's own natives, held, and read
//! back. What cannot be read back as asked for is a fault, so that no run is taken for a scene it
//! was not.

use std::time::Duration;

/// What the sky needs of the title.
pub(super) trait Heavens {
    /// The title's hour and minute.
    fn clock(&self) -> (u32, u32);
    fn set_clock(&self, hour: u32, minute: u32);
    /// The title's clock stands from now on.
    fn stop_clock(&self);
    /// The kind of weather the title takes for `name`; none: it knows no such name.
    fn kind(&self, name: u32) -> Option<Kind>;
    /// The kinds the title mixes now: from, to.
    fn weather(&self) -> (u32, u32);
    /// At once, and until somebody sets another.
    fn set_weather(&self, name: u32);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Kind {
    /// Its name in the title's table: another than was asked for where that stands for it.
    pub name: u32,
    /// The rain of its preset, as far as we know that figure (0: dry).
    pub rain: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Weather {
    /// The names to try, in this order.
    pub names: Vec<(String, u32)>,
    /// One of them whose preset has rain goes before one without.
    pub wet: bool,
}

/// What rains, the usual rain first.
const WET: [&str; 5] = ["rain", "heavyrain", "thunderstorm", "shower", "drizzle"];

/// The title's hash of a name.
pub(super) fn hash(name: &str) -> u32 {
    let mut h = 0u32;
    for b in name.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

impl Weather {
    /// A name, or its hash as `0x...`. `rain` is any that rains.
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(hex) = text.strip_prefix("0x") {
            let number = u32::from_str_radix(hex, 16).ok().filter(|&n| n != 0)?;
            return Some(Self {
                names: vec![(text.to_owned(), number)],
                wet: false,
            });
        }
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        let wet = text.eq_ignore_ascii_case("rain");
        let names = if wet { WET.to_vec() } else { vec![text] };
        Some(Self {
            names: names.into_iter().map(|n| (n.to_owned(), hash(n))).collect(),
            wet,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SkyPlan {
    pub time: Option<(u32, u32)>,
    /// The clock goes on from `time` instead of standing.
    pub runs: bool,
    pub weather: Option<Weather>,
}

impl SkyPlan {
    pub fn is_none(&self) -> bool {
        self.time.is_none() && self.weather.is_none()
    }
}

/// `HH:MM`.
pub(super) fn parse_time(text: &str) -> Option<(u32, u32)> {
    let (hour, minute) = text.split_once(':')?;
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let (hour, minute) = (number(hour)?, number(minute)?);
    (hour < 24 && minute < 60).then_some((hour, minute))
}

/// It is looked after this often.
const EVERY: Duration = Duration::from_millis(250);
/// It has to be right for so long before it is said to be.
const SURE: Duration = Duration::from_secs(2);
/// Set more often than this, somebody else sets it too: the picture is not one of the sky.
const MOST_SET: u32 = 8;

pub(super) struct Sky {
    plan: SkyPlan,
    looked: Option<Duration>,
    /// The weather taken: as asked for, its hash, and what the title has for it.
    taken: Option<(String, u32, Kind)>,
    clock_set: u32,
    weather_set: u32,
    right_since: Option<Duration>,
    fault: Option<String>,
}

impl Sky {
    pub fn new(plan: SkyPlan) -> Self {
        Self {
            plan,
            looked: None,
            taken: None,
            clock_set: 0,
            weather_set: 0,
            right_since: None,
            fault: None,
        }
    }

    /// Once a frame of the title while the player is in the world.
    pub fn tick(&mut self, now: Duration, title: &impl Heavens, say: &mut dyn FnMut(String)) {
        if self.plan.is_none() || self.looked.is_some_and(|last| now < last + EVERY) {
            return;
        }
        self.looked = Some(now);
        let clock = self.keep_clock(title);
        let weather = self.keep_weather(title, say);
        // Both are looked after in each round, also when the first is wrong.
        match (clock, weather) {
            (Ok(()), Ok(())) => {
                self.right_since = self.right_since.or(Some(now));
                self.fault = None;
            }
            (Err(why), _) | (_, Err(why)) => {
                if self.right_since.take().is_some() {
                    say(format!(
                        "test scene: CHANGED by the title, set again: {why}"
                    ));
                }
                self.fault = Some(why);
            }
        }
    }

    fn keep_clock(&mut self, title: &impl Heavens) -> Result<(), String> {
        let Some((hour, minute)) = self.plan.time else {
            return Ok(());
        };
        let now = title.clock();
        // A clock that runs is set once and then left alone.
        if self.clock_set > 0 && (self.plan.runs || now == (hour, minute)) {
            return Ok(());
        }
        title.set_clock(hour, minute);
        if !self.plan.runs {
            title.stop_clock();
        }
        self.clock_set += 1;
        Err(format!(
            "the clock was {:02}:{:02}, not {hour:02}:{minute:02}, set {} times",
            now.0, now.1, self.clock_set
        ))
    }

    fn keep_weather(
        &mut self,
        title: &impl Heavens,
        say: &mut dyn FnMut(String),
    ) -> Result<(), String> {
        let Some(plan) = &self.plan.weather else {
            return Ok(());
        };
        if self.taken.is_none() {
            let known: Vec<_> = plan
                .names
                .iter()
                .filter_map(|(text, name)| Some((text.clone(), *name, title.kind(*name)?)))
                .collect();
            let wet = known.iter().find(|k| plan.wet && k.2.rain > 0.0);
            let Some(taken) = wet.or(known.first()).cloned() else {
                return Err(format!(
                    "the title has no weather of the name {}",
                    plan.names[0].0
                ));
            };
            say(format!(
                "test scene: weather {} ({:#010x}), rain of its preset {:.2}",
                taken.0, taken.1, taken.2.rain
            ));
            self.taken = Some(taken);
        }
        let Some((text, name, kind)) = &self.taken else {
            return Ok(());
        };
        let now = title.weather();
        if self.weather_set > 0 && now == (kind.name, kind.name) {
            return Ok(());
        }
        title.set_weather(*name);
        self.weather_set += 1;
        Err(format!(
            "the weather was {:#010x} to {:#010x}, not {text}, set {} times",
            now.0, now.1, self.weather_set
        ))
    }

    /// Whether the sky is the one asked for, and in words which or why not.
    pub fn state(&self, now: Duration) -> Result<String, String> {
        if self.plan.is_none() {
            return Ok("the sky as the title has it".into());
        }
        if self.clock_set > MOST_SET || self.weather_set > MOST_SET {
            return Err(format!(
                "the title sets it too: clock set {} times, weather {} times",
                self.clock_set, self.weather_set
            ));
        }
        if self.right_since.is_none_or(|since| now < since + SURE) {
            return Err(self
                .fault
                .clone()
                .unwrap_or_else(|| "the sky was not looked at for long enough".into()));
        }
        let mut words = Vec::new();
        if let Some((hour, minute)) = self.plan.time {
            words.push(format!(
                "clock {hour:02}:{minute:02} {}",
                if self.plan.runs {
                    "and running"
                } else {
                    "stopped"
                }
            ));
        }
        if let Some((text, _, kind)) = &self.taken {
            words.push(format!("weather {text}, rain {:.2}", kind.rain));
        }
        Ok(words.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    /// A title with a few weathers and a clock that runs unless it was stopped.
    struct Fake {
        minutes: Cell<u32>,
        stopped: Cell<bool>,
        kinds: Vec<(&'static str, f32)>,
        now: Cell<(u32, u32)>,
        set: RefCell<Vec<u32>>,
        /// Another script sets its own weather all the time.
        fights: bool,
    }

    impl Fake {
        fn new(kinds: Vec<(&'static str, f32)>) -> Self {
            Self {
                minutes: Cell::new(17 * 60 + 29),
                stopped: Cell::new(false),
                kinds,
                now: Cell::new((1, 2)),
                set: RefCell::default(),
                fights: false,
            }
        }

        fn minute_on(&self) {
            if !self.stopped.get() {
                self.minutes.set((self.minutes.get() + 1) % 1440);
            }
            if self.fights {
                self.now.set((7, 7));
            }
        }
    }

    impl Heavens for Fake {
        fn clock(&self) -> (u32, u32) {
            (self.minutes.get() / 60, self.minutes.get() % 60)
        }
        fn set_clock(&self, hour: u32, minute: u32) {
            self.minutes.set(hour * 60 + minute);
        }
        fn stop_clock(&self) {
            self.stopped.set(true);
        }
        fn kind(&self, name: u32) -> Option<Kind> {
            self.kinds
                .iter()
                .find(|k| hash(k.0) == name)
                .map(|k| Kind { name, rain: k.1 })
        }
        fn weather(&self) -> (u32, u32) {
            self.now.get()
        }
        fn set_weather(&self, name: u32) {
            self.now.set((name, name));
            self.set.borrow_mut().push(name);
        }
    }

    fn plan(time: &str, weather: &str) -> SkyPlan {
        SkyPlan {
            time: parse_time(time),
            runs: false,
            weather: Weather::parse(weather),
        }
    }

    /// Looks after it for `seconds` and gives the state, the log and the end.
    fn run(title: &Fake, plan: SkyPlan, seconds: u64) -> (Result<String, String>, Vec<String>) {
        let (mut sky, mut log) = (Sky::new(plan), Vec::new());
        for i in 0..seconds * 4 {
            sky.tick(Duration::from_millis(i * 250), title, &mut |line| {
                log.push(line)
            });
            title.minute_on();
        }
        (sky.state(Duration::from_secs(seconds)), log)
    }

    #[test]
    fn names_are_hashed_as_the_title_does() {
        // Entries 6, 7 and 1 of the title's own table.
        assert_eq!(hash("OvercastDark"), 0x19D4_F1D9);
        assert_eq!(hash("drizzle"), 0x995C_7F44);
        assert_eq!(hash("sunny"), 0x614A_1F91);
    }

    #[test]
    fn times_and_weathers_are_read_or_refused() {
        assert_eq!(
            (parse_time("23:00"), parse_time("0:05")),
            (Some((23, 0)), Some((0, 5)))
        );
        for text in ["", "12", "24:00", "12:60", "-1:00", "+1:00", "12:", "noon"] {
            assert_eq!(parse_time(text), None, "{text}");
        }
        assert_eq!(
            Weather::parse("0x995c7f44").unwrap().names[0].1,
            0x995C_7F44
        );
        assert!(Weather::parse("rain").unwrap().names.len() > 1);
        for text in ["", "0x", "0xZ", "0x0", "a b", "rain!"] {
            assert_eq!(Weather::parse(text), None, "{text}");
        }
    }

    #[test]
    fn clock_and_weather_are_set_once_and_said_to_be_right() {
        let title = Fake::new(vec![("sunny", 0.0)]);
        let (state, log) = run(&title, plan("23:00", "sunny"), 10);
        assert_eq!(
            state.unwrap(),
            "clock 23:00 stopped, weather sunny, rain 0.00"
        );
        assert_eq!(
            (title.clock(), title.set.borrow().len(), log.len()),
            ((23, 0), 1, 1)
        );
    }

    #[test]
    fn of_the_rains_the_first_that_rains_is_taken() {
        let title = Fake::new(vec![("rain", 0.0), ("drizzle", 0.2), ("thunderstorm", 1.0)]);
        assert!(
            run(&title, plan("", "rain"), 10)
                .0
                .unwrap()
                .contains("thunderstorm")
        );
        let dry = Fake::new(vec![("rain", 0.0)]);
        assert_eq!(
            run(&dry, plan("", "rain"), 10).0.unwrap(),
            "weather rain, rain 0.00"
        );
    }

    #[test]
    fn what_the_title_does_not_have_or_undoes_is_a_fault() {
        let title = Fake::new(vec![("sunny", 0.0)]);
        assert!(
            run(&title, plan("", "snowstorm"), 10)
                .0
                .unwrap_err()
                .contains("no weather of the name snowstorm")
        );
        assert!(title.set.borrow().is_empty(), "nothing was set for it");
        let mut title = Fake::new(vec![("sunny", 0.0)]);
        title.fights = true;
        assert!(run(&title, plan("", "sunny"), 10).0.is_err());
        // Undone once: said, set again and right again.
        let title = Fake::new(vec![("sunny", 0.0)]);
        let (mut sky, mut log) = (Sky::new(plan("", "sunny")), Vec::new());
        for s in 0..20 {
            if s == 10 {
                title.now.set((7, 7));
            }
            sky.tick(Duration::from_secs(s), &title, &mut |line| log.push(line));
        }
        assert!(
            log[1].starts_with("test scene: CHANGED") && log.len() == 2,
            "{log:?}"
        );
        assert!(sky.state(Duration::from_secs(20)).is_ok());
    }

    #[test]
    fn a_clock_that_may_run_is_set_once() {
        let title = Fake::new(vec![]);
        let runs = SkyPlan {
            time: Some((12, 0)),
            runs: true,
            weather: None,
        };
        assert_eq!(run(&title, runs, 10).0.unwrap(), "clock 12:00 and running");
        assert_ne!(title.clock(), (12, 0));
        assert_eq!(
            run(&title, SkyPlan::default(), 10).0.unwrap(),
            "the sky as the title has it"
        );
    }
}
