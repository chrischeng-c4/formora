//! Stops the writes of a save where a test says so. Only the tests of this crate have this
//! module: the binary cannot do it.
//!
//! The code that writes a project calls [`reach`] immediately before each step on the disk.
//! It calls it a second time for a write, after half of the bytes.
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    CreateFolder,
    /// The bytes of a file, under the name that is written.
    Write,
    SyncFile,
    SyncFolder,
    /// With the new name.
    Rename,
    /// A file or a folder.
    Remove,
}

#[derive(Default)]
struct State {
    /// The number of the step that fails, from 0.
    fails: Option<usize>,
    /// Whether every later step fails too, as after a loss of power.
    for_good: bool,
    reached: Vec<(Step, PathBuf)>,
}

thread_local! {
    /// Tests run at the same time, and each saves on its own thread.
    static STATE: RefCell<State> = RefCell::default();
}

/// Fails if the test wants the disk to stop here.
pub fn reach(step: Step, path: &Path) -> io::Result<()> {
    STATE.with_borrow_mut(|state| {
        let number = state.reached.len();
        state.reached.push((step, path.into()));
        let stops = state
            .fails
            .is_some_and(|fails| number == fails || (state.for_good && number > fails));
        if stops {
            return Err(io::Error::other("the test stops the disk"));
        }
        Ok(())
    })
}

/// The result, and every step that was reached.
fn watch<T>(
    fails: Option<usize>,
    for_good: bool,
    run: impl FnOnce() -> T,
) -> (T, Vec<(Step, PathBuf)>) {
    let state = State {
        fails,
        for_good,
        reached: Vec::new(),
    };
    STATE.set(state);
    let result = run();
    (result, STATE.take().reached)
}

pub fn trace<T>(run: impl FnOnce() -> T) -> (T, Vec<(Step, PathBuf)>) {
    watch(None, false, run)
}

/// The power goes at the step `number`: it and all later steps fail. Also tells whether the
/// run came that far.
pub fn crash_at<T>(number: usize, run: impl FnOnce() -> T) -> (T, bool) {
    let (result, reached) = watch(Some(number), true, run);
    (result, reached.len() > number)
}

/// Only the step `number` fails, as when a disk is full for a moment.
pub fn fail_at<T>(number: usize, run: impl FnOnce() -> T) -> (T, bool) {
    let (result, reached) = watch(Some(number), false, run);
    (result, reached.len() > number)
}

#[test]
fn a_crash_stops_every_later_step_and_a_failure_only_one() {
    let steps = [
        Step::CreateFolder,
        Step::Write,
        Step::SyncFile,
        Step::Rename,
        Step::SyncFolder,
        Step::Remove,
    ];
    let run = || steps.map(|step| reach(step, Path::new("a")).is_ok());
    assert_eq!(
        crash_at(4, run),
        ([true, true, true, true, false, false], true)
    );
    assert_eq!(
        fail_at(4, run),
        ([true, true, true, true, false, true], true)
    );
    assert_eq!(crash_at(6, run), ([true; 6], false));
    let (done, reached) = trace(run);
    assert_eq!(done, [true; 6]);
    assert_eq!(reached, steps.map(|step| (step, PathBuf::from("a"))));
}
