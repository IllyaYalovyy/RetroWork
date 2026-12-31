//! The editor groups of the document area.
//!
//! Each group shows some of the open documents as tabs, one of them in front.
//! There is one group, or two that divide the area side by side or one above
//! the other. One group has the focus: its front tab is the active document
//! that commands act on.
//!
//! A document can be shown in both groups. Each group then has its own view of
//! the same document, which stays open while either group shows it. A group
//! that loses its last tab closes, and the other group fills the area.

use serde::{Deserialize, Serialize};

use crate::{
    id::DocumentId,
    state::{PersistedDocument, PersistedSplit, SavedTabs},
};

/// The smallest share of the document area that either group keeps.
pub const MIN_SHARE: f32 = 0.15;

/// How much Grow Group and Shrink Group change the focused group's share.
pub const SHARE_STEP: f32 = 0.1;

/// Identity of an editor group while it is open. A closed group's identity is
/// not used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(u64);

/// Where the second group is, relative to the first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitAxis {
    /// On the right of the first group.
    #[default]
    Right,
    /// Below the first group.
    Down,
}

impl SplitAxis {
    /// The axis in one word: `right` or `down`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Down => "down",
        }
    }
}

/// The tabs of one group and the one in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorGroup {
    id: GroupId,
    tabs: Vec<DocumentId>,
    /// How many of the first tabs are pinned.
    pinned: usize,
    active: Option<DocumentId>,
    /// The tabs that were in front, the one used last first. While the user goes
    /// through them, the one in front is not the first yet.
    used: Vec<DocumentId>,
}

impl EditorGroup {
    fn new(id: GroupId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            pinned: 0,
            active: None,
            used: Vec::new(),
        }
    }

    /// The identity of this group.
    pub fn id(&self) -> GroupId {
        self.id
    }

    /// The documents this group shows, in tab order.
    pub fn tabs(&self) -> &[DocumentId] {
        &self.tabs
    }

    /// The first tabs, which stay open when the others are closed together.
    pub fn pinned_tabs(&self) -> &[DocumentId] {
        &self.tabs[..self.pinned]
    }

    /// Whether the tab of `document` is one of [`Self::pinned_tabs`].
    pub fn is_pinned(&self, document: DocumentId) -> bool {
        self.pinned_tabs().contains(&document)
    }

    /// The tab in front. `None` while the group is empty, or before any of its
    /// tabs was brought to the front.
    pub fn active(&self) -> Option<DocumentId> {
        self.active
    }

    /// The documents this group shows, the one used last first. Those that were
    /// never in front follow in tab order.
    pub fn tabs_by_use(&self) -> Vec<DocumentId> {
        let rest = self.tabs.iter().filter(|tab| !self.used.contains(tab));
        self.used.iter().chain(rest).copied().collect()
    }

    /// Whether the user goes through the tabs, and has not stopped at the one in
    /// front.
    pub fn is_passing(&self) -> bool {
        self.active.as_ref() != self.used.first()
    }

    fn shows(&self, document: DocumentId) -> bool {
        self.tabs.contains(&document)
    }

    fn add(&mut self, document: DocumentId) {
        if !self.shows(document) {
            self.tabs.push(document);
        }
    }

    /// Brings `document` to the front, with a tab if it has none.
    fn show(&mut self, document: DocumentId) {
        self.settle();
        self.add(document);
        self.active = Some(document);
        self.settle();
    }

    /// Makes the tab in front the one used last.
    fn settle(&mut self) {
        if let Some(active) = self.active {
            self.used.retain(|tab| *tab != active);
            self.used.insert(0, active);
        }
    }

    /// Takes the tab of `document` out of the row. Returns where it was.
    fn take(&mut self, document: DocumentId) -> Option<usize> {
        let position = self.tabs.iter().position(|&tab| tab == document)?;
        self.tabs.remove(position);
        self.pinned -= usize::from(position < self.pinned);
        Some(position)
    }

    /// Puts the tab of `document` into the row at `place`, or as near to it as
    /// the pinned tabs stay before the others.
    fn put(&mut self, document: DocumentId, place: usize, pinned: bool) {
        let place = if pinned {
            place.min(self.pinned)
        } else {
            place.clamp(self.pinned, self.tabs.len())
        };
        self.tabs.insert(place, document);
        self.pinned += usize::from(pinned);
    }

    /// Pins the tab of `document`, behind those that are pinned already, or lets
    /// it go, before those that are not.
    fn pin(&mut self, document: DocumentId, pinned: bool) {
        if self.is_pinned(document) != pinned && self.take(document).is_some() {
            self.put(document, self.pinned, pinned);
        }
    }

    /// Removes the tab of `document`. When it was in front, the one used before
    /// it comes to the front, or a neighbour if none was. Returns whether the
    /// group showed the document.
    fn remove(&mut self, document: DocumentId) -> bool {
        let Some(position) = self.take(document) else {
            return false;
        };
        self.used.retain(|tab| *tab != document);
        if self.active == Some(document) {
            let neighbour = self.tabs.get(position).or(self.tabs.last());
            self.active = self.used.first().or(neighbour).copied();
            self.settle();
        }
        true
    }
}

/// The groups of the document area, which one has the focus, and how two
/// groups share the area.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorGroups {
    /// One group, or two: the first is on the left or at the top.
    groups: Vec<EditorGroup>,
    focused: usize,
    axis: SplitAxis,
    /// The share of the area that the first group takes while there are two.
    share: f32,
    next_id: u64,
}

impl Default for EditorGroups {
    fn default() -> Self {
        Self {
            groups: vec![EditorGroup::new(GroupId(1))],
            focused: 0,
            axis: SplitAxis::Right,
            share: 0.5,
            next_id: 2,
        }
    }
}

impl EditorGroups {
    /// The groups, the first on the left or at the top.
    pub fn groups(&self) -> &[EditorGroup] {
        &self.groups
    }

    /// The group that has the focus.
    pub fn focused(&self) -> &EditorGroup {
        &self.groups[self.focused]
    }

    /// The group with identity `id`, while it is open.
    pub fn group(&self, id: GroupId) -> Option<&EditorGroup> {
        self.groups.iter().find(|group| group.id == id)
    }

    /// How the area is divided and the first group's share of it, while there
    /// are two groups.
    pub fn split(&self) -> Option<(SplitAxis, f32)> {
        (self.groups.len() == 2).then_some((self.axis, self.share))
    }

    /// Whether a group other than `group` shows `document`.
    pub fn shown_elsewhere(&self, group: GroupId, document: DocumentId) -> bool {
        (self.groups.iter()).any(|other| other.id != group && other.shows(document))
    }

    fn position(&self, group: GroupId) -> Option<usize> {
        self.groups.iter().position(|other| other.id == group)
    }

    /// Adds `document` as the last tab of the focused group, unless it has one.
    pub(crate) fn add(&mut self, document: DocumentId) {
        self.groups[self.focused].add(document);
    }

    /// Brings `document` to the front of the focused group, adding its tab
    /// there when the group does not show it yet.
    pub(crate) fn activate(&mut self, document: DocumentId) {
        self.groups[self.focused].show(document);
    }

    /// Brings another tab of the focused group to the front: the one used before
    /// the current one, or the other way round. The order stays as it is until
    /// [`Self::settle`], so that the next step goes on from there.
    pub(crate) fn pass_tabs(&mut self, back: bool) {
        let group = &mut self.groups[self.focused];
        group.used = group.tabs_by_use();
        let count = group.used.len();
        let step = if back { 1 } else { count.saturating_sub(1) };
        if let Some(at) = (group.used.iter()).position(|tab| Some(*tab) == group.active) {
            group.active = Some(group.used[(at + step) % count]);
        }
    }

    /// Ends what [`Self::pass_tabs`] began: the tab in front is the one used
    /// last from now on.
    pub(crate) fn settle(&mut self) {
        self.groups[self.focused].settle();
    }

    /// The tab on the right of the one in front of the focused group, or on the
    /// left. The first follows the last.
    pub(crate) fn tab_beside(&self, right: bool) -> Option<DocumentId> {
        let group = self.focused();
        let at = (group.tabs.iter()).position(|tab| Some(*tab) == group.active)?;
        let count = group.tabs.len();
        let step = if right { 1 } else { count - 1 };
        (count > 1).then(|| group.tabs[(at + step) % count])
    }

    /// Gives the focus to `group`. Returns whether the focus moved.
    pub(crate) fn focus(&mut self, group: GroupId) -> bool {
        match self.position(group) {
            Some(position) if position != self.focused => {
                self.focused = position;
                true
            }
            _ => false,
        }
    }

    /// Removes every tab of `document`. A second group left without tabs
    /// closes.
    pub(crate) fn remove_document(&mut self, document: DocumentId) {
        for group in &mut self.groups {
            group.remove(document);
        }
        self.close_empty();
    }

    /// Removes the tab of `document` from `group` only. A second group left
    /// without tabs closes. Returns whether the group showed the document.
    pub(crate) fn remove_tab(&mut self, group: GroupId, document: DocumentId) -> bool {
        let Some(position) = self.position(group) else {
            return false;
        };
        let removed = self.groups[position].remove(document);
        self.close_empty();
        removed
    }

    /// Pins the tab of `document` in `group`, behind those that are pinned
    /// already, or lets it go, before those that are not.
    pub(crate) fn pin_tab(&mut self, group: GroupId, document: DocumentId, pinned: bool) {
        if let Some(position) = self.position(group) {
            self.groups[position].pin(document, pinned);
        }
    }

    /// Moves the tab of `document` from the group `from` to the group `to`, into
    /// the place of the tab `at` or after the last one, where it comes to the
    /// front and gets the focus. A pinned one stays pinned and among the pinned
    /// tabs. A document that `to` shows already keeps one tab there. A group
    /// left without tabs closes. Returns whether there was such a tab.
    pub(crate) fn move_tab(
        &mut self,
        from: GroupId,
        document: DocumentId,
        to: GroupId,
        at: Option<DocumentId>,
    ) -> bool {
        let (Some(source), Some(target)) = (self.position(from), self.position(to)) else {
            return false;
        };
        if !self.groups[source].shows(document) {
            return false;
        }
        let pinned = self.groups[source].is_pinned(document);
        if source != target {
            self.groups[source].remove(document);
        }
        let group = &mut self.groups[target];
        let place = at.and_then(|at| group.tabs.iter().position(|tab| *tab == at));
        group.take(document);
        group.put(document, place.unwrap_or(usize::MAX), pinned);
        group.show(document);
        self.focused = target;
        self.close_empty();
        true
    }

    fn close_empty(&mut self) {
        if self.groups.len() == 2
            && let Some(empty) = self.groups.iter().position(|group| group.tabs.is_empty())
        {
            self.groups.remove(empty);
            self.focused = 0;
        }
    }

    /// Shows `document` in the group other than the focused one, creating that
    /// group in the direction of `axis`, and gives it the focus. With two
    /// groups, `axis` becomes the direction of the existing split.
    pub(crate) fn split_with(&mut self, axis: SplitAxis, document: DocumentId) {
        if self.groups.len() == 1 {
            self.add_group(1, axis, 0.5);
        }
        self.axis = axis;
        self.focused = 1 - self.focused;
        self.activate(document);
    }

    /// Closes `group` while there are two. Its tabs move to the other group,
    /// after that group's own; a document both show keeps one tab. When the
    /// closed group had the focus, its front tab comes to the front of the
    /// other group. Returns whether a group closed.
    pub(crate) fn close_group(&mut self, group: GroupId) -> bool {
        let Some(position) = self.position(group).filter(|_| self.groups.len() == 2) else {
            return false;
        };
        let closed = self.groups.remove(position);
        let remaining = &mut self.groups[0];
        for &document in &closed.tabs {
            remaining.add(document);
            if closed.is_pinned(document) {
                remaining.pin(document, true);
            }
        }
        if self.focused == position
            && let Some(active) = closed.active
        {
            remaining.show(active);
        }
        self.focused = 0;
        true
    }

    /// Sets the first group's share of the area, kept so that each group has
    /// at least [`MIN_SHARE`]. A share that is not a finite number is ignored.
    /// Returns whether the share changed.
    pub(crate) fn set_share(&mut self, share: f32) -> bool {
        if !share.is_finite() {
            return false;
        }
        let share = share.clamp(MIN_SHARE, 1. - MIN_SHARE);
        let changed = self.share != share;
        self.share = share;
        changed
    }

    /// Makes the focused group larger by [`SHARE_STEP`], or smaller when
    /// `grow` is false, while there are two groups. Returns whether the share
    /// changed.
    pub(crate) fn resize_focused(&mut self, grow: bool) -> bool {
        if self.groups.len() != 2 {
            return false;
        }
        let step = if grow == (self.focused == 0) {
            SHARE_STEP
        } else {
            -SHARE_STEP
        };
        self.set_share(self.share + step)
    }

    /// The tabs of the documents that `position` finds in `documents`, for
    /// [`Self::reopen`]. If another one is in front of a group, the one used last
    /// before it counts as in front. `closes` names the tabs that close now, also those
    /// that `position` does not find because they cannot be opened again.
    pub(crate) fn save(
        &self,
        documents: Vec<PersistedDocument>,
        position: impl Fn(DocumentId) -> Option<usize>,
        closes: impl Fn(DocumentId) -> bool,
    ) -> SavedTabs {
        let of = |tabs: &[DocumentId]| tabs.iter().filter_map(|tab| position(*tab)).collect();
        let front = |group: &EditorGroup| {
            (group.active.into_iter().chain(group.tabs_by_use())).find_map(&position)
        };
        let split = self.split().map(|(axis, share)| PersistedSplit {
            axis,
            share,
            tabs: [0, 1].map(|index| of(&self.groups[index].tabs)),
            active: [0, 1].map(|index| front(&self.groups[index])),
            second_focused: self.focused == 1,
        });
        SavedTabs {
            documents,
            active_document: front(self.focused()),
            pinned: (self.groups.iter())
                .map(|group| of(group.pinned_tabs()))
                .collect(),
            closed_groups: (self.groups.iter().enumerate())
                .filter(|(_, group)| split.is_some() && group.tabs.iter().all(|tab| closes(*tab)))
                .map(|(index, _)| index)
                .collect(),
            split,
        }
    }

    /// Puts saved tabs behind those that are there, each in its group, and brings the ones
    /// to the front that were there. `opened` names the document that a saved one is now;
    /// one without a name is left out.
    pub(crate) fn reopen(&mut self, saved: &SavedTabs, opened: &[Option<DocumentId>]) {
        let all: Vec<_> = (0..saved.documents.len()).collect();
        let groups = match &saved.split {
            Some(split) => vec![
                (&split.tabs[0], split.active[0]),
                (&split.tabs[1], split.active[1]),
            ],
            None => vec![(&all, saved.active_document)],
        };
        let opened = |position: &usize| opened.get(*position).copied().flatten();
        let used: Vec<_> = (groups.into_iter().enumerate())
            .map(|(index, (tabs, front))| {
                let tabs: Vec<_> = tabs.iter().filter_map(opened).collect();
                (index, tabs, front.as_ref().and_then(opened))
            })
            .filter(|(_, tabs, _)| !tabs.is_empty())
            .collect();
        if let Some(split) = &saved.split
            && self.groups.len() == 1
        {
            let is_empty = self.groups[0].tabs.is_empty();
            let has_closed = |index| !is_empty && saved.closed_groups.contains(&index);
            let missing = match used[..] {
                [_, _] => Some(usize::from(!has_closed(0) || has_closed(1))),
                [(index, ..)] if has_closed(index) => Some(index),
                _ => None,
            };
            if let Some(index) = missing {
                self.add_group(index, split.axis, split.share);
            }
        }
        let is_split = self.groups.len() == 2;
        let place = |index: usize| if is_split { index } else { 0 };
        for (index, tabs, front) in &used {
            let pinned: Vec<_> = (saved.pinned.get(*index).into_iter().flatten())
                .filter_map(opened)
                .collect();
            let group = &mut self.groups[place(*index)];
            for tab in tabs {
                group.add(*tab);
            }
            for tab in pinned.into_iter().filter(|tab| tabs.contains(tab)) {
                group.pin(tab, true);
            }
            group.show(front.unwrap_or(tabs[0]));
        }
        let focused = usize::from((saved.split.as_ref()).is_some_and(|it| it.second_focused));
        if let Some((index, ..)) =
            (used.iter().find(|(index, ..)| *index == focused)).or(used.first())
        {
            self.focused = place(*index);
        }
    }

    /// Opens an empty group beside the only one, as the first (0) or the second (1).
    /// The focus stays where it is.
    fn add_group(&mut self, index: usize, axis: SplitAxis, share: f32) {
        let id = GroupId(self.next_id);
        self.next_id += 1;
        self.groups.insert(index, EditorGroup::new(id));
        self.focused = 1 - index;
        self.axis = axis;
        self.set_share(share);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(id: u64) -> DocumentId {
        DocumentId(id)
    }

    fn groups_with(documents: &[u64]) -> EditorGroups {
        let mut groups = EditorGroups::default();
        for &id in documents {
            groups.activate(doc(id));
        }
        groups
    }

    fn tabs(groups: &EditorGroups) -> Vec<Vec<u64>> {
        (groups.groups.iter())
            .map(|group| group.tabs.iter().map(|id| id.0).collect())
            .collect()
    }

    #[test]
    fn a_split_shows_the_document_in_a_new_focused_group() {
        let mut groups = groups_with(&[1, 2]);
        assert_eq!(groups.split(), None);
        groups.split_with(SplitAxis::Down, doc(2));
        assert_eq!(tabs(&groups), [vec![1, 2], vec![2]]);
        assert_eq!(groups.split(), Some((SplitAxis::Down, 0.5)));
        assert_eq!(groups.focused().id(), groups.groups()[1].id());
        assert_eq!(groups.focused().active(), Some(doc(2)));
        assert!(groups.shown_elsewhere(groups.groups()[0].id(), doc(2)));
        assert!(!groups.shown_elsewhere(groups.groups()[0].id(), doc(1)));

        // Splitting again changes the direction and shows the document in the
        // other group, which takes the focus.
        groups.activate(doc(3));
        groups.split_with(SplitAxis::Right, doc(3));
        assert_eq!(tabs(&groups), [vec![1, 2, 3], vec![2, 3]]);
        assert_eq!(groups.split(), Some((SplitAxis::Right, 0.5)));
        assert_eq!(groups.focused().id(), groups.groups()[0].id());
    }

    #[test]
    fn a_group_that_loses_its_last_tab_closes() {
        let mut groups = groups_with(&[1, 2]);
        groups.split_with(SplitAxis::Right, doc(2));
        let second = groups.groups()[1].id();
        assert!(groups.remove_tab(second, doc(2)));
        assert_eq!(tabs(&groups), [vec![1, 2]]);
        assert_eq!(groups.split(), None);
        assert!(!groups.remove_tab(second, doc(2)), "the group is closed");

        groups.split_with(SplitAxis::Right, doc(1));
        groups.remove_document(doc(1));
        assert_eq!(tabs(&groups), [vec![2]]);
        assert_eq!(groups.focused().active(), Some(doc(2)));
    }

    #[test]
    fn removing_the_front_tab_brings_its_neighbour_forward() {
        let mut groups = groups_with(&[1, 2, 3]);
        groups.activate(doc(2));
        groups.remove_document(doc(2));
        assert_eq!(groups.focused().active(), Some(doc(3)));
        groups.remove_document(doc(3));
        assert_eq!(groups.focused().active(), Some(doc(1)));
        groups.remove_document(doc(1));
        assert_eq!(groups.focused().active(), None);
    }

    #[test]
    fn going_through_the_tabs_follows_their_use_until_the_user_stops() {
        let mut groups = groups_with(&[1, 2, 3, 4]);
        let front = |groups: &EditorGroups| groups.focused().active().map(|tab| tab.0);
        groups.pass_tabs(true);
        groups.pass_tabs(true);
        assert_eq!(front(&groups), Some(2));
        groups.pass_tabs(false);
        assert_eq!(front(&groups), Some(3), "one step back");
        assert!(groups.focused().is_passing());
        groups.settle();
        assert_eq!(groups.focused().tabs_by_use(), [3, 4, 2, 1].map(doc));

        // One step goes to and fro between the two that were used last, and
        // closing a tab goes back to the one before.
        groups.pass_tabs(true);
        groups.settle();
        assert_eq!(front(&groups), Some(4));
        groups.remove_document(doc(4));
        assert_eq!(front(&groups), Some(3));
        groups.remove_document(doc(3));
        assert_eq!(front(&groups), Some(2));
        assert_eq!(groups.tab_beside(true), Some(doc(1)), "after the last tab");
    }

    #[test]
    fn a_tab_moves_within_its_group_and_to_the_other() {
        let mut groups = groups_with(&[1, 2, 3]);
        let first = groups.focused().id();
        assert!(groups.move_tab(first, doc(1), first, Some(doc(3))));
        assert_eq!(tabs(&groups), [vec![2, 3, 1]]);
        assert!(groups.move_tab(first, doc(1), first, Some(doc(2))));
        assert_eq!(tabs(&groups), [vec![1, 2, 3]]);
        assert!(groups.move_tab(first, doc(1), first, None));
        assert_eq!(tabs(&groups), [vec![2, 3, 1]]);
        assert_eq!(groups.focused().active(), Some(doc(1)));

        groups.split_with(SplitAxis::Right, doc(3));
        let second = groups.focused().id();
        assert!(groups.move_tab(first, doc(2), second, Some(doc(3))));
        assert_eq!(tabs(&groups), [vec![3, 1], vec![2, 3]]);
        assert_eq!(groups.focused().active(), Some(doc(2)));
        // A document that is there already keeps one tab.
        assert!(groups.move_tab(first, doc(3), second, None));
        assert_eq!(tabs(&groups), [vec![1], vec![2, 3]]);
        assert!(!groups.move_tab(first, doc(3), second, None), "it is gone");
        // The last tab takes its group along.
        assert!(groups.move_tab(first, doc(1), second, None));
        assert_eq!(tabs(&groups), [vec![2, 3, 1]]);
        assert_eq!(groups.focused().active(), Some(doc(1)));
        assert!(
            !groups.move_tab(first, doc(1), second, None),
            "the group is closed"
        );
    }

    #[test]
    fn pinned_tabs_stay_before_the_others() {
        let mut groups = groups_with(&[1, 2, 3, 4]);
        let first = groups.focused().id();
        groups.pin_tab(first, doc(3), true);
        groups.pin_tab(first, doc(2), true);
        assert_eq!(tabs(&groups), [vec![3, 2, 1, 4]]);

        // Neither kind goes among the other.
        groups.move_tab(first, doc(4), first, Some(doc(3)));
        assert_eq!(tabs(&groups), [vec![3, 2, 4, 1]]);
        groups.move_tab(first, doc(3), first, None);
        assert_eq!(tabs(&groups), [vec![2, 3, 4, 1]]);

        // In another group a tab stays what it is.
        groups.split_with(SplitAxis::Right, doc(4));
        let second = groups.focused().id();
        groups.move_tab(first, doc(3), second, None);
        assert_eq!(tabs(&groups), [vec![2, 4, 1], vec![3, 4]]);
        assert_eq!(groups.focused().pinned_tabs(), [doc(3)]);
        groups.close_group(second);
        assert_eq!(tabs(&groups), [vec![2, 3, 4, 1]]);

        groups.pin_tab(first, doc(2), false);
        assert_eq!(tabs(&groups), [vec![3, 2, 4, 1]]);
        groups.remove_document(doc(3));
        assert!(groups.focused().pinned_tabs().is_empty());
    }

    #[test]
    fn closing_a_group_moves_its_tabs_to_the_other() {
        let mut groups = groups_with(&[1, 2]);
        groups.split_with(SplitAxis::Right, doc(2));
        groups.activate(doc(3));
        let first = groups.groups()[0].id();
        let second = groups.groups()[1].id();

        // The focused group closes: what it had in front stays in front.
        assert!(groups.close_group(second));
        assert_eq!(tabs(&groups), [vec![1, 2, 3]]);
        assert_eq!(groups.focused().active(), Some(doc(3)));
        assert!(!groups.close_group(first), "one group cannot close");

        // A group without the focus closes: the focused one keeps its front tab.
        groups.split_with(SplitAxis::Down, doc(1));
        groups.activate(doc(4));
        let first = groups.groups()[0].id();
        assert!(groups.close_group(first));
        assert_eq!(tabs(&groups), [vec![1, 4, 2, 3]]);
        assert_eq!(groups.focused().active(), Some(doc(4)));
    }

    #[test]
    fn focus_moves_only_to_an_open_group() {
        let mut groups = groups_with(&[1]);
        let first = groups.groups()[0].id();
        assert!(!groups.focus(first));
        groups.split_with(SplitAxis::Right, doc(1));
        assert!(groups.focus(first));
        assert!(!groups.focus(first));
        let second = groups.groups()[1].id();
        groups.close_group(second);
        assert!(!groups.focus(second));
    }

    #[test]
    fn each_group_keeps_a_least_share() {
        let mut groups = groups_with(&[1]);
        assert!(!groups.resize_focused(true), "one group has the whole area");
        groups.split_with(SplitAxis::Right, doc(1));
        assert!(groups.resize_focused(true));
        assert_eq!(groups.split(), Some((SplitAxis::Right, 0.4)));
        for _ in 0..10 {
            groups.resize_focused(true);
        }
        assert_eq!(groups.split(), Some((SplitAxis::Right, MIN_SHARE)));
        assert!(!groups.resize_focused(true));
        groups.focus(groups.groups()[0].id());
        assert!(
            !groups.resize_focused(false),
            "the first group is at its least"
        );
        assert!(groups.resize_focused(true));
        assert!(groups.set_share(2.));
        assert_eq!(groups.split(), Some((SplitAxis::Right, 1. - MIN_SHARE)));
        assert!(!groups.set_share(f32::NAN));
    }

    /// Saves the documents with these ids, as closing them together does. One from 90 on
    /// cannot be opened again.
    fn saved(groups: &EditorGroups, ids: &[u64]) -> SavedTabs {
        let closes = |id: DocumentId| ids.contains(&id.0);
        let ids: Vec<_> = ids.iter().filter(|id| **id < 90).collect();
        let documents = ids.iter().map(|id| PersistedDocument {
            kind: "test.file".into(),
            resource: id.to_string(),
            opened_paths: Vec::new(),
            state: None,
        });
        let position = |id: DocumentId| ids.iter().position(|it| **it == id.0);
        groups.save(documents.collect(), position, closes)
    }

    #[test]
    fn a_window_gets_its_groups_back() {
        let mut groups = groups_with(&[1, 2, 3]);
        groups.split_with(SplitAxis::Down, doc(4));
        groups.set_share(0.3);
        let first = groups.groups()[0].id();
        groups.pin_tab(first, doc(3), true);
        groups.groups[0].show(doc(1));
        let saved = saved(&groups, &[3, 1, 2, 4]);

        let mut restored = EditorGroups::default();
        let ids = [Some(doc(13)), Some(doc(11)), None, Some(doc(14))];
        restored.reopen(&saved, &ids);
        assert_eq!(tabs(&restored), [vec![13, 11], vec![14]]);
        assert_eq!(restored.groups()[0].pinned_tabs(), [doc(13)]);
        assert_eq!(restored.groups()[0].active(), Some(doc(11)));
        assert_eq!(restored.split(), Some((SplitAxis::Down, 0.3)));
        assert_eq!(restored.focused().active(), Some(doc(14)));

        // A group whose documents are all gone does not come back.
        let mut restored = EditorGroups::default();
        restored.reopen(&saved, &[Some(doc(13)), None, None, None]);
        assert_eq!(tabs(&restored), [vec![13]]);
        assert_eq!(restored.focused().active(), Some(doc(13)));
    }

    /// Closes the documents `ids` together and opens them again.
    fn close_and_reopen(groups: &mut EditorGroups, ids: &[u64]) {
        let saved = saved(groups, ids);
        for id in ids {
            groups.remove_document(doc(*id));
        }
        let opened = saved.documents.iter();
        let ids: Vec<_> = opened
            .map(|it| Some(doc(it.resource.parse().unwrap())))
            .collect();
        groups.reopen(&saved, &ids);
    }

    #[test]
    fn a_group_comes_back_without_the_tab_that_cannot_be_opened_again() {
        // The file 9 stays open.
        let mut groups = groups_with(&[9]);
        groups.split_with(SplitAxis::Right, doc(1));
        groups.activate(doc(90));
        close_and_reopen(&mut groups, &[1, 90]);
        assert_eq!(tabs(&groups), [[9], [1]]);

        // Both groups have files, and the first one closes.
        let mut groups = groups_with(&[90, 1]);
        groups.split_with(SplitAxis::Right, doc(9));
        groups.activate(doc(2));
        close_and_reopen(&mut groups, &[90, 1, 2]);
        assert_eq!(tabs(&groups), [vec![1], vec![9, 2]]);
    }

    #[test]
    fn tabs_closed_together_come_back_beside_the_others() {
        // The ones from 10 on belong together.
        let mut groups = groups_with(&[10, 1, 11, 2]);
        groups.split_with(SplitAxis::Right, doc(12));
        groups.activate(doc(3));
        let first = groups.groups()[0].id();
        groups.pin_tab(first, doc(11), true);
        groups.pin_tab(first, doc(2), true);
        assert_eq!(tabs(&groups), [vec![11, 2, 10, 1], vec![12, 3]]);
        groups.groups[0].show(doc(10));
        close_and_reopen(&mut groups, &[11, 10, 12]);
        assert_eq!(tabs(&groups), [vec![2, 11, 1, 10], vec![3, 12]]);
        assert_eq!(groups.groups()[0].pinned_tabs(), [doc(2), doc(11)]);
        assert_eq!(groups.groups()[0].active(), Some(doc(10)));
        assert_eq!(groups.focused().active(), Some(doc(12)));
    }

    #[test]
    fn a_group_that_closed_with_its_tabs_opens_on_the_same_side() {
        for closed in [[1, 2], [3, 4]] {
            let mut groups = groups_with(&[1, 2]);
            groups.split_with(SplitAxis::Right, doc(3));
            groups.activate(doc(4));
            groups.set_share(0.4);
            close_and_reopen(&mut groups, &closed);
            assert_eq!(tabs(&groups), [vec![1, 2], vec![3, 4]]);
            assert_eq!(groups.split(), Some((SplitAxis::Right, 0.4)));
            assert_eq!(groups.focused().active(), Some(doc(closed[1])));
            // Without the others, one group is enough.
            let saved = saved(&groups, &closed);
            let mut alone = EditorGroups::default();
            alone.reopen(&saved, &closed.map(|id| Some(doc(id))));
            assert_eq!(tabs(&alone), [closed.to_vec()]);
        }
    }

    #[test]
    fn axes_have_names() {
        assert_eq!(SplitAxis::Right.as_str(), "right");
        assert_eq!(SplitAxis::Down.as_str(), "down");
    }
}
