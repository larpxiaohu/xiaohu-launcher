//! Every place of its tables a compute program takes a descriptor from, where
//! that can be said for certain.
//!
//! The console's compiler lists what a program uses, but not what it picks: from
//! the view heap, from a table at an index it computes, or a descriptor each lane
//! fetches. Who has to know all a program can touch needs the code itself.

use crate::native::{NativeProgram, RootParam, RootType};
use crate::resource::{Address, CODE, Role, Site, Source};

/// The table places (root parameter, dword in its table) every descriptor and
/// every other word read out of a table comes from. `None`: the program picks
/// one at run time, reaches memory no root parameter names, or was not
/// understood to the end.
pub fn table_places(native: &NativeProgram) -> Option<Vec<(u8, u32)>> {
    if crate::spill::is_spilled(native) || native.layout.iter().any(|p| p.root == RootType::ResourceHeap) {
        return None;
    }
    let program = crate::spill::build(native).ok()?;
    let found = crate::resource::track(&program, &native.layout, native.stage, None).ok()?;
    if !found.bvh.is_empty() || !found.waterfall.loads.is_empty() {
        return None;
    }
    let fixed = |s: &Source| matches!(s, Source::Loaded { .. } | Source::Constant(_));
    if !found.descriptors.iter().all(|d| d.source.leaves().into_iter().all(fixed)) {
        return None;
    }
    let mut places = Vec::new();
    for (_, at) in &found.scalar {
        if at.param == CODE {
            continue;
        }
        let param = native.layout.get(at.param)?;
        match param.root {
            RootType::Table if at.dynamic.is_none() => places.push((param.slot, at.offset / 4)),
            // The bytes behind a root view: whoever binds it knows them.
            RootType::Descriptor => {}
            _ => return None,
        }
    }
    places.sort_unstable();
    places.dedup();
    Some(places)
}

/// Whether every store and atomic of a program goes to a view at a fixed place of a
/// table, or into the bytes behind a root view: to what its bind names. False as well
/// where the program was not understood to the end.
pub fn stores_named(native: &NativeProgram) -> bool {
    let Ok(program) = crate::spill::build(native) else { return false };
    let Ok(found) = crate::resource::track(&program, &native.layout, native.stage, None) else { return false };
    let writes = |(block, at): Site| {
        let name = program.blocks[block].insts[at].name();
        name.contains("store") || name.contains("atomic")
    };
    let views = found.descriptors.iter().filter(|d| d.role == Role::Resource && writes(d.site));
    views.flat_map(|d| d.source.leaves()).all(|leaf| fixed_view(&native.layout, &found.scalar, leaf))
        && found.scalar.iter().filter(|(site, _)| writes(*site)).all(|(_, at)| {
            native.layout.get(at.param).is_some_and(|p| p.root == RootType::Descriptor)
        })
}

/// Whether `leaf` is always the same entry of a table, or fixed in the code.
fn fixed_view(layout: &[RootParam], scalar: &[(Site, Address)], leaf: &Source) -> bool {
    match leaf {
        Source::Constant(_) => true,
        Source::Loaded { load, .. } => scalar.iter().find(|(site, _)| site == load).is_some_and(|(_, at)| {
            at.dynamic.is_none() && layout.get(at.param).is_some_and(|p| p.root == RootType::Table)
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Value;

    #[test]
    fn a_view_is_fixed_only_at_a_place_of_a_table_nothing_computes() {
        let param = |root| RootParam { root, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0 };
        let layout = [param(RootType::Table), param(RootType::ResourceHeap), param(RootType::Descriptor)];
        let at = |param, dynamic| Address { param, offset: 32, dynamic };
        let scalar =
            [((0, 0), at(0, None)), ((0, 1), at(0, Some(Value(0)))), ((0, 2), at(1, None)), ((0, 3), at(CODE, None))];
        let fixed = |load| fixed_view(&layout, &scalar, &Source::Loaded { load, first: 0 });
        assert!(fixed((0, 0)));
        assert!(!fixed((0, 1)), "the index is computed");
        assert!(!fixed((0, 2)), "out of the heap");
        assert!(!fixed((0, 3)));
        assert!(!fixed((1, 0)), "a load nobody traced");
        assert!(fixed_view(&layout, &scalar, &Source::Constant(vec![0; 8])));
        assert!(!fixed_view(&layout, &scalar, &Source::Fetched { load: (0, 0), first: 0 }), "each lane its own");
        assert!(!fixed_view(&layout, &scalar, &Source::Built { address: at(2, None), bits: 0, words: [0; 2] }));
    }
}
