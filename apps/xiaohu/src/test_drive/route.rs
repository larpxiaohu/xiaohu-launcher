//! Where the test drive goes: along the title's own roads, always the same way.
//!
//! The title keeps its roads as nodes with links to the next ones, loaded piece by piece around
//! the player. [`Walk`] goes from node to node by a fixed rule, so that the same start gives the
//! same way in every run. It never goes round a piece that is not loaded yet: it waits for it,
//! as the way would otherwise hang on how fast the disk was.

use std::collections::HashSet;
use std::f32::consts::{PI, TAU};

pub(super) type Point = [f32; 3];

/// A node's address in the title: its piece of the map (low half), its place in it (high half).
pub(super) type NodeId = u32;

/// The road class of tracks off the road.
const OFF_ROAD: u8 = 5;
/// No road has two neighbouring nodes further apart: what says so is not a node.
const LONGEST_LINK: f32 = 2_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Node {
    pub at: Point,
    /// 0: motorway, up to 5: off the road.
    pub class: u8,
    /// How much traffic the title puts there, 0 to 15: the more, the more of a city.
    pub density: u8,
    pub dead_end: bool,
    pub water: bool,
}

impl Node {
    pub fn drivable(&self) -> bool {
        !self.water && self.class < OFF_ROAD && self.at.iter().all(|v| v.is_finite())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Link {
    pub to: NodeId,
    /// Lanes in the direction of `to`; none: one way, against us.
    pub lanes: u8,
    pub shortcut: bool,
}

/// The title's roads.
pub(super) trait Roads {
    /// None: that piece of the map is not loaded.
    fn node(&self, id: NodeId) -> Option<Node>;
    fn links(&self, id: NodeId) -> Vec<Link>;
    /// The nearest drivable node that is no dead end.
    fn nearest(&self, at: Point, within: f32) -> Option<NodeId>;
}

/// The distance on the map, without the height.
pub(super) fn flat(a: Point, b: Point) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// The title's heading from `a` to `b`: radians, 0 is +y, a quarter turn is -x.
pub(super) fn heading(a: Point, b: Point) -> f32 {
    (a[0] - b[0]).atan2(b[1] - a[1]).rem_euclid(TAU)
}

/// How far two headings are apart, 0 to pi.
fn turn(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(TAU);
    if d > PI { TAU - d } else { d }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Grown {
    /// One point more.
    On,
    /// The next piece of the map is not loaded yet.
    Waits,
    /// There is no way on.
    Ends,
}

/// The way, made a point at a time.
#[derive(Debug)]
pub(super) struct Walk {
    /// The heading the way leans to, if one was asked for.
    compass: Option<f32>,
    points: Vec<Point>,
    /// How far each point is from the first, along the way.
    run: Vec<f32>,
    /// The points' nodes; empty for a way of given points.
    nodes: Vec<NodeId>,
    seen: HashSet<NodeId>,
}

impl Walk {
    pub fn from_node(id: NodeId, at: Point, compass: Option<f32>) -> Self {
        Self {
            compass,
            points: vec![at],
            run: vec![0.0],
            nodes: vec![id],
            seen: HashSet::from([id]),
        }
    }

    pub fn of_points(points: &[Point]) -> Self {
        let mut walk = Self {
            compass: None,
            points: Vec::new(),
            run: Vec::new(),
            nodes: Vec::new(),
            seen: HashSet::new(),
        };
        points.iter().for_each(|&p| walk.push(p));
        walk
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// Metres from the first point to point `i` (to the last for a larger `i`).
    pub fn run(&self, i: usize) -> f32 {
        self.run.get(i).or(self.run.last()).copied().unwrap_or(0.0)
    }

    pub fn last(&self) -> usize {
        self.points.len().saturating_sub(1)
    }

    /// The first point that is `metres` or more from the first one, along the way.
    pub fn at_run(&self, metres: f32) -> usize {
        self.run.partition_point(|&run| run < metres)
    }

    /// The heading at point `i`: to the next point, at the last one from the one before.
    pub fn heading(&self, i: usize) -> f32 {
        let last = self.last();
        if last == 0 {
            return self.compass.unwrap_or(0.0);
        }
        let i = i.min(last - 1);
        heading(self.points[i], self.points[i + 1])
    }

    fn push(&mut self, p: Point) {
        let run = self
            .points
            .last()
            .map_or(0.0, |&last| self.run(self.last()) + flat(last, p));
        self.points.push(p);
        self.run.push(run);
    }

    /// One point more. Points after `kept` may go again when they lead into a dead end. With
    /// `wait` a way into a piece that is not loaded is waited for, without it is not there.
    pub fn grow(&mut self, roads: &impl Roads, kept: usize, wait: bool) -> Grown {
        // What was gone back from: driven after all if there is no other way.
        let mut back = Vec::new();
        let end = 'way: loop {
            let (Some(&here), Some(&at)) = (self.nodes.last(), self.points.last()) else {
                break Grown::Ends;
            };
            // Its links are of its own piece: gone again, they are waited for, not taken as none.
            if wait && roads.node(here).is_none() {
                break Grown::Waits;
            }
            let mut best: Option<(f32, NodeId, Point)> = None;
            for link in roads.links(here) {
                if link.lanes == 0 || link.shortcut || self.seen.contains(&link.to) {
                    continue;
                }
                let Some(node) = roads.node(link.to) else {
                    if wait {
                        break 'way Grown::Waits;
                    }
                    continue;
                };
                if !node.drivable() || flat(at, node.at) > LONGEST_LINK {
                    continue;
                }
                let cost = self.cost(at, &node);
                if best.is_none_or(|(c, id, _)| (cost, link.to) < (c, id)) {
                    best = Some((cost, link.to, node.at));
                }
            }
            if let Some((_, id, p)) = best {
                self.seen.insert(id);
                self.nodes.push(id);
                self.push(p);
                return Grown::On;
            }
            if self.last() <= kept {
                break Grown::Ends;
            }
            // Back to the junction before; the node stays seen, so it is not tried again.
            self.nodes.pop();
            self.points.pop();
            self.run.pop();
            back.push((here, at));
        };
        for (id, p) in back.into_iter().rev() {
            self.nodes.push(id);
            self.push(p);
        }
        end
    }

    /// Straight on first, then busy streets, then new places. In radians, more or less.
    fn cost(&self, at: Point, to: &Node) -> f32 {
        let new = heading(at, to.at);
        let n = self.points.len();
        let old = if n >= 2 {
            Some(heading(self.points[n - 2], at))
        } else {
            self.compass
        };
        let mut cost = old.map_or(0.0, |old| turn(old, new));
        cost += f32::from(15 - to.density.min(15)) * 0.03;
        cost += self.compass.map_or(0.0, |c| 0.4 * turn(c, new));
        if to.dead_end {
            cost += 3.0;
        }
        // Streets driven before are in memory already.
        let far = self.run(self.last()) - 400.0;
        if self
            .points
            .iter()
            .zip(&self.run)
            .any(|(&p, &run)| run < far && flat(p, to.at) < 120.0)
        {
            cost += 1.0;
        }
        cost
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Roads made up for a test.
    #[derive(Default)]
    pub struct Map {
        pub nodes: HashMap<NodeId, Node>,
        pub links: HashMap<NodeId, Vec<Link>>,
        pub unloaded: HashSet<NodeId>,
    }

    impl Map {
        pub fn put(&mut self, id: NodeId, x: f32, y: f32) -> &mut Node {
            self.nodes.entry(id).or_insert(Node {
                at: [x, y, 3.0],
                class: 2,
                density: 8,
                dead_end: false,
                water: false,
            })
        }

        pub fn both(&mut self, a: NodeId, b: NodeId) {
            self.one(a, b, 1);
            self.one(b, a, 1);
        }

        pub fn one(&mut self, a: NodeId, b: NodeId, lanes: u8) {
            self.links.entry(a).or_default().push(Link {
                to: b,
                lanes,
                shortcut: false,
            });
        }

        /// A straight road to the north, a node every 50 m, from (0, 0): ids 0 to `n - 1`.
        pub fn road(n: u32) -> Self {
            let mut map = Self::default();
            for i in 0..n {
                map.put(i, 0.0, 50.0 * i as f32);
                if i > 0 {
                    map.both(i - 1, i);
                }
            }
            map
        }
    }

    impl Roads for Map {
        fn node(&self, id: NodeId) -> Option<Node> {
            self.nodes
                .get(&id)
                .copied()
                .filter(|_| !self.unloaded.contains(&id))
        }

        fn links(&self, id: NodeId) -> Vec<Link> {
            self.links.get(&id).cloned().unwrap_or_default()
        }

        fn nearest(&self, at: Point, within: f32) -> Option<NodeId> {
            let far = |id: &NodeId| self.node(*id).map(|n| flat(n.at, at));
            let mut near: Vec<_> = self
                .nodes
                .keys()
                .filter_map(|id| Some((far(id)?, *id)))
                .filter(|f| f.0 <= within)
                .collect();
            near.sort_by(|a, b| a.partial_cmp(b).unwrap());
            near.first().map(|f| f.1)
        }
    }

    fn start(map: &Map, id: NodeId, compass: Option<f32>) -> Walk {
        Walk::from_node(id, map.nodes[&id].at, compass)
    }

    fn all(walk: &mut Walk, map: &Map) -> Grown {
        loop {
            match walk.grow(map, 0, true) {
                Grown::On => {}
                end => return end,
            }
        }
    }

    #[test]
    fn headings_are_the_titles() {
        let o = [0.0, 0.0, 0.0];
        for (to, want) in [
            ([0.0, 1.0, 0.0], 0.0),
            ([-1.0, 0.0, 0.0], PI / 2.0),
            ([0.0, -1.0, 0.0], PI),
            ([1.0, 0.0, 0.0], 1.5 * PI),
        ] {
            assert!((heading(o, to) - want).abs() < 1e-5, "{to:?}");
        }
        assert!((turn(0.1, TAU - 0.1) - 0.2).abs() < 1e-5);
    }

    #[test]
    fn straight_on_at_a_crossing_and_never_back() {
        let mut map = Map::road(6);
        map.put(20, -50.0, 100.0);
        map.put(21, 50.0, 100.0);
        map.both(2, 20);
        map.both(2, 21);
        let mut walk = start(&map, 0, None);
        assert_eq!(all(&mut walk, &map), Grown::Ends);
        // Each arm ends blind, so all are tried, and the last one stays.
        assert_eq!((&walk.nodes[..3], walk.nodes.len()), (&[0, 1, 2][..], 4));
        assert!(walk.nodes[3] == 20 || walk.nodes[3] == 21);
        let mut walk = start(&map, 0, None);
        for kept in 0..5 {
            assert_eq!(walk.grow(&map, kept, true), Grown::On);
        }
        assert_eq!(walk.nodes, [0, 1, 2, 3, 4, 5]);
        assert_eq!((walk.run(5), walk.last()), (250.0, 5));
        assert_eq!(walk.grow(&map, 5, true), Grown::Ends);
        assert_eq!(walk.points().len(), 6);
    }

    #[test]
    fn a_dead_end_is_gone_back_from_to_the_last_junction() {
        // North from 2 it is 100 m to a wall, east the road goes on for good.
        let mut map = Map::road(5);
        for i in 0..40 {
            map.put(100 + i, 50.0 + 50.0 * i as f32, 100.0);
            if i > 0 {
                map.both(99 + i, 100 + i);
            }
        }
        map.both(2, 100);
        let mut walk = start(&map, 0, None);
        for _ in 0..6 {
            assert_eq!(walk.grow(&map, 0, true), Grown::On);
        }
        assert_eq!(walk.nodes, [0, 1, 2, 100, 101]);
        assert_eq!(walk.run(walk.last()), 200.0);
    }

    #[test]
    fn what_is_not_loaded_is_waited_for_and_gives_the_same_way() {
        let mut map = Map::road(10);
        map.unloaded.extend(4..10);
        let mut walk = start(&map, 0, None);
        assert_eq!(all(&mut walk, &map), Grown::Waits);
        assert_eq!(walk.nodes, [0, 1, 2, 3]);
        map.unloaded.clear();
        for _ in 0..3 {
            assert_eq!(walk.grow(&map, 3, true), Grown::On);
        }
        assert_eq!(walk.nodes, [0, 1, 2, 3, 4, 5, 6]);
        map.unloaded.insert(7);
        assert_eq!(walk.grow(&map, 6, false), Grown::Ends);
        // The last node itself went again: no dead end, the way back is not taken.
        map.unloaded.insert(6);
        assert_eq!(walk.grow(&map, 0, true), Grown::Waits);
        assert_eq!(walk.nodes.len(), 7);
        assert_eq!(
            (
                walk.at_run(0.0),
                walk.at_run(100.0),
                walk.at_run(101.0),
                walk.at_run(9e9)
            ),
            (0, 2, 3, 7)
        );
    }

    #[test]
    fn one_way_streets_water_and_tracks_are_left_out() {
        let mut map = Map::road(2);
        map.put(10, 0.0, 100.0);
        map.one(1, 10, 0);
        map.put(11, 10.0, 100.0).water = true;
        map.one(1, 11, 1);
        map.put(12, 20.0, 100.0).class = OFF_ROAD;
        map.one(1, 12, 1);
        map.put(13, 100.0, 50.0);
        map.one(1, 13, 1);
        let mut walk = start(&map, 0, None);
        walk.grow(&map, 0, true);
        assert_eq!(walk.grow(&map, 1, true), Grown::On);
        assert_eq!(walk.nodes, [0, 1, 13]);
    }

    #[test]
    fn a_compass_and_traffic_choose_between_equal_turns() {
        let fork = |west: u8, east: u8, compass| {
            let mut map = Map::road(2);
            map.put(10, -50.0, 50.0).density = west;
            map.put(11, 50.0, 50.0).density = east;
            map.both(1, 10);
            map.both(1, 11);
            let mut walk = start(&map, 0, compass);
            walk.grow(&map, 0, true);
            walk.grow(&map, 1, true);
            walk.nodes[2]
        };
        assert_eq!(fork(3, 12, None), 11);
        assert_eq!(fork(12, 3, None), 10);
        assert_eq!(fork(8, 8, Some(PI / 2.0)), 10);
        assert_eq!(fork(8, 8, Some(1.5 * PI)), 11);
    }

    #[test]
    fn given_points_are_the_way_as_they_are() {
        let mut walk = Walk::of_points(&[[0.0, 0.0, 1.0], [30.0, 40.0, 1.0], [30.0, 140.0, 1.0]]);
        assert_eq!(
            (walk.run(0), walk.run(1), walk.run(2), walk.run(9)),
            (0.0, 50.0, 150.0, 150.0)
        );
        assert_eq!(walk.heading(1), 0.0);
        assert_eq!(walk.heading(2), 0.0);
        assert_eq!(walk.grow(&Map::default(), 0, true), Grown::Ends);
        assert_eq!(walk.points().len(), 3);
    }
}
