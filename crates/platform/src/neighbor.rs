//! The next of several places in order, as seen from where the user is.

use std::cmp::Ordering;

/// The place after the user, or the one before, out of `places` in order. From
/// the last one it goes on with the first. `side` tells where a place is.
pub fn neighbor<T>(
    places: impl DoubleEndedIterator<Item = T> + Clone,
    side: impl Fn(&T) -> Ordering,
    forward: bool,
) -> Option<T> {
    let (mut all, mut others) = (places.clone(), places);
    if forward {
        others
            .find(|place| side(place).is_gt())
            .or_else(|| all.next())
    } else {
        (others.rfind(|place| side(place).is_lt())).or_else(|| all.next_back())
    }
}
