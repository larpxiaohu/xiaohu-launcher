use super::*;

#[test]
fn the_switch_decides_and_without_it_the_split_stays_off_until_the_flip() {
    for by_itself in [false, true] {
        for value in [" 1 ", "on", "true", "yes"] {
            assert_eq!(choice(Some(OsStr::new(value)), by_itself), Choice::On, "{value:?}");
        }
        for value in ["0 ", "off", "false", "no"] {
            assert_eq!(choice(Some(OsStr::new(value)), by_itself), Choice::Off, "{value:?}");
        }
        assert_eq!(choice(Some(OsStr::new("auto")), by_itself), Choice::Rule);
    }
    for value in [None, Some(""), Some("2")] {
        assert_eq!(choice(value.map(OsStr::new), false), Choice::Off, "{value:?}");
        assert_eq!(choice(value.map(OsStr::new), true), Choice::Rule, "{value:?}");
    }
}

#[test]
fn a_cap_counts_waiting_and_not_the_time_the_pc_slept() {
    use std::time::{Duration, Instant};
    let start = Instant::now();

    // Nobody signals: twenty naps of 250 ms, then the cap.
    let mut patience = Patience::default();
    let mut now = start;
    let mut naps = 0;
    while let Some(nap) = patience.nap(now, ORDER_WAIT_CAP) {
        assert_eq!(nap, NAP);
        naps += 1;
        now += nap;
    }
    assert_eq!(naps, 20);
    assert_eq!(patience.started, Some(start));

    // Eight hours asleep in the middle of a nap cost half a second of the cap.
    let mut patience = Patience::default();
    assert!(patience.nap(start, ORDER_WAIT_CAP).is_some());
    let woken = start + Duration::from_secs(8 * 3600);
    assert!(patience.nap(woken, ORDER_WAIT_CAP).is_some());
    assert_eq!(patience.spent, NAP_COUNTED);

    // Early wakes count what they took, and the last nap ends at the cap.
    let mut patience = Patience::default();
    let cap = Duration::from_millis(100);
    assert_eq!(patience.nap(start, cap), Some(cap));
    let early = start + Duration::from_millis(30);
    assert_eq!(patience.nap(early, cap), Some(Duration::from_millis(70)));
    assert_eq!(patience.nap(early + Duration::from_millis(70), cap), None);
}

#[test]
fn whichever_part_is_late_the_others_keep_the_titles_order() {
    use Part::*;
    use std::time::Duration;
    let _serial = LIGHT_TEST.lock().unwrap();
    let caps = WAITS.caps.load(Ordering::Relaxed);
    // Every order in which four workers can get going.
    for code in 0..256usize {
        let rank = [code & 3, (code >> 2) & 3, (code >> 4) & 3, code >> 6];
        if (0..4).any(|i| (0..i).any(|j| rank[i] == rank[j])) {
            continue;
        }
        // The queue has handed out A1, as it does before any later part.
        reset_frame(
            Frame {
                a1_claimed: true,
                ..Frame::default()
            },
            false,
        );
        let mut threads = Vec::new();
        for (part, rank) in [A1, A2, B, C].into_iter().zip(rank) {
            threads.push(std::thread::spawn(move || {
                let _sync = A1Sync::set(true);
                let active = light_part(part);
                let work = || std::thread::sleep(Duration::from_millis(2));
                std::thread::sleep(Duration::from_millis(3 * rank as u64));
                let _exit = active.enter();
                match part {
                    A1 => {
                        active.rt_complete(1);
                        work();
                        active.publish(|f| f.dil = Some(1));
                        work();
                    }
                    A2 => {
                        assert_eq!(ACTIVE.get().dil, Some(1), "A2 before A1's predicate");
                        work();
                        active.publish(|f| f.shadow_lights_set = true);
                        active.rt_complete(4);
                        work();
                        active.publish(|f| f.past_46 = true);
                        work();
                    }
                    B => {
                        let s = state();
                        assert!(s.frame.rt4_ready && s.frame.past_46, "B before A2's targets");
                    }
                    _ => {
                        assert!(state().frame.a1_done, "C beside A1");
                        active.wait(Gate::ShadowMask, |f| f.shadow_lights_set || f.a2_done);
                        assert!(state().frame.shadow_lights_set, "C before A2's lights");
                    }
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }
    assert_eq!(WAITS.caps.load(Ordering::Relaxed), caps, "no part gave up");
    reset_frame(Frame::default(), false);
}

#[test]
fn a_changed_phase_release_is_seen_before_anything_is_written() {
    let retail = patches::FREE_PHASE_CODE;
    assert!(patches::free_phase_matches(|_, len| &retail[..len]));
    // As the loader leaves it: its own call in place of the thread block's load.
    let mut loaded = retail;
    loaded[7..].copy_from_slice(&[0xE8, 0x12, 0x34, 0x56, 0x02, 0x0F, 0x1F, 0x40, 0x00]);
    assert!(patches::free_phase_matches(|_, len| &loaded[..len]));
    loaded[15] = 0x90;
    assert!(!patches::free_phase_matches(|_, len| &loaded[..len]));
    // As after a detour: a jump in place of the first instructions.
    let mut detoured = retail;
    detoured[0] = 0xE9;
    assert!(!patches::free_phase_matches(|_, len| &detoured[..len]));
}

#[test]
fn split_recording_stays_off_by_itself_on_machines_unlike_the_measured_one() {
    use xiaohu_hle::modules::placement::{FastL3Domain, fast_l3_domain};

    let measured = Machine {
        workers: 8,
        async_compute: false,
        fast_l3: Some(FastL3Domain { cores: 8, threads: 16 }),
        workers_on_slow_cores: false,
    };
    assert_eq!(unsuited(measured), None);
    assert_eq!(
        unsuited(Machine {
            fast_l3: Some(FastL3Domain { cores: 16, threads: 32 }),
            ..measured
        }),
        None
    );
    for (what, m) in [
        ("5 threads", Machine { workers: 5, ..measured }),
        ("7 threads", Machine { workers: 7, ..measured }),
        ("async compute", Machine { async_compute: true, ..measured }),
        ("workers on slow cores", Machine { workers_on_slow_cores: true, ..measured }),
        ("4 cores", Machine { fast_l3: Some(FastL3Domain { cores: 4, threads: 8 }), ..measured }),
        ("6 cores", Machine { fast_l3: Some(FastL3Domain { cores: 6, threads: 12 }), ..measured }),
        (
            "8 cores with one thread each",
            Machine { fast_l3: Some(FastL3Domain { cores: 8, threads: 8 }), ..measured },
        ),
        ("unknown", Machine { fast_l3: None, ..measured }),
    ] {
        assert!(unsuited(m).is_some(), "{what}");
    }

    // Pure end-to-end topology rule checks across real processor layouts and masks.
    let smt_cores = |n: usize, class: u8, start_lp: usize| -> Vec<(u8, u64)> {
        (0..n).map(|i| (class, 3u64 << (start_lp + 2 * i))).collect()
    };
    let single_cores = |n: usize, class: u8, start_lp: usize| -> Vec<(u8, u64)> {
        (0..n).map(|i| (class, 1u64 << (start_lp + i))).collect()
    };
    let eval = |cores: &[(u8, u64)],
                caches: &[(u64, u64)],
                system: u64,
                allowed: u64,
                bound: Option<u64>,
                workers_on_slow_cores: bool| {
        let domain = fast_l3_domain(cores, caches, system, allowed, bound);
        let on = unsuited(Machine {
            workers: 8,
            async_compute: false,
            fast_l3: domain,
            workers_on_slow_cores,
        })
        .is_none();
        (domain, on)
    };

    // 1. 9800X3D: 8C/16T, single 96 MiB L3 -> ON.
    let c_9800x3d = smt_cores(8, 0, 0);
    let l3_9800x3d = [(96u64 << 20, 0xFFFF)];
    assert_eq!(
        eval(&c_9800x3d, &l3_9800x3d, 0xFFFF, 0xFFFF, None, false),
        (Some(FastL3Domain { cores: 8, threads: 16 }), true)
    );

    // 2. 8 threads masked out of 16 (on 9800X3D): both 1-thread/core (0x5555) and 4-core (0x00FF) -> OFF.
    assert_eq!(
        eval(&c_9800x3d, &l3_9800x3d, 0xFFFF, 0x5555, None, false),
        (Some(FastL3Domain { cores: 8, threads: 8 }), false)
    );
    assert_eq!(
        eval(&c_9800x3d, &l3_9800x3d, 0xFFFF, 0x00FF, None, false),
        (Some(FastL3Domain { cores: 4, threads: 8 }), false)
    );

    // 3. 7950X3D: 8C/16T (96 MiB L3) + 8C/16T (32 MiB L3).
    let c_7950x3d = smt_cores(16, 0, 0);
    let l3_7950x3d = [(96u64 << 20, 0x0000_FFFF), (32u64 << 20, 0xFFFF_0000)];
    // Without mask (Mode::Fast pins CCD0) -> ON.
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0xFFFF_FFFF, Some(0x0000_FFFF), false),
        (Some(FastL3Domain { cores: 8, threads: 16 }), true)
    );
    // Masked to CCD0 (8C/16T) -> ON.
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0x0000_FFFF, None, false),
        (Some(FastL3Domain { cores: 8, threads: 16 }), true)
    );
    // Masked to CCD1 (8C/16T in one 32 MiB L3) -> ON.
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0xFFFF_0000, None, false),
        (Some(FastL3Domain { cores: 8, threads: 16 }), true)
    );
    // Masked 4C/8T on CCD0 + 4C/8T on CCD1 (16 threads split across 2 L3s) -> OFF.
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0x00FF_00FF, Some(0x0000_00FF), false),
        (Some(FastL3Domain { cores: 4, threads: 8 }), false)
    );
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0x00FF_00FF, None, false),
        (Some(FastL3Domain { cores: 4, threads: 8 }), false)
    );
    // Masked 6C/12T on CCD0 -> OFF.
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0x0000_0FFF, None, false),
        (Some(FastL3Domain { cores: 6, threads: 12 }), false)
    );
    // Masked 8 single-SMT threads on CCD0 -> OFF.
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0x0000_5555, None, false),
        (Some(FastL3Domain { cores: 8, threads: 8 }), false)
    );
    // Masked 4C on CCD0 + 8C on CCD1 while Mode::Fast binds CCD0 -> OFF.
    assert_eq!(
        eval(&c_7950x3d, &l3_7950x3d, 0xFFFF_FFFF, 0xFFFF_00FF, Some(0x0000_00FF), false),
        (Some(FastL3Domain { cores: 4, threads: 8 }), false)
    );
    // 7950X3D with SMT off (8C/8T + 8C/8T = 16T across 2 CCDs) -> OFF.
    let c_7950x3d_nosmt = single_cores(16, 0, 0);
    let l3_7950x3d_nosmt = [(96u64 << 20, 0x00FF), (32u64 << 20, 0xFF00)];
    assert_eq!(
        eval(&c_7950x3d_nosmt, &l3_7950x3d_nosmt, 0xFFFF, 0xFFFF, Some(0x00FF), false),
        (Some(FastL3Domain { cores: 8, threads: 8 }), false)
    );

    // 4. 7900X: 6C/12T (32 MiB L3) + 6C/12T (32 MiB L3) -> max 6C/12T in one L3 -> OFF.
    let c_7900x = smt_cores(12, 0, 0);
    let l3_7900x = [(32u64 << 20, 0x0000_0FFF), (32u64 << 20, 0x00FF_F000)];
    assert_eq!(
        eval(&c_7900x, &l3_7900x, 0x00FF_FFFF, 0x00FF_FFFF, None, false),
        (Some(FastL3Domain { cores: 6, threads: 12 }), false)
    );

    // 5. 14900K: 8P/16T + 16E/16T, single 36 MiB L3.
    let mut c_14900k = smt_cores(8, 1, 0);
    c_14900k.extend(single_cores(16, 0, 16));
    let l3_14900k = [(36u64 << 20, 0xFFFF_FFFF)];
    // Default Mode::Fast (pinned to P-cores) -> ON.
    assert_eq!(
        eval(&c_14900k, &l3_14900k, 0xFFFF_FFFF, 0xFFFF_FFFF, Some(0x0000_FFFF), false),
        (Some(FastL3Domain { cores: 8, threads: 16 }), true)
    );
    // Opt-in Mode::Hybrid Legacy (recording workers remapped to E-cores) -> OFF.
    assert_eq!(
        eval(&c_14900k, &l3_14900k, 0xFFFF_FFFF, 0xFFFF_FFFF, None, true),
        (Some(FastL3Domain { cores: 8, threads: 16 }), false)
    );
    // Masked to 8 single-SMT P-core threads -> OFF.
    assert_eq!(
        eval(&c_14900k, &l3_14900k, 0xFFFF_FFFF, 0x0000_5555, None, false),
        (Some(FastL3Domain { cores: 8, threads: 8 }), false)
    );
    // Masked to E-cores only -> 0 fast cores -> OFF.
    assert_eq!(
        eval(&c_14900k, &l3_14900k, 0xFFFF_FFFF, 0xFFFF_0000, None, false),
        (Some(FastL3Domain { cores: 0, threads: 0 }), false)
    );

    // 6. 12600K: 6P/12T + 4E/4T, single 20 MiB L3 -> 6 fast cores -> OFF.
    let mut c_12600k = smt_cores(6, 1, 0);
    c_12600k.extend(single_cores(4, 0, 12));
    let l3_12600k = [(20u64 << 20, 0xFFFF)];
    assert_eq!(
        eval(&c_12600k, &l3_12600k, 0xFFFF, 0xFFFF, Some(0x0FFF), false),
        (Some(FastL3Domain { cores: 6, threads: 12 }), false)
    );

    // 7. 5600X: 6C/12T, single 32 MiB L3 -> 6 fast cores -> OFF.
    let c_5600x = smt_cores(6, 0, 0);
    let l3_5600x = [(32u64 << 20, 0x0FFF)];
    assert_eq!(
        eval(&c_5600x, &l3_5600x, 0x0FFF, 0x0FFF, None, false),
        (Some(FastL3Domain { cores: 6, threads: 12 }), false)
    );

    // 8. Unsure / incomplete topology always returns None and stays OFF.
    // Missing L3 data:
    assert_eq!(eval(&c_9800x3d, &[], 0xFFFF, 0xFFFF, None, false), (None, false));
    // L3 does not cover all fast cores:
    assert_eq!(
        eval(&c_9800x3d, &[(96u64 << 20, 0x0FFF)], 0xFFFF, 0xFFFF, None, false),
        (None, false)
    );
    // Overlapping distinct L3 domains:
    assert_eq!(
        eval(&c_9800x3d, &[(32u64 << 20, 0x0FFF), (32u64 << 20, 0xFFF0)], 0xFFFF, 0xFFFF, None, false),
        (None, false)
    );
    // Zero-size L3 record:
    assert_eq!(eval(&c_9800x3d, &[(0, 0xFFFF)], 0xFFFF, 0xFFFF, None, false), (None, false));
    // Core list does not cover system mask (e.g., partial/multi-group):
    assert_eq!(eval(&c_9800x3d, &l3_9800x3d, 0xFFFF_FFFF, 0xFFFF, None, false), (None, false));
    // Zero or out-of-range allowed mask:
    assert_eq!(eval(&c_9800x3d, &l3_9800x3d, 0xFFFF, 0, None, false), (None, false));
    assert_eq!(eval(&c_9800x3d, &l3_9800x3d, 0xFFFF, 0x1_FFFF, None, false), (None, false));
    // Duplicate identical L3 entries are accepted cleanly:
    assert_eq!(
        eval(&c_9800x3d, &[(96u64 << 20, 0xFFFF), (96u64 << 20, 0xFFFF)], 0xFFFF, 0xFFFF, None, false),
        (Some(FastL3Domain { cores: 8, threads: 16 }), true)
    );
}

#[test]
fn scheduler_requires_both_retail_hash_and_runner() {
    let hash = xiaohu_game::KNOWN_BUILDS[0].blake3;
    let run = xiaohu_game::hooks::hooks(hash)
        .unwrap()
        .subrender
        .unwrap()
        .run_phases;
    assert!(supported(hash, run));
    assert!(!supported(&format!("0{}", &hash[1..]), run));
    assert!(!supported(hash, run + 1));
}

#[test]
fn ema_seeds_once_and_bounds_outliers_before_averaging() {
    assert_eq!(ema(0, 8_000), 8_000);
    assert_eq!(ema(8_000, 4_000), 7_500);
    assert_eq!(ema(2_000, u128::MAX), 8_000);
}

const HEALTHY: Headroom = Headroom {
    page_count: 128,
    unreserved: 100,
};

#[test]
fn five_worker_pressure_windows() {
    for (unreserved, expected) in [(4, 0), (5, 16), (6, 60)] {
        assert_eq!(Headroom { unreserved, ..HEALTHY }.lookahead(5), expected);
    }
}

fn jobs(weights: &[u32]) -> Vec<Job> {
    weights
        .iter()
        .enumerate()
        .map(|(i, &us)| Job {
            task: i + 1,
            us,
            part: Part::Whole,
            reserved_left: 1,
            go_flag: false,
            ready: true,
        })
        .collect()
}

fn order(jobs: &[Job]) -> Vec<usize> {
    jobs.iter().map(|j| j.task).collect()
}

#[test]
fn wave_hoists_only_ready_heavy_jobs_with_stable_ties_and_two_fifo_workers() {
    let mut batch = jobs(&[1, 1199, 8000, 1200, 7000, 9000, 7000, 6000, 4000, 10_000]);
    batch[2].ready = false;
    batch[8].task = 0;
    let mut hoisted = [0usize; MAX_HOISTED];
    assert_eq!(prioritize(&mut batch, 4, CAP, &[], &mut hoisted).added, 4);
    assert_eq!(order(&batch), [6, 5, 7, 8, 1, 2, 3, 4, 0, 10]);
    let mut small = jobs(&[100, 1199, 1200]);
    assert_eq!(prioritize(&mut small, 6, CAP, &[], &mut hoisted).added, 1);
    assert_eq!(order(&small), [3, 1, 2]);
}

#[test]
fn late_pop_rotates_to_first_ready_heavy_without_crossing_sentinel() {
    let mut batch = jobs(&[100, 9000, 2999, 1000, 6000]);
    batch[1].ready = false;
    batch[3].task = 0;
    assert!(pick(&mut batch, CAP).is_none());
    batch[1].ready = true;
    assert!(pick(&mut batch, CAP).is_some());
    assert_eq!(order(&batch), [2, 1, 3, 0, 5]);
    assert!(pick(&mut batch, CAP).is_none());
}

const BASE: usize = 0x1400_0000;
fn phase(addr: usize) -> Phase {
    match addr {
        11 => Phase {
            dep: 99,
            entry: BASE + 0x1258ad0,
            id: 11,
            object: 123,
            arg: 456,
        },
        1 => Phase {
            dep: 0,
            entry: BASE + 0x15b4aa0,
            id: 1,
            object: 789,
            arg: 42,
        },
        _ => Phase::default(),
    }
}

#[test]
fn splits_wrap_and_keep_submission_order_arguments_and_single_dependency_owner() {
    let mut entries = [0; CAP];
    entries[126..].copy_from_slice(&[50, 1]);
    entries[..2].copy_from_slice(&[11, 51]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 125,
        count: 4,
        write: 1,
    };
    let mut extra = Default::default();
    let frame = ring.split(BASE, &mut extra, phase, |_| true);
    assert_eq!((frame.lighting, frame.water), (1, 11));
    assert!(!frame.water_ready);
    assert_eq!((ring.count, ring.write), (8, 5));
    assert_eq!(&ring.entries[126..], &[50, 1]);
    let [a2, b, c, w] = extra.each_ref().map(|e| std::ptr::from_ref(e) as usize);
    assert_eq!(&ring.entries[..6], &[a2, b, c, 11, w, 51]);
    for (i, e) in extra.iter().enumerate() {
        let p = e.phase;
        assert_eq!(p.dep, 0);
        assert_ne!(p.entry, 0);
        assert_eq!(
            (p.id, p.object, p.arg),
            if i == 3 { (11, 123, 456) } else { (1, 789, 42) }
        );
    }
}

#[test]
fn split_rejects_bad_rings_serial_flags_wrong_entries_and_dependent_lighting() {
    for (count, write, base, parallel, dep) in [
        (121, 121, BASE, true, 0),
        (4, 6, BASE, true, 0),
        (4, 4, BASE, false, 0),
        (4, 4, BASE + 1, true, 0),
        (4, 4, BASE, true, 9),
    ] {
        let mut entries = [0; CAP];
        entries[1..5].copy_from_slice(&[50, 1, 51, 52]);
        let before = entries;
        let mut ring = Ring {
            entries: &mut entries,
            read: 0,
            count,
            write,
        };
        let frame = ring.split(
            base,
            &mut Default::default(),
            |addr| Phase { dep, ..phase(addr) },
            |_| parallel,
        );
        assert_eq!(frame.lighting, 0);
        assert_eq!((ring.count, ring.write), (count, write));
        assert_eq!(entries, before);
    }
}

#[test]
fn split_jobs_require_their_inputs_before_hoisting() {
    let _sync = A1Sync::set(false);
    let mut s = State::default();
    s.frame.extra = [2, 3, 4, 12];
    let ready = |s: &State, dependency| {
        [2, 4, 3, 12].map(|task| {
            s.job(
                task,
                task,
                phase(task),
                BASE,
                TaskBudget {
                    reserved_left: 1,
                    go_flag: false,
                },
                dependency,
            )
            .ready
        })
    };
    // A2, C, B, WaterB
    assert_eq!(ready(&s, true), [false; 4]);
    s.frame.dil = Some(0);
    s.frame.rt4_ready = true;
    assert_eq!(ready(&s, true), [false; 4]);
    s.frame.dil = None;
    s.frame.rt1_ready = true;
    s.frame.past_46 = true;
    assert_eq!(ready(&s, true), [false, true, true, false]);
    s.frame.dil = Some(0);
    s.frame.rt4_ready = false;
    s.frame.water_ready = true;
    assert_eq!(ready(&s, true), [true, true, false, true]);
    s.frame.rt1_ready = false;
    s.frame.dil = None;
    s.frame.a1_done = true;
    s.frame.a2_done = true;
    assert_eq!(ready(&s, true), [true; 4]);
    assert_eq!(ready(&s, false), [false; 4]);
}

#[test]
fn live_estimates_keep_head_before_tail_and_respect_ready_gates() {
    let mut state = State::default();
    state.frame.lighting = 1;
    state.frame.water = 11;
    state.frame.extra = [2, 3, 4, 12];
    let mut entries = [0; CAP];
    entries[127] = 1;
    entries[..5].copy_from_slice(&[2, 3, 4, 11, 12]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 126,
        count: 6,
        write: 4,
    };
    let job = |s: &State, task| {
        s.job(
            task,
            task,
            phase(task),
            BASE,
            TaskBudget {
                reserved_left: 1,
                go_flag: false,
            },
            task != 11,
        )
    };
    let wave = |r: &Ring<'_>| {
        (0..r.count)
            .map(|i| r.entries[r.slot(i)])
            .collect::<Vec<_>>()
    };
    // Neither A2/B/C nor waiting WaterB can hoist ahead of their heads.
    state.reorder(&mut ring, 8, true, HEALTHY, job);
    assert_eq!(wave(&ring), [1, 2, 3, 4, 11, 12]);

    let a1 = estimate(Part::A1, phase(1), BASE).slot;
    let water_b = estimate(Part::WaterB, phase(12), BASE).slot;
    state.timings[a1] = ema(0, 12_000);
    state.timings[water_b] = ema(0, 20_000);
    state.frame.water_ready = true;
    // Even with water_ready=true and higher EMA on WaterB, WaterB stays behind WaterA.
    state.reorder(&mut ring, 8, true, HEALTHY, job);
    assert_eq!(wave(&ring), [1, 2, 3, 4, 11, 12]);
    assert_eq!((ring.read, ring.write, ring.count), (126, 4, 6));
}

#[test]
fn late_pop_reserves_two_workers_and_never_looks_past_the_wave() {
    let mut state = State::default();
    let mut entries = [0; CAP];
    entries[1..5].copy_from_slice(&[1, 2, 0, 3]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 4,
        write: 4,
    };
    let job = |_: &State, task| {
        assert_ne!(task, 3, "read beyond the sentinel");
        Job {
            task,
            us: if task == 1 { 50 } else { 4000 },
            part: Part::Whole,
            reserved_left: 1,
            go_flag: false,
            ready: true,
        }
    };
    for _ in 0..6 {
        assert!(!state.reorder(&mut ring, 6, false, HEALTHY, job).0);
    }
    state.promoted = 4;
    assert!(!state.reorder(&mut ring, 6, false, HEALTHY, job).0);
    state.promoted = 3;
    assert!(state.reorder(&mut ring, 6, false, HEALTHY, job).0);
    assert_eq!(&ring.entries[1..5], &[2, 1, 0, 3]);
    assert_eq!(state.promoted, 4);
}

#[test]
fn split_only_changes_the_matching_instance_and_fits_the_last_slot() {
    let mut entries = [0; CAP];
    entries[1..5].copy_from_slice(&[50, 1, 11, 51]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 120,
        write: 120,
    };
    let mut extra = Default::default();
    let frame = ring.split(
        BASE,
        &mut extra,
        |addr| Phase {
            dep: 0,
            ..phase(addr)
        },
        |_| true,
    );
    assert_eq!(frame.part(1), Part::Whole);
    assert_eq!(frame.part(11), Part::WaterA);
    assert_eq!(frame.part(ring.entries[4]), Part::WaterB);
    assert_eq!(frame.part(51), Part::Whole);
    assert!(frame.water_ready);
    assert_eq!((ring.count, ring.write), (121, 121));
    assert_eq!(ring.entries[5], 51);
}

fn pop_head(ring: &mut Ring<'_>) -> usize {
    let task = ring.entries[ring.slot(0)];
    ring.read = (ring.read + 1) % CAP;
    ring.count -= 1;
    task
}

#[test]
fn batch_hoist_tracks_promoted_and_preserves_two_fifo_workers_across_late_pops() {
    let mut state = State::default();
    let mut entries = [0; CAP];
    // 1..4 light, 5..10 heavy (5ms), 11..14 light, 15..16 late-heavy (4ms)
    let wave: [usize; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    entries[1..17].copy_from_slice(&wave);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 16,
        write: 16,
    };
    let job = |_: &State, task| Job {
        task,
        us: match task {
            5..=10 => 5_000,
            15..=16 => 4_000,
            _ => 50,
        },
        part: Part::Whole,
        reserved_left: 2,
        go_flag: false,
        ready: true,
    };

    assert!(!state.reorder(&mut ring, 8, true, HEALTHY, job).0);
    assert_eq!(state.hoisted_len, 6);
    assert_eq!(state.promoted, 0);

    // Pops 1..6: the 6 batch-hoisted heavy tasks claim PROMOTED TLS and raise in-flight to 6.
    let mut gen_id = 0;
    for _ in 0..6 {
        let (promoted, g) = state.reorder(&mut ring, 8, false, HEALTHY, job);
        assert!(promoted);
        gen_id = g;
        pop_head(&mut ring);
    }
    assert_eq!(state.hoisted_len, 0);
    assert_eq!(state.promoted, 6);

    // Pops 7..10: the 2 FIFO workers take light tasks 1..=4 without stealing late-heavy 15..=16.
    for expected in 1..=4 {
        let (promoted, _) = state.reorder(&mut ring, 8, false, HEALTHY, job);
        assert!(!promoted);
        assert_eq!(pop_head(&mut ring), expected);
    }
    assert_eq!(state.promoted, 6);

    // Completing one reserved task frees a worker slot so one late-heavy task can hoist.
    state.finish_promoted(true, gen_id);
    assert_eq!(state.promoted, 5);
    let (promoted, old_gen) = state.reorder(&mut ring, 8, false, HEALTHY, job);
    assert!(promoted);
    assert_eq!(pop_head(&mut ring), 15);
    assert_eq!(state.promoted, 6);

    // Next FIFO pop is blocked again (6 == workers - 2).
    assert!(!state.reorder(&mut ring, 8, false, HEALTHY, job).0);

    // Frame reset bumps generation so stale worker completion cannot corrupt the next frame.
    state.reset_frame(Frame::default());
    assert_eq!((state.promoted, state.pops, state.hoisted_len), (0, 0, 0));
    state.promoted = 2;
    state.finish_promoted(true, old_gen);
    assert_eq!(state.promoted, 2);
}

#[test]
fn second_batch_caps_hoists_by_in_flight_promoted_workers() {
    // Two promotions already in flight leave one slot at W5, four at W8.
    check_batch_cap(5, 1);
    check_batch_cap(8, 4);
}

fn check_batch_cap(workers: usize, expected: usize) {
    let mut state = State::default();
    state.promoted = 2;
    let mut entries = [0; CAP];
    entries[1..9].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 8,
        write: 8,
    };
    let job = |_: &State, task| Job {
        task,
        us: if task >= 3 { 4_000 } else { 50 },
        part: Part::Whole,
        reserved_left: 1,
        go_flag: false,
        ready: true,
    };
    state.reorder(&mut ring, workers, true, HEALTHY, job);
    assert_eq!(state.hoisted_len, expected);
}

#[test]
fn split_tails_preserve_head_order_and_b_blocks_until_past_46() {
    check_split_order(5);
    check_split_order(8);
}

fn check_split_order(workers: usize) {
    let mut state = State::default();
    state.frame.lighting = 10;
    state.frame.extra = [11, 12, 13, 21];
    state.frame.water = 20;
    state.frame.water_ready = true;
    let mut entries = [0; CAP];
    entries[1..9].copy_from_slice(&[50, 51, 10, 11, 12, 13, 20, 21]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 8,
        write: 8,
    };
    let job = |s: &State, task| {
        s.job(
            task,
            task,
            phase(task),
            BASE,
            TaskBudget {
                reserved_left: 2,
                go_flag: false,
            },
            true,
        )
    };
    let wave = |r: &Ring<'_>| {
        (0..r.count)
            .map(|i| r.entries[r.slot(i)])
            .collect::<Vec<_>>()
    };

    state.reorder(&mut ring, workers, true, HEALTHY, job);
    let ordered = wave(&ring);
    let pos = |t: usize| ordered.iter().position(|&x| x == t).unwrap();
    assert!(pos(10) < pos(11), "A1 must precede A2: {ordered:?}");
    assert!(pos(11) < pos(12), "A2 must precede B: {ordered:?}");
    assert!(pos(12) < pos(13), "B must precede C: {ordered:?}");
    assert!(pos(20) < pos(21), "WaterA must precede WaterB: {ordered:?}");
    assert_eq!(state.hoisted[0], 10);

    // Pop A1, A2, WaterA, 50, leaving [51, 12(B), 13(C)] while !past_46.
    state.hoisted_len = 0;
    state.promoted = 0;
    ring.entries[1..4].copy_from_slice(&[51, 12, 13]);
    ring.read = 0;
    ring.count = 3;
    ring.write = 3;
    state.pops = workers;
    assert!(!state.reorder(&mut ring, workers, false, HEALTHY, job).0);
    assert_eq!(wave(&ring), [51, 12, 13]);

    // Once RT4 is locked, passing marker 46 makes B eligible for a late pop.
    state.frame.rt4_ready = true;
    state.frame.past_46 = true;
    assert!(state.reorder(&mut ring, workers, false, HEALTHY, job).0);
    assert_eq!(wave(&ring), [12, 51, 13]);

    // WaterB stays gated on water_ready=false, then hoists once water_ready=true.
    ring.entries[1..3].copy_from_slice(&[51, 21]);
    ring.read = 0;
    ring.count = 2;
    ring.write = 2;
    state.frame.water_ready = false;
    assert!(!state.reorder(&mut ring, workers, false, HEALTHY, job).0);
    assert_eq!(wave(&ring), [51, 21]);

    state.frame.water_ready = true;
    assert!(state.reorder(&mut ring, workers, false, HEALTHY, job).0);
    assert_eq!(wave(&ring), [21, 51]);
}

#[test]
fn low_headroom_forces_fifo_and_hoists_only_reserved_tasks() {
    // 1. Uninitialized or critical transient pool headroom disables out-of-order hoisting.
    for low in [
        Headroom {
            page_count: 0,
            unreserved: 0,
        },
        Headroom {
            page_count: 32,
            unreserved: 4,
        },
        Headroom {
            page_count: 64,
            unreserved: 4,
        },
    ] {
        let mut state = State::default();
        let mut entries = [0; CAP];
        entries[1..4].copy_from_slice(&[1, 2, 3]);
        let mut ring = Ring {
            entries: &mut entries,
            read: 0,
            count: 3,
            write: 3,
        };
        let job = |_: &State, task| Job {
            task,
            us: if task == 1 { 50 } else { 8_000 },
            part: Part::Whole,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        };
        assert!(!state.reorder(&mut ring, 8, true, low, job).0);
        assert_eq!(&ring.entries[1..4], &[1, 2, 3]);
        state.pops = 10;
        assert!(!state.reorder(&mut ring, 8, false, low, job).0);
        assert_eq!(&ring.entries[1..4], &[1, 2, 3]);
    }

    // 2. Retail 20% headroom on 32-page pool (unreserved=5, min=4): lookahead=24;
    //    skips unreserved jobs 10 & 11 and hoists reserved task 12 within lookahead 24.
    let tight_reserved = Headroom {
        page_count: 32,
        unreserved: 5,
    };
    let mut state = State::default();
    let mut entries = [0; CAP];
    for i in 0..32 {
        entries[1 + i] = i + 1;
    }
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 32,
        write: 32,
    };
    let job = |_: &State, task| match task {
        10 => Job {
            task,
            us: 9_000,
            part: Part::Whole,
            reserved_left: 0,
            go_flag: false,
            ready: true,
        },
        11 => Job {
            task,
            us: 8_000,
            part: Part::Whole,
            reserved_left: 0,
            go_flag: false,
            ready: true,
        },
        12 => Job {
            task,
            us: 4_000,
            part: Part::Whole,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        },
        30 => Job {
            task,
            us: 12_000,
            part: Part::Whole,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        },
        _ => Job {
            task,
            us: 50,
            part: Part::Whole,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        },
    };
    state.reorder(&mut ring, 8, true, tight_reserved, job);
    assert_eq!(state.hoisted_len, 1);
    assert_eq!(state.hoisted[0], 12);
    assert_eq!((ring.entries[1], ring.entries[30]), (12, 30));

    // 3. Even with high unreserved headroom (lookahead=96), unreserved tasks 10 & 11 are never hoisted.
    let mut state_high = State::default();
    let mut entries_high = [0; CAP];
    for i in 0..32 {
        entries_high[1 + i] = i + 1;
    }
    let mut ring_high = Ring {
        entries: &mut entries_high,
        read: 0,
        count: 32,
        write: 32,
    };
    state_high.reorder(&mut ring_high, 8, true, HEALTHY, job);
    assert_eq!(state_high.hoisted_len, 2);
    assert_eq!(&state_high.hoisted[..2], &[30, 12]);

    // Late pop also refuses unreserved task 11 and hoists reserved task 12.
    state.hoisted_len = 0;
    state.promoted = 0;
    state.pops = 10;
    let mut entries2 = [0; CAP];
    entries2[1..4].copy_from_slice(&[1, 11, 12]);
    let mut ring2 = Ring {
        entries: &mut entries2,
        read: 0,
        count: 3,
        write: 3,
    };
    assert!(state.reorder(&mut ring2, 8, false, HEALTHY, job).0);
    assert_eq!(&ring2.entries[1..4], &[12, 1, 11]);
    state.pops = 10;
    ring2.entries[1..3].copy_from_slice(&[1, 11]);
    ring2.read = 0;
    ring2.count = 2;
    ring2.write = 2;
    assert!(!state.reorder(&mut ring2, 8, false, HEALTHY, job).0);
    assert_eq!(&ring2.entries[1..3], &[1, 11]);
}

#[test]
fn unmoved_head_does_not_burn_slots_and_pick_rejects_u32_max() {
    let min_plus_one = Headroom {
        page_count: 32,
        unreserved: 5,
    };
    let mut state = State::default();
    let mut entries = [0; CAP];
    entries[1..5].copy_from_slice(&[1, 2, 3, 4]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 4,
        write: 4,
    };
    let job = |_: &State, task| match task {
        1 => Job {
            task,
            us: 5_000,
            part: Part::Whole,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        },
        2 => Job {
            task,
            us: 50,
            part: Part::Whole,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        },
        3 => Job {
            task,
            us: 9_000,
            part: Part::Whole,
            reserved_left: 0,
            go_flag: false,
            ready: true,
        },
        _ => Job {
            task,
            us: 4_000,
            part: Part::Whole,
            reserved_left: 1,
            go_flag: false,
            ready: true,
        },
    };
    state.reorder(&mut ring, 8, true, min_plus_one, job);
    assert_eq!(&ring.entries[1..5], &[1, 4, 2, 3]);
    assert_eq!(state.hoisted_len, 1);
    assert_eq!(state.hoisted[0], 4);

    // Suffix at start > 0 with best == 0 must skip unreserved task 11 without hoisting.
    let mut suffix = vec![
        Job {
            task: 10,
            us: 5_000,
            part: Part::Whole,
            reserved_left: 1,
            go_flag: false,
            ready: true,
        },
        Job {
            task: 11,
            us: 8_000,
            part: Part::Whole,
            reserved_left: 0,
            go_flag: false,
            ready: true,
        },
        Job {
            task: 12,
            us: 4_000,
            part: Part::Whole,
            reserved_left: 1,
            go_flag: false,
            ready: true,
        },
    ];
    let mut out = [0usize; MAX_HOISTED];
    let res = prioritize(&mut suffix, 6, CAP, &[], &mut out);
    assert_eq!((res.added, res.rotated), (0, false));
    assert_eq!(order(&suffix), [10, 11, 12]);

    // pick() must reject best == 0 even when head.us == u32::MAX (with another u32::MAX later).
    let mut max_jobs = jobs(&[u32::MAX, u32::MAX]);
    assert!(pick(&mut max_jobs, CAP).is_none());
    let mut state_max = State::default();
    state_max.pops = 10;
    let mut max_entries = [0; CAP];
    max_entries[1..3].copy_from_slice(&[1, 2]);
    let mut max_ring = Ring {
        entries: &mut max_entries,
        read: 0,
        count: 2,
        write: 2,
    };
    let (promoted, _) = state_max.reorder(&mut max_ring, 8, false, HEALTHY, |_, task| Job {
        task,
        us: u32::MAX,
        part: Part::Whole,
        reserved_left: 2,
        go_flag: false,
        ready: true,
    });
    assert!(!promoted);
    assert_eq!(state_max.promoted, 0);
}

#[test]
fn overlapping_batch_early_returns_preserve_unpopped_hoisted_and_deduplicate() {
    let mut state = State::default();
    let mut entries = [0; CAP];
    entries[1..7].copy_from_slice(&[1, 2, 10, 11, 12, 13]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 6,
        write: 6,
    };
    let job = |_: &State, task| Job {
        task,
        us: match task {
            10 => 6_000,
            11 => 5_000,
            15 => 4_000,
            _ => 50,
        },
        part: Part::Whole,
        reserved_left: 2,
        go_flag: false,
        ready: true,
    };

    state.reorder(&mut ring, 8, true, HEALTHY, job);
    assert_eq!(state.hoisted_len, 2);
    assert_eq!(&state.hoisted[..2], &[10, 11]);

    // Pop task 10; task 11 remains unpopped in the ring.
    assert!(state.reorder(&mut ring, 8, false, HEALTHY, job).0);
    assert_eq!(pop_head(&mut ring), 10);
    assert_eq!(state.promoted, 1);
    assert_eq!(state.hoisted_len, 1);

    // 1. Overlapping batch with lookahead == 0 must retain unpopped task 11.
    let low = Headroom {
        page_count: 32,
        unreserved: 4,
    };
    state.reorder(&mut ring, 8, true, low, job);
    assert_eq!(state.hoisted_len, 1);
    assert_eq!(state.hoisted[0], 11);

    // 2. Overlapping batch with count == 1 (only task 11 left) retains task 11.
    let mut single_entries = [0; CAP];
    single_entries[1] = 11;
    let mut single_ring = Ring {
        entries: &mut single_entries,
        read: 0,
        count: 1,
        write: 1,
    };
    state.reorder(&mut single_ring, 8, true, HEALTHY, job);
    assert_eq!(state.hoisted_len, 1);
    assert_eq!(state.hoisted[0], 11);

    // 3. Overlapping batch with available_slots == 0 preserves unpopped task 11.
    state.promoted = 5;
    state.reorder(&mut ring, 8, true, HEALTHY, job);
    assert_eq!(state.hoisted_len, 1);
    assert_eq!(state.hoisted[0], 11);
    state.promoted = 1;

    // 4. Overlapping batch with invalid ring preserves hoisted; empty ring clears vanished tasks.
    let mut invalid_entries = [0; CAP];
    let mut invalid_ring = Ring {
        entries: &mut invalid_entries,
        read: 0,
        count: 3,
        write: 99,
    };
    state.reorder(&mut invalid_ring, 8, true, HEALTHY, job);
    assert_eq!(state.hoisted_len, 1);

    // 5. Overlapping batch on [1, 11, 2, 15] retains unpopped 11 (without duplicating) and adds 15.
    ring.entries[1..5].copy_from_slice(&[1, 11, 2, 15]);
    ring.read = 0;
    ring.count = 4;
    ring.write = 4;
    state.reorder(&mut ring, 8, true, HEALTHY, job);
    assert_eq!(state.hoisted_len, 2);
    assert_eq!(&state.hoisted[..2], &[11, 15]);
    assert_eq!(&ring.entries[1..5], &[11, 15, 1, 2]);
    assert!(state.reorder(&mut ring, 8, false, HEALTHY, job).0);
    assert_eq!(pop_head(&mut ring), 11);
    assert_eq!(state.promoted, 2);
    assert!(state.reorder(&mut ring, 8, false, HEALTHY, job).0);
    assert_eq!(pop_head(&mut ring), 15);
    assert_eq!((state.promoted, state.hoisted_len), (3, 0));

    // Empty ring drops any remaining unpopped hoisted markers.
    state.hoisted[0] = 99;
    state.hoisted_len = 1;
    let mut empty_ring = Ring {
        entries: &mut invalid_entries,
        read: 0,
        count: 0,
        write: 0,
    };
    state.reorder(&mut empty_ring, 8, true, HEALTHY, job);
    assert_eq!(state.hoisted_len, 0);
}

#[test]
fn headroom_boundary_cases_clamp_tiny_pools_negative_unreserved_and_oversized_counts() {
    for page_count in [0, 1, 2] {
        let tiny = Headroom {
            page_count,
            unreserved: page_count.max(10),
        };
        assert_eq!(tiny.min_unreserved(8), u32::MAX);
        assert_eq!(tiny.lookahead(8), 0);
    }

    // Signed underflow (-1 or i32::MIN) in UNRESERVED_BUDGET must clamp to 0, never u32::MAX.
    for raw in [-1, i32::MIN] {
        let decoded = patches::decode_headroom(64, raw);
        assert_eq!(decoded.unreserved, 0);
        assert_eq!(decoded.lookahead(8), 0);
    }

    // Oversized unreserved > page_count clamps to page_count.
    let oversized = Headroom {
        page_count: 32,
        unreserved: 500,
    };
    assert_eq!(oversized.unreserved(), 32);
    assert_eq!(oversized.lookahead(8), 96);

    // Retail 20% unreserved budgets across 32/64/128-page pools remain active for reserved hoists.
    assert_eq!(
        Headroom {
            page_count: 32,
            unreserved: 5,
        }
        .lookahead(8),
        24
    );
    assert_eq!(
        Headroom {
            page_count: 64,
            unreserved: 12,
        }
        .lookahead(8),
        96
    );
    assert_eq!(
        Headroom {
            page_count: 128,
            unreserved: 24,
        }
        .lookahead(8),
        96
    );
}

#[test]
fn sacred_go_flag_is_never_overtaken_by_pick_or_prioritize() {
    // 1. Go-flag at head cannot be popped/promoted or overtaken.
    let mut batch = jobs(&[50, 50, 9_000, 8_000]);
    batch[0].go_flag = true;
    assert!(pick(&mut batch, CAP).is_none());

    let mut hoisted = [0usize; MAX_HOISTED];
    let res = prioritize(&mut batch, 4, CAP, &[], &mut hoisted);
    assert_eq!(res.added, 2);
    assert!(res.rotated);
    assert_eq!(order(&batch), [1, 3, 4, 2]);
    assert_eq!(&hoisted[..2], &[3, 4]);

    // 2. Go-flag deeper in the ring also blocks later heavy tasks from jumping ahead of it.
    let mut inner = jobs(&[50, 50, 9_000]);
    inner[1].go_flag = true;
    assert!(pick(&mut inner, CAP).is_none());
    let res_inner = prioritize(&mut inner, 4, CAP, &[], &mut hoisted);
    assert_eq!((res_inner.added, res_inner.rotated), (0, false));
    assert_eq!(order(&inner), [1, 2, 3]);

    let mut state = State::default();
    let mut entries = [0; CAP];
    entries[1..5].copy_from_slice(&[1, 2, 3, 4]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 4,
        write: 4,
    };
    state.pops = 10;
    let job = |_: &State, task| Job {
        task,
        us: if task >= 3 { 8_000 } else { 50 },
        part: Part::Whole,
        reserved_left: 2,
        go_flag: task == 1,
        ready: true,
    };
    assert!(!state.reorder(&mut ring, 8, false, HEALTHY, job).0);
    assert_eq!(&ring.entries[1..5], &[1, 2, 3, 4]);
}

#[test]
fn telemetry_tracks_headroom_hoists_skips_and_resets_periodically() {
    let telemetry = Telemetry::new();
    let mut state = State::default();
    let mut entries = [0; CAP];
    // Queue: [light reserved, unreserved heavy 9ms, reserved heavy 5ms]
    entries[1..4].copy_from_slice(&[1, 2, 3]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 3,
        write: 3,
    };
    let job = |_: &State, task| match task {
        1 => Job {
            task,
            us: 50,
            part: Part::Whole,
            reserved_left: 1,
            go_flag: false,
            ready: true,
        },
        2 => Job {
            task,
            us: 9_000,
            part: Part::Whole,
            reserved_left: 0,
            go_flag: false,
            ready: true,
        },
        _ => Job {
            task,
            us: 5_000,
            part: Part::Whole,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        },
    };

    // Frame before any sample should not log a bogus u32::MAX min.
    assert!(telemetry.poll_report().is_none());

    // Batch hoists task 3 (reserved), skips task 2 (unreserved), and records headroom 64/12.
    state.reorder_with(
        &mut ring,
        8,
        true,
        Headroom {
            page_count: 64,
            unreserved: 12,
        },
        &telemetry,
        job,
    );
    assert!(
        state
            .reorder_with(
                &mut ring,
                8,
                false,
                Headroom {
                    page_count: 64,
                    unreserved: 9,
                },
                &telemetry,
                job,
            )
            .0
    );
    pop_head(&mut ring);
    // Low headroom skip on next reorder.
    state.pops = 10;
    state.reorder_with(
        &mut ring,
        8,
        false,
        Headroom {
            page_count: 64,
            unreserved: 4,
        },
        &telemetry,
        job,
    );

    telemetry.record_lighting_a2_skip();

    let first = telemetry.poll_report().expect("first sampled frame logs");
    assert_eq!(first.frames, 2);
    assert_eq!((first.min_page_count, first.max_page_count), (64, 64));
    assert_eq!((first.min_unreserved, first.max_unreserved), (4, 12));
    assert_eq!(first.reserved_hoists, 1);
    assert_eq!(first.unreserved_skips, 1);
    assert_eq!(first.headroom_skips, 1);
    assert_eq!(first.lighting_a2_skips, 1);
    assert_eq!(first.max_in_flight_promoted, 1);

    // Subsequent frames stay silent until the 1500-frame periodic report, which resets the window.
    for _ in 2..STATS_INTERVAL - 1 {
        assert!(telemetry.poll_report().is_none());
    }
    let periodic = telemetry.poll_report().expect("1500th frame logs");
    assert_eq!(periodic.frames, STATS_INTERVAL);
    assert_eq!(periodic.reserved_hoists, 1);
    let after_reset = telemetry.snapshot(STATS_INTERVAL, false);
    assert_eq!(
        (after_reset.min_page_count, after_reset.max_page_count),
        (0, 0)
    );
    assert_eq!(after_reset.reserved_hoists, 0);
    assert_eq!(periodic.lighting_a2_skips, 1);
    assert_eq!(after_reset.lighting_a2_skips, 0);
}

// -----------------------------------------------------------------------------
// Consolidated faithful retail simulator (80/20 split, Bit-25 go-flag bypass,
// non-strict-FIFO +0x20 retirement passdown, slot reuse, wrapped ring, batches).
// -----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SimPolicy {
    PureFifo,
    Current,
    PreFix,
}

#[derive(Clone)]
struct RetailTask {
    rank: usize,
    need_pages: u8,
    used: u8,
    allowance: u8,
    borrowed: u8,
    bypass_pages: u8,
    part: Part,
    us: u32,
    go_flag: bool,
    retired: bool,
    pages_released: bool,
}

struct SimOutcome {
    completed: bool,
    released_count: usize,
    total_tasks: usize,
    unreserved_budget: u32,
    min_unreserved_budget: u32,
    expected_final_budget: u32,
    hoist_count: usize,
    saw_go_flag_bypass: bool,
    saw_completed_go_flag_before_release: bool,
    saw_recycled_slot: bool,
    saw_wrapped_ring: bool,
    saw_zero_unreserved: bool,
    deadlock_msg: Option<String>,
}

fn pre_fix_reorder(
    state: &mut State,
    ring: &mut Ring<'_>,
    workers: usize,
    batch: bool,
    job: impl Fn(&State, usize) -> Job,
) -> (bool, u64) {
    if batch {
        (state.pops, state.promoted) = (0, 0);
    }
    if !ring.valid() || !(2..=120).contains(&ring.count) {
        return (false, state.generation);
    }
    if !batch {
        state.pops += 1;
        if state.pops <= workers || state.promoted >= workers.saturating_sub(2) {
            return (false, state.generation);
        }
    }
    let mut jobs = [Job::default(); CAP];
    let mut len = 0;
    for (i, dst) in jobs.iter_mut().take(ring.count).enumerate() {
        let task = ring.entries[ring.slot(i)];
        if task == 0 {
            break;
        }
        *dst = job(state, task);
        len += 1;
    }
    let jobs = &mut jobs[..len];
    let rotate_best = |slice: &mut [Job], min_us: u32| -> bool {
        let Some((best, _)) = slice
            .iter()
            .enumerate()
            .take_while(|(_, j)| j.task != 0)
            .filter(|(_, j)| j.ready && j.us >= min_us)
            .max_by_key(|(i, j)| (j.us, std::cmp::Reverse(*i)))
        else {
            return false;
        };
        slice[..=best].rotate_right(1);
        true
    };
    let picked = if batch {
        for start in 0..workers.saturating_sub(2).min(jobs.len()) {
            if !rotate_best(&mut jobs[start..], 1_200) {
                break;
            }
        }
        false
    } else if let Some(head) = jobs.first() {
        let min = if head.ready {
            3_000u32.max(head.us.saturating_add(1))
        } else {
            1
        };
        if !rotate_best(jobs, min) {
            return (false, state.generation);
        }
        state.promoted += 1;
        true
    } else {
        return (false, state.generation);
    };
    for (i, job) in jobs.iter().enumerate() {
        ring.entries[ring.slot(i)] = job.task;
    }
    (picked, state.generation)
}

fn retail_rank_table(max_usable: u32, unreserved_cap: u32) -> [u8; 8] {
    let rank_pool = max_usable - unreserved_cap;
    let weights = [10u32, 8, 6, 5, 4, 3, 2, 2];
    let weight_sum: u32 = weights.iter().sum();
    let base_each = ((rank_pool * 3) / 10) / 8;
    let weighted_rem = rank_pool - base_each * 8;
    let mut table = [0u8; 8];
    let mut assigned = 0u32;
    for (i, slot) in table.iter_mut().enumerate() {
        let share = base_each + (weighted_rem * weights[i]) / weight_sum;
        *slot = share as u8;
        assigned += share;
    }
    for slot in &mut table {
        if assigned >= rank_pool {
            break;
        }
        *slot += 1;
        assigned += 1;
    }
    assert_eq!(table.iter().map(|&v| u32::from(v)).sum::<u32>(), rank_pool);
    table
}

fn pass_down_pages(
    tasks: &mut [RetailTask],
    start: usize,
    pool_free: &mut u32,
    unreserved_budget: &mut u32,
    unreserved_cap: u32,
    rank_budget: &[u8; 8],
    decrement_rank: bool,
) {
    // Models 0x050BB3F0 -> 0x04DEB640: skip tasks with +0x20 retirement set.
    for t in &mut tasks[start..] {
        if t.retired {
            continue;
        }
        if decrement_rank {
            t.rank = t.rank.saturating_sub(1);
        }
        if *pool_free == 0 {
            continue;
        }
        let cap = rank_budget.get(t.rank).copied().unwrap_or(0);
        let want = cap.saturating_sub(t.allowance.saturating_sub(t.borrowed));
        let grant = u32::from(want).min(*pool_free);
        if grant == 0 {
            continue;
        }
        let repay = grant
            .min(u32::from(t.borrowed))
            .min(unreserved_cap.saturating_sub(*unreserved_budget));
        t.borrowed -= repay as u8;
        *unreserved_budget += repay;
        t.allowance += (grant - repay) as u8;
        *pool_free -= grant;
    }
}

fn run_retail_sim(
    workers: usize,
    page_count: u32,
    policy: SimPolicy,
    waves: &[&[(usize, &[(u8, Part, u32)])]],
    zero_unreserved_mode: bool,
    initial_read: usize,
) -> SimOutcome {
    const SLOT_BASE: usize = 0x1000;
    const SLOT_STRIDE: usize = 0x30;
    let max_usable = page_count.checked_sub(4).expect("page_count >= 4");
    let unreserved_cap = if zero_unreserved_mode {
        0
    } else {
        (max_usable * 2) / 10
    };
    let rank_budget = retail_rank_table(max_usable, unreserved_cap);
    let mut unreserved_budget = unreserved_cap;
    let mut min_unreserved_budget = unreserved_budget;
    let mut saw_zero_unreserved = unreserved_budget == 0;
    let mut state = State::default();
    let mut entries = [0usize; CAP];
    let mut ring = Ring {
        entries: &mut entries,
        read: initial_read % CAP,
        count: 0,
        write: initial_read % CAP,
    };
    let (mut total_tasks, mut released_total, mut hoist_count) = (0usize, 0usize, 0usize);
    let (mut saw_go_flag_bypass, mut saw_completed_go_flag_before_release) = (false, false);
    let (mut saw_recycled_slot, mut saw_wrapped_ring) = (false, false);
    let mut used_slots = [false; CAP];

    for (wave_idx, batches) in waves.iter().enumerate() {
        state.reset_frame(Frame::default());
        let mut surplus = 0u32;
        let mut tasks = Vec::<RetailTask>::new();
        let mut slot_to_idx = [usize::MAX; CAP];
        let mut slots = vec![(None::<usize>, false, 0u64); workers];
        let (mut next_release_idx, mut next_batch_idx, mut wave_done) = (0usize, 0usize, false);

        let build_job = |s: &State, slice: &[RetailTask], slot_map: &[usize; CAP], ptr: usize| {
            let t = &slice[slot_map[(ptr - SLOT_BASE) / SLOT_STRIDE]];
            let reserved_left = t.allowance.saturating_sub(t.used);
            let ready = if policy == SimPolicy::PreFix {
                t.part != Part::WaterB || s.frame.water_ready
            } else {
                s.frame.ready_to_hoist(t.part)
            };
            Job {
                task: ptr,
                us: t.us,
                part: t.part,
                reserved_left,
                go_flag: policy != SimPolicy::PreFix && t.go_flag,
                ready,
            }
        };

        for tick in 0..10_000usize {
            while next_batch_idx < batches.len() && batches[next_batch_idx].0 == tick {
                let batch = batches[next_batch_idx].1;
                let base_idx = tasks.len();
                let active_unretired = tasks.iter().filter(|t| !t.retired).count();
                for (i, &(need_pages, part, us)) in batch.iter().enumerate() {
                    let global_i = base_idx + i;
                    let slot_idx = (wave_idx * 17 + global_i) % CAP;
                    saw_recycled_slot |= used_slots[slot_idx];
                    used_slots[slot_idx] = true;
                    let slot_ptr = SLOT_BASE + slot_idx * SLOT_STRIDE;
                    let rank = active_unretired + i;
                    slot_to_idx[slot_idx] = global_i;
                    let allowance = if base_idx == 0 {
                        rank_budget.get(i).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    tasks.push(RetailTask {
                        rank,
                        need_pages,
                        used: 0,
                        allowance,
                        borrowed: 0,
                        bypass_pages: 0,
                        part,
                        us,
                        go_flag: global_i == 0,
                        retired: false,
                        pages_released: false,
                    });
                    assert!(ring.count < CAP, "ring overflow");
                    ring.entries[ring.slot(ring.count)] = slot_ptr;
                    ring.count += 1;
                    ring.write = (ring.write + 1) % CAP;
                }
                total_tasks += batch.len();
                saw_wrapped_ring |= ring.count > 0 && ring.read >= ring.write;
                let headroom = Headroom {
                    page_count,
                    unreserved: unreserved_budget,
                };
                if policy == SimPolicy::Current {
                    let before = state.hoisted_len;
                    state.reorder(&mut ring, workers, true, headroom, |s, ptr| {
                        build_job(s, &tasks, &slot_to_idx, ptr)
                    });
                    assert!(state.promoted + state.hoisted_len <= workers - 2);
                    hoist_count += state.hoisted_len.saturating_sub(before);
                } else if policy == SimPolicy::PreFix {
                    pre_fix_reorder(&mut state, &mut ring, workers, true, |s, ptr| {
                        build_job(s, &tasks, &slot_to_idx, ptr)
                    });
                }
                next_batch_idx += 1;
            }

            // Release at most one completed FIFO head per tick so a completed task can become Bit-25 go-flag before release.
            let mut released_any = false;
            if next_release_idx < tasks.len() && tasks[next_release_idx].retired {
                let head = &mut tasks[next_release_idx];
                let (rel_allowance, rel_borrowed, part) =
                    (head.allowance, head.borrowed, head.part);
                (
                    head.pages_released,
                    head.go_flag,
                    head.allowance,
                    head.borrowed,
                ) = (true, false, 0, 0);
                let repay =
                    u32::from(rel_borrowed).min(unreserved_cap.saturating_sub(unreserved_budget));
                unreserved_budget += repay;
                let mut pool_free = u32::from(rel_allowance) - repay + surplus;
                pass_down_pages(
                    &mut tasks,
                    next_release_idx + 1,
                    &mut pool_free,
                    &mut unreserved_budget,
                    unreserved_cap,
                    &rank_budget,
                    false,
                );
                surplus = pool_free;
                state.frame.water_ready |= part == Part::WaterA;
                state.frame.past_46 |= part == Part::A2;
                next_release_idx += 1;
                released_total += 1;
                released_any = true;
                if let Some(next_head) = tasks.get_mut(next_release_idx) {
                    next_head.go_flag = true;
                    saw_completed_go_flag_before_release |=
                        next_head.retired && !next_head.pages_released;
                }
            }
            if next_release_idx == tasks.len() && next_batch_idx == batches.len() {
                wave_done = true;
                break;
            }

            for w in &mut slots {
                if w.0.is_some() || ring.count == 0 {
                    continue;
                }
                let headroom = Headroom {
                    page_count,
                    unreserved: unreserved_budget,
                };
                let (promoted, gen_id) = match policy {
                    SimPolicy::PureFifo => (false, state.generation),
                    SimPolicy::Current => {
                        let was_hoisted = state.hoisted[..state.hoisted_len]
                            .contains(&ring.entries[ring.slot(0)]);
                        let res = state.reorder(&mut ring, workers, false, headroom, |s, ptr| {
                            build_job(s, &tasks, &slot_to_idx, ptr)
                        });
                        assert!(state.promoted + state.hoisted_len <= workers - 2);
                        if !was_hoisted && res.0 {
                            hoist_count += 1;
                        }
                        res
                    }
                    SimPolicy::PreFix => {
                        pre_fix_reorder(&mut state, &mut ring, workers, false, |s, ptr| {
                            build_job(s, &tasks, &slot_to_idx, ptr)
                        })
                    }
                };
                *w = (
                    Some(slot_to_idx[(pop_head(&mut ring) - SLOT_BASE) / SLOT_STRIDE]),
                    promoted,
                    gen_id,
                );
            }

            let (mut progress, mut blocked_pool) = (false, 0usize);
            for w in &mut slots {
                let Some(idx) = w.0 else { continue };
                let part = tasks[idx].part;
                // FIFO can still pop a consumer before its producer exits.
                if (matches!(part, Part::A2 | Part::C) && !state.frame.a1_done)
                    || (part == Part::B && !state.frame.past_46)
                    || (part == Part::WaterB && !state.frame.water_ready)
                {
                    continue;
                }
                if tasks[idx].used < tasks[idx].allowance {
                    tasks[idx].used += 1;
                    progress = true;
                } else if tasks[idx].go_flag {
                    // Retail 0x000049E7: Bit-25 go-flag bypasses budget and never parks on unreserved.
                    tasks[idx].used += 1;
                    tasks[idx].bypass_pages += 1;
                    saw_go_flag_bypass = true;
                    progress = true;
                } else if unreserved_budget > 0 {
                    unreserved_budget -= 1;
                    min_unreserved_budget = min_unreserved_budget.min(unreserved_budget);
                    saw_zero_unreserved |= unreserved_budget == 0;
                    tasks[idx].borrowed += 1;
                    tasks[idx].used += 1;
                    tasks[idx].allowance += 1;
                    progress = true;
                } else {
                    blocked_pool += 1;
                    continue;
                }
                if tasks[idx].used == tasks[idx].need_pages {
                    tasks[idx].retired = true;
                    // Model the latest release of each wait, at producer exit.
                    state.frame.a1_done |= part == Part::A1;
                    state.frame.a2_done |= part == Part::A2;
                    state.frame.past_46 |= part == Part::A2;
                    state.frame.water_ready |= part == Part::WaterA;
                    let budgeted_used = tasks[idx].used - tasks[idx].bypass_pages;
                    let unused = tasks[idx].allowance.saturating_sub(budgeted_used);
                    tasks[idx].allowance = budgeted_used;
                    let mut pool_free = u32::from(unused) + surplus;
                    pass_down_pages(
                        &mut tasks,
                        idx + 1,
                        &mut pool_free,
                        &mut unreserved_budget,
                        unreserved_cap,
                        &rank_budget,
                        true,
                    );
                    surplus = pool_free;
                    if policy == SimPolicy::Current {
                        state.finish_promoted(w.1, w.2);
                    } else if policy == SimPolicy::PreFix && w.1 {
                        state.promoted = state.promoted.saturating_sub(1);
                    }
                    *w = (None, false, 0);
                }
            }

            let unreleased: u32 = tasks[next_release_idx..]
                .iter()
                .map(|t| u32::from(t.allowance))
                .sum();
            assert_eq!(unreserved_budget + surplus + unreleased, max_usable);
            if !progress && !released_any && next_batch_idx == batches.len() {
                return SimOutcome {
                    completed: false,
                    released_count: released_total,
                    total_tasks,
                    unreserved_budget,
                    min_unreserved_budget,
                    expected_final_budget: unreserved_cap,
                    hoist_count,
                    saw_go_flag_bypass,
                    saw_completed_go_flag_before_release,
                    saw_recycled_slot,
                    saw_wrapped_ring,
                    saw_zero_unreserved,
                    deadlock_msg: Some(format!(
                        "workers={workers} wave={wave_idx} tick={tick} blocked_pool={blocked_pool} unreserved={unreserved_budget} next_release={next_release_idx} ring={}",
                        ring.count
                    )),
                };
            }
        }
        assert!(wave_done, "wave={wave_idx}: exceeded MAX_TICKS");
    }

    SimOutcome {
        completed: true,
        released_count: released_total,
        total_tasks,
        unreserved_budget,
        min_unreserved_budget,
        expected_final_budget: unreserved_cap,
        hoist_count,
        saw_go_flag_bypass,
        saw_completed_go_flag_before_release,
        saw_recycled_slot,
        saw_wrapped_ring,
        saw_zero_unreserved,
        deadlock_msg: None,
    }
}

#[test]
fn retail_simulator_completes_80_20_waves_and_kills_pre_fix_with_bit25_bypass() {
    for workers in [5, 8] {
        check_retail_waves(workers);
    }
}

fn check_retail_waves(workers: usize) {
    let mut wave_splits = Vec::with_capacity(48);
    for i in 0..48 {
        match i {
            0..=4 => wave_splits.push((2, Part::Whole, 150)),
            5 => wave_splits.push((1, Part::Whole, 8_500)),
            6 => wave_splits.push((1, Part::Whole, 7_500)),
            7 => wave_splits.push((1, Part::Whole, 200)),
            8 => wave_splits.push((2, Part::A1, 5_000)),
            9 => wave_splits.push((2, Part::A2, 6_000)),
            10 => wave_splits.push((2, Part::B, 14_000)),
            11 => wave_splits.push((2, Part::C, 5_500)),
            12 => wave_splits.push((2, Part::WaterA, 4_800)),
            13 => wave_splits.push((2, Part::WaterB, 16_000)),
            _ if i % 2 == 0 => wave_splits.push((2, Part::Whole, 9_500)),
            _ => wave_splits.push((2, Part::Whole, 250)),
        }
    }
    let wave_whole: Vec<(u8, Part, u32)> = (0..48)
        .map(|i| match i {
            0..=4 => (2, Part::Whole, 150),
            5 => (1, Part::Whole, 8_500),
            6 => (1, Part::Whole, 7_500),
            _ if i % 2 == 0 => (2, Part::Whole, 9_500),
            _ => (2, Part::Whole, 250),
        })
        .collect();
    let overlap_tail: Vec<(u8, Part, u32)> = (0..16)
        .map(|i| (2, Part::Whole, if i % 2 == 0 { 9_000 } else { 150 }))
        .collect();

    for (label, wave) in [("splits", &wave_splits), ("whole_only", &wave_whole)] {
        let broken = run_retail_sim(workers, 32, SimPolicy::PreFix, &[&[(0, wave)]], false, 118);
        // The original 32-page deadlock needs the wider eight-worker batch.
        assert_eq!(broken.completed, workers == 5, "PreFix {label} with {workers} workers");
    }

    for page_count in [32u32, 64, 128] {
        let waves: [&[(usize, &[(u8, Part, u32)])]; 2] = [
            &[(0, &wave_splits), (1, &overlap_tail)],
            &[(0, &wave_whole)],
        ];
        let fifo = run_retail_sim(workers, page_count, SimPolicy::PureFifo, &waves, false, 118);
        assert!(fifo.completed, "{:?}", fifo.deadlock_msg);

        let cur = run_retail_sim(workers, page_count, SimPolicy::Current, &waves, false, 118);
        assert!(cur.completed, "{:?}", cur.deadlock_msg);
        assert_eq!(cur.released_count, cur.total_tasks);
        assert_eq!(cur.unreserved_budget, cur.expected_final_budget);
        assert!(
            cur.hoist_count > 0,
            "expected active hoisting on {page_count}"
        );
        assert!(
            cur.saw_wrapped_ring
                && cur.saw_recycled_slot
                && cur.saw_completed_go_flag_before_release
        );
    }

    let overflow_wave: Vec<(u8, Part, u32)> = (0..24)
        .map(|i| {
            (
                8,
                Part::Whole,
                if i >= 8 && i % 2 == 0 { 9_000 } else { 150 },
            )
        })
        .collect();
    let zero_unres = run_retail_sim(workers, 32, SimPolicy::Current, &[&[(0, &overflow_wave)]], true, 120);
    assert!(zero_unres.completed, "{:?}", zero_unres.deadlock_msg);
    assert_eq!(
        (zero_unres.hoist_count, zero_unres.min_unreserved_budget),
        (0, 0)
    );
    assert!(zero_unres.saw_zero_unreserved && zero_unres.saw_go_flag_bypass);

    let drain_wave: Vec<(u8, Part, u32)> = (0..32)
        .map(|i| match i {
            0 | 2 | 3 => (2, Part::Whole, 100),
            1 => (7, Part::Whole, 100),
            4..=7 => (6, Part::Whole, 8_000),
            _ if i % 2 == 0 => (4, Part::Whole, 9_500),
            _ => (2, Part::Whole, 200),
        })
        .collect();
    let drained = run_retail_sim(workers, 32, SimPolicy::Current, &[&[(0, &drain_wave)]], false, 115);
    assert!(drained.completed, "{:?}", drained.deadlock_msg);
    assert_eq!(drained.min_unreserved_budget, 0);
    assert!(
        drained.hoist_count > 0 && drained.saw_zero_unreserved && drained.saw_go_flag_bypass,
        "hoist={} zero={} bypass={}",
        drained.hoist_count,
        drained.saw_zero_unreserved,
        drained.saw_go_flag_bypass
    );
}

/// Sets the A1 sync switch for this test thread and puts it back.
struct A1Sync(Option<bool>);

impl A1Sync {
    fn set(on: bool) -> Self {
        Self(TEST_LIGHTING_A1_SYNC.replace(Some(on)))
    }
}

impl Drop for A1Sync {
    fn drop(&mut self) {
        TEST_LIGHTING_A1_SYNC.set(self.0);
    }
}

// Only these tests use the hook's process-wide state.
pub(super) static LIGHT_TEST: Mutex<()> = Mutex::new(());

fn light_part(part: Part) -> Active {
    Active {
        part,
        generation: state().generation,
        dil: None,
    }
}

#[test]
fn light_generation_rejects_late_publication_and_drop() {
    let _serial = LIGHT_TEST.lock().unwrap();
    reset_frame(Frame::default(), false);
    let a1 = light_part(Part::A1);
    let a2 = light_part(Part::A2);
    let exit = a1.enter();
    a1.rt_complete(1);
    a1.publish(|f| f.dil = Some(1));
    a2.rt_complete(4);
    assert_eq!(a2.wait(Gate::A2Start, |_| true), Some(1));
    assert!(state().frame.rt4_ready);
    reset_frame(Frame::default(), false);
    a1.rt_complete(1);
    a1.publish(|f| f.dil = Some(1));
    a2.rt_complete(4);
    drop(exit);
    let s = state();
    assert_eq!(s.frame.dil, None);
    assert!(!s.frame.rt1_ready && !s.frame.rt4_ready && !s.frame.a1_done);
}

#[test]
fn light_workers_publish_before_exit_and_release_on_early_return() {
    use Part::*;
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::Duration;
    let _serial = LIGHT_TEST.lock().unwrap();
    for workers in 5..=8 {
        for early in [None, Some(A1), Some(A2)] {
            reset_frame(Frame::default(), false);
            let start = Arc::new(Barrier::new(workers));
            let (send, receive) = mpsc::channel();
            let (resume_a1, after_c) = mpsc::channel();
            let (resume_a2, after_b) = mpsc::channel();
            let mut threads = Vec::new();
            for (part, resume) in [
                (A1, Some(after_c)),
                (A2, Some(after_b)),
                (B, None),
                (C, None),
            ]
            .into_iter()
            .chain((4..workers).map(|_| (Whole, None)))
            {
                let start = start.clone();
                let send = send.clone();
                threads.push(std::thread::spawn(move || {
                    // C reports before A1 is let go, which needs the older rule.
                    let _sync = A1Sync::set(false);
                    let active = light_part(part);
                    start.wait();
                    let _exit = active.enter();
                    {
                        let f = &state().frame;
                        match part {
                            A2 => {
                                assert!(f.a1_done || f.rt1_ready);
                                assert_eq!(ACTIVE.get().dil, (early != Some(A1)).then_some(1));
                            }
                            C => assert!(f.a1_done || f.rt1_ready),
                            B => assert!(f.a2_done || (f.rt4_ready && f.past_46)),
                            _ => {}
                        }
                    }
                    if early == Some(part) || (part == A2 && early == Some(A1)) {
                        return;
                    }
                    match part {
                        A1 => active.rt_complete(1),
                        A2 => {
                            active.rt_complete(4);
                            active.publish(|f| f.past_46 = true);
                        }
                        _ => {
                            send.send(part).unwrap();
                            return;
                        }
                    }
                    resume
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                    if part == A1 {
                        active.publish(|f| f.dil = Some(1));
                    }
                }));
            }
            for _ in 0..workers - 2 {
                match receive.recv_timeout(Duration::from_secs(10)).unwrap() {
                    C if early != Some(A1) => resume_a1.send(()).unwrap(),
                    B if early.is_none() => resume_a2.send(()).unwrap(),
                    _ => {}
                }
            }
            for thread in threads {
                thread.join().unwrap();
            }
            assert!(state().frame.past_46);
        }
    }
    reset_frame(Frame::default(), false);
}

#[test]
fn lighting_a1_sync_holds_part_c_until_a1_exits_and_caps_only_unclaimed_a1() {
    use std::time::Duration;

    // 1. Switch parser: on by default, accepts XIAOHU_ primary and VICTORY_ alias.
    assert!(parse_lighting_a1_sync(None, None));
    assert!(!parse_lighting_a1_sync(Some(OsStr::new("0")), Some(OsStr::new("1"))));
    assert!(parse_lighting_a1_sync(Some(OsStr::new("1")), None));
    assert!(parse_lighting_a1_sync(Some(OsStr::new("  ")), Some(OsStr::new("on"))));
    assert!(!parse_lighting_a1_sync(None, Some(OsStr::new("off"))));

    // 2. ready_to_hoist(Part::C): with switch ON, rt1_ready alone is not enough until a1_done.
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_LIGHTING_A1_SYNC.set(self.0);
        }
    }
    let mut f = Frame::default();
    f.rt1_ready = true;
    {
        let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(false)));
        assert!(f.ready_to_hoist(Part::C), "with the switch off Part C hoists once rt1_ready");
    }
    {
        let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(true)));
        assert!(!f.ready_to_hoist(Part::C), "A1 sync ON must hold Part C until a1_done");
        f.a1_done = true;
        assert!(f.ready_to_hoist(Part::C), "Part C hoists once a1_done");
    }

    // 3. Switched off: taking Part A1 from the ring and entering must not set a1_claimed.
    let _serial = LIGHT_TEST.lock().unwrap();
    let take_a1_from_ring = || {
        let mut entries = [0; CAP];
        entries[1] = 1;
        let mut ring = Ring {
            entries: &mut entries,
            read: 0,
            count: 1,
            write: 1,
        };
        let mut s = state();
        s.frame.lighting = 1;
        s.reorder(&mut ring, 8, false, HEALTHY, |_, task| Job {
            task,
            us: 5_000,
            part: Part::A1,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        });
        pop_head(&mut ring);
    };
    reset_frame(Frame::default(), false);
    {
        let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(false)));
        take_a1_from_ring();
        let _a1_exit = light_part(Part::A1).enter();
        assert!(
            !state().frame.a1_claimed,
            "Part A1 must not set a1_claimed when XIAOHU_LIGHTING_A1_SYNC is OFF"
        );
    }

    // 4. wait_part_c_a1: unclaimed A1 times out at unclaimed cap; A1 claimed on ring pop
    // waits past unclaimed cap until exit, and A1::enter alone does not claim it.
    reset_frame(Frame::default(), false);
    {
        let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(true)));
        let _a1_exit = light_part(Part::A1).enter();
        assert!(
            !state().frame.a1_claimed,
            "A1::enter must not set a1_claimed; claiming happens when taken from the ring"
        );
    }
    reset_frame(Frame::default(), false);
    let c = light_part(Part::C);
    assert!(
        !c.wait_part_c_a1(Duration::from_millis(15), Duration::from_secs(5)),
        "unclaimed A1 must time out at cap so a skipped A1 cannot hang Part C"
    );

    reset_frame(Frame::default(), false);
    let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(true)));
    take_a1_from_ring();
    assert!(state().frame.a1_claimed, "taking A1 from the ring must publish a1_claimed when ON");
    let a1 = light_part(Part::A1);
    let c = light_part(Part::C);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let finisher = std::thread::spawn(move || {
        let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(true)));
        let _a1_exit = a1.enter();
        entered_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(35));
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        c.wait_part_c_a1(Duration::from_millis(10), Duration::from_secs(5)),
        "claimed A1 must wait past unclaimed cap until A1 exits and sets a1_done"
    );
    assert!(state().frame.a1_done);
    finisher.join().unwrap();
    reset_frame(Frame::default(), false);
}

#[test]
fn lighting_a1_sync_claimed_failsafe_cap_bounds_stalled_a1() {
    use std::time::{Duration, Instant};

    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_LIGHTING_A1_SYNC.set(self.0);
        }
    }

    let _serial = LIGHT_TEST.lock().unwrap();
    reset_frame(Frame::default(), false);
    let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(true)));
    {
        let mut entries = [0; CAP];
        entries[1] = 1;
        let mut ring = Ring {
            entries: &mut entries,
            read: 0,
            count: 1,
            write: 1,
        };
        let mut s = state();
        s.frame.lighting = 1;
        s.reorder(&mut ring, 8, false, HEALTHY, |_, task| Job {
            task,
            us: 5_000,
            part: Part::A1,
            reserved_left: 2,
            go_flag: false,
            ready: true,
        });
        pop_head(&mut ring);
    }
    let a1 = light_part(Part::A1);
    let c = light_part(Part::C);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let stalled = std::thread::spawn(move || {
        let _r = Reset(TEST_LIGHTING_A1_SYNC.replace(Some(true)));
        let _a1_exit = a1.enter();
        entered_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(state().frame.a1_claimed);
    assert!(!state().frame.a1_done);

    let before = A1_CLAIMED_WAIT_TIMEOUTS.load(Ordering::Relaxed);
    let start = Instant::now();
    let completed = c.wait_part_c_a1(Duration::from_millis(5), Duration::from_millis(30));
    let elapsed = start.elapsed();
    assert!(!completed, "claimed A1 exceeding failsafe cap must return false instead of hanging");
    assert!(
        elapsed >= Duration::from_millis(20),
        "Part C must wait for the claimed failsafe cap before returning (elapsed {elapsed:?})"
    );
    assert_eq!(A1_CLAIMED_WAIT_TIMEOUTS.load(Ordering::Relaxed), before + 1);
    assert!(!state().frame.a1_done);

    release_tx.send(()).unwrap();
    stalled.join().unwrap();
    assert!(state().frame.a1_done);
    reset_frame(Frame::default(), false);
}

#[test]
fn a1_taken_from_ring_keeps_c_waiting_across_300ms_stall_and_unclaimed_releases_at_cap() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let _serial = LIGHT_TEST.lock().unwrap();
    let _sync = A1Sync::set(true);

    // 1. Worker takes A1 off the ring, then stalls 300 ms (3x A1_WAIT_CAP) before entering.
    //    Part C must stay blocked until A1 enters and exits, never bolting at 100 ms.
    reset_frame(
        Frame {
            lighting: 1,
            extra: [2, 3, 4, 0],
            ..Frame::default()
        },
        false,
    );
    let mut entries = [0; CAP];
    entries[1..3].copy_from_slice(&[1, 4]);
    let mut ring = Ring {
        entries: &mut entries,
        read: 0,
        count: 2,
        write: 2,
    };
    let job = |s: &State, task| Job {
        task,
        us: 5_000,
        part: s.frame.part(task),
        reserved_left: 2,
        go_flag: false,
        ready: true,
    };
    // Worker 1 takes A1 from the ring (pop_lock -> reorder(false)) and stalls before enter().
    {
        let mut s = state();
        s.reorder(&mut ring, 8, false, HEALTHY, job);
        assert_eq!(pop_head(&mut ring), 1);
        assert!(s.frame.a1_claimed, "A1 must be claimed when taken from the ring");
        assert!(!s.frame.a1_done);
    }
    // Worker 2 takes C from the ring and enters immediately.
    {
        let mut s = state();
        s.reorder(&mut ring, 8, false, HEALTHY, job);
        assert_eq!(pop_head(&mut ring), 4);
    }
    let a1 = light_part(Part::A1);
    let c = light_part(Part::C);
    let unclaimed_before = A1_WAIT_TIMEOUTS.load(Ordering::Relaxed);
    let claimed_before = A1_CLAIMED_WAIT_TIMEOUTS.load(Ordering::Relaxed);
    let (c_entered_tx, c_entered_rx) = mpsc::channel();
    let c_worker = std::thread::spawn(move || {
        let _sync = A1Sync::set(true);
        let _c_exit = c.enter();
        c_entered_tx.send(Instant::now()).unwrap();
    });

    // 300 ms stall between taking A1 off the ring and entering A1.
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        c_entered_rx.try_recv().is_err(),
        "Part C must not run beside A1 during a 300 ms stall between take and enter"
    );
    let a1_exit = a1.enter();
    assert!(
        c_entered_rx.recv_timeout(Duration::from_millis(25)).is_err(),
        "Part C must remain blocked while A1 is running"
    );
    let released_at = Instant::now();
    drop(a1_exit);
    let c_entered_at = c_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("Part C must continue once A1 exits");
    c_worker.join().unwrap();
    assert!(c_entered_at >= released_at);
    assert_eq!(A1_WAIT_TIMEOUTS.load(Ordering::Relaxed), unclaimed_before);
    assert_eq!(A1_CLAIMED_WAIT_TIMEOUTS.load(Ordering::Relaxed), claimed_before);

    // 2. Nobody ever takes A1 off the ring: Part C is released after A1_WAIT_CAP (100 ms).
    reset_frame(
        Frame {
            lighting: 1,
            extra: [2, 3, 4, 0],
            ..Frame::default()
        },
        false,
    );
    assert!(!state().frame.a1_claimed);
    let c = light_part(Part::C);
    let unclaimed_before = A1_WAIT_TIMEOUTS.load(Ordering::Relaxed);
    let claimed_before = A1_CLAIMED_WAIT_TIMEOUTS.load(Ordering::Relaxed);
    let start = Instant::now();
    let _c_exit = c.enter();
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(80) && elapsed < Duration::from_secs(2),
        "unclaimed A1 must release Part C after A1_WAIT_CAP (elapsed {elapsed:?})"
    );
    assert_eq!(A1_WAIT_TIMEOUTS.load(Ordering::Relaxed), unclaimed_before + 1);
    assert_eq!(A1_CLAIMED_WAIT_TIMEOUTS.load(Ordering::Relaxed), claimed_before);

    // 3. Every pop path (batch-hoisted pop, late-pop pick, low headroom) claims A1.
    for case in 0..3 {
        let mut s = State::default();
        s.frame.lighting = 1;
        let mut entries = [0; CAP];
        let (count, headroom) = match case {
            0 => {
                // Batch-hoisted pop (take_hoisted path).
                entries[1..3].copy_from_slice(&[1, 9]);
                s.hoisted[0] = 1;
                s.hoisted_len = 1;
                (2, HEALTHY)
            }
            1 => {
                // Late-pop pick rotates A1 ahead of a light job.
                entries[1..3].copy_from_slice(&[9, 1]);
                s.pops = 8;
                (2, HEALTHY)
            }
            _ => {
                // Low headroom (lookahead == 0) still pops head A1.
                entries[1..3].copy_from_slice(&[1, 9]);
                s.pops = 8;
                (2, Headroom { page_count: 32, unreserved: 4 })
            }
        };
        let mut ring = Ring {
            entries: &mut entries,
            read: 0,
            count,
            write: count,
        };
        s.reorder(&mut ring, 8, false, headroom, |st, task| Job {
            task,
            us: if task == 1 { 5_000 } else { 50 },
            part: st.frame.part(task),
            reserved_left: 2,
            go_flag: false,
            ready: true,
        });
        assert_eq!(ring.entries[ring.slot(0)], 1, "case {case}");
        assert!(s.frame.a1_claimed, "case {case} must claim A1 on pop");
    }
    reset_frame(Frame::default(), false);
}

#[test]
fn a_lost_signal_ends_at_the_cap_and_is_counted_and_timed() {
    use std::time::Duration;
    let _serial = LIGHT_TEST.lock().unwrap();
    reset_frame(Frame::default(), false);
    let b = light_part(Part::B);
    let caps = WAITS.caps.load(Ordering::Relaxed);
    let cap = Duration::from_millis(20);
    assert_eq!(b.wait_for(Gate::BStart, cap, |f| f.a2_done, |_| Some(1)), Some(1));
    assert_eq!(WAITS.caps.load(Ordering::Relaxed), caps + 1);
    assert!(WAITS.longest_us[Gate::BStart as usize].load(Ordering::Relaxed) >= 20_000);

    // A signal that is already there costs neither time nor a cap.
    state().frame.a2_done = true;
    let total = WAITS.total_us[Gate::BStart as usize].load(Ordering::Relaxed);
    b.wait_for(Gate::BStart, Duration::ZERO, |f| f.a2_done, |_| Some(()));
    assert_eq!(WAITS.total_us[Gate::BStart as usize].load(Ordering::Relaxed), total);
    assert_eq!(WAITS.caps.load(Ordering::Relaxed), caps + 1);

    // The frame's end releases a waiter that belongs to it.
    reset_frame(Frame::default(), false);
    assert_eq!(b.wait_for(Gate::BStart, cap, |_| false, |_| Some(())), None);
    assert_eq!(WAITS.caps.load(Ordering::Relaxed), caps + 1);
}

#[test]
fn c_denoises_local_shadows_only_after_a2_chose_the_lights() {
    use std::sync::mpsc;
    use std::time::Duration;
    let _serial = LIGHT_TEST.lock().unwrap();
    for a2_skipped in [false, true] {
        reset_frame(Frame { a1_done: true, dil: Some(1), rt1_ready: true, ..Frame::default() }, false);
        let (a2, c) = (light_part(Part::A2), light_part(Part::C));
        let exit = a2.enter();
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            c.wait(Gate::ShadowMask, |f| f.shadow_lights_set || f.a2_done);
            tx.send(()).unwrap();
        });
        // Everything else A2 publishes is not enough.
        a2.rt_complete(4);
        a2.publish(|f| f.past_46 = true);
        assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
        let mut exit = Some(exit);
        if a2_skipped {
            drop(exit.take());
        } else {
            a2.publish(|f| f.shadow_lights_set = true);
        }
        rx.recv_timeout(Duration::from_secs(4)).unwrap();
        waiter.join().unwrap();
        drop(exit);
    }
    reset_frame(Frame::default(), false);
}

#[test]
fn water_b_empties_the_shared_list_only_after_water_a_read_it() {
    use std::sync::mpsc;
    use std::time::Duration;
    let _serial = LIGHT_TEST.lock().unwrap();
    for early_exit in [false, true] {
        reset_frame(Frame::default(), false);
        let (a, b) = (light_part(Part::WaterA), light_part(Part::WaterB));
        let mut exit = Some(a.enter());
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _exit = b.enter();
            b.wait(Gate::WaterList, |f| f.water_list_read || f.water_a_done);
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
        if early_exit {
            drop(exit.take());
        } else {
            a.publish(|f| f.water_list_read = true);
        }
        rx.recv_timeout(Duration::from_secs(4)).unwrap();
        waiter.join().unwrap();
        drop(exit);
    }
    reset_frame(Frame::default(), false);
}

#[test]
fn a_later_part_makes_no_first_bind_ahead_of_the_part_that_owns_it() {
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;
    let _serial = LIGHT_TEST.lock().unwrap();
    // The earlier part binds the table, or ends without binding it.
    for owner_binds in [true, false] {
        reset_frame(Frame { a1_done: true, dil: Some(1), rt1_ready: true, ..Frame::default() }, false);
        let (a2, b) = (light_part(Part::A2), light_part(Part::B));
        let bytes = Arc::new(AtomicU32::new(0));
        let order = Arc::new(Mutex::new(Vec::new()));
        let bind = |part: &'static str| {
            let (bytes, order) = (bytes.clone(), order.clone());
            move || {
                let written = bytes.clone();
                bind_in_order(
                    0x34,
                    move |_| written.load(Ordering::Acquire) != 0,
                    || {
                        order.lock().unwrap().push(part);
                        bytes.store(1, Ordering::Release);
                        7
                    },
                )
            }
        };
        let exit = a2.enter();
        a2.rt_complete(4);
        a2.publish(|f| f.past_46 = true);
        let (tx, rx) = mpsc::channel();
        let b_bind = bind("B");
        let waiter = std::thread::spawn(move || {
            let _exit = b.enter();
            tx.send(b_bind()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
        if owner_binds {
            assert_eq!(bind("A2")(), 7);
            assert_eq!(rx.recv_timeout(Duration::from_secs(4)).unwrap(), 7);
        }
        drop(exit);
        if !owner_binds {
            assert_eq!(rx.recv_timeout(Duration::from_secs(4)).unwrap(), 7);
        }
        waiter.join().unwrap();
        let expected: &[&str] = if owner_binds { &["A2", "B"] } else { &["B"] };
        assert_eq!(*order.lock().unwrap(), expected);
    }
    reset_frame(Frame::default(), false);
    // Outside a split part nothing waits, and no part waits for a later one.
    assert_eq!(bind_in_order(0x34, |_| false, || 3), 3);
    let rank = |p| [Part::A1, Part::A2, Part::B, Part::C, Part::WaterA, Part::WaterB].iter().position(|&q| q == p);
    for part in [Part::A1, Part::A2, Part::B, Part::C, Part::WaterA, Part::WaterB] {
        for block in 0..62 {
            if let Some(first) = binds_first(part, block) {
                assert!(rank(first) < rank(part), "{part:?} waits for {first:?}");
                assert!(waited_view_table(block), "block {block:#x} must be in waited_view_table");
            }
        }
    }
    for block in 0..62 {
        let any_waits = [Part::A1, Part::A2, Part::B, Part::C, Part::WaterA, Part::WaterB]
            .into_iter()
            .any(|part| binds_first(part, block).is_some());
        assert_eq!(waited_view_table(block), any_waits, "block {block:#x}");
    }
}

#[test]
fn whole_phase_binding_shared_view_table_first_wakes_sleeping_parts_at_once() {
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    let _serial = LIGHT_TEST.lock().unwrap();
    let _sync = A1Sync::set(false);

    // Every split consumer that can sleep at Gate::ViewTable: B, C, WaterB.
    for (producer, consumer, block, enter_whole) in [
        (Part::A2, Part::B, 0x2B, true),
        (Part::A2, Part::B, 0x34, false),
        (Part::B, Part::C, 0x13, true),
        (Part::B, Part::C, 0x15, false),
        (Part::WaterA, Part::WaterB, 0x00, true),
        (Part::WaterA, Part::WaterB, 0x01, false),
        (Part::WaterA, Part::WaterB, 0x0B, true),
        (Part::WaterA, Part::WaterB, 0x34, false),
    ] {
        reset_frame(
            Frame {
                a1_done: true,
                dil: Some(1),
                rt1_ready: true,
                rt4_ready: true,
                past_46: true,
                water_ready: true,
                ..Frame::default()
            },
            false,
        );
        let prod = light_part(producer);
        let cons = light_part(consumer);
        let whole = light_part(Part::Whole);
        let prod_exit = prod.enter();

        let bytes = Arc::new(AtomicU32::new(0));
        let (tx, rx) = mpsc::channel();
        let cons_bytes = bytes.clone();
        let waiter = std::thread::spawn(move || {
            let _sync = A1Sync::set(false);
            let _exit = cons.enter();
            let got = bind_in_order(
                block,
                move |_| cons_bytes.load(Ordering::Acquire) != 0,
                || 11,
            );
            tx.send((got, Instant::now())).unwrap();
        });

        // Confirm the split consumer is sleeping at Gate::ViewTable.
        assert!(
            rx.recv_timeout(Duration::from_millis(40)).is_err(),
            "{consumer:?} should sleep on block {block:#x} while {producer:?} is open"
        );

        // A phase recorded whole binds the block first (both with enter() and with
        // default generation 0) while the producer stays open.
        let whole_bytes = bytes.clone();
        let whole_thread = std::thread::spawn(move || {
            let _whole_exit = enter_whole.then(|| whole.enter());
            let read_bytes = whole_bytes.clone();
            let got = bind_in_order(
                block,
                move |_| read_bytes.load(Ordering::Acquire) != 0,
                || {
                    whole_bytes.store(1, Ordering::Release);
                    9
                },
            );
            assert_eq!(got, 9);
        });
        whole_thread.join().unwrap();

        // The sleeping consumer must wake at once, BEFORE producer exits!
        let woke_start = Instant::now();
        let (got, _) = rx
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_else(|_| {
                panic!(
                    "{consumer:?} stayed stuck on block {block:#x} after Part::Whole bound it"
                )
            });
        assert_eq!(got, 11);
        assert!(
            woke_start.elapsed() < Duration::from_millis(500),
            "{consumer:?} woke too slowly"
        );
        // Producer is still open right here: consumer continued immediately, not on exit.
        assert!(!state().frame.done(producer));
        drop(prod_exit);
        waiter.join().unwrap();
    }

    // Recursive path (where global_table_ordered holds a table lock and calls
    // view_table_written directly after writing a block) also wakes immediately.
    reset_frame(
        Frame {
            a1_done: true,
            dil: Some(1),
            rt1_ready: true,
            rt4_ready: true,
            past_46: true,
            ..Frame::default()
        },
        false,
    );
    let prod_exit = light_part(Part::A2).enter();
    let b = light_part(Part::B);
    let bytes = Arc::new(AtomicU32::new(0));
    let (tx, rx) = mpsc::channel();
    let cons_bytes = bytes.clone();
    let waiter = std::thread::spawn(move || {
        let _exit = b.enter();
        let got = bind_in_order(0x34, move |_| cons_bytes.load(Ordering::Acquire) != 0, || 13);
        tx.send(got).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
    bytes.store(1, Ordering::Release);
    view_table_written(0x34);
    assert_eq!(rx.recv_timeout(Duration::from_millis(500)).unwrap(), 13);
    assert!(!state().frame.a2_done);
    drop(prod_exit);
    waiter.join().unwrap();
    reset_frame(Frame::default(), false);
}

#[test]
fn a_deferred_start_always_leaves_room_for_every_stop_mark() {
    // The unsplit list can be longer than what a split accepts.
    const { assert!(MAX_DEFERRED + 8 <= CAP) };
    const { assert!(MAX_DEFERRED < MAX_PHASES) };
}

#[test]
fn a_summary_comes_once_a_minute_and_starts_a_new_window() {
    use std::time::{Duration, Instant};
    let waits = Waits::new();
    let mut minute = Minute::default();
    let start = Instant::now();
    let split = Frame { lighting: 1, water: 2, ..Frame::default() };
    assert_eq!(minute.count(&split, start, &waits), None);
    waits.record(Gate::BStart, Duration::from_micros(4_000));
    waits.record(Gate::ShadowMask, Duration::from_micros(2_000));
    waits.caps.store(1, Ordering::Relaxed);
    assert_eq!(minute.count(&Frame::default(), start + Duration::from_secs(59), &waits), None);
    let line = minute.count(&split, start + Duration::from_secs(60), &waits).unwrap();
    assert!(
        line.starts_with("60 s: 3 frames, lighting split in 2, water in 2; longest wait 4.0 ms (B start); caps hit 1;"),
        "{line}"
    );
    assert!(line.contains("C shadow mask 0.67, 2.0"), "{line}");
    // Nothing carries over.
    assert_eq!(minute.count(&split, start + Duration::from_secs(119), &waits), None);
    let line = minute.count(&split, start + Duration::from_secs(120), &waits).unwrap();
    assert!(line.starts_with("60 s: 2 frames, lighting split in 2, water in 2; longest wait 0.0 ms"), "{line}");
    assert!(line.contains("caps hit 0;"), "{line}");
}
