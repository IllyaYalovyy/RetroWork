//! A review as it travels. Most of its files stay the same from one time to the next,
//! and their texts are large, so only those that are new go along.

use std::{collections::HashMap, sync::Arc};

use serde::{Deserialize, Serialize};

use super::{comparison::Differing, review::Snapshot};

/// A snapshot without the files that the one before it had as well.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Fresh {
    /// Its lists have only the files that are new.
    rest: Snapshot,
    /// Where each file of the three lists comes from: this place in the list before, or
    /// else the next new one.
    order: [Vec<Option<usize>>; 3],
}

impl Fresh {
    /// Leaves out the files that `last` has, which the other side was told before.
    pub(super) fn new(mut next: Snapshot, last: Option<&Snapshot>) -> Self {
        let nothing = Snapshot::default();
        let last = last.unwrap_or(&nothing);
        let order = [
            take_known(&mut next.commit, &last.commit),
            take_known(&mut next.index, &last.index),
            (differing_mut(&mut next))
                .map_or_else(Vec::new, |files| take_known(files, differing(last))),
        ];
        Self { rest: next, order }
    }

    /// The whole snapshot. `last` must be the one before it, or else there is none.
    pub(super) fn complete(self, last: Option<&Snapshot>) -> Option<Snapshot> {
        let nothing = Snapshot::default();
        let last = last.unwrap_or(&nothing);
        let Self { mut rest, order } = self;
        let [commit, index, since] = order;
        put_back(&mut rest.commit, commit, &last.commit)?;
        put_back(&mut rest.index, index, &last.index)?;
        if let Some(files) = differing_mut(&mut rest) {
            put_back(files, since, differing(last))?;
        }
        Some(rest)
    }
}

/// The files that differ from an older commit, as far as that was asked for.
fn differing(snapshot: &Snapshot) -> &[Arc<Differing>] {
    match &snapshot.since {
        Some((_, Ok(difference))) => &difference.files,
        _ => &[],
    }
}

fn differing_mut(snapshot: &mut Snapshot) -> Option<&mut Vec<Arc<Differing>>> {
    match &mut snapshot.since {
        Some((_, Ok(difference))) => Some(&mut difference.files),
        _ => None,
    }
}

/// Takes the files out of `list` that `last` has, and tells where all of them are.
fn take_known<T>(list: &mut Vec<Arc<T>>, last: &[Arc<T>]) -> Vec<Option<usize>> {
    let last = last.iter().enumerate();
    let places: HashMap<_, _> = last
        .map(|(place, file)| (Arc::as_ptr(file), place))
        .collect();
    let place = |file: &Arc<T>| places.get(&Arc::as_ptr(file)).copied();
    let order = list.iter().map(place).collect();
    list.retain(|file| place(file).is_none());
    order
}

/// Undoes [`take_known`].
fn put_back<T>(list: &mut Vec<Arc<T>>, order: Vec<Option<usize>>, last: &[Arc<T>]) -> Option<()> {
    let mut fresh = std::mem::take(list).into_iter();
    let files = order.into_iter().map(|place| match place {
        Some(place) => last.get(place).cloned(),
        None => fresh.next(),
    });
    *list = files.collect::<Option<_>>()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_new_files_travel_and_the_order_is_kept() {
        let files = ["a", "b", "c", "d"].map(|name| Arc::new(name.to_owned()));
        let [a, b, c, d] = &files;
        let list = |files: &[&Arc<String>]| files.iter().copied().cloned().collect::<Vec<_>>();
        let last = list(&[a, b, c]);
        for (next, fresh) in [
            (list(&[c, d, a]), list(&[d])),
            (list(&[a, b, c]), Vec::new()),
            (Vec::new(), Vec::new()),
            (list(&[d, d]), list(&[d, d])),
        ] {
            let mut sent = next.clone();
            let order = take_known(&mut sent, &last);
            assert_eq!(sent, fresh);
            put_back(&mut sent, order, &last).unwrap();
            assert_eq!(sent, next);
            assert!((sent.iter().zip(&next)).all(|(sent, next)| Arc::ptr_eq(sent, next)));
        }

        // Without the list that it was made for, nothing is made up.
        let mut sent = list(&[a, d]);
        let order = take_known(&mut sent, &last);
        assert_eq!(put_back(&mut sent, order, &[]), None);
    }
}
