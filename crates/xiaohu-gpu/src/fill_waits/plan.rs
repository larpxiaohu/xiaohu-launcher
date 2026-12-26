//! Which dispatch of a run may stand ahead of which wait, and which is worth it.
//!
//! A run is a stretch of one list with nothing but dispatches and barrier calls.
//! The barrier calls cut it into waves: what stands in one wave the card may run
//! side by side. A dispatch may go up into an earlier wave if nothing it would
//! pass has to be ahead of it:
//!
//! - no dispatch that wrote what it touches, or read what it writes, unless the
//!   title had no barrier between the two either;
//! - no barrier that names what it touches. D3D12 asks for one between any two
//!   uses that must keep their order, so this also covers what the first rule
//!   might not see. The barrier itself goes up as far as the uses it stands
//!   between let it.
//!
//! A dispatch that cannot say all it touches ([`Job::open`]) stays, and nothing
//! passes it, neither dispatch nor barrier.

use std::collections::HashMap;

/// A piece of memory: a range of title addresses, or a texture by its object.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(crate) struct Place {
    pub(crate) texture: bool,
    pub(crate) from: u64,
    pub(crate) to: u64,
}

impl Place {
    pub(crate) fn range(from: u64, len: u64) -> Place {
        Place { texture: false, from, to: from.saturating_add(len.max(1)) }
    }

    pub(crate) fn texture(object: usize) -> Place {
        Place { texture: true, from: object as u64, to: object as u64 + 1 }
    }

    pub(crate) fn meets(&self, other: &Place) -> bool {
        self.texture == other.texture && self.from < other.to && other.from < self.to
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Touch {
    pub(crate) place: Place,
    pub(crate) writes: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Job {
    /// The wave the title has it in.
    pub(crate) wave: u32,
    pub(crate) touches: Vec<Touch>,
    /// It may touch more than `touches` says.
    pub(crate) open: bool,
    /// Alone on the card, and its share of the whole card, in microseconds.
    pub(crate) alone: f32,
    pub(crate) work: f32,
}

/// What a barrier call names.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Name {
    pub(crate) place: Place,
    /// It stays where the title has it: memory that changes hands, a discard, a
    /// split barrier.
    pub(crate) stays: bool,
}

/// The barrier calls between wave `n` and wave `n + 1`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Wait {
    pub(crate) names: Vec<Name>,
    /// It has an entry nobody can name: nothing passes it.
    pub(crate) wall: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Plan {
    /// The wave of each job.
    pub(crate) waves: Vec<u32>,
    /// By wait and name: the wave the barrier now stands ahead of.
    pub(crate) names: Vec<Vec<u32>>,
    pub(crate) moved: u32,
    /// Microseconds by the guess.
    pub(crate) saved: f32,
}

/// A wait's own time, and how full the card gets, for the guess.
const WAIT: f32 = 0.8;
const FULL: f32 = 0.85;

#[derive(Clone, Copy, Default)]
struct Load {
    jobs: u32,
    longest: f32,
    work: f32,
}

impl Load {
    fn time(&self) -> f32 {
        if self.jobs == 0 { 0.0 } else { self.longest.max(self.work / FULL) + WAIT }
    }

    fn with(&self, job: &Job) -> Load {
        Load { jobs: self.jobs + 1, longest: self.longest.max(job.alone), work: self.work + job.work }
    }

    fn and(&self, other: &Load) -> Load {
        Load {
            jobs: self.jobs + other.jobs,
            longest: self.longest.max(other.longest),
            work: self.work + other.work,
        }
    }
}

/// The first wave a later use may stand in, by the uses so far. Uses of the
/// wave the title is in now bind less: the title has nothing between them.
#[derive(Clone, Copy, Default)]
struct Behind {
    /// Behind every use of an earlier wave of the title's.
    earlier: u32,
    /// The waves of the uses in the title's wave `of`.
    of: u32,
    now: u32,
    any_now: bool,
}

impl Behind {
    fn turn(&mut self, wave: u32) {
        if self.of != wave {
            if self.any_now {
                self.earlier = self.earlier.max(self.now + 1);
            }
            (self.of, self.now, self.any_now) = (wave, 0, false);
        }
    }

    fn note(&mut self, wave: u32, stands: u32) {
        self.turn(wave);
        self.now = self.now.max(stands);
        self.any_now = true;
    }

    /// For a use in the title's wave `wave`.
    fn first(mut self, wave: u32) -> u32 {
        self.turn(wave);
        self.earlier.max(self.now)
    }

    /// For what the title has behind a barrier call after these uses.
    fn after(self) -> u32 {
        if self.any_now { self.earlier.max(self.now + 1) } else { self.earlier }
    }
}

#[derive(Clone, Copy, Default)]
struct Uses {
    reads: Behind,
    writes: Behind,
    /// Behind the last barrier that names it.
    named: u32,
}

/// Every place touched so far with its last uses. Textures by object, ranges in
/// a list: a run has few different ones.
#[derive(Default)]
struct Book {
    textures: HashMap<u64, Uses>,
    ranges: Vec<(Place, Uses)>,
}

impl Book {
    fn at(&mut self, place: Place) -> &mut Uses {
        if place.texture {
            return self.textures.entry(place.from).or_default();
        }
        let i = match self.ranges.iter().position(|(p, _)| *p == place) {
            Some(i) => i,
            None => {
                self.ranges.push((place, Uses::default()));
                self.ranges.len() - 1
            }
        };
        &mut self.ranges[i].1
    }

    fn each(&self, place: Place, mut see: impl FnMut(&Uses)) {
        if place.texture {
            if let Some(uses) = self.textures.get(&place.from) {
                see(uses);
            }
            return;
        }
        for (p, uses) in &self.ranges {
            if p.meets(&place) {
                see(uses);
            }
        }
    }
}

/// `jobs` in the title's order, `waits[n]` between wave `n` and `n + 1`. A wait
/// may stand behind the last job.
pub(crate) fn plan(jobs: &[Job], waits: &[Wait]) -> Plan {
    let waves = waits.len() + 1;
    let mut rest = vec![Load::default(); waves];
    for job in jobs {
        rest[job.wave as usize] = rest[job.wave as usize].with(job);
    }
    let before: f32 = rest.iter().map(Load::time).sum();
    let mut new = vec![Load::default(); waves];
    let mut out = Plan { waves: Vec::with_capacity(jobs.len()), names: Vec::with_capacity(waits.len()), ..Plan::default() };
    let mut book = Book::default();
    // Behind a wall, and behind the last job that may touch anything.
    let (mut floor, mut open) = (0u32, Behind::default());
    let mut next = 0;
    for wave in 0..waves as u32 {
        if let Some(wait) = wave.checked_sub(1).map(|n| &waits[n as usize]) {
            if wait.wall {
                floor = wave;
            }
            let stands: Vec<u32> = wait
                .names
                .iter()
                .map(|name| {
                    let mut at = if name.stays || wait.wall { wave } else { floor.max(open.after()) };
                    book.each(name.place, |u| at = at.max(u.reads.after()).max(u.writes.after()).max(u.named));
                    at
                })
                .collect();
            for (name, &at) in wait.names.iter().zip(&stands) {
                let uses = book.at(name.place);
                uses.named = uses.named.max(at);
            }
            out.names.push(stands);
        }
        // What is left of the wave, without the jobs already placed.
        while let Some(job) = jobs.get(next).filter(|j| j.wave == wave) {
            next += 1;
            let mut first = floor.max(open.first(wave));
            for touch in &job.touches {
                book.each(touch.place, |u| {
                    first = first.max(u.named).max(u.writes.first(wave));
                    if touch.writes {
                        first = first.max(u.reads.first(wave));
                    }
                });
            }
            // The wave again from what has not been placed yet.
            let mut left = Load::default();
            for other in jobs[next..].iter().take_while(|j| j.wave == wave) {
                left = left.with(other);
            }
            let here = new[wave as usize].and(&left);
            let stay = here.with(job).time() - here.time();
            let (mut best, mut to) = (stay - 0.001, wave);
            if !job.open {
                for at in first..wave {
                    let load = new[at as usize];
                    let costs = load.with(job).time() - load.time();
                    if load.jobs > 0 && costs < best {
                        (best, to) = (costs, at);
                    }
                }
            }
            new[to as usize] = new[to as usize].with(job);
            out.moved += u32::from(to != wave);
            out.waves.push(to);
            for touch in &job.touches {
                let uses = book.at(touch.place);
                let uses = if touch.writes { &mut uses.writes } else { &mut uses.reads };
                uses.note(wave, to);
            }
            if job.open {
                open.note(wave, to);
            }
        }
    }
    out.saved = before - new.iter().map(Load::time).sum::<f32>();
    out
}

/// The proof: looks at every pair of the run, without the book [`plan`] keeps,
/// and says the first that would be wrong.
pub(crate) fn wrong(jobs: &[Job], waits: &[Wait], plan: &Plan) -> Option<String> {
    if plan.waves.len() != jobs.len() || plan.names.len() != waits.len() {
        return Some("a plan of another run".to_owned());
    }
    let meet = |a: &Job, b: &Job| {
        a.touches.iter().any(|x| b.touches.iter().any(|y| (x.writes || y.writes) && x.place.meets(&y.place)))
    };
    for (j, (job, &to)) in jobs.iter().zip(&plan.waves).enumerate() {
        if to > job.wave || (job.open && to != job.wave) {
            return Some(format!("job {j} from wave {} to {to}", job.wave));
        }
        for (i, (other, &at)) in jobs[..j].iter().zip(&plan.waves).enumerate() {
            if at + u32::from(other.wave != job.wave) > to && (other.open || meet(other, job)) {
                return Some(format!("job {j} in wave {to} no longer behind job {i} in wave {at}"));
            }
        }
    }
    for (w, (wait, stands)) in waits.iter().zip(&plan.names).enumerate() {
        let title = w as u32 + 1;
        if stands.len() != wait.names.len() {
            return Some(format!("wait {w}: names left out"));
        }
        if wait.wall && jobs.iter().zip(&plan.waves).any(|(j, &to)| j.wave >= title && to < title) {
            return Some(format!("wait {w} is a wall and was passed"));
        }
        for (n, (name, &at)) in wait.names.iter().zip(stands).enumerate() {
            if at > title || ((name.stays || wait.wall) && at != title) {
                return Some(format!("wait {w} name {n} ahead of wave {at}"));
            }
            for (j, (job, &to)) in jobs.iter().zip(&plan.waves).enumerate() {
                let touches = job.touches.iter().any(|t| t.place.meets(&name.place));
                if job.wave < title && (touches || job.open) && to >= at {
                    return Some(format!("wait {w} name {n} ahead of wave {at} passed job {j} in wave {to}"));
                }
                if job.wave >= title && touches && to < at {
                    return Some(format!("job {j} in wave {to} passed wait {w} name {n} ahead of wave {at}"));
                }
            }
            // The barriers of one place keep their order.
            let later = waits.iter().zip(&plan.names).skip(w + 1).flat_map(|(o, s)| o.names.iter().zip(s));
            for (other, &then) in later {
                if other.place.meets(&name.place) && then < at {
                    return Some(format!("wait {w} name {n}: a later barrier of the same place stands ahead of it"));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(wave: u32, alone: f32, touches: &[(u64, bool)]) -> Job {
        let touches = touches.iter().map(|&(at, writes)| Touch { place: Place::texture(at as usize), writes }).collect();
        Job { wave, touches, open: false, alone, work: alone * 0.1 }
    }

    fn wait(names: &[u64]) -> Wait {
        let names = names.iter().map(|&at| Name { place: Place::texture(at as usize), stays: false }).collect();
        Wait { names, wall: false }
    }

    fn both(jobs: &[Job], waits: &[Wait]) -> Plan {
        let plan = plan(jobs, waits);
        assert_eq!(wrong(jobs, waits, &plan), None);
        plan
    }

    #[test]
    fn a_chain_goes_beside_another_with_its_barriers() {
        // 1 > 2 > 3 (long), then 11 > 12 > 13, which has nothing to do with it.
        let jobs = [
            job(0, 50.0, &[(1, true)]),
            job(1, 50.0, &[(1, false), (2, true)]),
            job(2, 50.0, &[(2, false), (3, true)]),
            job(3, 10.0, &[(11, true)]),
            job(4, 10.0, &[(11, false), (12, true)]),
            job(5, 10.0, &[(12, false), (13, true)]),
        ];
        let waits = [wait(&[1]), wait(&[2]), wait(&[3]), wait(&[11]), wait(&[12])];
        let plan = both(&jobs, &waits);
        assert_eq!(plan.waves, [0, 1, 2, 0, 1, 2]);
        assert_eq!(plan.names, [vec![1], vec![2], vec![3], vec![1], vec![2]]);
        assert!(plan.saved > 30.0, "{}", plan.saved);
    }

    #[test]
    fn nothing_passes_what_nobody_can_name() {
        let free = job(1, 10.0, &[(9, true)]);
        let long = job(0, 50.0, &[(1, true)]);
        // Nothing in the way.
        assert_eq!(both(&[long.clone(), free.clone()], &[wait(&[1])]).waves, [0, 0]);
        // A wall.
        let wall = Wait { wall: true, ..wait(&[1]) };
        assert_eq!(both(&[long.clone(), free.clone()], &[wall]).waves, [0, 1]);
        // It says itself that it may touch more.
        let open = Job { open: true, ..free.clone() };
        assert_eq!(both(&[long.clone(), open], &[wait(&[1])]).waves, [0, 1]);
        // The job ahead may touch more, named by the barrier or not.
        let picks = Job { open: true, ..long.clone() };
        for at in [1, 9] {
            let plan = both(&[picks.clone(), free.clone()], &[wait(&[at])]);
            assert_eq!((plan.waves, plan.names), (vec![0, 1], vec![vec![1]]));
        }
        // Named, but nothing ahead touches it: the barrier goes along.
        let plan = both(&[long.clone(), free.clone()], &[wait(&[9])]);
        assert_eq!((plan.waves, plan.names), (vec![0, 0], vec![vec![0]]));
        // Memory that changes hands stays.
        let stays = Wait { names: vec![Name { place: Place::texture(9), stays: true }], wall: false };
        assert_eq!(both(&[long, free], &[stays]).waves, [0, 1]);
    }

    #[test]
    fn ranges_meet_where_they_overlap() {
        let ranged = |wave, from, len, writes| Job {
            touches: vec![Touch { place: Place::range(from, len), writes }],
            ..job(wave, 10.0, &[])
        };
        let long = |from, len, writes| Job { alone: 50.0, ..ranged(0, from, len, writes) };
        for (first, second, moves) in [
            (long(0, 16, true), ranged(1, 16, 16, true), true),
            (long(0, 17, true), ranged(1, 16, 16, false), false),
            (long(0, 17, false), ranged(1, 16, 16, true), false),
            (long(0, 17, false), ranged(1, 16, 16, false), true),
        ] {
            assert_eq!(both(&[first, second], &[wait(&[1])]).waves[1] == 0, moves);
        }
        assert!(!Place::range(5, 1).meets(&Place::texture(5)));
    }

    /// A small generator (xorshift), so that a failure comes again.
    struct Dice(u64);
    impl Dice {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    fn run(dice: &mut Dice) -> (Vec<Job>, Vec<Wait>) {
        let waves = 2 + dice.below(8) as u32;
        let mut jobs = Vec::new();
        for wave in 0..waves {
            for _ in 0..1 + dice.below(3) {
                let touches = (0..1 + dice.below(4))
                    .map(|_| {
                        let place = if dice.below(2) == 0 {
                            Place::texture(1 + dice.below(12) as usize)
                        } else {
                            Place::range(dice.below(40) * 8, 1 + dice.below(24))
                        };
                        Touch { place, writes: dice.below(3) == 0 }
                    })
                    .collect();
                let alone = 1.0 + dice.below(400) as f32 / 10.0;
                jobs.push(Job { wave, touches, open: dice.below(8) == 0, alone, work: alone * dice.below(10) as f32 / 10.0 });
            }
        }
        let waits = (1..waves)
            .map(|_| {
                let names = (0..dice.below(4))
                    .map(|_| Name {
                        place: if dice.below(2) == 0 {
                            Place::texture(1 + dice.below(12) as usize)
                        } else {
                            Place::range(dice.below(10) * 32, 32)
                        },
                        stays: dice.below(6) == 0,
                    })
                    .collect();
                Wait { names, wall: dice.below(12) == 0 }
            })
            .collect();
        (jobs, waits)
    }

    #[test]
    fn every_plan_stands_the_proof_and_the_proof_finds_planted_faults() {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let (mut moved, mut faults, mut found) = (0, 0, 0);
        for _ in 0..4000 {
            let (jobs, waits) = run(&mut dice);
            let good = both(&jobs, &waits);
            moved += good.moved;
            // A job put one wave ahead of the first it may stand in.
            for j in 0..jobs.len() {
                for to in 0..good.waves[j] {
                    let mut bad = good.clone();
                    bad.waves[j] = to;
                    // Wrong by the plain rules, spelt out once more.
                    let clash = |a: &Job, b: &Job| {
                        a.touches.iter().any(|x| {
                            b.touches.iter().any(|y| (x.writes || y.writes) && x.place.meets(&y.place))
                        })
                    };
                    let is_wrong = jobs[j].open
                        || jobs.iter().enumerate().take(j).any(|(i, o)| {
                            (o.open || clash(o, &jobs[j])) && bad.waves[i] + u32::from(o.wave != jobs[j].wave) > to
                        })
                        || waits.iter().enumerate().any(|(w, wait)| {
                            let title = w as u32 + 1;
                            jobs[j].wave >= title
                                && ((wait.wall && to < title)
                                    || wait.names.iter().zip(&bad.names[w]).any(|(n, &at)| {
                                        to < at && jobs[j].touches.iter().any(|t| t.place.meets(&n.place))
                                    }))
                        });
                    faults += u32::from(is_wrong);
                    found += u32::from(is_wrong && wrong(&jobs, &waits, &bad).is_some());
                }
            }
        }
        assert!(moved > 1000 && faults > 1000, "{moved} moved, {faults} faults");
        assert_eq!(faults, found);
    }
}
