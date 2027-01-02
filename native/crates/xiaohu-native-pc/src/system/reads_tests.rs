use super::super::files::tests::{Folder, bytes, stream, threads, went_bad};
use super::*;
use std::fs::OpenOptions;

#[path = "reads_more_tests.rs"]
mod more;

fn read_from(from: Source, stored: usize, packing: Packing, out: &mut [u8]) -> Read {
    Read { from, stored: stored as u32, packing, to: out.as_mut_ptr() as usize, bytes: out.len() as u32, kept: None }
}

/// Whoever holds a lock the others wait for stands with those that read, and then where it stood before. Nobody comes to stand lower by it.
#[test]
fn who_holds_a_lock_does_not_stand_behind_the_games() {
    use windows_sys::Win32::System::Threading::THREAD_PRIORITY_HIGHEST;
    // SAFETY: this thread's own priority.
    let at = || unsafe { GetThreadPriority(GetCurrentThread()) };
    let ours = std::thread::spawn(move || {
        [(THREAD_PRIORITY_BELOW_NORMAL, READS_AT), (THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_HIGHEST)].map(|(own, held)| {
            stand(own);
            (ahead(at), at()) == (held, own)
        })
    });
    assert_eq!(ours.join().unwrap(), [true; 2]);
}

/// What is urgent goes first, and nothing waits for ever.
#[test]
fn every_kind_gets_its_share() {
    let mut lanes = Lanes::default();
    let mut there = [0; 64];
    let left = Arc::new(Left::default());
    let mut add = |lanes: &mut Lanes, lane: usize, n: usize| {
        let read = read_from(Source::Memory(lane + 1), 64, Packing::None, &mut there);
        lanes.add(lane, (0..n).map(|_| Underway::new(read, left.clone())));
    };
    for lane in [SOMETIME, SOON, URGENT] {
        add(&mut lanes, lane, 100);
    }
    let next = |lanes: &mut Lanes| match lanes.next()?.read.from {
        Source::Memory(at) => Some(at - 1),
        Source::File(..) => None,
    };
    assert_eq!(next(&mut lanes), Some(URGENT));
    let mut taken = [1, 0, 0];
    for _ in 1..42 {
        taken[next(&mut lanes).unwrap()] += 1;
    }
    assert!((30..=33).contains(&taken[URGENT]) && (7..=9).contains(&taken[SOON]) && (2..=3).contains(&taken[SOMETIME]), "{taken:?}");
    // Whoever comes back after a while has not saved up for it.
    while next(&mut lanes).is_some() {}
    add(&mut lanes, SOMETIME, 50);
    for _ in 0..40 {
        next(&mut lanes);
    }
    add(&mut lanes, URGENT, 50);
    let first: Vec<_> = (0..12).filter_map(|_| next(&mut lanes)).collect();
    assert!(first.iter().filter(|&&lane| lane == URGENT).count() >= 10 && first.contains(&SOMETIME) || first.iter().all(|&lane| lane == URGENT), "{first:?}");
}

/// The helpers come when many reads wait, for what plays next as well, and are told how urgent it is.
#[test]
fn helpers_come_when_many_wait() {
    let mut lanes = Lanes::default();
    let mut there = [0; 64];
    let left = Arc::new(Left::default());
    let mut add = |lanes: &mut Lanes, lane: usize, n: usize| {
        let read = read_from(Source::Memory(lane + 1), 64, Packing::None, &mut there);
        lanes.add(lane, (0..n).map(|_| Underway::new(read, left.clone())));
    };
    add(&mut lanes, SOON, 11);
    assert!(lanes.next_for_help(12).is_none() && lanes.waiting() == 11);
    add(&mut lanes, SOMETIME, 2);
    assert!(lanes.next_for_help(12).is_some() && lanes.next_for_help(12).is_some() && lanes.next_for_help(12).is_none());
    while lanes.next().is_some() {}
    add(&mut lanes, URGENT, 40);
    assert!((0..29).all(|_| lanes.next_for_help(12).is_some_and(|(lane, _)| lane == URGENT)));
    assert!(lanes.next_for_help(12).is_none() && lanes.waiting() == 11);
}

/// The first of each line counts, whichever line that is.
#[test]
fn it_knows_how_long_the_first_ones_have_waited() {
    let mut lanes = Lanes::default();
    assert_eq!(lanes.longest(), Duration::ZERO);
    let mut there = [0; 64];
    let read = read_from(Source::Memory(1), 64, Packing::None, &mut there);
    let left = Arc::new(Left::default());
    let since = |ago: u64| {
        let one = Underway::new(read, left.clone());
        Underway { since: one.since.checked_sub(Duration::from_millis(ago)).unwrap_or(one.since), ..one }
    };
    lanes.add(URGENT, [since(100), since(0)].into_iter());
    lanes.add(SOMETIME, [since(700)].into_iter());
    assert!((700..5_000).contains(&lanes.longest().as_millis()), "{:?}", lanes.longest());
    lanes.waiting[SOMETIME].clear();
    assert!((100..5_000).contains(&lanes.longest().as_millis()));
}

#[test]
fn a_small_processor_has_helpers_enough_for_its_drive() {
    assert_eq!([2, 3, 4, 6].map(helpers), [4, 4, 4, 6]);
}

#[test]
fn what_is_late_is_not_unpacked_behind_the_game() {
    let (soon, late) = (LATE - Duration::from_millis(1), LATE);
    assert_eq!([SOON, SOMETIME].map(|lane| unpacked_at(true, lane, soon)), [THREAD_PRIORITY_BELOW_NORMAL; 2]);
    assert_eq!([(true, URGENT, soon), (true, SOON, late), (true, SOMETIME, late), (false, SOMETIME, soon)].map(|(h, l, w)| unpacked_at(h, l, w)), [THREAD_PRIORITY_NORMAL; 4]);
}

#[test]
fn anti_starvation_promotes_helpers_at_50ms_on_four_threads_only() {
    let (fresh, past) = (LATE_FEW - Duration::from_millis(1), LATE_FEW);
    assert_eq!([SOON, SOMETIME].map(|lane| unpacked_at_with(true, lane, fresh, true)), [THREAD_PRIORITY_BELOW_NORMAL; 2]);
    assert_eq!([SOON, SOMETIME].map(|lane| unpacked_at_with(true, lane, past, true)), [THREAD_PRIORITY_NORMAL; 2]);
    assert_eq!([SOON, SOMETIME].map(|lane| unpacked_at_with(true, lane, past, false)), [THREAD_PRIORITY_BELOW_NORMAL; 2]);
    assert!(no_starve_for(true, 4) && no_starve_for(true, 2));
    assert!(!no_starve_for(false, 4) && !no_starve_for(true, 5) && !no_starve_for(true, 6) && !no_starve_for(true, 8));
}

#[test]
fn what_has_waited_is_unpacked_beside_the_workers_but_not_by_helpers() {
    let (fresh, past) = (LATE_FEW - Duration::from_millis(1), LATE_FEW);
    let at = |helps, waited| beside_the_workers(helps, waited, THREAD_PRIORITY_NORMAL);
    assert_eq!([at(false, fresh), at(true, fresh), at(true, past), at(true, LATE)], [THREAD_PRIORITY_NORMAL; 4]);
    assert_eq!([at(false, past), at(false, LATE)], [THREAD_PRIORITY_ABOVE_NORMAL; 2]);
}

#[test]
fn it_knows_what_is_being_read_into() {
    let mut places = Places::default();
    places.add(0x10_0000, 1, 0x1000);
    places.add(0x10_0000, 2, 0x100);
    places.add(0x100_0000, 3, 5 << 20);
    let any = |places: &Places, at: usize, bytes: usize| places.any_in(at, bytes);
    assert!(any(&places, 0x10_0FFF, 1) && any(&places, 0xF_FFFF, 2) && any(&places, 0, 0x200_0000));
    assert!(!any(&places, 0x10_1000, 0x1000) && !any(&places, 0xF_0000, 0x1_0000));
    assert!(any(&places, 0x14F_FFFF, 1) && !any(&places, 0x150_0000, 0x1000));
    places.remove(0x10_0000, 1);
    assert!(any(&places, 0x10_00FF, 1) && !any(&places, 0x10_0100, 0xF00));
    places.remove(0x10_0000, 2);
    places.remove(0x100_0000, 3);
    assert!(!any(&places, 0, usize::MAX));
}

/// With a read go those right behind it in its line and its file, up to so many bytes.
#[test]
fn what_lies_behind_a_read_goes_with_it() {
    let folder = Folder::new("behind");
    let [a, b] = ["a.bin", "b.bin"].map(|name| folder.file(name, &bytes(100, 1)).file());
    let mut there = [0; 64];
    let left = Arc::new(Left::default());
    let mut lanes = Lanes::default();
    let mut with = |line: &[(&'static File, u64, usize, Packing)]| {
        lanes = Lanes::default();
        let reads: Vec<_> = line.iter().map(|&(file, at, stored, packing)| read_from(Source::File(file, at), stored, packing, &mut there)).collect();
        lanes.add(URGENT, reads.into_iter().map(|read| Underway::new(read, left.clone())));
        let (lane, first) = lanes.take().unwrap();
        let (paid, all) = (lanes.paid[lane], lanes.behind(lane, &first.read));
        assert_eq!(lanes.paid[lane] - paid, all.iter().map(Underway::cost).sum::<u64>());
        assert_eq!(all.len() + lanes.waiting() + 1, line.len());
        all.len()
    };
    let (stream, plain) = (Packing::Stream, Packing::None);
    // (Up to fifteen bytes between two of them belong to nobody.)
    assert_eq!(with(&[(a, 100, 1000, stream), (a, 1100, 500, plain), (a, 1608, 10, stream), (a, 1618, 9, stream)]), 3);
    // One that lies elsewhere, before it, in it or in another file ends that, though one behind it would fit again.
    for (file, at) in [(a, 9000), (a, 0), (a, 1099), (b, 1100)] {
        assert_eq!(with(&[(a, 100, 1000, stream), (file, at, 100, stream), (a, 1100, 100, stream)]), 0);
    }
    // Large ones are read by themselves, and a texture the console's way always is.
    assert_eq!(with(&(0..20).map(|i| (a, i * 40_000, 40_000, stream)).collect::<Vec<_>>()), 5);
    assert_eq!(with(&[(a, 0, 300_000, stream), (a, 300_000, 100, stream)]), 0);
    assert_eq!(with(&[(a, 0, 100, stream), (a, 100, 100, Packing::Blocks(1)), (a, 200, 100, stream)]), 0);
    assert_eq!(with(&[(a, 0, 100, Packing::Blocks(1)), (a, 100, 100, stream)]), 0);
    // Where the engine's memory is read there is no drive to spare.
    let read = read_from(Source::Memory(1), 64, plain, &mut there);
    lanes = Lanes::default();
    lanes.add(SOON, (0..3).map(|_| Underway::new(read, left.clone())));
    assert!(lanes.behind(SOON, &read).is_empty() && lanes.waiting() == 3);
}

/// Pieces that were read together are as if each had been read by itself, also where one is damaged or the file ends too soon.
#[test]
fn pieces_read_together_end_up_in_their_places() {
    threads();
    let folder = Folder::new("together");
    let whole: Vec<Vec<u8>> = (0..6).map(|i| bytes(20_000 + i * 700, i as u32 + 20)).collect();
    let (mut all, mut places) = (bytes(77, 3), Vec::new());
    for (i, says) in whole.iter().enumerate() {
        let (packed, packing) = if i == 2 { (says.clone(), Packing::None) } else { (stream(says), Packing::Stream) };
        places.push((all.len() as u64, packed.len(), packing));
        all.extend(packed);
        all.extend([0xEE; 9]);
    }
    all.truncate(all.len() - 9);
    let ours = Reads::new(1, None);
    let done = |file: &'static File, count: usize| {
        let left = Arc::new(Left::default());
        left.add(count);
        let mut out: Vec<Vec<u8>> = whole.iter().take(count).map(|says| vec![1; says.len() + 5]).collect();
        let mut reads = out.iter_mut().zip(&places).map(|(out, &(at, stored, packing))| {
            let out = if packing == Packing::None { &mut out[..stored] } else { &mut out[..] };
            Underway::new(read_from(Source::File(file, at), stored, packing, out), left.clone())
        });
        let first = reads.next().unwrap();
        ours.finish_all(first, reads.collect(), &mut Room::default());
        assert!(left.none());
        (out, left.failed.load(SeqCst))
    };
    let right = |out: &[u8], i: usize| out[..whole[i].len()] == whole[i] && out[whole[i].len()..].iter().all(|&byte| byte == if i == 2 { 1 } else { 0 });
    let (out, failed) = done(folder.file("good.bin", &all).file(), 6);
    assert!(failed == 0 && out.iter().enumerate().all(|(i, out)| right(out, i)));
    assert_eq!((ours.counts.reads.load(Relaxed), ours.counts.together.load(Relaxed)), (6, 5));
    // The fourth is damaged: it alone is nought.
    let mut bad = all.clone();
    bad[places[3].0 as usize + 900] ^= 0x40;
    let (out, failed) = done(folder.file("bad.bin", &bad).file(), 6);
    assert!(failed == 1 && out.iter().enumerate().all(|(i, out)| if i == 3 { out.iter().all(|&byte| byte == 0) } else { right(out, i) }));
    // The file ends within the last one: together they cannot be read, the others can.
    let (out, failed) = done(folder.file("short.bin", &all[..all.len() - 50]).file(), 6);
    assert!(failed == 1 && out.iter().enumerate().all(|(i, out)| if i == 5 { out.iter().all(|&byte| byte == 0) } else { right(out, i) }));
    // As the threads do it, with many in line.
    let file = folder.file("many.bin", &all).file();
    let mut out: Vec<Vec<u8>> = (0..600).map(|i| vec![1; whole[i % 6].len()]).collect();
    let good = now(out.iter_mut().enumerate().map(|(i, out)| read_from(Source::File(file, places[i % 6].0), places[i % 6].1, places[i % 6].2, out)).collect());
    assert!(good && out.iter().enumerate().all(|(i, out)| *out == whole[i % 6]));
    assert!(reads().counts.together.load(Relaxed) > 0);
}

/// Bytes come from files and from memory, packed or not, and what is behind the end of a stream is nought.
#[test]
fn reads_end_up_in_their_places() {
    threads();
    let folder = Folder::new("reads");
    let says = bytes(50_000, 11);
    let mut all = bytes(333, 12);
    all.extend(stream(&says));
    let n = all.len() - 333;
    let file = folder.file("a.bin", &all).file();
    let (mut a, mut b, mut c, mut d) = (vec![1; 50_000], vec![1; 60_000], vec![1; 50_000], vec![1; 333]);
    let packed = stream(&says);
    let good = now(vec![
        read_from(Source::File(file, 333), n, Packing::Stream, &mut a),
        read_from(Source::File(file, 333), n, Packing::Stream, &mut b),
        read_from(Source::Memory(packed.as_ptr() as usize), packed.len(), Packing::Stream, &mut c),
        read_from(Source::File(file, 0), 333, Packing::None, &mut d),
    ]);
    assert!(good && a == says && c == says && d == all[..333]);
    assert!(b[..50_000] == says && b[50_000..].iter().all(|&byte| byte == 0));
    // One or two are read by whoever asks.
    a.fill(0);
    assert!(now(vec![read_from(Source::File(file, 333), n, Packing::Stream, &mut a)]) && a == says);
}

/// What cannot be read is nought, whoever waits goes on, and it is counted.
#[test]
fn a_read_that_fails_ends_too() {
    threads();
    let folder = Folder::new("fails");
    let mut all = stream(&bytes(5000, 13));
    all[2000] ^= 0x40;
    let file = folder.file("a.bin", &all).file();
    for ask in [1, 5] {
        let mut out = vec![vec![1; 5000]; ask];
        assert!(!now(out.iter_mut().map(|out| read_from(Source::File(file, 0), all.len(), Packing::Stream, out)).collect()));
        assert!(out.iter().flatten().all(|&byte| byte == 0));
    }
    let mut out = vec![1; 100];
    assert!(!now(vec![read_from(Source::File(file, all.len() as u64 - 50), 100, Packing::None, &mut out)]));
    assert!(out.iter().all(|&byte| byte == 0));
}

/// The player hears of a damaged archive, once, and by the name it has in the game's folder.
#[test]
fn a_damaged_archive_is_told_of_once() {
    threads();
    let folder = Folder::new("damaged");
    let mut all = stream(&bytes(5000, 15));
    let good = folder.file("good.rpf", &all).file();
    let mut out = vec![1; 5000];
    assert!(now(vec![read_from(Source::File(good, 0), all.len(), Packing::Stream, &mut out)]));
    assert!(tell_of(&good.name), "nobody was told of one that is as it should be");
    all[2000] ^= 0x40;
    let (damaged, short) = (folder.file("damaged.rpf", &all).file(), folder.file("short.rpf", &all[..1000]).file());
    assert!(!now(vec![read_from(Source::File(damaged, 0), all.len(), Packing::Stream, &mut out)]));
    assert!(!now(vec![read_from(Source::File(short, 0), all.len(), Packing::Stream, &mut out)]));
    assert!(!tell_of(&damaged.name) && !tell_of(&short.name), "both were told of when they were read");
    assert!(tell_of("g:\\pack\\a.rpf") && !tell_of("g:\\pack\\a.rpf") && !tell_of("pack\\a.rpf"));
    assert!(!tell_of("g:\\a.bin"));
}

/// What went bad in the PC's memory is taken from the drive, and nobody is told that the file is damaged.
#[test]
fn what_is_damaged_in_memory_alone_comes_from_the_drive() {
    threads();
    let folder = Folder::new("bad");
    let was = bytes(5000, 16);
    let mut all = stream(&was);
    folder.file("drive.rpf", &all);
    all[2000] ^= 0x40;
    folder.file("kept.rpf", &all);
    let file = went_bad(&folder.0.join("kept.rpf"), &folder.0.join("drive.rpf"));
    let mut out = vec![1; 5000];
    let ask = |out: &mut Vec<u8>| now(vec![read_from(Source::File(file, 0), all.len(), Packing::Stream, out)]);
    assert!(ask(&mut out) && out == was);
    assert!(tell_of(&file.name), "nobody was told");
}

/// What cannot be read for a moment is read a moment later.
#[test]
fn a_file_that_is_out_of_reach_for_a_moment_is_read_all_the_same() {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LockFileEx, UnlockFile};
    threads();
    let folder = Folder::new("moment");
    let all = bytes(20_000, 14);
    let file = folder.file("a.bin", &all).file();
    // Another one's lock on some of it: reads of that fail, others do not.
    let other = std::fs::File::open(folder.0.join("a.bin")).unwrap();
    let locked = std::thread::scope(|s| {
        // SAFETY: a file that is open, and a structure of numbers.
        unsafe {
            let mut place = std::mem::zeroed();
            assert!(LockFileEx(other.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK, 0, 10_000, 0, &mut place) != 0);
        }
        let before = crate::system::files::AGAIN.load(Relaxed);
        let mut out = vec![1; 1000];
        assert!(now(vec![read_from(Source::File(file, 15_000), 1000, Packing::None, &mut out)]) && out == all[15_000..16_000]);
        let (tells, begins) = std::sync::mpsc::channel();
        let reader = s.spawn(move || {
            let began = Instant::now();
            tells.send(()).unwrap();
            let mut out = vec![1; 20_000];
            let ok = now(vec![read_from(Source::File(file, 0), 20_000, Packing::None, &mut out)]);
            (ok, out, began.elapsed())
        });
        begins.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        // SAFETY: as above.
        assert!(unsafe { UnlockFile(other.as_raw_handle(), 0, 0, 10_000, 0) } != 0);
        let (ok, out, took) = reader.join().unwrap();
        assert!(ok && out == all, "it was given up");
        assert!(crate::system::files::AGAIN.load(Relaxed) >= before + 2);
        took
    });
    assert!(locked >= std::time::Duration::from_millis(60), "{locked:?}");
}

/// Many at once from many threads: all of them right, and nothing is left on the way.
#[test]
fn many_threads_ask_at_once() {
    threads();
    let folder = Folder::new("crowd");
    let says = bytes(1 << 20, 14);
    let file = folder.file("a.bin", &says).file();
    std::thread::scope(|scope| {
        for t in 0..6u32 {
            let says = &says;
            scope.spawn(move || {
                let mut out = vec![0u8; 64 * 3000];
                for round in 0..20u32 {
                    out.fill(0);
                    let from = |i: usize| (bytes(4, t * 1000 + round * 70 + i as u32)[1] as usize * 3989 + i * 7) % ((1 << 20) - 3000);
                    let left = Arc::new(Left::default());
                    let reads: Vec<_> = out.chunks_mut(3000).enumerate().map(|(i, out)| read_from(Source::File(file, from(i) as u64), 3000, Packing::None, out)).collect();
                    left.add(reads.len());
                    let first = reads[0].to;
                    start((t % 3) as usize, reads.into_iter().map(|read| Underway::new(read, left.clone())).collect());
                    left.wait();
                    assert!(!into(first, 64 * 3000), "round {round}");
                    for (i, out) in out.chunks(3000).enumerate() {
                        assert!(out == &says[from(i)..from(i) + 3000], "thread {t}, round {round}, read {i}");
                    }
                }
            });
        }
    });
}

/// What was prepared comes as unpacking gives it, to the byte: one by one, with one read for several, for many threads at once, where one has gone bad, and where the
/// whole of it can no longer be read. The game's own file is there for all of that.
#[test]
fn what_was_prepared_is_what_unpacking_gives() {
    use super::super::prepared::Writer;

    let folder = Folder::new("prepared-reads");
    let whole: Vec<Vec<u8>> = (0..8).map(|i| bytes(20_000 + i * 700, i as u32 + 40)).collect();
    let (mut all, mut places) = (bytes(512, 3), Vec::new());
    for says in &whole {
        let packed = stream(says);
        places.push((all.len() as u64, packed.len()));
        all.extend(packed);
        all.resize(all.len().next_multiple_of(256), 0);
    }
    let file = folder.file("a.ttpf", &all).file();
    let kept = folder.0.join("kept");
    // (Each has more room than its stream has bytes: the rest is nought, whoever brings it.)
    let room = |i: usize| vec![1; whole[i].len() + 300];
    let read = |i: usize, out: &mut [u8]| read_from(Source::File(file, places[i].0), places[i].1, Packing::Stream, out);
    {
        let mut to = Writer::open(&kept).unwrap();
        for (i, says) in whole.iter().enumerate() {
            let read = read(i, &mut room(i));
            let id = super::super::prepared::id(file, places[i].0, read.stored, read.bytes, read.packing).unwrap();
            assert!(to.lay(id, says).unwrap());
        }
        to.seal().unwrap();
    }
    let start = || {
        let ours = Reads::new(1, None);
        let prepared = Prepared::new(kept.clone(), 0);
        drop(prepared.begin());
        assert!(ours.prepared.set(prepared).is_ok());
        ours
    };
    // Reads all of them, says how many came from what was prepared.
    let run = |ours: &Reads, together: bool| {
        let left = Arc::new(Left::default());
        left.add(whole.len());
        let mut out: Vec<Vec<u8>> = (0..whole.len()).map(room).collect();
        let reads = out.iter_mut().enumerate().map(|(i, out)| {
            let read = read(i, out);
            Underway::new(Read { kept: ours.prepared.get().and_then(|prepared| prepared.look(&read)), ..read }, left.clone())
        });
        let reads: Vec<Underway> = reads.collect();
        let kept = reads.iter().filter(|one| one.read.kept.is_some()).count();
        if together {
            // As the threads take them: all that lie one behind the other.
            let mut lanes = Lanes::default();
            lanes.add(SOON, reads.into_iter());
            while let Some((lane, first)) = lanes.take() {
                let behind = lanes.behind(lane, &first.read);
                assert!(kept < whole.len() || behind.len() == whole.len() - 1, "{}", behind.len());
                ours.finish_all(first, behind, &mut Room::default());
            }
        } else {
            reads.into_iter().for_each(|one| ours.finish(one, None, &mut Room::default()));
        }
        assert!(left.none() && left.failed.load(SeqCst) == 0);
        for (i, (out, says)) in out.iter().zip(&whole).enumerate() {
            assert!(out[..says.len()] == says[..] && out[says.len()..].iter().all(|&byte| byte == 0), "{i}, {together}");
        }
        kept
    };
    let ours = start();
    assert_eq!([run(&ours, false), run(&ours, true)], [8, 8]);
    assert_eq!(ours.counts.kept.load(Relaxed), 16);
    std::thread::scope(|s| {
        for t in 0..6 {
            let (ours, run) = (&ours, &run);
            s.spawn(move || (0..40).for_each(|n| assert_eq!(run(ours, (n + t) % 2 == 0), 8)));
        }
    });
    assert_eq!(ours.counts.kept.load(Relaxed), 16 + 6 * 40 * 8);
    drop(ours);
    // One that is not what it was is unpacked, whichever way it comes, and is not asked for again.
    let data = kept.join("part-000.bin");
    let good = std::fs::read(&data).unwrap();
    let mut bad = good.clone();
    bad[64 + whole[0].len().next_multiple_of(64) + 900] ^= 0x40;
    std::fs::write(&data, &bad).unwrap();
    for together in [true, false] {
        let ours = start();
        assert_eq!([run(&ours, together), run(&ours, true), run(&ours, false)], [8, 7, 7]);
        assert_eq!(ours.counts.kept.load(Relaxed), 21);
    }
    // The data became shorter while the game runs: all is unpacked.
    std::fs::write(&data, &good).unwrap();
    for together in [true, false] {
        let ours = start();
        OpenOptions::new().write(true).open(&data).unwrap().set_len(64).unwrap();
        run(&ours, together);
        assert_eq!((run(&ours, together), ours.counts.kept.load(Relaxed)), (0, 0));
        std::fs::write(&data, &good).unwrap();
    }
}

/// `XIAOHU_NATIVE_READS_BURST=1` lowers `help_from` to `threads`, caps packed coalescing to 128 KiB stored while keeping
/// prepared coalescing at 1 MiB, lets helpers join 12-piece bursts, and produces byte-identical output to default mode.
#[test]
fn burst_mode_wakes_helpers_earlier_caps_packed_batch_and_matches_old_byte_for_byte() {
    let folder = Folder::new("reads-burst");
    let whole: Vec<Vec<u8>> = (0..12).map(|i| bytes(40_000 + (i % 3) * 1024, i as u32 + 120)).collect();
    let (mut all, mut places) = (bytes(64, 5), Vec::new());
    for (i, says) in whole.iter().enumerate() {
        let (packed, packing) = if i == 5 { (says.clone(), Packing::None) } else { (stream(says), Packing::Stream) };
        places.push((all.len() as u64, packed.len(), packing));
        all.extend(packed);
        all.extend([0xEE; 8]);
    }
    all.truncate(all.len() - 8);
    let file = folder.file("burst.bin", &all).file();

    let plain = Reads::with_burst(4, None, false);
    let burst = Reads::with_burst(4, None, true);
    assert_eq!((burst.help_from, burst.packed_together), (4, Lanes::TOGETHER_BURST));
    assert_eq!(plain.packed_together, Lanes::TOGETHER);
    assert!(plain.help_from >= 8);

    // 20 adjacent 40 KiB packed pieces: default coalesces 5 behind (6 total <= 256 KiB), burst coalesces 2 behind (3 total <= 128 KiB).
    let mut scratch = [0u8; 64];
    let left_cap = Arc::new(Left::default());
    let mut behind_count = |cap: u64| {
        let mut lanes = Lanes::default();
        let reads = (0..20u64).map(|i| Underway::new(read_from(Source::File(file, i * 40_000), 40_000, Packing::Stream, &mut scratch), left_cap.clone()));
        lanes.add(SOON, reads);
        let (lane, first) = lanes.take().unwrap();
        lanes.behind_up_to(lane, &first.read, cap).len()
    };
    assert_eq!((behind_count(Lanes::TOGETHER), behind_count(Lanes::TOGETHER_BURST)), (5, 2));

    // Run the same 12-piece burst through default vs burst mode and hold outputs byte for byte.
    let run_mode = |ours: &Reads| {
        let left = Arc::new(Left::default());
        left.add(whole.len());
        let mut out: Vec<Vec<u8>> = whole.iter().map(|s| vec![0xAA; s.len()]).collect();
        let reads = out.iter_mut().zip(&places).map(|(buf, &(at, stored, packing))| {
            Underway::new(read_from(Source::File(file, at), stored, packing, buf), left.clone())
        });
        let mut lanes = Lanes::default();
        lanes.add(SOON, reads);
        let mut room = Room::for_worker();
        room.unpacks_at = Some(THREAD_PRIORITY_BELOW_NORMAL);
        let mut helper_batches = 0usize;
        while lanes.waiting() > 0 {
            let taken = if let Some(pair) = lanes.next_for_help(ours.help_from) {
                helper_batches += 1;
                pair
            } else {
                lanes.take().unwrap()
            };
            let (lane, first) = taken;
            let behind = if lanes.waiting() > ours.enough { lanes.behind_up_to(lane, &first.read, ours.packed_together) } else { Vec::new() };
            if behind.is_empty() {
                ours.finish(first, None, &mut room);
            } else {
                ours.finish_all(first, behind, &mut room);
            }
        }
        assert!(left.none() && left.failed.load(SeqCst) == 0);
        assert_eq!(ours.counts.reads.load(Relaxed), whole.len() as u64);
        (out, helper_batches)
    };

    let (old_out, _) = run_mode(&plain);
    let (new_out, burst_helpers) = run_mode(&burst);
    assert_eq!(new_out, old_out);
    assert_eq!(new_out, whole);
    assert!(burst_helpers > 0, "helpers must join a 12-piece burst when burst mode is active");
}

#[test]
fn stream_yield_bounds_read_deferral_and_lowers_unpack_priority_until_late() {
    let young = YIELD_MAX_AGE - Duration::from_millis(1);
    assert!(should_yield_read(true, 1, Duration::ZERO));
    assert!(should_yield_read(true, YIELD_MAX_WAITING - 1, young));
    assert!(!should_yield_read(false, 1, Duration::ZERO), "off when stream_yield is inactive");
    assert!(!should_yield_read(true, YIELD_MAX_WAITING, Duration::ZERO), "backlog cap wakes reads");
    assert!(!should_yield_read(true, 1, YIELD_MAX_AGE), "age cap prevents late textures");

    let fresh = LATE - Duration::from_millis(1);
    assert_eq!(unpacked_at_yielding(THREAD_PRIORITY_NORMAL, true, fresh, LATE), THREAD_PRIORITY_BELOW_NORMAL);
    assert_eq!(unpacked_at_yielding(THREAD_PRIORITY_NORMAL, true, LATE, LATE), THREAD_PRIORITY_NORMAL);
    assert_eq!(unpacked_at_yielding(THREAD_PRIORITY_NORMAL, false, fresh, LATE), THREAD_PRIORITY_NORMAL);
    assert_eq!(unpacked_at_yielding(THREAD_PRIORITY_BELOW_NORMAL, false, fresh, LATE), THREAD_PRIORITY_BELOW_NORMAL);
    assert!(reads_use_slow(true, SOON, fresh));
    assert!(!reads_use_slow(false, SOON, Duration::ZERO), "initial loading uses all cores");
    assert!(!reads_use_slow(true, URGENT, Duration::ZERO), "urgent synchronous reads escape slow cores");
    assert!(!reads_use_slow(true, SOON, LATE), "backed-up reads escape slow cores");
}
