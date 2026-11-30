pub trait NavigationAction {
    fn perform(&self) -> usize;
}

pub struct NavigationWorker;
pub struct BackupWorker;

impl NavigationAction for NavigationWorker {
    fn perform(&self) -> usize {
        1
    }
}

impl NavigationAction for BackupWorker {
    fn perform(&self) -> usize {
        2
    }
}

fn navigation_leaf() -> usize {
    3
}

fn navigation_target(worker: NavigationWorker) -> usize {
    worker.perform() + navigation_leaf()
}

pub fn navigation_entry() -> usize {
    navigation_target(NavigationWorker)
}
