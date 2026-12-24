//! Where a real plug was when it lost its power: compares its flash with every
//! state that the simulation goes through.

use std::ops::Range;

use crate::flash::{Flash, Op};
use crate::stock::{self, Life};

const SUPPLY_MV: u32 = 3_300;

#[derive(Debug, PartialEq, Eq)]
pub enum Place {
    /// After this many operations. The last number is the same unless later
    /// operations changed nothing.
    Between(usize, usize),
    /// In the operation with this index, the first one that fits: everything
    /// else is as before it, and this many bytes of its sector or page are not.
    Inside(usize, usize),
    Nowhere,
}

/// What a plug does from power-up in state `start` until stock runs.
pub fn course(start: &[u8]) -> Result<Flash, String> {
    let mut flash = Flash::new(start.to_vec());
    flash.history = Some(Vec::new());
    match stock::live(&mut flash, 1, SUPPLY_MV, &mut |_| {}) {
        Life::Stock => Ok(flash),
        life => Err(format!("stock does not come back: {life:?}")),
    }
}

/// Find `actual` on the way of `course` from `start`. Only `areas` count.
pub fn locate(start: &[u8], course: &Flash, actual: &[u8], areas: &[Range<usize>]) -> Place {
    let counts = |at: usize| areas.iter().any(|area| area.contains(&at));
    let mut state = start.to_vec();
    let mut wrong = (0..state.len())
        .filter(|at| counts(*at) && state[*at] != actual[*at])
        .count();
    let mut found = (wrong == 0).then_some((0, 0));
    let mut inside = None;
    let history = course.history.as_deref().unwrap_or_default();
    for (index, (at, bytes)) in history.iter().enumerate() {
        let range = *at..at + bytes.len();
        let differs = |state: &[u8]| {
            let of = |place: &usize| counts(*place) && state[*place] != actual[*place];
            range.clone().filter(of).count()
        };
        let before = differs(&state);
        // Everything outside this operation fits already. An interrupted erase
        // can leave anything in its sector; in a write, each bit is either
        // still the old one or already the new one.
        let erase = matches!(course.ops.get(index), Some(Op::Erase(_)));
        let torn = |at: usize| {
            let new = bytes[at - range.start];
            erase || (actual[at] ^ state[at]) & (actual[at] ^ new) == 0
        };
        if wrong == before && before > 0 && range.clone().all(|at| !counts(at) || torn(at)) {
            inside.get_or_insert((index, before));
        }
        state[range.clone()].copy_from_slice(bytes);
        wrong = wrong - before + differs(&state);
        if wrong == 0 {
            let first = found.map_or(index + 1, |(first, _)| first);
            found = Some((first, index + 1));
        }
    }
    match (found, inside) {
        (Some((first, last)), _) => Place::Between(first, last),
        (None, Some((index, neither))) => Place::Inside(index, neither),
        (None, None) => Place::Nowhere,
    }
}

/// A name for the phase that operation `index` belongs to.
pub fn phase(course: &Flash, index: usize) -> &'static str {
    let marker = |op: &Op| {
        matches!(
            op,
            Op::Erase(crate::MARKER) | Op::Program(crate::MARKER.., _)
        )
    };
    let orders: Vec<usize> = (0..course.ops.len())
        .filter(|index| marker(&course.ops[*index]))
        .collect();
    // The bootloader writes its marker twice, two operations each.
    let [three, _, four, started, ..] = orders[..] else {
        return "?";
    };
    let copy = orders[4..].iter().rfind(|at| **at + 100 < course.ops.len());
    match index {
        _ if index < three => "bootloader erases",
        _ if index < four => "BOOTLOADER COPIES",
        _ if index <= started => "bootloader's last marker",
        _ if copy.is_some_and(|copy| index <= *copy) => "loader sets its order",
        _ => match course.ops.get(index) {
            Some(Op::Erase(_)) => "loader erases",
            Some(Op::Program(at, _)) if *at < crate::MARKER => "loader copies stock",
            _ => "loader finishes",
        },
    }
}
