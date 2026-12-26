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

use crate::shell::DocumentId;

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
        self.axis = axis;
        if self.groups.len() == 1 {
            let id = GroupId(self.next_id);
            self.next_id += 1;
            self.groups.push(EditorGroup::new(id));
            self.share = 0.5;
        }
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

    /// Lets only the tabs in front count as used, once the tabs of the last
    /// session were opened one after another.
    pub(crate) fn forget_use(&mut self) {
        for group in &mut self.groups {
            group.used = group.active.into_iter().collect();
        }
    }

    /// Divides the area again as a saved session left it. `tabs` and `active`
    /// describe the first and the second group. Documents that neither group
    /// lists stay in the first. Nothing changes unless both groups have tabs.
    pub(crate) fn restore_split(
        &mut self,
        axis: SplitAxis,
        share: f32,
        tabs: [Vec<DocumentId>; 2],
        active: [Option<DocumentId>; 2],
        second_focused: bool,
    ) {
        if tabs.iter().any(Vec::is_empty) || self.groups.len() != 1 {
            return;
        }
        let unlisted: Vec<DocumentId> = (self.groups[0].tabs.iter().copied())
            .filter(|document| !tabs.iter().any(|tabs| tabs.contains(document)))
            .collect();
        self.split_with(axis, tabs[1][0]);
        self.set_share(share);
        for (group, (tabs, active)) in self.groups.iter_mut().zip(tabs.into_iter().zip(active)) {
            group.tabs = tabs;
            group.active = active.filter(|active| group.tabs.contains(active));
            group.active = group.active.or(group.tabs.first().copied());
            group.used = group.active.into_iter().collect();
        }
        for document in unlisted {
            self.groups[0].add(document);
        }
        self.focused = usize::from(second_focused);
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

    #[test]
    fn a_saved_split_comes_back_with_its_tabs() {
        let mut groups = groups_with(&[1, 2, 3, 4]);
        groups.restore_split(
            SplitAxis::Down,
            0.3,
            [vec![1, 2].into_iter().map(doc).collect(), vec![doc(3)]],
            [Some(doc(2)), Some(doc(9))],
            true,
        );
        assert_eq!(tabs(&groups), [vec![1, 2, 4], vec![3]]);
        assert_eq!(groups.split(), Some((SplitAxis::Down, 0.3)));
        assert_eq!(groups.groups()[0].active(), Some(doc(2)));
        assert_eq!(groups.focused().active(), Some(doc(3)));

        let mut unsplit = groups_with(&[1]);
        unsplit.restore_split(
            SplitAxis::Down,
            0.3,
            [vec![doc(1)], vec![]],
            [None; 2],
            true,
        );
        assert_eq!(unsplit.split(), None);
    }

    #[test]
    fn axes_have_names() {
        assert_eq!(SplitAxis::Right.as_str(), "right");
        assert_eq!(SplitAxis::Down.as_str(), "down");
    }
}
