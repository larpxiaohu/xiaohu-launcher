//! The course of a test drive, step by step, over what the title can do ([`World`]): wait for the
//! world, put the player into a car on the road, have the title's driver take it from target to
//! target, and where that does not work move it along the road itself.

use std::f32::consts::{PI, TAU};
use std::time::Duration;

use super::route::{Grown, Point, Roads, Walk, flat, heading};

/// An entity's handle as the title's natives take it.
pub(super) type Handle = [u64; 2];

/// What the title says to the question for a car near a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Near {
    /// The closest one that is finished.
    pub car: Option<Handle>,
    /// It passed over at least one that is not finished yet.
    pub unfinished: bool,
}

/// What the drive needs of the title, besides its roads.
pub(super) trait World: Roads {
    fn player(&self) -> Option<Handle>;
    fn at(&self, entity: Handle) -> Point;
    /// The car the character sits in.
    fn car_of(&self, ped: Handle) -> Option<Handle>;
    fn car_near(&self, at: Point, within: f32) -> Near;
    /// Puts the character behind the wheel, at once.
    fn seat(&self, ped: Handle, car: Handle);
    fn start_engine(&self, car: Handle);
    fn place(&self, entity: Handle, at: Point, heading: f32);
    /// Nothing moves a held entity but [`World::place`].
    fn hold(&self, entity: Handle, held: bool);
    fn protect(&self, entity: Handle);
    /// No police.
    fn calm(&self);
    /// The title's own driver takes the car to `to`.
    fn drive(&self, ped: Handle, car: Handle, to: Point, speed: f32, flags: u32);
    fn stop_driving(&self, ped: Handle);
    /// The player's camera straight behind them.
    fn look_ahead(&self);
    /// The height of the ground below `at`; none: not loaded.
    fn ground(&self, at: Point) -> Option<f32>;
}

/// Where the player stands in the bench's parking scene: the fixed start of `city`.
const PARKING: Point = [-2394.76, -5665.10, 3.79];

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Where {
    /// Along the title's roads from the start of the scene, leaning to a heading (radians).
    City(Option<f32>),
    Points(Vec<Point>),
    /// Nowhere: the player stands where they are.
    Stay,
}

/// Whether the player is in the car beside them when they are moved along the road.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seat {
    /// If there is one.
    Car,
    /// Without one there is no drive.
    Must,
    Foot,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Plan {
    pub to: Where,
    /// Where `City` begins, if not where the player is: they are put there first.
    pub start: Option<Point>,
    /// The title's driver; without it the player is moved along the road.
    pub driver: bool,
    pub seat: Seat,
    /// How long they stand at the first point, once it is loaded, before they are moved.
    pub stand: Duration,
    /// Metres a second.
    pub speed: f32,
    /// How the title's driver drives.
    pub flags: u32,
    /// How long the player has been in the world before it starts.
    pub after: Duration,
    /// How long it goes on.
    pub lasts: Duration,
}

/// The title's driver, as reckless as it gets: round cars, people and things instead of stopping,
/// against the traffic and across lanes, no lights, no speed limit. Of these bits the code proves
/// 0x200 (its own natives set it for "against the traffic") and that 0x104083 is the usual
/// driver (stops for cars, people and lights); the rest goes by the title's predecessor.
pub(super) const RECKLESS: u32 = 0x18_023C;

/// A target every so many metres of the way: near enough that the driver takes our road.
const TARGET_EVERY: f32 = 250.0;
/// The next target is given this far before one, so that the car does not brake for it.
const REACHED: f32 = 60.0;
/// The way is known this far ahead, if the map there is loaded.
const AHEAD: f32 = 1_500.0;
/// Points are nodes in the road's surface; a car has its middle above it.
const LIFT: f32 = 1.0;
/// So long without coming nearer is stuck.
const STUCK: Duration = Duration::from_secs(6);
/// So often in a row, then we move the car ourselves.
const MOST_STUCK: u32 = 3;
/// So long at the end of the known way, then what is not loaded is taken as not there.
const PATIENCE: Duration = Duration::from_secs(10);
/// So long the ground may take to load.
const GROUND_WAIT: Duration = Duration::from_secs(2);
/// So long getting into the car may take.
const BOARDING: Duration = Duration::from_secs(3);
/// So long the vehicles near the player may take to be finished: the closest one may be among
/// them, and another car is another drive. Asked again so often.
const UNFINISHED: Duration = Duration::from_secs(20);
const ASK_AGAIN: Duration = Duration::from_millis(500);
/// So long the place where it begins may take to load.
const ARRIVING: Duration = Duration::from_secs(60);
/// Only so far back from its end the known way may still change (metres). By the way alone, not
/// by how far the car has come, so that it does not hang on how fast things load.
const BACK: f32 = 250.0;
/// The heading goes over to that of the next stretch over about this many metres.
const BEND: f32 = 8.0;

#[derive(Debug)]
enum Phase {
    /// The player was put behind the wheel at this time.
    Seats(Duration),
    /// The car stands on the road until this time.
    Settles(Duration),
    Goes,
}

#[derive(Debug)]
struct Driver {
    car: Handle,
    phase: Phase,
    /// The point driven to.
    target: Option<usize>,
    nearest: f32,
    nearer_at: Duration,
    stuck: u32,
}

#[derive(Debug)]
struct Slide {
    entity: Handle,
    /// The point moved to.
    next: usize,
    at: Point,
    heading: f32,
    last: Duration,
    /// Waits for the ground since.
    waits: Option<Duration>,
    /// The ground did not come in time: on without it until it is there again.
    blind: bool,
    waited: u32,
    /// Metres of the way at which the next target is said.
    say_at: f32,
}

/// Held where the way begins until the place is loaded, and a while longer.
#[derive(Debug)]
struct Arrival {
    entity: Handle,
    at: Point,
    heading: f32,
    since: Duration,
    /// Stands at the first point of the way since.
    stands: Option<Duration>,
    /// The camera was put behind the player.
    looks: bool,
}

#[derive(Debug)]
enum Stage {
    /// Where the player was last seen, and since when it stands about there.
    Waits(Option<(Point, Duration)>),
    /// Was put behind the wheel at this time, to be moved along the road in the car.
    Boards(Handle, Duration),
    Arrives(Arrival),
    Drives(Driver),
    Slides(Slide),
    Over,
}

pub(super) struct Course {
    plan: Plan,
    stage: Stage,
    walk: Walk,
    ended: bool,
    /// The point last reached.
    done: usize,
    targets: u32,
    put_back: u32,
    began: Duration,
    calmed: Duration,
    /// Since when it has been at the end of the known way.
    at_end: Option<Duration>,
    no_roads: Option<Duration>,
    /// Since when a vehicle near the player was not finished, and when to ask again.
    unfinished: Option<(Duration, Duration)>,
    ready: bool,
}

/// Where a line of the log goes.
pub(super) type Say<'a> = &'a mut dyn FnMut(String);

/// A point as `XIAOHU_TEST_DRIVE` takes it.
fn point(p: Point) -> String {
    format!("{:.1}/{:.1}/{:.1}", p[0], p[1], p[2])
}

fn lifted(p: Point) -> Point {
    [p[0], p[1], p[2] + LIFT]
}

impl Course {
    pub fn new(plan: Plan) -> Self {
        Self {
            plan,
            stage: Stage::Waits(None),
            walk: Walk::of_points(&[]),
            ended: false,
            done: 0,
            targets: 0,
            put_back: 0,
            began: Duration::ZERO,
            calmed: Duration::ZERO,
            at_end: None,
            no_roads: None,
            unfinished: None,
            ready: false,
        }
    }

    pub fn over(&self) -> bool {
        matches!(self.stage, Stage::Over)
    }

    /// Whether what was asked for has begun; it stays so after its end.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Whether we move the player along the road now.
    pub fn slides(&self) -> bool {
        matches!(self.stage, Stage::Slides(_))
    }

    /// Whether the player has been in the world for `least`: no loading screen any more.
    pub fn in_world(&self, now: Duration, least: Duration) -> bool {
        match self.stage {
            Stage::Waits(seen) => seen.is_some_and(|(_, since)| now - since >= least),
            _ => true,
        }
    }

    /// Once a frame of the title, on the thread its scripts run on. `now` counts from anywhere.
    pub fn tick(&mut self, now: Duration, world: &impl World, say: Say) {
        if self.over() {
            return;
        }
        let Some(ped) = world.player() else {
            if let Stage::Waits(seen) = &mut self.stage {
                *seen = None;
            }
            return;
        };
        if let Stage::Waits(seen) = &mut self.stage {
            let at = world.at(ped);
            // A load puts the player somewhere else: then the wait begins again.
            let since = seen
                .filter(|(was, _)| flat(*was, at) < 20.0)
                .map_or(now, |s| s.1);
            *seen = Some((at, since));
            if now - since >= self.plan.after {
                self.begin(now, world, ped, at, say);
            }
            return;
        }
        if now >= self.calmed + Duration::from_millis(250) {
            self.calmed = now;
            world.calm();
        }
        if matches!(self.stage, Stage::Boards(..) | Stage::Arrives(_)) {
            return self.prepare(now, world, ped, say);
        }
        if now - self.began >= self.plan.lasts {
            return self.end(now, world, ped, "its time is over", say);
        }
        self.look_ahead(now, world);
        match std::mem::replace(&mut self.stage, Stage::Over) {
            Stage::Drives(driver) => self.drive(now, world, ped, driver, say),
            Stage::Slides(slide) => self.slide(now, world, ped, slide, say),
            other => self.stage = other,
        }
    }

    /// The way from its beginning on; none: the title has no road loaded there.
    fn way_from(&self, world: &impl World, at: Point) -> Option<Walk> {
        let compass = match &self.plan.to {
            Where::Points(points) => return Some(Walk::of_points(points)),
            Where::City(compass) => *compass,
            Where::Stay => None,
        };
        let here = if flat(at, PARKING) < 500.0 {
            PARKING
        } else {
            at
        };
        let id = world.nearest(self.plan.start.unwrap_or(here), 250.0)?;
        Some(Walk::from_node(id, world.node(id)?.at, compass))
    }

    /// The car the player sits in, or else the closest one. `None`: the vehicles there are still
    /// being made, ask again later.
    fn car(
        &mut self,
        now: Duration,
        world: &impl World,
        ped: Handle,
        at: Point,
        say: Say,
    ) -> Option<Option<Handle>> {
        if let Some(car) = world.car_of(ped) {
            return Some(Some(car));
        }
        let near = world.car_near(at, 60.0);
        let since = self.unfinished.map(|(since, _)| since);
        let waited = now - since.unwrap_or(now);
        if near.unfinished && waited < UNFINISHED {
            if since.is_none() {
                say("test drive: WAITS: a vehicle near the player is not finished yet".into());
            }
            self.unfinished = Some((now - waited, now + ASK_AGAIN));
            return None;
        }
        if since.is_some() {
            say(format!(
                "test drive: {} after {:.1} s",
                if near.unfinished {
                    "a vehicle near the player is STILL not finished, the closest finished one is taken"
                } else {
                    "the vehicles near the player are finished"
                },
                waited.as_secs_f32()
            ));
        }
        self.unfinished = None;
        Some(near.car)
    }

    fn begin(&mut self, now: Duration, world: &impl World, ped: Handle, at: Point, say: Say) {
        if self.unfinished.is_some_and(|(_, again)| now < again) {
            return;
        }
        if self.plan.to == Where::Stay {
            world.protect(ped);
            say(format!("test drive: the player stays at {}", point(at)));
            self.ready = true;
            self.stage = Stage::Over;
            return;
        }
        let plain =
            self.plan.seat == Seat::Foot && self.plan.start.is_none() && self.plan.stand.is_zero();
        if !self.plan.driver && !plain {
            return self.board(now, world, ped, at, say);
        }
        let Some(walk) = self.way_from(world, at) else {
            return self.without_roads(now, at, say);
        };
        self.walk = walk;
        self.ended = false;
        self.look_ahead(now, world);
        if self.walk.last() == 0 {
            return self.without_roads(now, at, say);
        }
        let car = if self.plan.driver {
            let Some(car) = self.car(now, world, ped, at, say) else {
                return;
            };
            car
        } else {
            None
        };
        self.began = now;
        self.ready = true;
        let first = self.walk.points()[0];
        world.protect(ped);
        world.calm();
        say(format!(
            "test drive: START at {}, {:.0} m of the way known, {:.0} m/s, {}",
            point(first),
            self.walk.run(self.walk.last()),
            self.plan.speed,
            match (car, self.plan.driver) {
                (Some(_), _) => "the title's driver takes the car beside the player",
                (None, true) => "NO CAR within 60 m: the player is moved along the road",
                (None, false) => "the player is moved along the road",
            }
        ));
        match car {
            Some(car) => {
                if world.car_of(ped) != Some(car) {
                    world.seat(ped, car);
                }
                world.protect(car);
                self.stage = Stage::Drives(Driver {
                    car,
                    phase: Phase::Seats(now),
                    target: None,
                    nearest: f32::MAX,
                    nearer_at: now,
                    stuck: 0,
                });
            }
            None => self.begin_slide(now, world, ped),
        }
    }

    /// Into the car beside the player, which is then moved along the road.
    fn board(&mut self, now: Duration, world: &impl World, ped: Handle, at: Point, say: Say) {
        world.protect(ped);
        world.calm();
        let car = if self.plan.seat == Seat::Foot {
            None
        } else {
            let Some(car) = self.car(now, world, ped, at, say) else {
                return;
            };
            car
        };
        match car {
            Some(car) => {
                if world.car_of(ped) != Some(car) {
                    world.seat(ped, car);
                }
                world.protect(car);
                self.stage = Stage::Boards(car, now);
            }
            None if self.plan.seat == Seat::Must => {
                self.none("no car within 60 m of the player", say)
            }
            None => self.arrive(now, world, ped),
        }
    }

    /// To where the way begins, and held there.
    fn arrive(&mut self, now: Duration, world: &impl World, entity: Handle) {
        let here = world.at(entity);
        let (at, to) = match (&self.plan.to, self.plan.start) {
            (Where::Points(points), _) => (points[0], heading(points[0], points[1])),
            (Where::City(compass), Some(start)) => (start, compass.unwrap_or(0.0)),
            _ => ([here[0], here[1], here[2] - LIFT], 0.0),
        };
        world.hold(entity, true);
        world.place(entity, lifted(at), to);
        self.stage = Stage::Arrives(Arrival {
            entity,
            at,
            heading: to,
            since: now,
            stands: None,
            looks: false,
        });
    }

    fn prepare(&mut self, now: Duration, world: &impl World, ped: Handle, say: Say) {
        match std::mem::replace(&mut self.stage, Stage::Over) {
            Stage::Boards(car, since) => {
                if world.car_of(ped) == Some(car) {
                    world.start_engine(car);
                    self.arrive(now, world, car);
                } else if now - since < BOARDING {
                    self.stage = Stage::Boards(car, since);
                } else if self.plan.seat == Seat::Must {
                    self.none("the player does not get into the car", say);
                } else {
                    say("test drive: the player does not get into the car".into());
                    self.arrive(now, world, ped);
                }
            }
            Stage::Arrives(arrival) => self.arriving(now, world, ped, arrival, say),
            other => self.stage = other,
        }
    }

    fn arriving(
        &mut self,
        now: Duration,
        world: &impl World,
        ped: Handle,
        mut a: Arrival,
        say: Say,
    ) {
        if self.plan.seat == Seat::Must && world.car_of(ped) != Some(a.entity) {
            world.hold(a.entity, false);
            return self.none("the player is out of the car before it began", say);
        }
        let Some(since) = a.stands else {
            // The ground says that the place is there; the way needs its roads too.
            let ground = world.ground([a.at[0], a.at[1], a.at[2] + 2.0]);
            if let Some(walk) = ground.and_then(|_| self.way_from(world, a.at)) {
                self.walk = walk;
                self.ended = false;
                self.look_ahead(now, world);
            }
            if self.walk.last() > 0 {
                (a.at, a.heading) = (self.walk.points()[0], self.walk.heading(0));
                a.stands = Some(now);
            } else if now - a.since >= ARRIVING {
                world.hold(a.entity, false);
                return self.none(
                    &format!("the place at {} was not loaded in time", point(a.at)),
                    say,
                );
            }
            world.place(a.entity, lifted(a.at), a.heading);
            self.stage = Stage::Arrives(a);
            return;
        };
        if !a.looks && now - since >= self.plan.stand / 2 {
            world.look_ahead();
            a.looks = true;
        }
        if now - since < self.plan.stand {
            self.look_ahead(now, world);
            world.place(a.entity, lifted(a.at), a.heading);
            self.stage = Stage::Arrives(a);
            return;
        }
        self.began = now;
        self.ready = true;
        say(format!(
            "test drive: START at {}, {:.0} m of the way known, {:.0} m/s, the player is moved along the road {}, {:.1} s after they were put there",
            point(a.at),
            self.walk.run(self.walk.last()),
            self.plan.speed,
            if a.entity == ped {
                "on foot"
            } else {
                "in the car"
            },
            (now - a.since).as_secs_f32()
        ));
        self.begin_slide(now, world, ped);
    }

    /// There is no drive.
    fn none(&mut self, why: &str, say: Say) {
        say(format!("test drive: NONE: {why}"));
        self.stage = Stage::Over;
    }

    fn without_roads(&mut self, now: Duration, at: Point, say: Say) {
        let since = *self.no_roads.get_or_insert(now);
        if now - since >= PATIENCE * 2 {
            say(format!(
                "test drive: NONE: the title has no road loaded at {}",
                point(at)
            ));
            self.stage = Stage::Over;
        }
    }

    /// Keeps the way known ahead of the car.
    fn look_ahead(&mut self, now: Duration, world: &impl World) {
        // What was already driven or is being driven to stays.
        let kept = match &self.stage {
            Stage::Drives(d) => d.target.unwrap_or(self.done),
            Stage::Slides(s) => s.next,
            _ => 0,
        };
        let wait = self.at_end.is_none_or(|since| now - since < PATIENCE);
        for _ in 0..64 {
            if self.ended || self.walk.run(self.walk.last()) - self.walk.run(self.done) >= AHEAD {
                return;
            }
            let end = self.walk.run(self.walk.last());
            let kept = kept.max(self.walk.at_run(end - BACK));
            match self.walk.grow(world, kept, wait) {
                Grown::On => {}
                Grown::Waits => return,
                Grown::Ends => self.ended = true,
            }
        }
    }

    /// The next point to drive to: a stretch further on, or the last one known if it is nearer.
    fn next_target(&self) -> Option<usize> {
        let (from, last) = (self.walk.run(self.done), self.walk.last());
        let far = |i: usize| self.walk.run(i) - from;
        let next = (self.done + 1..=last).find(|&i| far(i) >= TARGET_EVERY);
        next.or((last > self.done && (self.ended || far(last) >= REACHED + 20.0)).then_some(last))
    }

    fn reach(&mut self, now: Duration, i: usize, say: Say) {
        self.done = i;
        self.targets += 1;
        say(format!(
            "test drive: target {} at {} after {:.1} s, {:.0} m",
            self.targets,
            point(self.walk.points()[i]),
            (now - self.began).as_secs_f32(),
            self.walk.run(i)
        ));
    }

    /// Whether there is nothing left to drive to for good.
    fn no_way_on(&mut self, now: Duration) -> bool {
        self.at_end = self.at_end.or(Some(now));
        self.ended
    }

    fn drive(&mut self, now: Duration, world: &impl World, ped: Handle, mut d: Driver, say: Say) {
        let seated = world.car_of(ped) == Some(d.car);
        match d.phase {
            Phase::Seats(since) => {
                if seated {
                    world.start_engine(d.car);
                    world.place(d.car, lifted(self.walk.points()[0]), self.walk.heading(0));
                    d.phase = Phase::Settles(now + Duration::from_secs(1));
                } else if now - since >= Duration::from_secs(3) {
                    say("test drive: the player does not get into the car: moved along the road instead".into());
                    return self.begin_slide(now, world, ped);
                }
            }
            Phase::Settles(until) => {
                if now >= until {
                    if !seated {
                        world.seat(ped, d.car);
                    }
                    world.start_engine(d.car);
                    d.target = None;
                    d.phase = Phase::Goes;
                }
            }
            Phase::Goes => {
                let at = world.at(d.car);
                if let Some(target) = d.target {
                    let far = flat(at, self.walk.points()[target]);
                    if far < REACHED {
                        self.reach(now, target, say);
                        (d.target, d.stuck) = (None, 0);
                    } else if far < d.nearest - 5.0 {
                        (d.nearest, d.nearer_at) = (far, now);
                    }
                }
                if d.target.is_none() {
                    if let Some(next) = self.next_target() {
                        let to = self.walk.points()[next];
                        world.drive(ped, d.car, to, self.plan.speed, self.plan.flags);
                        (d.target, d.nearest, d.nearer_at) = (Some(next), flat(at, to), now);
                        self.at_end = None;
                    } else if self.no_way_on(now) {
                        self.stage = Stage::Drives(d);
                        return self.end(now, world, ped, "the way ends", say);
                    }
                } else if !seated || now - d.nearer_at >= STUCK {
                    d.stuck += 1;
                    if d.stuck > MOST_STUCK {
                        say("test drive: the title's driver does not get on: the car is moved along the road from here".into());
                        world.stop_driving(ped);
                        return self.begin_slide(now, world, ped);
                    }
                    let i = self.nearest_point(at, d.target.unwrap_or(self.done));
                    self.put_back += 1;
                    say(format!(
                        "test drive: {} at {}, put back on the road at {}",
                        if seated { "stuck" } else { "out of the car" },
                        point(at),
                        point(self.walk.points()[i])
                    ));
                    world.place(d.car, lifted(self.walk.points()[i]), self.walk.heading(i));
                    d.phase = Phase::Settles(now + Duration::from_millis(500));
                }
            }
        }
        self.stage = Stage::Drives(d);
    }

    /// The point from the last one reached to `target` that is nearest to `at`.
    fn nearest_point(&self, at: Point, target: usize) -> usize {
        let points = self.walk.points();
        let far = |i: usize| flat(points[i], at);
        (self.done..=target)
            .min_by(|&a, &b| far(a).total_cmp(&far(b)))
            .unwrap_or(self.done)
    }

    fn begin_slide(&mut self, now: Duration, world: &impl World, ped: Handle) {
        let entity = world.car_of(ped).unwrap_or(ped);
        let last = self.walk.last();
        // From where the car stood when the driver gave up; at the start that is the first point.
        let i = if self.targets == 0 && self.put_back == 0 {
            0
        } else {
            self.nearest_point(world.at(entity), last)
        };
        self.done = i;
        let (at, heading) = (self.walk.points()[i], self.walk.heading(i));
        world.hold(entity, true);
        world.place(entity, lifted(at), heading);
        self.stage = Stage::Slides(Slide {
            entity,
            next: (i + 1).min(last),
            at,
            heading,
            last: now,
            waits: None,
            blind: false,
            waited: 0,
            say_at: self.walk.run(i) + TARGET_EVERY,
        });
    }

    fn slide(&mut self, now: Duration, world: &impl World, ped: Handle, mut s: Slide, say: Say) {
        // The distance goes by the clock, so that a slow run covers the same way in the same time.
        let step = (now - s.last).min(Duration::from_secs(1)).as_secs_f32() * self.plan.speed;
        s.last = now;
        let (at, to, next) = self.along(&s, step);
        let ground = world.ground([at[0], at[1], at[2] + 2.0]);
        if ground.is_some() {
            (s.blind, s.waits) = (false, None);
        } else if !s.blind {
            let since = *s.waits.get_or_insert_with(|| {
                s.waited += 1;
                now
            });
            if now - since < GROUND_WAIT {
                self.stage = Stage::Slides(s);
                return;
            }
            s.blind = true;
        }
        // No car turns on the spot, and the camera behind it would jump with it.
        let turn = (to - s.heading + PI).rem_euclid(TAU) - PI;
        let to = (s.heading + turn * (1.0 - (-step / BEND).exp())).rem_euclid(TAU);
        (s.at, s.heading, s.next) = (at, to, next);
        world.place(s.entity, lifted(at), to);
        self.done = next.saturating_sub(1);
        let left = flat(at, self.walk.points()[next]);
        let gone = self.walk.run(next) - left;
        if gone >= s.say_at {
            s.say_at += TARGET_EVERY;
            self.targets += 1;
            say(format!(
                "test drive: target {} at {} after {:.1} s, {gone:.0} m, waited for the ground {} times",
                self.targets,
                point(at),
                (now - self.began).as_secs_f32(),
                s.waited
            ));
        }
        let at_last = next == self.walk.last() && left < 0.5;
        self.stage = Stage::Slides(s);
        if !at_last {
            self.at_end = None;
        } else if self.no_way_on(now) {
            self.done = next;
            self.end(now, world, ped, "the way ends", say);
        }
    }

    /// `step` metres on from where the slide is: the place, the heading and the next point.
    fn along(&self, s: &Slide, step: f32) -> (Point, f32, usize) {
        let (points, last) = (self.walk.points(), self.walk.last());
        let (mut at, mut next, mut left, mut to) = (s.at, s.next, step, s.heading);
        loop {
            let goal = points[next];
            let far = flat(at, goal);
            if far > 0.01 {
                to = heading(at, goal);
            }
            if left < far {
                let part = left / far;
                for i in 0..3 {
                    at[i] += (goal[i] - at[i]) * part;
                }
                return (at, to, next);
            }
            left -= far;
            at = goal;
            if next == last {
                return (at, to, next);
            }
            next += 1;
        }
    }

    fn end(&mut self, now: Duration, world: &impl World, ped: Handle, why: &str, say: Say) {
        let (way, waited) = match &self.stage {
            Stage::Drives(_) => {
                world.stop_driving(ped);
                ("the title's driver", 0)
            }
            Stage::Slides(s) => {
                world.hold(s.entity, false);
                if s.entity != ped && world.car_of(ped) != Some(s.entity) {
                    say("test drive: OUT: the player did not sit in the car to the end".into());
                }
                ("moved along the road", s.waited)
            }
            _ => ("not begun", 0),
        };
        self.stage = Stage::Over;
        let (seconds, metres) = ((now - self.began).as_secs_f32(), self.walk.run(self.done));
        say(format!(
            "test drive: END, {why}: {way}, {metres:.0} m in {seconds:.0} s ({:.0} m/s), {} targets, put back {} times, waited for the ground {waited} times",
            metres / seconds.max(0.1),
            self.targets,
            self.put_back
        ));
        // The way in the form XIAOHU_TEST_DRIVE takes, to go exactly this one again.
        let points: Vec<_> = self
            .walk
            .points()
            .iter()
            .take(self.done + 1)
            .map(|&p| point(p))
            .collect();
        say(format!("test drive: ROUTE {}", points.join("+")));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::super::route::tests::Map;
    use super::super::route::{Link, Node, NodeId};
    use super::*;

    const PED: Handle = [1, 1];
    const CAR: Handle = [2, 2];

    /// A world with a player, a car and a driver that drives straight to where it is told.
    struct Fake {
        map: Map,
        there: Cell<bool>,
        ped: Cell<Point>,
        car: Cell<Option<Point>>,
        seated: Cell<bool>,
        lets_in: bool,
        /// The car is finished after so many questions.
        unfinished: Cell<u32>,
        asked: Cell<u32>,
        drives: Cell<bool>,
        goal: Cell<Option<(Point, f32)>>,
        held: Cell<bool>,
        ground: Cell<bool>,
        orders: RefCell<Vec<Point>>,
        headings: RefCell<Vec<f32>>,
        looks: Cell<u32>,
    }

    impl Fake {
        fn new(map: Map) -> Self {
            Self {
                map,
                there: Cell::new(true),
                ped: Cell::new([20.0, 0.0, 3.0]),
                car: Cell::new(Some([25.0, 0.0, 3.0])),
                seated: Cell::new(false),
                lets_in: true,
                unfinished: Cell::new(0),
                asked: Cell::new(0),
                drives: Cell::new(true),
                goal: Cell::new(None),
                held: Cell::new(false),
                ground: Cell::new(true),
                orders: RefCell::default(),
                headings: RefCell::default(),
                looks: Cell::new(0),
            }
        }

        /// The title's own step: the driver drives.
        fn step(&self, seconds: f32) {
            let (Some((to, speed)), Some(at)) = (self.goal.get(), self.car.get()) else {
                return;
            };
            if !self.drives.get() || self.held.get() || !self.seated.get() {
                return;
            }
            let part = (speed * seconds / flat(at, to).max(0.1)).min(1.0);
            self.car.set(Some([
                at[0] + (to[0] - at[0]) * part,
                at[1] + (to[1] - at[1]) * part,
                to[2],
            ]));
        }

        fn now_at(&self) -> Point {
            if self.seated.get() {
                self.car.get().unwrap()
            } else {
                self.ped.get()
            }
        }
    }

    impl Roads for Fake {
        fn node(&self, id: NodeId) -> Option<Node> {
            self.map.node(id)
        }
        fn links(&self, id: NodeId) -> Vec<Link> {
            self.map.links(id)
        }
        fn nearest(&self, at: Point, within: f32) -> Option<NodeId> {
            self.map.nearest(at, within)
        }
    }

    impl World for Fake {
        fn player(&self) -> Option<Handle> {
            self.there.get().then_some(PED)
        }
        fn at(&self, entity: Handle) -> Point {
            if entity == CAR {
                self.car.get().unwrap()
            } else {
                self.now_at()
            }
        }
        fn car_of(&self, _: Handle) -> Option<Handle> {
            self.seated.get().then_some(CAR)
        }
        fn car_near(&self, at: Point, within: f32) -> Near {
            self.asked.set(self.asked.get() + 1);
            let near = self.car.get().filter(|&c| flat(c, at) < within);
            let unfinished = near.is_some() && self.asked.get() <= self.unfinished.get();
            Near {
                car: near.filter(|_| !unfinished).map(|_| CAR),
                unfinished,
            }
        }
        fn seat(&self, _: Handle, _: Handle) {
            self.seated.set(self.lets_in);
        }
        fn start_engine(&self, _: Handle) {}
        fn look_ahead(&self) {
            self.looks.set(self.looks.get() + 1);
        }
        fn place(&self, entity: Handle, at: Point, heading: f32) {
            self.headings.borrow_mut().push(heading);
            if entity == CAR {
                self.car.set(Some(at))
            } else {
                self.ped.set(at)
            }
        }
        fn hold(&self, _: Handle, held: bool) {
            self.held.set(held);
        }
        fn protect(&self, _: Handle) {}
        fn calm(&self) {}
        fn drive(&self, _: Handle, _: Handle, to: Point, speed: f32, _: u32) {
            self.orders.borrow_mut().push(to);
            self.goal.set(Some((to, speed)));
        }
        fn stop_driving(&self, _: Handle) {
            self.goal.set(None);
        }
        fn ground(&self, at: Point) -> Option<f32> {
            self.ground.get().then_some(at[2])
        }
    }

    fn plan(to: Where, driver: bool) -> Plan {
        Plan {
            to,
            start: None,
            driver,
            seat: Seat::Foot,
            stand: Duration::ZERO,
            speed: 40.0,
            flags: RECKLESS,
            after: Duration::from_secs(20),
            lasts: Duration::from_secs(300),
        }
    }

    /// Runs it at 20 frames a second until it is over, at most `seconds`; the log and the time.
    fn run(world: &Fake, plan: Plan, seconds: u64) -> (Vec<String>, Duration) {
        let (mut course, mut log, mut now) =
            (Course::new(plan), Vec::new(), Duration::from_secs(100));
        while !course.over() && now < Duration::from_secs(100 + seconds) {
            course.tick(now, world, &mut |line| log.push(line));
            world.step(0.05);
            now += Duration::from_millis(50);
        }
        (log, now - Duration::from_secs(100))
    }

    fn has(log: &[String], text: &str) -> usize {
        log.iter().filter(|l| l.contains(text)).count()
    }

    #[test]
    fn the_titles_driver_goes_from_target_to_target() {
        let world = Fake::new(Map::road(41));
        let (log, took) = run(&world, plan(Where::City(None), true), 200);
        assert!(
            log[0].contains("START at 0.0/0.0/3.0") && log[0].contains("the title's driver"),
            "{log:?}"
        );
        assert_eq!(world.orders.borrow().len(), 8, "2000 m, a target every 250");
        assert_eq!(has(&log, "test drive: target "), 8);
        assert_eq!(
            has(&log, "END, the way ends: the title's driver, 2000 m"),
            1,
            "{log:?}"
        );
        assert!(
            log.last()
                .unwrap()
                .starts_with("test drive: ROUTE 0.0/0.0/3.0+0.0/50.0/3.0+")
        );
        assert!(
            (68..76).contains(&took.as_secs()),
            "20 s of waiting, 50 s of driving: {took:?}"
        );
        assert_eq!(world.goal.get(), None, "the driver is told to stop");
    }

    #[test]
    fn it_begins_only_after_the_player_stood_in_the_world_for_long_enough() {
        let world = Fake::new(Map::road(41));
        let mut course = Course::new(plan(Where::City(None), true));
        let mut lines = 0;
        let mut at = |s: u64, there: bool, x: f32| {
            world.there.set(there);
            world.ped.set([x, 0.0, 3.0]);
            course.tick(Duration::from_secs(s), &world, &mut |_| lines += 1);
            matches!(course.stage, Stage::Waits(_))
        };
        // The world comes, a load moves the player, it goes and comes back: each time anew.
        assert!(
            [
                (0, true, 900.0),
                (15, true, 900.0),
                (19, true, 20.0),
                (38, true, 20.0)
            ]
            .iter()
            .all(|&(s, t, x)| at(s, t, x))
        );
        assert!(
            [(38, false, 20.0), (39, true, 20.0), (58, true, 21.0)]
                .iter()
                .all(|&(s, t, x)| at(s, t, x))
        );
        assert!(!at(59, true, 21.0));
        assert_eq!(lines, 1);
    }

    #[test]
    fn a_driver_that_does_not_drive_is_replaced() {
        let world = Fake::new(Map::road(41));
        world.drives.set(false);
        let (log, _) = run(&world, plan(Where::City(None), true), 200);
        assert_eq!(has(&log, "put back on the road"), 3);
        assert_eq!(has(&log, "the car is moved along the road"), 1, "{log:?}");
        assert_eq!(
            has(&log, "END, the way ends: moved along the road, 2000 m"),
            1,
            "{log:?}"
        );
        assert_eq!(world.car.get().unwrap()[1], 2000.0);
        assert!(!world.held.get(), "let go at the end");
    }

    #[test]
    fn without_a_car_or_a_way_in_the_player_is_moved() {
        let mut shut = Fake::new(Map::road(41));
        shut.lets_in = false;
        let far = Fake::new(Map::road(41));
        far.car.set(None);
        for (world, text) in [
            (&shut, "does not get into the car"),
            (&far, "NO CAR within 60 m"),
        ] {
            let (log, _) = run(world, plan(Where::City(None), true), 200);
            assert_eq!(has(&log, text), 1, "{log:?}");
            assert_eq!(
                has(&log, "END, the way ends: moved along the road, 2000 m"),
                1,
                "{log:?}"
            );
            assert_eq!(world.ped.get(), [0.0, 2000.0, 4.0]);
        }
    }

    #[test]
    fn moving_goes_by_the_clock_and_waits_for_the_ground() {
        let points = vec![[0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [-300.0, 100.0, 30.0]];
        let world = Fake::new(Map::default());
        let (log, took) = run(&world, plan(Where::Points(points.clone()), false), 200);
        assert_eq!(
            has(
                &log,
                "END, the way ends: moved along the road, 400 m in 10 s (40 m/s)"
            ),
            1,
            "{log:?}"
        );
        assert!((29..32).contains(&took.as_secs()), "{took:?}");
        assert!(
            log.last()
                .unwrap()
                .ends_with("ROUTE 0.0/0.0/0.0+0.0/100.0/0.0+-300.0/100.0/30.0")
        );
        // Without ground it waits two seconds, once, and goes on.
        let world = Fake::new(Map::default());
        world.ground.set(false);
        let (log, took) = run(&world, plan(Where::Points(points), false), 200);
        assert_eq!(
            has(&log, "waited for the ground 1 times"),
            2,
            "one target and the end: {log:?}"
        );
        assert!((31..34).contains(&took.as_secs()), "{took:?}");
    }

    #[test]
    fn the_car_is_moved_with_the_player_in_it() {
        let world = Fake::new(Map::default());
        let points = vec![[0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [-300.0, 100.0, 30.0]];
        let mut seated = plan(Where::Points(points), false);
        (seated.seat, seated.stand) = (Seat::Must, Duration::from_secs(5));
        let (log, took) = run(&world, seated, 200);
        assert_eq!(
            has(&log, "START at 0.0/0.0/0.0, 400 m of the way known"),
            1,
            "{log:?}"
        );
        assert_eq!(has(&log, "moved along the road in the car"), 1, "{log:?}");
        assert_eq!(
            has(
                &log,
                "END, the way ends: moved along the road, 400 m in 10 s (40 m/s)"
            ),
            1,
            "{log:?}"
        );
        assert!(
            (35..37).contains(&took.as_secs()),
            "20 s of waiting, 5 of standing, 10 of moving: {took:?}"
        );
        assert!(
            world.seated.get() && !world.held.get(),
            "sits in it, and it is let go"
        );
        assert_eq!(
            (world.car.get(), world.looks.get()),
            (Some([-300.0, 100.0, 31.0]), 1)
        );
        // Round the corner it turns bit by bit, 2 m a step.
        let headings = world.headings.borrow();
        assert!(
            headings.windows(2).all(|w| (w[1] - w[0]).abs() < 0.4),
            "{headings:?}"
        );
        assert!((headings.last().unwrap() - PI / 2.0).abs() < 1e-3);
    }

    #[test]
    fn who_needs_the_car_has_no_drive_without_it() {
        let mut shut = Fake::new(Map::road(41));
        shut.lets_in = false;
        let far = Fake::new(Map::road(41));
        far.car.set(None);
        for (world, text) in [
            (&shut, "NONE: the player does not get into the car"),
            (&far, "NONE: no car within 60 m"),
        ] {
            let mut must = plan(Where::City(None), false);
            must.seat = Seat::Must;
            let mut course = Course::new(must.clone());
            for s in 0..60 {
                course.tick(Duration::from_secs(s), world, &mut |_| {});
            }
            assert!(course.over() && !course.ready());
            assert_eq!(has(&run(world, must, 60).0, text), 1);
        }
        // Who takes one if there is one goes on foot.
        let mut car = plan(Where::City(None), false);
        car.seat = Seat::Car;
        let (log, _) = run(&far, car, 200);
        assert_eq!(has(&log, "moved along the road on foot"), 1, "{log:?}");
        assert_eq!(
            has(&log, "END, the way ends: moved along the road, 2000 m"),
            1,
            "{log:?}"
        );
    }

    #[test]
    fn vehicles_that_are_still_made_are_waited_for() {
        for driver in [false, true] {
            let mut must = plan(Where::City(None), driver);
            must.seat = Seat::Must;
            // Four questions in vain, half a second apart, and the fifth is answered.
            let world = Fake::new(Map::road(41));
            world.unfinished.set(4);
            let (log, _) = run(&world, must.clone(), 200);
            assert_eq!(world.asked.get(), 5, "{log:?}");
            assert_eq!(has(&log, "WAITS: a vehicle near the player"), 1);
            assert_eq!(has(&log, "are finished after 2.0 s"), 1, "{log:?}");
            assert_eq!(has(&log, "START at 0.0/0.0/3.0"), 1, "{log:?}");
            assert!(world.seated.get());
            // One that never is: it goes by what is there then, here by none.
            let world = Fake::new(Map::road(41));
            world.unfinished.set(u32::MAX);
            let (log, _) = run(&world, must, 60);
            assert_eq!(has(&log, "STILL not finished"), 1, "{log:?}");
            assert_eq!(has(&log, "after 20.0 s"), 1, "{log:?}");
            let none = if driver {
                "NO CAR within 60 m"
            } else {
                "NONE: no car within 60 m"
            };
            assert_eq!(has(&log, none), 1, "{log:?}");
        }
        // Who finds all of them finished asks once, at once.
        let world = Fake::new(Map::road(41));
        let (log, _) = run(&world, plan(Where::City(None), true), 200);
        assert_eq!((world.asked.get(), has(&log, "finished")), (1, 0));
    }

    #[test]
    fn a_place_far_off_is_waited_for() {
        let mut map = Map::default();
        for i in 0..20 {
            map.put(i, 5000.0 + 50.0 * i as f32, 900.0);
            if i > 0 {
                map.both(i - 1, i);
            }
        }
        let world = Fake::new(map);
        world.ground.set(false);
        let mut there = plan(Where::City(Some(1.5 * PI)), false);
        (there.start, there.seat) = (Some([5010.0, 890.0, 2.0]), Seat::Must);
        there.stand = Duration::from_secs(4);
        let (mut course, mut log) = (Course::new(there.clone()), Vec::new());
        let mut tick = |s: u64, course: &mut Course| {
            course.tick(Duration::from_secs(s), &world, &mut |line| log.push(line));
        };
        (0..=50).for_each(|s| tick(s, &mut course));
        assert_eq!(
            world.car.get(),
            Some([5010.0, 890.0, 3.0]),
            "held where it was asked for"
        );
        assert!(world.held.get() && !course.ready());
        world.ground.set(true);
        (51..=54).for_each(|s| tick(s, &mut course));
        assert_eq!(
            world.car.get(),
            Some([5000.0, 900.0, 4.0]),
            "on the road beside it"
        );
        assert!(!course.ready());
        tick(55, &mut course);
        assert!(course.ready() && course.slides());
        assert_eq!(has(&log, "START at 5000.0/900.0/3.0"), 1, "{log:?}");
        // A place that never loads is none.
        world.ground.set(false);
        let (log, _) = run(&world, there, 200);
        assert_eq!(
            has(
                &log,
                "NONE: the place at 5010.0/890.0/2.0 was not loaded in time"
            ),
            1,
            "{log:?}"
        );
        assert!(!world.held.get());
    }

    #[test]
    fn who_stays_is_ready_after_the_wait() {
        let world = Fake::new(Map::default());
        let mut course = Course::new(plan(Where::Stay, false));
        for s in 0..20 {
            let now = Duration::from_secs(s);
            course.tick(now, &world, &mut |_| {});
            assert_eq!(
                (course.ready(), course.in_world(now, Duration::from_secs(3))),
                (false, s >= 3)
            );
        }
        course.tick(Duration::from_secs(20), &world, &mut |_| {});
        assert!(course.ready() && course.over() && !world.seated.get());
        assert_eq!(world.ped.get(), [20.0, 0.0, 3.0]);
    }

    #[test]
    fn it_ends_with_its_time_and_without_roads_there_is_none() {
        let world = Fake::new(Map::road(400));
        let mut short = plan(Where::City(None), true);
        short.lasts = Duration::from_secs(30);
        let (log, took) = run(&world, short, 200);
        assert_eq!(has(&log, "END, its time is over"), 1, "{log:?}");
        assert!((49..52).contains(&took.as_secs()), "{took:?}");
        let world = Fake::new(Map::default());
        let (log, _) = run(&world, plan(Where::City(None), true), 200);
        assert_eq!(log.len(), 1);
        assert!(log[0].contains("NONE: the title has no road loaded"));
        assert!(!world.seated.get(), "nothing was touched");
    }

    #[test]
    fn a_way_that_is_not_loaded_yet_is_waited_for_at_its_end() {
        let mut map = Map::road(41);
        map.unloaded.extend(9..41);
        let world = Fake::new(map);
        // Node 8 is 400 m away: one target at 250 m, then the last one once no more comes.
        let (log, took) = run(&world, plan(Where::City(None), true), 200);
        assert_eq!(has(&log, "test drive: target "), 2, "{log:?}");
        assert_eq!(
            has(&log, "END, the way ends: the title's driver, 400 m"),
            1,
            "{log:?}"
        );
        assert!(took >= Duration::from_secs(20) + PATIENCE, "{took:?}");
    }
}
