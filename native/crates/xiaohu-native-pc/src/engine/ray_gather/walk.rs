//! Our walk: a block of entries is looked at, by this thread or the helper, and at once committed here, in the engine's order. After EngineHook's (see
//! [`super`]).
use std::cell::RefCell;

use xiaohu_native_ray_gather::commit::Walk;
use xiaohu_native_ray_gather::entry::SimplerCounts;
use xiaohu_native_ray_gather::head::head;
use xiaohu_native_ray_gather::mem::Process;
use xiaohu_native_ray_gather::walk::{Looks, end, look, look_block, records};

use crate::engine::parts::RAY_SIMPLER;
use super::asked::Asked;
use super::hand::Hand;
use super::{helper, place};

/// Entries that are looked at together, then committed.
pub(super) const BLOCK: u32 = 64;

thread_local! {
    /// This thread's looks. The room stays between walks.
    static LOOKS: RefCell<Looks> = RefCell::new(Looks::default());
}

/// Gathers what rays can hit of the scene at `scene`, on the thread and in the place of the engine's walk.
pub(super) fn run(scene: usize) {
    // SAFETY: it reads and writes what the engine's walk does, on the thread that was about to run that.
    let (m, mut hand) = unsafe { (Process::new(), Hand::new()) };
    let s = scene as u64;
    let simpler_in_place = RAY_SIMPLER.is_in_place();
    let (simpler_on, simpler_from_sq) = super::simpler_from_sq();
    let mut simpler = SimplerCounts::default();
    LOOKS.with_borrow_mut(|looks| {
        let world = place::world(&m, simpler_from_sq);
        let seen = head(&m, &Asked, &world, s);
        let again = |hand: &Hand, record: u64, fresh: &mut Looks| look(hand, &Asked, &world, &seen, s, record, fresh);
        // (With a helper the walk's end has to be known before blocks are handed out: behind it the list is not the walk's.)
        let size = records(&m, s);
        let last = if helper::is_taken() { end(&m, s, size) } else { size };
        let mut helped = helper::open(s, world, seen, last);
        let mut walk = Walk::begin(&mut hand, &world, s);
        let mut from = 0;
        loop {
            let to = last.min(from + BLOCK);
            let (rows, on): (&Looks, bool) = match &mut helped {
                Some(helped) => {
                    let look = |k: usize, rows: &mut Looks| {
                        rows.clear();
                        let from = k as u32 * BLOCK;
                        look_block(&m, &Asked, &world, &seen, s, from, last.min(from + BLOCK), rows);
                    };
                    (helped.fetch((from / BLOCK) as usize, &mut *looks, look), true)
                }
                None => {
                    looks.clear();
                    let on = look_block(&m, &Asked, &world, &seen, s, from, to, &mut *looks);
                    (&*looks, on)
                }
            };
            if simpler_in_place {
                simpler.add(rows.simpler);
            }
            walk.block(&mut hand, &Asked, &world, s, rows, again);
            if !on || to >= last {
                break;
            }
            from = to;
        }
        if let Some(helped) = helped {
            helped.close(walk.late);
        }
        Walk::end(&mut hand, &world, s);
    });
    if simpler_in_place {
        super::note_simpler(simpler_on, simpler);
    }
}
