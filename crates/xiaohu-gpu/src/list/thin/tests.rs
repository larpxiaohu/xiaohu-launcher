//! Deferred list translation (`XIAOHU_THIN_LISTS`): the stream, the waits,
//! what is taken at the call, and the table.

use super::*;
use std::sync::atomic::AtomicU32;

/// The switches of this module take every word of a switch, in quotes too, and
/// their old name where the new one is empty: each through its shipped reader.
#[test]
fn the_thin_switches_are_read_as_every_other_switch() {
    const CHILD: &str = "TEST_THIN_WORDS";
    const SWITCHES: [&str; 5] = ["THIN_BIND", "THIN_SELF", "THIN_LOAD", "THIN_SUBMIT_ORDER", "THIN_CHECK"];
    let Ok(expect) = std::env::var(CHILD) else {
        let test = std::thread::current().name().unwrap().to_owned();
        for (new, old, expect) in [
            ("1", "0", "on"),
            (" OFF ", "1", "off"),
            ("\"0\"", "1", "off"),
            ("", "0", "off"),
            ("", "yes", "on"),
            ("\"\"", "\"1\"", "on"),
            ("", "", "unset"),
            ("2", "1", "unset"),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            for name in SWITCHES {
                child.env(format!("XIAOHU_{name}"), new).env(format!("VICTORY_{name}"), old);
            }
            let out = child.args(["--exact", &test]).env(CHILD, expect).output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{new:?} and {old:?}: {said}");
        }
        return;
    };
    let on = (expect != "unset").then_some(expect == "on");
    assert_eq!([bind_asked(), self_asked()], [on; 2]);
    assert_eq!([load_asked(), submit_order_asked(), check::start()], [on == Some(true); 3]);
}

#[test]
fn the_lists_asked_for_are_read_in_quotes_and_by_the_old_name() {
    let said = |new: &str, old: &str| first_said(&[new.to_owned(), old.to_owned()]).to_owned();
    assert_eq!(said("lighting", "1"), "lighting");
    assert_eq!(said(" \"phases:1,11\" ", "0"), "phases:1,11");
    assert_eq!(said("", "1"), "1");
    assert_eq!(said("\"\"", "\"lighting\""), "lighting");
    assert_eq!(said("", " "), "");
}

#[test]
fn submit_order_promotes_only_queued_recordings_in_batch_order() {
    let lists = (0..5).map(|_| thin_list()).collect::<Vec<_>>();
    let recs = lists.iter().map(|list| front(list).rec().clone()).collect::<Vec<_>>();
    let mut ready = Ready {
        lists: recs[..4].iter().cloned().collect(),
        has_reserve: false,
        waiting_regular: 0,
        early_large: EarlyLarge::Off,
    };
    // Recording 4 has left the queue. Repeating 3 must not displace another recording.
    ready.prioritize(&[(recs[3].clone(), 1), (recs[4].clone(), 1), (recs[3].clone(), 1), (recs[1].clone(), 1)]);
    assert_eq!(ready.lists.len(), 4);
    for (queued, expected) in ready.lists.iter().zip([3, 1, 0, 2]) {
        assert!(Arc::ptr_eq(queued, &recs[expected]));
    }
}

#[test]
fn submit_order_budget_applies_to_the_whole_batch() {
    let lists = (0..16).map(|_| thin_list()).collect::<Vec<_>>();
    let recs = lists.iter().map(|list| front(list).rec().clone()).collect::<Vec<_>>();
    let mut ready = Ready {
        lists: recs.iter().cloned().collect(),
        has_reserve: false,
        waiting_regular: 0,
        early_large: EarlyLarge::Off,
    };
    let mut pending = recs.iter().rev().map(|r| (r.clone(), 1)).collect::<Vec<_>>();
    pending.push((recs[0].clone(), 1));
    ready.prioritize(&pending);
    assert_eq!(ready.lists.len(), recs.len());
    assert!(ready.lists.iter().zip(&recs).all(|(a, b)| Arc::ptr_eq(a, b)));
    pending.pop();
    ready.prioritize(&pending);
    assert_eq!(ready.lists.len(), recs.len());
    assert!(ready.lists.iter().zip(recs.iter().rev()).all(|(a, b)| Arc::ptr_eq(a, b)));
}

#[test]
fn submit_order_distinguishes_recordings_of_a_reused_list() {
    let list = thin_list();
    let other = thin_list();
    let f = front(&list);
    let old = f.rec().clone();
    f.end();
    f.begin(this_of(&list));
    let current = f.rec().clone();
    let unrelated = front(&other).rec().clone();
    assert_eq!(old.list, current.list);

    let mut ready = Ready {
        lists: VecDeque::from([old.clone(), unrelated.clone(), current.clone()]),
        has_reserve: false,
        waiting_regular: 0,
        early_large: EarlyLarge::Off,
    };
    ready.prioritize(&[(current.clone(), 1)]);
    for expected in [current, old, unrelated] {
        assert!(Arc::ptr_eq(&ready.lists.pop_front().unwrap(), &expected));
    }
    assert!(ready.lists.is_empty());
}

#[test]
fn submit_order_reprioritizes_remaining_work_after_a_worker_dequeues() {
    let lists = (0..5).map(|_| thin_list()).collect::<Vec<_>>();
    let recs = lists.iter().map(|list| front(list).rec().clone()).collect::<Vec<_>>();
    let mut ready = Ready {
        lists: recs.iter().cloned().collect(),
        has_reserve: false,
        waiting_regular: 0,
        early_large: EarlyLarge::Off,
    };
    ready.prioritize(&[(recs[3].clone(), 1), (recs[2].clone(), 1)]);
    assert!(Arc::ptr_eq(&ready.lists.pop_front().unwrap(), &recs[3]));

    // The next batch also needs the recording already taken by the worker.
    ready.prioritize(&[(recs[3].clone(), 2), (recs[4].clone(), 1), (recs[0].clone(), 1)]);
    for index in [4, 0, 2, 1] {
        assert!(Arc::ptr_eq(&ready.lists.pop_front().unwrap(), &recs[index]));
    }
    assert!(ready.lists.is_empty());
}

#[test]
fn merged_draw_max_keeps_the_exact_ordered_record_range() {
    let a = [1, 2, 3, 16, 0, 8];
    let b = [1, 3, 3, 56, 0, 4];
    assert_eq!(merged_draw_max(&a, &b, 20, 116), Some(5));
    assert_eq!(merged_draw_max(&a, &b, 20, 115), None);
    assert_eq!(merged_draw_max(&b, &a, 20, 116), None);
    let mut counted = a;
    counted[4] = 1;
    assert_eq!(merged_draw_max(&counted, &b, 20, 116), None);
    for stride in [0, 13, 24] {
        assert_eq!(merged_draw_max(&a, &b, stride, 1024), None);
    }
    for (field, value) in [(0, 7), (1, 0), (2, 9), (3, 52), (3, 60), (4, 1)] {
        let mut changed = b;
        changed[field] = value;
        assert_eq!(merged_draw_max(&a, &changed, 20, 1024), None);
    }
}

#[test]
fn merged_draw_max_rejects_overflow() {
    let a = [1, u64::from(u32::MAX), 3, 0, 0, 0];
    let b = [1, 1, 3, a[1] * 16, 0, 0];
    assert_eq!(merged_draw_max(&a, &b, 16, u64::MAX), None);
    let a = [1, 1, 3, u64::MAX - 15, 0, 0];
    assert_eq!(merged_draw_max(&a, &b, 16, u64::MAX), None);
}

#[test]
fn merged_draw_lookahead_stops_at_publication_and_command_boundaries() {
    let mut block = Block::new(16);
    let base = block.words;
    let r = Reader { block: &mut *block, pos: 1, total: 8, frame: 0, scope: None, fills: Vec::new() };
    let payload = [4u64, 2, 7, 64, 0, 0];
    // SAFETY: two complete packets fit at position one, with no other writer.
    unsafe {
        base.add(1).write((6u64 << 16) | u64::from(EXECUTE_INDIRECT));
        std::ptr::copy_nonoverlapping(payload.as_ptr(), base.add(2), 6);
        std::ptr::copy_nonoverlapping(base.add(1), base.add(8), 7);
        base.add(15).write(u64::from(NEXT));
    }
    assert_eq!(r.following_indirect(14).count(), 0);
    assert_eq!(r.following_indirect(15).next(), Some(&payload));
    assert_eq!(r.following_indirect(21).count(), 1);
    assert_eq!(r.following_indirect(22).count(), 2);
    assert_eq!(r.following_indirect(100).count(), 2);
    for op in [NEXT, FRAME, SCOPE, TOPOLOGY] {
        // SAFETY: the previous borrow of the packet ended.
        unsafe { base.add(1).write(u64::from(op)) };
        assert_eq!(r.following_indirect(22).count(), 0);
    }
}

#[test]
fn merged_draw_max_accepts_the_last_record_without_wrapping() {
    let stride = 20u32;
    let bytes = u64::MAX - 3;
    let count = u64::from(u32::MAX);
    let start = bytes - count * u64::from(stride);
    let prefix = [1, count - 2, 3, start, 0, 0];
    let tail = [1, 2, 3, bytes - 40, 0, 0];

    assert_eq!(merged_draw_max(&prefix, &tail, stride, bytes), Some(u32::MAX));
    assert_eq!(merged_draw_max(&prefix, &tail, stride, bytes - 1), None);
    let mut beyond_address_space = tail;
    beyond_address_space[1] += 1;
    let mut shorter_prefix = prefix;
    shorter_prefix[1] -= 1;
    shorter_prefix[3] += 20;
    assert_eq!(merged_draw_max(&shorter_prefix, &beyond_address_space, stride, u64::MAX), None);
}

#[test]
fn merged_draw_lookahead_preserves_order_across_publications_and_stops_at_block_link() {
    let mut writer = Front::new();
    writer.begin(std::ptr::null());
    // SAFETY: begin installed the first block and writer owns its recording.
    let cap = unsafe { (*writer.block).cap };
    let slots = (cap - 1) / INDIRECT_PACKET_WORDS;
    let packet = |i: usize| [0, 1, 0, i as u64 * 16, 0, 0];
    for i in 0..slots - 2 {
        writer.raw(EXECUTE_INDIRECT, &packet(i), &[]);
    }
    let reader = Reader { block: writer.block, pos: writer.pos, total: writer.written, frame: 0, scope: None, fills: Vec::new() };
    writer.raw(EXECUTE_INDIRECT, &packet(slots - 2), &[]);
    writer.publish();
    let first_target = writer.rec().published.load(Ordering::Acquire);
    writer.raw(EXECUTE_INDIRECT, &packet(slots - 1), &[]);
    writer.raw(EXECUTE_INDIRECT, &packet(slots), &[]);
    writer.publish();
    let full_target = writer.rec().published.load(Ordering::Acquire);
    assert_ne!(reader.block, writer.block);
    assert_eq!(reader.following_indirect(first_target).copied().collect::<Vec<_>>(), [packet(slots - 2)]);
    assert_eq!(
        reader.following_indirect(full_target).copied().collect::<Vec<_>>(),
        [packet(slots - 2), packet(slots - 1)]
    );
    let next = Reader { block: writer.block, pos: 0, total: full_target - 7, frame: 0, scope: None, fills: Vec::new() };
    assert_eq!(next.following_indirect(full_target).copied().collect::<Vec<_>>(), [packet(slots)]);
}

#[test]
fn camera_dump_replays_every_indirect_packet_even_when_merging_is_enabled() {
    let words = 3 * INDIRECT_PACKET_WORDS;
    let mut block = Block::new(words);
    let stream = unsafe { std::slice::from_raw_parts_mut(block.words, words) };
    for (i, packet) in stream.chunks_exact_mut(INDIRECT_PACKET_WORDS).enumerate() {
        packet.copy_from_slice(&[6 << 16 | u64::from(EXECUTE_INDIRECT), 1, 1, 3, i as u64 * 20, 0, 0]);
    }
    let mut r = Reader { block: &mut *block, pos: 0, total: 0, frame: 0, scope: None, fills: Vec::new() };
    let mut offsets = Vec::new();
    translate_packets::<true>(&mut r, words as u64, true, |_, _| panic!("merged during camera dump"),
        |_, op, packet| {
            assert_eq!(op, EXECUTE_INDIRECT);
            offsets.push(packet[3]);
            false
        });
    assert_eq!(offsets, [0, 20, 40]);
}

#[test]
fn merged_draw_failed_execution_replays_each_packet_once() {
    for count in [128, 256] {
        // Two compatible packets after the rejected range can still merge.
        let words = (count + 2) * INDIRECT_PACKET_WORDS;
        let mut block = Block::new(words);
        // SAFETY: the block is exclusively owned and contains exactly this many words.
        let stream = unsafe { std::slice::from_raw_parts_mut(block.words, words) };
        for (i, packet) in stream.chunks_exact_mut(INDIRECT_PACKET_WORDS).enumerate() {
            let signature = if i < count { 1 } else { 2 };
            packet.copy_from_slice(&[6 << 16 | u64::from(EXECUTE_INDIRECT), signature, 1, 3, i as u64 * 20, 0, 0]);
        }
        let mut r = Reader { block: &mut *block, pos: 0, total: 0, frame: 0, scope: None, fills: Vec::new() };
        let mut inspected = 0;
        let mut rejected = 0;
        let saved = translate_packets::<false>(&mut r, words as u64, true, |r, first| {
            inspected += 1;
            let extra = r.following_indirect(words as u64).take_while(|packet| {
                inspected += 1;
                packet[0] == first[0]
            }).count();
            Some(if first[0] == 1 { MergeRun::Replay(extra) } else { MergeRun::Executed(extra) })
        }, |_, op, packet| {
            assert_eq!(op, EXECUTE_INDIRECT);
            assert_eq!(packet[0], 1);
            assert_eq!(packet[3], rejected as u64 * 20);
            rejected += 1;
            false
        });
        assert_eq!(saved, 1);
        assert_eq!(rejected, count);
        assert_eq!(inspected, count + 3);
        assert_eq!(r.total, words as u64);
    }
}

/// A title list with no host list (calls reach the methods and do nothing
/// on a GPU) whose calls are written down.
fn thin_list() -> Box<List> {
    let mut list = Box::new(List {
        object: Object::new(&super::super::NEWER_LIST_FUNCTIONS),
        kind: 0,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        host: None,
        state: Default::default(),
        earlier: Vec::new(),
        gate: Vec::new(),
        taken: std::sync::atomic::AtomicBool::new(false),
        reset_at: std::sync::atomic::AtomicU64::new(0),
        turn: Default::default(),
        worked: std::sync::atomic::AtomicBool::new(false),
        syncs: std::sync::atomic::AtomicU32::new(0),
        open_events: std::sync::Mutex::new(OpenEvents::default()),
        cut_units: 0,
        row: Default::default(),
        lane: Default::default(),
        lane_back: None,
        beside_last: false,
        thin: AtomicPtr::new(std::ptr::null_mut()),
    });
    let this: This = std::ptr::from_ref::<List>(&list).cast();
    let front = Box::into_raw(Front::new());
    *list.thin.get_mut() = front;
    // SAFETY: just made.
    unsafe { (*front).begin(this) };
    list
}

fn this_of(list: &List) -> This {
    std::ptr::from_ref(list).cast()
}

fn front(list: &List) -> &mut Front {
    // SAFETY: made by `thin_list`.
    unsafe { &mut *list.thin.load(Ordering::Relaxed) }
}

/// The calls written so far (published first), as (op, words), without
/// the frame and phase marks.
fn calls(list: &List) -> Vec<(u16, Vec<u64>)> {
    let f = front(list);
    f.publish();
    let rec = f.rec().clone();
    let (mut block, mut pos, mut total) = (rec.first, 0usize, 0u64);
    let mut out = Vec::new();
    while total < rec.published.load(Ordering::Acquire) {
        // SAFETY: published words of the recording's blocks.
        let head = unsafe { (*block).words.add(pos).read() };
        let (op, len) = ((head & 0xffff) as u16, (head >> 16) as usize);
        if op == NEXT {
            // SAFETY: linked before the words past it were published.
            block = unsafe { (*block).next.load(Ordering::Acquire) };
            pos = 0;
            total += 1;
            continue;
        }
        // SAFETY: as above.
        let w = unsafe { std::slice::from_raw_parts((*block).words.add(pos + 1), len) }.to_vec();
        pos += 1 + len;
        total += 1 + len as u64;
        if op != FRAME && op != SCOPE {
            out.push((op, w));
        }
    }
    out
}

/// Translating threads for the tests that want them (once per run).
fn with_threads() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    // Exercise one regular and one reserve in the concurrent submit tests.
    STARTED.call_once(|| {
        assert_eq!(start(2, false, true, false, false).map(|n| n.get()), Some(2));
    });
}

#[test]
fn worker_start_all_failures_disable_thin_recording() {
    let mut attempts = 0;
    let pool = start_workers(4, true, |_, reserve| {
        attempts += 1;
        assert!(!reserve);
        Err(std::io::ErrorKind::WouldBlock.into())
    });
    assert_eq!(attempts, 4);
    assert_eq!(pool, None);
}

#[test]
fn worker_start_partial_pool_counts_successes_and_fills_regular_slots_first() {
    let mut roles = Vec::new();
    let pool = start_workers(5, true, |i, reserve| {
        roles.push(reserve);
        if i == 0 { Err(std::io::ErrorKind::WouldBlock.into()) } else { Ok(()) }
    });
    assert_eq!(roles, [false, false, false, false, true]);
    assert_eq!(pool.map(|n| n.get()), Some(4));
}

#[test]
fn load_reserves_only_take_backlogged_work() {
    let list = thin_list();
    let mut ready = Ready {
        lists: VecDeque::new(),
        has_reserve: true,
        waiting_regular: 1,
        early_large: EarlyLarge::Off,
    };
    assert!(!ready.can_take(false));
    assert!(!ready.can_take(true));
    ready.lists.push_back(front(&list).rec().clone());
    assert!(ready.can_take(false));
    assert!(!ready.can_take(true));
    ready.lists.push_back(front(&list).rec().clone());
    assert!(ready.can_take(true));
    ready.lists.pop_front();
    ready.waiting_regular = 0;
    assert!(ready.can_take(true));
}

#[test]
fn thin_load_reserves_leave_one_recording_per_waiting_regular() {
    let list = thin_list();
    let rec = front(&list).rec().clone();
    let mut ready = Ready {
        lists: VecDeque::from(vec![rec; 3]),
        has_reserve: true,
        waiting_regular: 2,
        early_large: EarlyLarge::Off,
    };
    assert!(ready.can_take(true));
    ready.lists.pop_front();
    assert!(!ready.can_take(true));
    assert!(ready.can_take(false));
    ready.waiting_regular += 1;
    assert!(!ready.can_take(true));
    ready.waiting_regular = 1;
    assert!(ready.can_take(true));
}

#[test]
fn thin_load_batch_submission_preserves_each_lists_uploads_across_an_open_prefix() {
    with_threads();
    let lists = [thin_list(), thin_list(), thin_list()];
    let handles = lists.each_ref().map(|list| this_of(list));
    let mut addresses = [Vec::new(), Vec::new(), Vec::new()];
    for _ in 0..8 {
        for (i, &this) in handles.iter().enumerate() {
            let address = t_allocate_upload(this, 16, 16);
            assert!(!address.is_null());
            addresses[i].push(address as usize);
        }
    }
    assert_eq!(t_close(handles[0]), S_OK);
    assert_eq!(t_close(handles[2]), S_OK);
    let batch = [handles[2], handles[1], handles[0], handles[1]];
    submitted(&batch);
    for (i, list) in lists.iter().enumerate() {
        let f = front(list);
        assert_eq!(f.rec().translated.load(Ordering::Acquire), f.written);
        assert_eq!(f.rec().done.load(Ordering::Acquire), i != 1);
    }

    let last = t_allocate_upload(handles[1], 16, 16);
    assert!(!last.is_null());
    addresses[1].push(last as usize);
    assert_eq!(t_close(handles[1]), S_OK);
    submitted(&batch);
    for (list, expected) in lists.iter().zip(addresses) {
        assert!(front(list).rec().done.load(Ordering::Acquire));
        let uploads = list.uploads.lock().unwrap();
        assert_eq!(uploads.len(), expected.len());
        for (block, address) in uploads.iter().zip(expected) {
            let start = block.as_ptr() as usize;
            assert!((start..start + block.len()).contains(&address));
        }
    }
}

#[test]
fn calls_round_trip_across_blocks_with_odd_sized_bytes() {
    let list = thin_list();
    let f = front(&list);
    let mut expected = Vec::new();
    for i in 0..3000u64 {
        // 1 to 23 bytes, not a whole number of words.
        let blob: Vec<u8> = (0..(i % 23 + 1) as u8).map(|b| b.wrapping_mul(7).wrapping_add(i as u8)).collect();
        f.put(VIEWPORTS, &[i, !i], &[blob.as_slice()]);
        let mut words = vec![i, !i];
        let mut padded = blob.clone();
        padded.resize(blob.len().div_ceil(8) * 8, 0);
        words.extend(padded.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())));
        expected.push((VIEWPORTS, words));
    }
    // One call larger than a block: a block of its own.
    let big: Vec<u64> = (0..(BLOCK_WORDS as u64 + 100)).collect();
    f.put(CONSTANTS, &big, &[]);
    expected.push((CONSTANTS, big));
    f.put(TOPOLOGY, &[4], &[]);
    expected.push((TOPOLOGY, vec![4]));
    let got = calls(&list);
    assert_eq!(got.len(), expected.len());
    assert!(got == expected, "the calls read back differ from those written");
    // Several blocks were used.
    let rec = front(&list).rec().clone();
    // SAFETY: the recording's first block.
    assert!(!unsafe { (*rec.first).next.load(Ordering::Acquire) }.is_null());
    // The recording is let go of with everything translated (no list
    // method touches a list without a host list).
    let this = this_of(&list);
    settle_list(this);
    assert_eq!(rec.translated.load(Ordering::Acquire), rec.published.load(Ordering::Acquire));
}

#[test]
fn upload_blocks_reach_the_list_in_order_on_this_thread_and_on_ours() {
    for threads in [false, true] {
        if threads {
            with_threads();
        }
        let list = thin_list();
        let this = this_of(&list);
        let mut handed = Vec::new();
        for i in 0..2000u32 {
            let at = t_allocate_upload(this, 64 + i % 7, 256);
            assert!(!at.is_null() && at as usize % 256 == 0);
            // The title writes the block at once.
            // SAFETY: 64 bytes at least were handed out.
            unsafe { std::ptr::write_bytes(at, i as u8, 64) };
            handed.push(at as usize);
            // Other calls between, as a list has them.
            t_topology(this, i);
        }
        assert_eq!(t_close(this), S_OK);
        submitted(&[this]);
        let rec = front(&list).rec().clone();
        assert!(rec.done.load(Ordering::Acquire), "the close was translated");
        assert_eq!(rec.translated.load(Ordering::Acquire), front(&list).written);
        let uploads = list.uploads.lock().unwrap();
        assert_eq!(uploads.len(), handed.len());
        for (i, (block, &at)) in uploads.iter().zip(&handed).enumerate() {
            let start = block.as_ptr() as usize;
            assert!(start <= at && at < start + block.len(), "block {i} is the one handed out");
            // SAFETY: inside the block.
            assert_eq!(unsafe { *(at as *const u8) }, i as u8);
        }
    }
}

#[test]
fn a_writer_and_our_threads_meet_at_the_submission() {
    with_threads();
    // Several lists written at once by several title threads, each
    // submitted when closed: every call is translated before the
    // submission returns.
    let workers: Vec<_> = (0..4)
        .map(|k| {
            std::thread::spawn(move || {
                for round in 0..20u32 {
                    let list = thin_list();
                    let this = this_of(&list);
                    for i in 0..(500 + 37 * k + round) {
                        t_topology(this, i);
                        if i % 50 == 0 {
                            let at = t_allocate_upload(this, 16, 16);
                            assert!(!at.is_null());
                        }
                    }
                    t_close(this);
                    submitted(&[this]);
                    let rec = front(&list).rec().clone();
                    assert!(rec.done.load(Ordering::Acquire));
                    assert_eq!(rec.translated.load(Ordering::Acquire), front(&list).written);
                    assert_eq!(list.uploads.lock().unwrap().len(), (500 + 37 * k + round).div_ceil(50) as usize);
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
}

#[test]
fn a_reset_translates_what_was_recorded_before_and_begins_anew() {
    let list = thin_list();
    let this = this_of(&list);
    for i in 0..100u32 {
        t_allocate_upload(this, 32, 16);
        t_topology(this, i);
    }
    // Not closed, not submitted: a reset lets it go after translating it,
    // as it was translated at its calls before.
    let before = front(&list).rec().clone();
    let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
    assert_eq!(t_reset(this, allocator, std::ptr::null()), S_OK);
    assert_eq!(before.translated.load(Ordering::Acquire), before.published.load(Ordering::Acquire));
    // 100 uploads and 100 topologies, two words each.
    assert_eq!(before.published.load(Ordering::Acquire), 400);
    // The reset itself cleared the uploads (made at once, on this thread).
    assert!(list.uploads.lock().unwrap().is_empty());
    let after = front(&list).rec().clone();
    assert!(!Arc::ptr_eq(&before, &after) && front(&list).open);
    assert_eq!(t_reset(this, std::ptr::null(), std::ptr::null()), E_INVALIDARG);
}

#[test]
fn late_recording_runs_inline_for_one_reuse() {
    for enabled in [false, true] {
        let list = thin_list();
        let this = this_of(&list);
        let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
        // Close without kicking a worker, so the submitting thread always finds
        // the close pending regardless of other tests sharing the worker pool.
        let f = front(&list);
        f.put(CLOSE, &[], &[]);
        f.open = false;
        f.publish();
        let previous = f.rec().clone();
        submitted_with_policy(&[this], enabled);
        assert!(previous.done.load(Ordering::Acquire));

        assert_eq!(t_reset(this, allocator, std::ptr::null()), S_OK);
        assert_eq!(front(&list).rec.is_none(), enabled);
        assert!(!t_allocate_upload(this, 32, 16).is_null());
        assert_eq!(list.uploads.lock().unwrap().len(), usize::from(enabled));
        assert_eq!(t_close(this), S_OK);
        submitted_with_policy(&[this], false);
        assert_eq!(t_reset(this, allocator, std::ptr::null()), S_OK);
        assert!(list.uploads.lock().unwrap().is_empty());
        assert!(front(&list).open && front(&list).rec.is_some());
    }
}

#[test]
fn a_call_on_a_closed_list_is_made_at_once() {
    let list = thin_list();
    let this = this_of(&list);
    t_close(this);
    let written = front(&list).written;
    // Allowed by the title's code: a block from a closed list.
    let at = t_allocate_upload(this, 100, 256);
    assert!(!at.is_null());
    assert_eq!(front(&list).written, written, "nothing is written down on a closed list");
    assert_eq!(list.uploads.lock().unwrap().len(), 1, "made at once, as without the switch");
}

/// Record bytes as the title's view slots hold them: a render target
/// view's tag, then words of its own.
fn record(seed: u8) -> RtvRecord {
    let mut bytes = [0u8; size_of::<RtvRecord>()];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = seed.wrapping_add(i as u8);
    }
    bytes[..4].copy_from_slice(b"vRTV");
    // SAFETY: plain words.
    unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<RtvRecord>()) }
}

fn record_eq(a: &Option<RtvRecord>, b: &Option<RtvRecord>) -> bool {
    record_bytes(a) == record_bytes(b)
}

#[test]
fn targets_keep_their_views_as_they_were_at_the_call() {
    let handles = [0x1000u64, 0, 0x1100, 0x1180, 0x1200, 0x1280, 0x1300, 0x1380, 0x1400, 0x1480];
    let views: Vec<Option<RtvRecord>> =
        handles.iter().enumerate().map(|(i, &h)| (h != 0 && i % 3 != 2).then(|| record(i as u8 * 9))).collect();
    for count in [0usize, 1, 8, 10] {
        for depth_view in [None, Some(record(200))] {
            let words = Targets::words(&handles[..count], &views[..count], 0xdead, &depth_view);
            let t = Targets::read(&words);
            assert_eq!(t.handles, handles[..count]);
            assert_eq!(t.depth, 0xdead);
            assert!(record_eq(&t.depth_view, &depth_view));
            assert_eq!(t.views.len(), count);
            for (a, b) in t.views.iter().zip(&views[..count]) {
                assert!(record_eq(a, b));
            }
        }
    }
    // Written by the method: the handles as `targets` reads them (one
    // range: 128 bytes apart), each view read at the call from its slot.
    // (Views of no resource: the call holds the one a view names.)
    let slots: Vec<RtvRecord> = (0..3)
        .map(|i| {
            let mut r = record(40 + i);
            r.resource = std::ptr::null();
            r
        })
        .collect();
    let mut memory = vec![0u8; 3 * 128];
    for (i, r) in slots.iter().enumerate() {
        // SAFETY: inside `memory`.
        unsafe { std::ptr::write_unaligned(memory.as_mut_ptr().add(128 * i).cast::<RtvRecord>(), *r) };
    }
    let first = memory.as_ptr() as u64;
    let list = thin_list();
    let this = this_of(&list);
    t_targets(this, 3, &first, 1, std::ptr::null());
    // The slots are written again at once: the stream keeps the views of
    // the call.
    memory.fill(0xee);
    let (op, w) = calls(&list).pop().unwrap();
    assert_eq!(op, TARGETS);
    let t = Targets::read(&w);
    assert_eq!(t.handles, vec![first, first + 128, first + 256]);
    assert_eq!(t.views.len(), 3);
    for (got, want) in t.views.iter().zip(&slots) {
        assert!(record_eq(got, &Some(*want)), "the view of the call, not the slot's bytes now");
    }
    // And the slot read now is no view at all.
    assert!(crate::descriptor::rtv_record(first).is_none());
    assert_eq!(t.depth, 0);
    assert!(t.depth_view.is_none());
}

#[test]
fn barrier_groups_are_copied_as_the_barriers_read_them() {
    let list = thin_list();
    let this = this_of(&list);
    let buffers: Vec<u8> = (0..2 * 40).map(|b| b as u8).collect();
    let textures: Vec<u8> = (0..3 * 64).map(|b| (b * 3) as u8).collect();
    let globals: Vec<u8> = (0..16).map(|b| (b + 100) as u8).collect();
    let groups = [
        GroupCopy { kind: 2, count: 2, records: buffers.as_ptr() },
        GroupCopy { kind: 1, count: 3, records: textures.as_ptr() },
        GroupCopy { kind: 0, count: 1, records: globals.as_ptr() },
        GroupCopy { kind: 2, count: 0, records: buffers.as_ptr() },
        GroupCopy { kind: 1, count: 1, records: std::ptr::null() },
        GroupCopy { kind: 9, count: 4, records: buffers.as_ptr() },
        GroupCopy { kind: 2, count: MOST_RECORDS + 1, records: buffers.as_ptr() },
    ];
    // (Records naming no object of ours: the holds skip null resources
    // only, so these name none: zero where a resource would be.)
    let mut buffers_zeroed = buffers.clone();
    for r in buffers_zeroed.chunks_exact_mut(40) {
        r[16..24].fill(0);
    }
    let mut textures_zeroed = textures.clone();
    for r in textures_zeroed.chunks_exact_mut(64) {
        r[24..32].fill(0);
    }
    let groups = [
        GroupCopy { records: buffers_zeroed.as_ptr(), ..groups[0] },
        GroupCopy { records: textures_zeroed.as_ptr(), ..groups[1] },
        GroupCopy { ..groups[2] },
        GroupCopy { ..groups[3] },
        GroupCopy { ..groups[4] },
        GroupCopy { ..groups[5] },
        GroupCopy { ..groups[6] },
    ];
    t_barrier_groups(this, groups.len() as u32, groups.as_ptr().cast());
    t_barrier_groups(this, 3, std::ptr::null());
    t_barrier_groups(this, MOST_GROUPS + 1, groups.as_ptr().cast());
    let got = calls(&list);
    let read: Vec<Option<Vec<GroupCopy>>> = got.iter().map(|(op, w)| {
        assert_eq!(*op, BARRIER_GROUPS);
        read_groups(w)
    }).collect();
    assert!(read[1].is_none() && read[2].is_none(), "null groups or too many: none, a full barrier");
    let copy = read[0].as_ref().unwrap();
    assert_eq!(copy.len(), groups.len());
    for (c, g) in copy.iter().zip(&groups) {
        assert_eq!((c.kind, c.count), (g.kind, g.count));
        assert_eq!(c.records.is_null(), g.records.is_null());
    }
    // SAFETY: the copies' records, as many as the groups say.
    unsafe {
        assert_eq!(std::slice::from_raw_parts(copy[0].records, 80), &buffers_zeroed[..]);
        assert_eq!(std::slice::from_raw_parts(copy[1].records, 192), &textures_zeroed[..]);
        assert_eq!(std::slice::from_raw_parts(copy[2].records, 16), &globals[..]);
    }
}

/// An object of ours that counts its references.
#[repr(C)]
struct Counted {
    object: Object,
}
static ADDS: AtomicU32 = AtomicU32::new(0);
static RELEASES: AtomicU32 = AtomicU32::new(0);
extern "system" fn counted_add_ref(_: This) -> u32 {
    ADDS.fetch_add(1, Ordering::SeqCst) + 1
}
extern "system" fn counted_release(_: This) -> u32 {
    RELEASES.fetch_add(1, Ordering::SeqCst) + 1
}
static COUNTED: Table<8> = {
    let mut f = [std::ptr::null(); 8];
    f[1] = counted_add_ref as *const ();
    f[2] = counted_release as *const ();
    Table(f)
};

#[test]
fn objects_named_by_a_call_are_held_until_the_close_is_translated() {
    let heap = Counted { object: Object::new(&COUNTED) };
    let heap_this: This = std::ptr::from_ref(&heap.object);
    let list = thin_list();
    let this = this_of(&list);
    let (adds, releases) = (ADDS.load(Ordering::SeqCst), RELEASES.load(Ordering::SeqCst));
    // Claim the reader so a parallel test's worker cannot translate the close
    // between t_close and our lifetime assertion. Drive that translation below.
    let rec = front(&list).rec().clone();
    assert_eq!(rec.state.compare_exchange(IDLE, RUNNING, Ordering::SeqCst, Ordering::Relaxed), Ok(IDLE));
    // The same heap set again: held once.
    t_heaps(this, 1, &heap_this);
    t_heaps(this, 1, &heap_this);
    assert_eq!(ADDS.load(Ordering::SeqCst) - adds, 1);
    assert_eq!(RELEASES.load(Ordering::SeqCst), releases);
    t_close(this);
    assert_eq!(RELEASES.load(Ordering::SeqCst), releases, "held until the close is translated");
    run(&rec);
    submitted(&[this]);
    assert_eq!(RELEASES.load(Ordering::SeqCst) - releases, 1);
}

#[test]
fn a_translated_call_sees_the_frame_of_its_call() {
    crate::frame::enable_override();
    let now = crate::frame::current();
    let before = crate::frame::set_override(now + 1 + 41);
    assert_eq!(crate::frame::current(), now + 41);
    crate::frame::set_override(before);
    assert_eq!(crate::frame::current(), now);
}

/// Slots a list whose calls are written down keeps as they are (older
/// titles' numbering): query, parent device, type, the ignored state
/// methods, the driver hint; none touches the list's host list or draw
/// state. (By slot, not by function: a release build may fold functions
/// with the same code, such as the empty pipeline sync and `ignored_state`,
/// into one address.)
const KEPT: [usize; 8] = [0, 7, 8, 33, 34, 73, 99, 124];

/// Every method the list table implements is written down, or is kept on
/// purpose: a method added to the table later and not written down would
/// reach the list beside its translation.
#[test]
fn every_list_method_is_written_down_or_kept_on_purpose() {
    let missing = object::d3d12_object(object::missing_table::<LIST, 160>());
    for newer in [false, true] {
        let plain = super::super::list_table(newer);
        let thin = thin_table(newer);
        let mut kept: Vec<usize> = KEPT.iter().map(|&s| if newer { newer_slot(s) } else { s }).collect();
        if newer {
            // `InsertTimingMarker`: logged only.
            kept.push(60);
        }
        for slot in 0..160 {
            if plain[slot] == missing[slot] {
                assert_eq!(thin[slot], missing[slot], "slot {slot} (newer {newer}) is in the thin table only");
                continue;
            }
            if kept.contains(&slot) {
                assert_eq!(thin[slot], plain[slot], "slot {slot} (newer {newer}) kept");
                continue;
            }
            assert_ne!(thin[slot], plain[slot], "slot {slot} (newer {newer}) is not written down");
        }
    }
}

/// `list`'s open recording binds persistent table `table`, as
/// [`Front::bound_table`] notes one (which asks the title's array for it).
fn bind_persistent(list: &List, table: u32) {
    let f = front(list);
    let bit = 1u128 << table;
    f.tables |= bit;
    let rec = f.rec().clone();
    let lane = usize::from(table >= 64);
    rec.tables[lane].fetch_or((bit >> (64 * lane)) as u64, Ordering::SeqCst);
    rec.registered.store(true, Ordering::SeqCst);
    held(&TABLE_RECS).push(rec);
}

/// A few calls behind the bind of a persistent table, too few to be published
/// or to wake a thread of ours: a rewrite of the table on another thread has
/// them translated all the same.
#[test]
fn a_rewrite_on_another_thread_finds_the_last_calls_of_an_open_recording() {
    let list = thin_list();
    bind_persistent(&list, 9);
    for _ in 0..3 {
        t_allocate_upload(this_of(&list), 16, 16);
    }
    let f = front(&list);
    assert_eq!(f.published, 0, "nothing published by the writer");
    let written = f.written;
    let rec = f.rec().clone();
    std::thread::spawn(|| wait_for_tables(1u128 << 9)).join().unwrap();
    assert_eq!(rec.translated.load(Ordering::Acquire), written);
    assert_eq!(list.uploads.lock().unwrap().len(), 3);
    // The writer goes on where it was.
    t_allocate_upload(this_of(&list), 16, 16);
    assert_eq!(t_close(this_of(&list)), S_OK);
    submitted(&[this_of(&list)]);
    assert_eq!(list.uploads.lock().unwrap().len(), 4);
}

/// A list reset and begun on one thread and handed over open: the next thread
/// asks the layer to record into it, or submits it, before any call of its own.
#[test]
fn a_list_handed_over_open_brings_its_last_calls() {
    for submit in [false, true] {
        let list = thin_list();
        t_allocate_upload(this_of(&list), 16, 16);
        t_topology(this_of(&list), 4);
        let (rec, written) = (front(&list).rec().clone(), front(&list).written);
        assert_eq!(front(&list).published, 0);
        let this = this_of(&list) as usize;
        std::thread::spawn(move || {
            if submit {
                submitted_with_policy(&[this as This], false);
            } else {
                settle_for_rt(this as This);
            }
        })
        .join()
        .unwrap();
        assert_eq!(rec.translated.load(Ordering::Acquire), written, "submit: {submit}");
        assert_eq!(list.uploads.lock().unwrap().len(), 1);
        // And it goes on.
        t_allocate_upload(this_of(&list), 16, 16);
        assert_eq!(t_close(this_of(&list)), S_OK);
        submitted(&[this_of(&list)]);
        assert_eq!(list.uploads.lock().unwrap().len(), 2);
    }
}

/// A thread takes `rec` as a translator does and keeps it for `ms`; what it
/// returns is set before it lets go.
fn held_by_a_translator(rec: &Arc<Rec>, ms: u64) -> Arc<AtomicBool> {
    let (rec, over) = (rec.clone(), Arc::new(AtomicBool::new(false)));
    let end = over.clone();
    assert_eq!(rec.state.compare_exchange(IDLE, RUNNING, Ordering::SeqCst, Ordering::Relaxed), Ok(IDLE));
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        end.store(true, Ordering::SeqCst);
        rec.state.store(IDLE, Ordering::SeqCst);
    });
    over
}

#[test]
fn ended_recordings_do_not_stay_in_the_ready_queue() {
    for _ in 0..1024 {
        let list = thin_list();
        let rec = front(&list).rec().clone();
        // A submitter already translated it, leaving its queue entry behind.
        held(&READY).lists.push_back(rec.clone());
        drop(list);
        assert!(!held(&READY).lists.iter().any(|r| Arc::ptr_eq(r, &rec)));
    }
}

/// Two threads release the last two references of a list at once, a
/// translator at it: whichever frees it waits for the translator.
#[test]
fn a_list_is_not_freed_under_its_translator() {
    for _ in 0..8 {
        let list = Box::into_raw(thin_list());
        let this = list as usize;
        // (A test's list begins with no reference.)
        for _ in 0..2 {
            object::add_ref(this as This);
        }
        t_allocate_upload(this as This, 16, 16);
        // SAFETY: just made; freed by its last release below.
        let f = front(unsafe { &*list });
        let (rec, written) = (f.rec().clone(), f.written);
        let over = held_by_a_translator(&rec, 20);
        let both = Arc::new(std::sync::Barrier::new(2));
        let releases: Vec<_> = (0..2)
            .map(|_| {
                let (both, over) = (both.clone(), over.clone());
                std::thread::spawn(move || {
                    both.wait();
                    let left = t_release(this as This);
                    // (Read behind the release: the list is gone if none is left.)
                    (left, over.load(Ordering::SeqCst))
                })
            })
            .collect();
        let mut left: Vec<_> = releases.into_iter().map(|r| r.join().unwrap()).collect();
        left.sort_unstable();
        assert_eq!(left[0], (0, true), "the last one waited");
        assert_eq!(rec.published.load(Ordering::Acquire), written, "settled before Drop");
        assert_eq!(left[1].0, 1);
        // No thread of ours begins with it any more, and nobody waits for it.
        assert_eq!(rec.state.load(Ordering::SeqCst), RUNNING);
        settle_rec(&rec, written);
    }
}

/// The recording is free before those who wait for it are told: held off from
/// telling them, the translator has let go of it already.
#[test]
fn a_recording_is_free_before_its_waiters_are_told() {
    let list = thin_list();
    t_allocate_upload(this_of(&list), 16, 16);
    let f = front(&list);
    f.publish();
    let (rec, written) = (f.rec().clone(), f.written);
    let until = |what: &dyn Fn() -> bool| {
        let began = std::time::Instant::now();
        while !what() && began.elapsed().as_secs() < 10 {
            std::thread::yield_now();
        }
        what()
    };
    rec.waiters.fetch_add(1, Ordering::SeqCst);
    // Whoever tells the waiters needs this first.
    let lock = held(&rec.lock);
    assert_eq!(rec.state.compare_exchange(IDLE, RUNNING, Ordering::SeqCst, Ordering::Relaxed), Ok(IDLE));
    let theirs = rec.clone();
    let translator = std::thread::spawn(move || run(&theirs));
    assert!(until(&|| rec.translated.load(Ordering::SeqCst) == written));
    assert!(until(&|| rec.state.load(Ordering::SeqCst) == IDLE), "told first, free later");
    drop(lock);
    translator.join().unwrap();
    rec.waiters.fetch_sub(1, Ordering::SeqCst);
    assert_eq!(list.uploads.lock().unwrap().len(), 1);
}

#[test]
fn a_wait_ends_when_the_translator_stops_short_of_it() {
    let list = thin_list();
    t_allocate_upload(this_of(&list), 16, 16);
    let f = front(&list);
    f.publish();
    let rec = f.rec().clone();
    // It goes without having translated anything: the waiting thread does.
    let over = held_by_a_translator(&rec, 5);
    settle_rec(&rec, f.written);
    assert!(over.load(Ordering::SeqCst));
    assert_eq!(list.uploads.lock().unwrap().len(), 1);
}

/// With the check each draw behind a persistent table, and each bind of a
/// table just filled, has a mark that is read again at the translation.
#[test]
fn the_check_marks_draws_and_fills_and_finds_a_table_filled_again() {
    let draw = |list: &List| t_draw(this_of(list), 3, 1, 0, 0);
    // Without it: no marks.
    let plain = thin_list();
    bind_persistent(&plain, 4);
    draw(&plain);
    assert_eq!(calls(&plain).iter().map(|c| c.0).collect::<Vec<_>>(), [DRAW]);

    check::FORCE.set(true);
    let list = thin_list();
    draw(&list);
    bind_persistent(&list, 4);
    t_topology(this_of(&list), 4);
    draw(&list);
    // A table of two slots, filled and bound, then filled again too early.
    let mut slots = [[1u32; 8]; 2];
    let table = slots.as_mut_ptr();
    let mut layout = [0u64; 4];
    layout[1] = 2; // the slot count, at byte 8
    crate::tablefill::replay_note(table as u64, layout.as_ptr() as u64);
    t_graphics_table(this_of(&list), 0, table as u64);
    // Two draws read it.
    draw(&list);
    draw(&list);
    let got = calls(&list);
    assert_eq!(
        got.iter().map(|c| c.0).collect::<Vec<_>>(),
        [DRAW, TOPOLOGY, CHECK_TABLES, DRAW, CHECK_FILL, TABLE, CHECK_TABLES, DRAW, CHECK_TABLES, DRAW]
    );
    assert_eq!(got[2].1, [4, crate::tablefill::writes(4)]);
    assert_eq!(got[4].1[..3], [0, table as u64, 2]);
    // The bind and both draws are translated, and only then the table is filled
    // again: nothing but the look before the next draw can find that. (Told by
    // what the reader keeps: the check's own tests move the count beside this.)
    settle_list(this_of(&list));
    let rec = front(&list).rec().clone();
    let kept = || {
        // SAFETY: everything is translated and nothing is queued: no thread reads.
        let reader = unsafe { &*rec.reader.get() };
        reader.fills.clone()
    };
    assert_eq!(kept(), [<[u64; 4]>::try_from(&got[4].1[..]).unwrap()]);
    let before = check::stale_so_far(check::Stale::Fill);
    // SAFETY: inside `slots`.
    unsafe { (*table)[1] = 2 };
    t_topology(this_of(&list), 5);
    settle_list(this_of(&list));
    assert_eq!(kept()[0][3], got[4].1[3], "no draw, no look");
    draw(&list);
    settle_list(this_of(&list));
    assert_ne!(kept()[0][3], got[4].1[3], "found at the draw");
    assert!(check::stale_so_far(check::Stale::Fill) > before);
    assert_eq!(t_close(this_of(&list)), S_OK);
    submitted(&[this_of(&list)]);
    assert_eq!(check::stale_so_far(check::Stale::Unfinished), 0);
    check::FORCE.set(false);
}

/// Every writer of a view outside the copies has the draws that read the old one
/// translated first. (Alone: the table and the switch are the process's.)
#[test]
fn a_view_made_right_in_a_persistent_table_waits_for_its_draws() {
    let name = "a_view_made_right_in_a_persistent_table_waits_for_its_draws";
    crate::host::alone_in_process::alone(module_path!(), name, &[], || {
        #[repr(align(32))]
        struct Slots([[u32; 8]; 4]);
        let mut slots = Box::new(Slots([[0; 8]; 4]));
        let table = std::ptr::from_mut(&mut *slots) as u64;
        crate::tablefill::set_persistent_for_test(table, 4);
        ACTIVE.store(true, Ordering::SeqCst);
        let (resource, desc) = ([0u32; 14], [0u32; 16]);
        let writers: [(&str, &dyn Fn(u64)); 2] = [
            ("the title's writer for mip handles", &|slot| {
                // SAFETY: both are readable; the slot is this test's.
                unsafe { crate::mips::view(&resource, &desc, slot) }
            }),
            ("a constant buffer view", &|slot| crate::descriptor::create_cbv(std::ptr::null(), &[0; 4], slot)),
        ];
        for (who, write) in writers {
            let list = thin_list();
            bind_persistent(&list, 0);
            t_allocate_upload(this_of(&list), 16, 16);
            assert!(list.uploads.lock().unwrap().is_empty());
            write(table + 32);
            assert_eq!(list.uploads.lock().unwrap().len(), 1, "{who}");
        }
        ACTIVE.store(false, Ordering::SeqCst);
        drop(slots);
    });
}

#[test]
fn a_target_and_a_cleared_view_hold_their_resource() {
    use windows::core::Interface;
    let texture = guest_resource(true, 1);
    let resource: This = texture.as_raw().cast_const().cast();
    let mut slot = [0u8; 128];
    let at = slot.as_mut_ptr() as u64;
    crate::descriptor::create_rtv(std::ptr::null(), resource, std::ptr::null(), at);
    let before = object::references(resource);
    type Call = fn(This, u64);
    let calls: [Call; 3] = [
        |this, at| t_targets(this, 1, &at, 0, std::ptr::null()),
        |this, at| t_clear_rtv(this, at, std::ptr::null(), 0, std::ptr::null()),
        |this, at| {
            // A depth view is the same record under another tag.
            crate::descriptor::create_dsv(std::ptr::null(), crate::descriptor::rtv_record(at).unwrap().resource, std::ptr::null(), at);
            t_clear_dsv(this, at, 1, 1.0, 0, 0, std::ptr::null());
        },
    ];
    for call in calls {
        let list = thin_list();
        call(this_of(&list), at);
        assert_eq!(object::references(resource), before + 1);
        // Closed without waking a thread of ours: held until it is translated.
        let f = front(&list);
        let refs = std::mem::take(&mut f.refs);
        held(&f.rec().refs).extend(refs);
        f.put(CLOSE, &[], &[]);
        f.open = false;
        f.publish();
        assert_eq!(object::references(resource), before + 1);
        submitted_with_policy(&[this_of(&list)], false);
        assert_eq!(object::references(resource), before);
    }
}

#[test]
fn a_persistent_table_rewrite_waits_for_recordings_that_bound_it() {
    // Two recordings: one bound table 5, one table 70; neither translated.
    let (a, b) = (thin_list(), thin_list());
    bind_persistent(&a, 5);
    bind_persistent(&b, 70);
    for i in 0..300u32 {
        t_allocate_upload(this_of(&a), 16, 16);
        t_allocate_upload(this_of(&b), 16, 16);
        t_topology(this_of(&a), i);
    }
    // A rewrite of table 5 on this thread, which wrote both: all of `a`
    // (published first) is translated before it.
    wait_for_tables(1u128 << 5);
    let ra = front(&a).rec().clone();
    assert_eq!(ra.translated.load(Ordering::Acquire), front(&a).written);
    assert_eq!(a.uploads.lock().unwrap().len(), 300);
    // A rewrite of table 70: `b` likewise.
    wait_for_tables(1u128 << 70);
    let rb = front(&b).rec().clone();
    assert_eq!(rb.translated.load(Ordering::Acquire), front(&b).written);
    // Once closed and translated, a recording no longer stands in the list.
    t_close(this_of(&a));
    t_close(this_of(&b));
    submitted(&[this_of(&a), this_of(&b)]);
    assert!(!held(&TABLE_RECS).iter().any(|r| Arc::ptr_eq(r, &ra) || Arc::ptr_eq(r, &rb)));
}

#[test]
fn clear_packet_matches_vec_encoding() {
    for view in [None, Some(record(17))] {
        let present = u64::from(view.is_some());
        let rtv = [present, 1, 3];
        let dsv = [present, 3, 0x3f800000, 0xff, 2];
        let color = [0x7fc00000_3f800000, 0x80000000_00000000];
        for (header, tail) in [(&rtv[..], &color[..]), (&dsv[..], &[][..])] {
            let mut expected = header.to_vec();
            push_record(&mut expected, &view);
            expected.extend_from_slice(tail);
            assert_eq!(clear_packet(header, &view, tail).as_slice(), expected.as_slice());
        }
    }
}

#[test]
fn the_default_is_off_at_every_processor_count_and_the_switch_turns_it_on() {
    // Nothing asked (or a value that is neither): off.
    for asked in ["", "auto", " ", "2"] {
        let d = decide(asked);
        assert!(!d.on, "asked {asked:?}");
        assert!(d.reason.starts_with("default: off"), "asked {asked:?}");
    }
    for asked in ["1", "on", "TRUE", " yes "] {
        let d = decide(asked);
        assert!(d.on && d.reason.contains("=1"), "asked {asked:?}");
    }
    for asked in ["0", "off", "False", " no"] {
        let d = decide(asked);
        assert!(!d.on && d.reason.contains("=0"), "asked {asked:?}");
    }
}

#[test]
fn the_switch_can_name_render_phases() {
    let phases = |asked: &str| decide(asked).phases;
    let lighting = phases(" Lighting ").expect("the lighting");
    assert!(decide("lighting").on && lighting.has(1));
    assert!((0..300).filter(|&id| id != 1).all(|id| !lighting.has(id)));
    let three = phases("phases: 1, 69,255").expect("three phases");
    assert_eq!([1, 69, 255].map(|id| three.has(id)), [true; 3]);
    assert_eq!([0, 2, 5, 191, 256, u32::MAX].map(|id| three.has(id)), [false; 6]);
    for asked in ["phases:", "phases:256", "phases:1,", "phases:x", "phases", "1,11", "light"] {
        assert!(!decide(asked).on && phases(asked).is_none(), "asked {asked:?}");
    }
    for asked in ["", "0", "1"] {
        assert_eq!(phases(asked), None, "asked {asked:?}: every list or none");
    }
}

#[test]
fn the_threads_of_ours_go_by_the_cores_there_are() {
    let threads = |n: usize, by_phase: bool| plan(n, None, by_phase).threads;
    assert_eq!([4, 8, 12, 16, 24].map(|n| threads(n, false)), [2, 4, 6, 6, 6]);
    assert_eq!([1, 4, 6, 8, 12, 15, 16, 24, 32].map(|n| threads(n, true)), [1, 1, 1, 1, 3, 3, 5, 5, 5]);
    // Every list: at normal priority, and the recording threads do not help.
    assert!([4, 12, 32].iter().all(|&n| {
        let p = plan(n, None, false);
        !p.bind && !p.self_translate
    }));
    // Chosen phases: above normal; the recorder helps where no processor idles.
    assert!([4, 12, 32].iter().all(|&n| plan(n, None, true).bind));
    assert_eq!([4, 8, 11, 12, 16].map(|n| plan(n, None, true).self_translate), [true, true, true, false, false]);
    // Two kinds of cores: only the processors of the fast ones count. Six fast
    // cores are 12 of them with hyper-threading and 6 without.
    assert_eq!(plan(16, Some(12), true), plan(12, None, true));
    assert_eq!(plan(14, Some(6), true), plan(6, None, true));
    assert_eq!(plan(24, Some(16), true), plan(16, None, true));
    // Never more than the process may run on.
    assert_eq!(plan(8, Some(16), true), plan(8, None, true));
}


#[test]
fn only_a_recording_begun_in_a_chosen_phase_is_written_down_and_then_to_its_close() {
    FORCE_BY_PHASE.set(true);
    let list = thin_list();
    let this = this_of(&list);
    let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();

    // Outside: made at the calls, as without the switch.
    assert_eq!(t_reset(this, allocator, std::ptr::null()), S_OK);
    assert!(front(&list).rec.is_none());
    t_topology(this, 4);
    assert!(!t_allocate_upload(this, 32, 16).is_null());
    assert_eq!(list.uploads.lock().unwrap().len(), 1);
    assert_eq!(t_close(this), S_OK);
    submitted_with_policy(&[this], false);

    // Inside: written down, also after the phase, until the close.
    let before = IN_CHOSEN.replace(true);
    assert_eq!(t_reset(this, allocator, std::ptr::null()), S_OK);
    phase_ends(before);
    assert!(!chosen_here());
    assert!(front(&list).open && front(&list).rec.is_some());
    assert!(!t_allocate_upload(this, 32, 16).is_null());
    assert!(list.uploads.lock().unwrap().is_empty(), "written down, not made yet");
    // Closed without asking a thread of ours: the submission translates it.
    let f = front(&list);
    f.put(CLOSE, &[], &[]);
    f.open = false;
    f.publish();
    let rec = f.rec().clone();
    submitted_with_policy(&[this], false);
    assert!(rec.done.load(Ordering::Acquire));
    assert_eq!(list.uploads.lock().unwrap().len(), 1);

    // Outside again: nothing of the recording before is left.
    assert_eq!(t_reset(this, allocator, std::ptr::null()), S_OK);
    assert!(front(&list).rec.is_none() && !front(&list).open);
    FORCE_BY_PHASE.set(false);
}

#[test]
fn our_threads_are_behind_when_as_many_recordings_wait_as_there_are_threads() {
    assert!(!behind(0, 2));
    assert!(!behind(1, 2));
    assert!(behind(2, 2));
    assert!(behind(9, 2));
    // With no thread (none started), one waiting is behind.
    assert!(!behind(0, 0));
    assert!(behind(1, 0));
}

#[test]
fn a_recording_thread_translates_its_own_list_while_ours_are_behind() {
    FORCE_SELF.set(true);
    let list = thin_list();
    let this = this_of(&list);
    let rec = front(&list).rec().clone();
    // A fill of this thread's not bound yet: its note outlives the binds
    // replayed on this thread.
    crate::tablefill::replay_note(0x1234_0000, 0x5678);
    let (mut kicks, mut last) = (0, 0);
    for i in 0..3000u32 {
        t_topology(this, i);
        if i % 100 == 0 {
            t_graphics_table(this, 0, 0x9999_0000 + u64::from(i));
            t_allocate_upload(this, 16, 16);
        }
        let f = front(&list);
        if f.kicked != last {
            kicks += 1;
            last = f.kicked;
        }
        // Translated here, at each kick, up to it: nothing waits for a
        // thread of ours.
        assert_eq!(rec.translated.load(Ordering::Acquire), f.kicked);
    }
    assert!(kicks >= 10, "{kicks} kicks");
    assert_eq!(t_close(this), S_OK);
    // The close too: the submission finds it done.
    assert!(rec.done.load(Ordering::Acquire), "the close was translated at the close");
    assert_eq!(rec.translated.load(Ordering::Acquire), front(&list).written);
    assert_eq!(rec.state.load(Ordering::Acquire), IDLE);
    submitted(&[this]);
    assert_eq!(list.uploads.lock().unwrap().len(), 30);
    FORCE_SELF.set(false);
    assert_eq!(crate::tablefill::noted(0x1234_0000), Some(0x5678), "the title's own note is kept");
}

#[test]
fn split_block_pools_separate_direct_and_compute_and_enforce_bucket_cap() {
    let pools = SplitBlockPools::new(2);
    let b_direct_1 = Block::new(16);
    let b_direct_2 = Block::new(16);
    let b_direct_3 = Block::new(16);
    let b_compute_1 = Block::new(16);
    // Tag each block's first word to identify its provenance.
    // SAFETY: newly allocated 16-word blocks owned exclusively by this test.
    unsafe {
        b_direct_1.words.write(0xD1);
        b_direct_2.words.write(0xD2);
        b_direct_3.words.write(0xD3);
        b_compute_1.words.write(0xC1);
    }
    pools.push_all(false, vec![b_direct_1, b_direct_2, b_direct_3]);
    pools.push_all(true, vec![b_compute_1]);

    // Compute pop returns only the compute block, never a direct block.
    let c = pools.pop(true).expect("compute block");
    // SAFETY: owned block written above.
    assert_eq!(unsafe { c.words.read() }, 0xC1);
    assert!(pools.pop(true).is_none());

    // Direct bucket kept at most cap_per_bucket (2) blocks in LIFO order.
    let d2 = pools.pop(false).expect("direct block 2");
    let d1 = pools.pop(false).expect("direct block 1");
    // SAFETY: owned blocks written above.
    assert_eq!(unsafe { d2.words.read() }, 0xD2);
    // SAFETY: owned blocks written above.
    assert_eq!(unsafe { d1.words.read() }, 0xD1);
    assert!(pools.pop(false).is_none());
}

fn stream_block(words: &[u64]) -> Box<Block> {
    let block = Block::new(words.len().max(1));
    // SAFETY: exclusively owned block with capacity >= words.len().
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), block.words, words.len()) };
    block
}

#[test]
fn compute_requires_a_complete_graphics_free_recording() {
    let run = |words: &[u64]| {
        let mut b = stream_block(words);
        compute_stream_blocks(&mut *b, words.len() as u64)
    };
    let reset = u64::from(RESET) | (1 << 16);
    let dispatch = u64::from(DISPATCH) | (3 << 16);
    let close = u64::from(CLOSE);
    assert!(run(&[reset, 0, dispatch, 1, 1, 1, close]));
    assert!(!run(&[reset, 0, dispatch, 1, 1, 1]));
    for op in [TARGETS, CLEAR_DSV, CLEAR_RTV, DRAW, BEGIN_QUERY, EXECUTE_INDIRECT, BARRIER] {
        assert!(!run(&[reset, 0, dispatch, 1, 1, 1, u64::from(op), close]));
    }
    // BARRIER_GROUPS layout: [count, carried=1, head, given=1, records...]
    assert!(compute_groups(&[1, 1, 1 << 32, 1, 0x80_0000_0080, 0]));
    assert!(!compute_groups(&[1, 1, 1 << 32, 1, 0x40_0000_0080, 0]));
    assert!(compute_groups(&[1, 1, (1 << 32) | 2, 1, 0x80_0000_0080, 0, 0, 0, 0]));
    assert!(!compute_groups(&[1, 1, (1 << 32) | 1, 1, 0x80_0000_0080, 0, 2, 0, 0, 0, 0, 0]));
}

#[test]
fn compute_fallback_replays_stream_and_consumes_uploads_once() {
    let mut list = thin_list();
    let (mut compute_host, _log) = crate::host::pix_test_support::mock_host_list();
    compute_host.compute_list = true;
    list.host = Some(Box::new(compute_host));
    let this = this_of(&list);
    let tex = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
    let upload = Box::into_raw(Box::new(Upload { block: vec![0; 64], at: 0, size: 64 }));
    let stream = [
        u64::from(UPLOAD) | (1 << 16),
        upload as u64,
        u64::from(DISPATCH) | (3 << 16),
        1,
        1,
        1,
        u64::from(CLOSE),
    ];
    let mut b = stream_block(&stream);
    list.host.as_ref().unwrap().uses(std::ptr::null(), &tex, 0x8);
    assert!(super::super::compute_fallback(this));

    let mut r = Reader { block: &mut *b, pos: 0, total: 0, frame: 0, scope: None, fills: Vec::new() };
    let rec = Arc::new(Rec {
        list: this as usize,
        compute: true,
        deferred_reset: false,
        native_decided: AtomicBool::new(true),
        #[cfg(feature = "diagnostics")]
        route: Mutex::new(None),
        first: std::ptr::null_mut(),
        recorded: AtomicU64::new(0),
        published: AtomicU64::new(stream.len() as u64),
        translated: AtomicU64::new(0),
        state: AtomicU8::new(IDLE),
        reader: UnsafeCell::new(Reader { block: std::ptr::null_mut(), pos: 0, total: 0, frame: 0, scope: None, fills: Vec::new() }),
        done: AtomicBool::new(false),
        demanded: AtomicBool::new(false),
        owner: AtomicU64::new(0),
        late_at_submit: AtomicBool::new(false),
        tables: [AtomicU64::new(0), AtomicU64::new(0)],
        registered: AtomicBool::new(false),
        waiters: AtomicU32::new(0),
        lock: Mutex::new(()),
        moved: Condvar::new(),
        refs: Mutex::new(Vec::new()),
    });
    let closed = translate_dispatch(&rec, &mut r, stream.len() as u64, false);
    assert!(!closed, "speculative pass must stop immediately on compute_fallback");
    assert!(list.uploads.lock().unwrap().is_empty());

    // Simulate fallback cleanup and replay with consume_uploads = true.
    list.host.as_ref().unwrap().clear_compute_fallback();
    assert!(!super::super::compute_fallback(this));
    let mut r2 = Reader { block: &mut *b, pos: 0, total: 0, frame: 0, scope: None, fills: Vec::new() };
    let closed2 = translate_dispatch(&rec, &mut r2, stream.len() as u64, true);
    assert!(closed2);
    assert_eq!(list.uploads.lock().unwrap().len(), 1);

    // Clean speculative pass transfers borrowed upload via take_uploads_blocks.
    let clean_list = thin_list();
    let clean_this = this_of(&clean_list);
    let upload2 = Box::into_raw(Box::new(Upload { block: vec![0; 32], at: 0, size: 32 }));
    let stream2 = [u64::from(UPLOAD) | (1 << 16), upload2 as u64, u64::from(CLOSE)];
    let mut b2 = stream_block(&stream2);
    let mut r3 = Reader { block: &mut *b2, pos: 0, total: 0, frame: 0, scope: None, fills: Vec::new() };
    let rec2 = Arc::new(Rec {
        list: clean_this as usize,
        compute: true,
        deferred_reset: false,
        native_decided: AtomicBool::new(true),
        #[cfg(feature = "diagnostics")]
        route: Mutex::new(None),
        first: std::ptr::null_mut(),
        recorded: AtomicU64::new(0),
        published: AtomicU64::new(stream2.len() as u64),
        translated: AtomicU64::new(0),
        state: AtomicU8::new(IDLE),
        reader: UnsafeCell::new(Reader { block: std::ptr::null_mut(), pos: 0, total: 0, frame: 0, scope: None, fills: Vec::new() }),
        done: AtomicBool::new(false),
        demanded: AtomicBool::new(false),
        owner: AtomicU64::new(0),
        late_at_submit: AtomicBool::new(false),
        tables: [AtomicU64::new(0), AtomicU64::new(0)],
        registered: AtomicBool::new(false),
        waiters: AtomicU32::new(0),
        lock: Mutex::new(()),
        moved: Condvar::new(),
        refs: Mutex::new(Vec::new()),
    });
    let closed3 = translate_dispatch(&rec2, &mut r3, stream2.len() as u64, false);
    assert!(closed3);
    assert!(clean_list.uploads.lock().unwrap().is_empty());
    take_uploads_blocks(clean_this, &mut *b2, 0, 0, stream2.len() as u64);
    assert_eq!(clean_list.uploads.lock().unwrap().len(), 1);
}

#[test]
fn compute_chunk_budget_and_routes() {
    let classify_slice = |words: &[u64]| {
        let mut b = stream_block(words);
        classify_blocks(&mut *b, words.len() as u64)
    };
    let reset = u64::from(RESET) | (1 << 16);
    let close = u64::from(CLOSE);
    assert_eq!(classify_slice(&[reset, 0, close]), Route::Idle);
    for (op, route) in [
        (BARRIER, Route::LegacyBarrier),
        (EXECUTE_INDIRECT, Route::Indirect),
        (COPY_TEXTURE, Route::Copyback),
        (TARGETS, Route::GraphicsCmd),
        (DISPATCH, Route::Native),
    ] {
        assert_eq!(classify_slice(&[reset, 0, u64::from(op), close]), route);
    }
    assert_eq!(classify_slice(&[reset, 0, u64::from(DISPATCH)]), Route::EarlyFed);

    // Whole-stream buffering keeps a compute stream past KICK_EVERY until BACKLOG overflow.
    let mut list = thin_list();
    list.kind = 2;
    let this = this_of(&list);
    let f = front(&list);
    f.begin_native_compute(this, std::ptr::null());
    assert!(f.classify_whole);
    for _ in 0..(KICK_EVERY as usize / 4 + 4) {
        f.put(DISPATCH, &[1, 1, 1], &[]);
    }
    assert!(f.written > KICK_EVERY);
    assert!(f.classify_whole, "must stay buffered past KICK_EVERY while below BACKLOG");
    assert_eq!(f.published, 0, "must not publish before Close or BACKLOG overflow");

    // Overflowing BACKLOG flushes the prefix and clears classify_whole.
    while f.classify_whole {
        f.put(DISPATCH, &[1, 1, 1], &[]);
    }
    assert!(!f.classify_whole, "overflow must clear classify_whole");
    assert!(f.published > 0 && f.published <= BACKLOG);
    assert_eq!(classify_blocks(f.rec().first, f.published), Route::EarlyFed);
}

fn guest_resource(texture: bool, flags: u32) -> windows::core::IUnknown {
    use std::ptr::{from_ref, null};
    use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
    use windows::core::Interface;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: if texture { D3D12_RESOURCE_DIMENSION_TEXTURE2D } else { D3D12_RESOURCE_DIMENSION_BUFFER },
        Width: 64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Layout: if texture { D3D12_TEXTURE_LAYOUT_UNKNOWN } else { D3D12_TEXTURE_LAYOUT_ROW_MAJOR },
        Format: if !texture {
            DXGI_FORMAT_UNKNOWN
        } else if flags == 6 {
            DXGI_FORMAT_D32_FLOAT
        } else {
            DXGI_FORMAT_R8G8B8A8_UNORM
        },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAGS(flags as i32),
        ..Default::default()
    };
    let mut raw = null();
    assert_eq!(
        crate::resource::create_committed(
            null(),
            from_ref(&heap).cast(),
            0,
            from_ref(&desc).cast(),
            0,
            null(),
            &crate::resource::PAGEABLE_IIDS[0],
            &mut raw,
        ),
        S_OK
    );
    // SAFETY: successful creation transfers an owned guest COM reference.
    unsafe { windows::core::IUnknown::from_raw(raw.cast_mut().cast()) }
}

#[test]
fn indirect_requires_dispatch_and_complete_ranges() {
    use windows::core::Interface;
    let classify_slice = |words: &[u64]| {
        let mut b = stream_block(words);
        classify_blocks(&mut *b, words.len() as u64)
    };
    let buffer = guest_resource(false, 0);
    let b = buffer.as_raw() as u64;
    assert_eq!(compute_indirect(&[0; 5]), Detail::Invalid);
    assert_eq!(compute_indirect(&[0; 6]), Detail::Invalid);
    for (kind, expected) in [
        (0, Detail::Graphics),
        (1, Detail::Graphics),
        (10, Detail::Graphics),
        (99, Detail::Invalid),
        (2, Detail::Dispatch),
        (105, Detail::Single),
    ] {
        let sig = crate::signature::test_signature(20, vec![[kind, 0, 0, 0]]);
        let ptr = std::ptr::from_ref(sig.as_ref()) as u64;
        let args = [ptr, 3, b, 4, b, 60];
        assert_eq!(compute_indirect(&args), expected);
        if matches!(kind, 2 | 105) {
            let op = u64::from(EXECUTE_INDIRECT) | (6 << 16);
            let mut words = vec![op];
            words.extend(args);
            words.push(u64::from(CLOSE));
            assert_eq!(classify_slice(&words), Route::Native);
            words.insert(7, u64::from(DRAW));
            assert_eq!(classify_slice(&words), Route::GraphicsCmd);
            for (slot, bad) in [
                (1, u32::MAX as u64),
                (1, u64::MAX),
                (2, 0),
                (3, 2),
                (3, 8),
                (3, u64::MAX - 3),
                (5, 1),
                (5, 64),
                (5, u64::MAX - 3),
            ] {
                let mut invalid = args;
                invalid[slot] = bad;
                assert_eq!(compute_indirect(&invalid), Detail::Invalid, "{invalid:?}");
            }
            assert_eq!(compute_indirect(&[ptr, 0, 0, 0, 0, 0]), expected);
        }
    }
    for (stride, count) in [(8, 1), (13, 1), (24, 2), (12, 0)] {
        let sig = crate::signature::test_signature(stride, vec![[2, 0, 0, 0]; count]);
        assert_eq!(
            compute_indirect(&[std::ptr::from_ref(sig.as_ref()) as u64, 1, b, 0, 0, 0]),
            Detail::Invalid
        );
    }
}

#[test]
fn legacy_texture_uav_entry_requires_flag() {
    use windows::core::Interface;
    let texture = guest_resource(true, 0);
    assert_eq!(compute_legacy(&[1, 1, 0, texture.as_raw() as u64, 0, 0x008]), Err(Detail::TextureUav));
}

#[test]
fn legacy_texture_uav_exit_requires_flag() {
    use windows::core::Interface;
    let texture = guest_resource(true, 0);
    assert_eq!(
        compute_legacy(&[1, 1, 0, texture.as_raw() as u64, 0x008 << 32, 0]),
        Err(Detail::TextureUav)
    );
}

#[test]
fn legacy_texture_uav_allows_flagged_transitions() {
    use windows::core::Interface;
    let texture = guest_resource(true, 0x4);
    let t = texture.as_raw() as u64;
    assert_eq!(compute_legacy(&[2, 1, 0, t, 0, 0x008, 0, t, 0x008 << 32, 0]), Ok(()));
}

#[test]
fn legacy_validates_every_raw_state_before_layout_conversion() {
    use windows::core::Interface;
    let classify_slice = |words: &[u64]| {
        let mut b = stream_block(words);
        classify_blocks(&mut *b, words.len() as u64)
    };
    let buffer = guest_resource(false, 0);
    let texture = guest_resource(true, 0);
    let twin = guest_resource(true, 6);
    let (b, t) = (buffer.as_raw() as u64, texture.as_raw() as u64);
    assert_eq!(compute_legacy(&[0, 0]), Ok(()));
    assert_eq!(compute_legacy(&[0, 1]), Ok(()));
    assert_eq!(compute_legacy(&[2, 1, 2, 0, 0, 0, 2, b, 0, 0]), Ok(()));
    assert_eq!(compute_legacy(&[2, 1, 0, b, 0x201 << 32, 8, 0, t, 0x40 << 32, 0x400]), Ok(()));
    for state in [0x80, 0xc0, 0x4, 0x408, 0x48, 0x400000, 0x80000000] {
        assert_eq!(compute_legacy(&[2, 1, 2, b, 0, 0, 0, t, state << 32, 0]), Err(Detail::State));
        assert_eq!(compute_legacy(&[1, 1, 0, b, 0, state]), Err(Detail::State));
    }
    assert_eq!(compute_legacy(&[1, 1, 0, t, 0, 0x200]), Err(Detail::State));
    assert_eq!(compute_legacy(&[1, 1, 0, twin.as_raw() as u64, 0, 8]), Err(Detail::Twin));
    assert_eq!(compute_legacy(&[1, 1, 2, t, 0, 0]), Err(Detail::TextureUav));
    assert_eq!(compute_legacy(&[1, 1, 1, b, 0, 0]), Err(Detail::Alias));
    assert_eq!(compute_legacy(&[1, 1, 1 << 32, b, 0, 0]), Err(Detail::Split));
    assert_eq!(compute_legacy(&[1, 1, 9, b, 0, 0]), Err(Detail::Unknown));
    for bad in [&[0, 1, 0][..], &[1, 1, 2, b, 0], &[u64::MAX, 1], &[1, 0]] {
        assert_eq!(compute_legacy(bad), Err(Detail::Payload));
    }
    assert_eq!(classify_slice(&[u64::from(BARRIER) | (2 << 16), 0, 1, u64::from(DRAW), u64::from(CLOSE)]), Route::GraphicsCmd);
}

#[test]
fn early_large_alternates_large_speculative_picks_and_respects_demanded_lists() {
    let lists = (0..5).map(|_| thin_list()).collect::<Vec<_>>();
    let recs = lists.iter().map(|list| front(list).rec().clone()).collect::<Vec<_>>();
    recs[0].published.store(200, Ordering::Release);
    recs[1].published.store(400, Ordering::Release);
    recs[2].published.store(2_048, Ordering::Release);
    recs[3].published.store(4_096, Ordering::Release);
    recs[4].published.store(3_000, Ordering::Release);

    // Off stays pure FIFO.
    let mut off = Ready {
        lists: recs.iter().cloned().collect(),
        has_reserve: false,
        waiting_regular: 0,
        early_large: EarlyLarge::Off,
    };
    assert!(Arc::ptr_eq(&off.take().unwrap(), &recs[0]));

    // Scan picks the largest eligible entry (recs[3]: 4096 >= 1536 and >= 2 * 200),
    // then forces the very next pick to FIFO front (recs[0]), then scans again (recs[4]).
    let mut ready = Ready {
        lists: recs.iter().cloned().collect(),
        has_reserve: false,
        waiting_regular: 0,
        early_large: EarlyLarge::Scan,
    };
    assert!(Arc::ptr_eq(&ready.take().unwrap(), &recs[3]));
    assert!(Arc::ptr_eq(&ready.take().unwrap(), &recs[0]));
    assert!(Arc::ptr_eq(&ready.take().unwrap(), &recs[4]));

    // A demanded list within the lookahead window suppresses speculative jumping.
    recs[2].demanded.store(true, Ordering::Release);
    let mut demanded_q = Ready {
        lists: VecDeque::from([recs[1].clone(), recs[2].clone(), recs[3].clone()]),
        has_reserve: false,
        waiting_regular: 0,
        early_large: EarlyLarge::Scan,
    };
    assert!(Arc::ptr_eq(&demanded_q.take().unwrap(), &recs[1]));
}

#[test]
fn tail_boost_is_exclusive_rejects_stale_epoch_and_restores_cleanly() {
    let list_a = thin_list();
    let list_b = thin_list();
    let rec_a = front(&list_a).rec().clone();
    let rec_b = front(&list_b).rec().clone();
    let slots = [WorkerSlot::new(), WorkerSlot::new()];
    slots[0].register(100, 0);
    slots[1].register(101, 1);

    let tail = TailBoost::new();
    let epoch_a = slots[0].begin_recording();
    let tok_a = pack_owner(0, epoch_a);
    rec_a.owner.store(tok_a, Ordering::Release);

    let epoch_b = slots[1].begin_recording();
    let tok_b = pack_owner(1, epoch_b);
    rec_b.owner.store(tok_b, Ordering::Release);

    // First stalled worker wins the single exclusive slot.
    let mut raised = Vec::new();
    assert!(tail.try_boost_with(&rec_a, tok_a, &slots, |h, is_self, lvl| {
        assert!(!is_self);
        raised.push((h, lvl));
        true
    }));
    assert_eq!(raised, vec![(100, boost_priority_level(0))]);
    assert_eq!(tail.grants.load(Ordering::Relaxed), 1);

    // Second worker cannot claim while first is boosted.
    assert!(!tail.try_boost_with(&rec_b, tok_b, &slots, |_, _, _| unreachable!()));

    // Finishing worker 0 restores base priority and frees the slot.
    let mut restored = Vec::new();
    rec_a.owner.store(0, Ordering::Release);
    tail.finish_with(0, tok_a, &slots, |h, is_self, lvl| {
        assert!(is_self);
        restored.push((h, lvl));
        true
    });
    assert_eq!(restored, vec![(100, 0)]);
    assert_eq!(tail.restores.load(Ordering::Relaxed), 1);
    assert_eq!(tail.owner.load(Ordering::Acquire), 0);

    // Stale token on worker 0 is rejected.
    assert!(!tail.try_boost_with(&rec_a, tok_a, &slots, |_, _, _| unreachable!()));

    // Failed OS boost does not leak the exclusive owner slot.
    assert!(!tail.try_boost_with(&rec_b, tok_b, &slots, |_, _, _| false));
    assert_eq!(tail.failures.load(Ordering::Relaxed), 1);
    assert_eq!(tail.owner.load(Ordering::Acquire), 0);

    // Now worker 1 can be boosted (ABOVE_NORMAL -> HIGHEST) and restored.
    assert!(tail.try_boost_with(&rec_b, tok_b, &slots, |h, _, lvl| {
        assert_eq!(h, 101);
        assert_eq!(lvl, boost_priority_level(1));
        true
    }));
    rec_b.owner.store(0, Ordering::Release);
    tail.finish_with(1, tok_b, &slots, |_, is_self, lvl| {
        assert!(is_self);
        assert_eq!(lvl, 1);
        true
    });
    assert_eq!(tail.owner.load(Ordering::Acquire), 0);
    assert_eq!(tail.grants.load(Ordering::Relaxed), 2);
    assert_eq!(tail.restores.load(Ordering::Relaxed), 2);
}
