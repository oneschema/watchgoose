// SPDX-License-Identifier: MPL-2.0

use super::imp::{TestTrigger, files_named};
use crate::{
    registry::testing::{block, wait_until},
    trigger::actor::UNDISTURBED,
    value::Value,
};
use rustix::fs::{CWD, Mode, mkfifoat};
use std::{collections::BTreeSet, fs, time::Instant};

const HOLDING: &str = "if [ -p \"$0.hold\" ]; then : > \"$0.held\"; read _ < \"$0.hold\"; fi; \
                       { echo \"$WATCHMAN_SINCE\"; echo \"$WATCHMAN_CLOCK\"; \
                       echo \"$WATCHGOOSE_WARNING\"; cat; } > \"$0\"";

impl TestTrigger {
    fn holding() -> Self {
        Self::with_script(HOLDING, |_| ["suffix", "c"].map(Value::text).to_vec())
    }

    fn hold(&self, holds: bool) {
        let hold = self.output.with_extension("hold");
        if holds {
            mkfifoat(CWD, &hold, Mode::RUSR | Mode::WUSR).expect("pipe created");
        } else {
            fs::remove_file(hold).expect("file removed");
        }
    }

    fn start_and_hold(&mut self) {
        self.evaluate_when_ready();
        let held = self.output.with_extension("held");
        wait_until("the command holds", || held.exists());
        fs::remove_file(held).expect("file removed");
        assert!(self.running_command().is_some(), "it still runs");
    }

    fn release(&mut self) -> BTreeSet<String> {
        let hold = self.output.with_extension("hold");
        fs::write(hold, "\n").expect("the command reads the pipe");
        let run = self.wait_for_exit();
        assert_eq!(self.running_command(), None);
        run.files
    }

    fn change_while_undisturbed(&mut self, name: &str) {
        let command = self.running_command();
        self.write(name);
        block(self.actor.evaluate());
        assert_eq!(self.running_command(), command, "it goes on");
        assert!(self.actor.must_look_again);
        let until = self.actor.undisturbed_until.expect("the last command was stopped");
        assert_eq!(self.actor.ready_at, Some(until), "it isn't forgotten");
        assert!(until <= Instant::now() + UNDISTURBED);
    }
}

#[test]
fn a_command_gets_the_files_of_the_ones_that_were_interrupted() {
    let mut trigger = TestTrigger::holding();
    trigger.write("a.c");
    let first = trigger.assert_runs("", &["a.c"]);
    trigger.hold(true);
    trigger.write("b.c");
    trigger.start_and_hold();
    trigger.write("c.c");
    trigger.start_and_hold();
    trigger.actor.undisturbed_until = Some(Instant::now());
    trigger.write("d.c");
    trigger.start_and_hold();
    trigger.remove("c.c");
    assert_eq!(trigger.release(), files_named(&["b.c", "c.c", "d.c"]));
    trigger.hold(false);
    trigger.write("a.c");
    let run = trigger.evaluate().expect("the command runs");
    assert_eq!(run.files, files_named(&["a.c", "c.c"]));
    assert_ne!(run.since, first);
}

#[test]
fn a_server_is_restarted_for_each_change() {
    let mut trigger = TestTrigger::holding();
    trigger.hold(true);
    trigger.write("0.c");
    trigger.start_and_hold();
    let mut expected = vec!["0.c"];
    for name in ["1.c", "2.c", "3.c"] {
        trigger.write(name);
        trigger.start_and_hold();
        trigger.actor.undisturbed_until = Some(Instant::now());
        expected.push(name);
    }
    assert_eq!(trigger.release(), files_named(&expected), "the last one has them all");
}

#[test]
fn a_command_that_writes_files_doesnt_interrupt_itself_forever() {
    let mut trigger = TestTrigger::with_script(HOLDING, |_| vec![Value::text("true")]);
    trigger.write("a.c");
    trigger.hold(true);
    trigger.start_and_hold();
    trigger.write("a.o");
    trigger.start_and_hold();
    trigger.change_while_undisturbed("a.o");
    assert_eq!(trigger.release(), files_named(&["a.c", "a.o"]));
    trigger.look_again_after_exit();
    assert_eq!(trigger.release(), files_named(&["a.o"]));
    trigger.look_again_after_exit();
    assert_eq!(trigger.running_command(), None, "nothing is left to do");
}

#[test]
fn every_second_command_ends_while_files_keep_changing() {
    let mut trigger = TestTrigger::holding();
    trigger.hold(true);
    trigger.write("0.c");
    trigger.start_and_hold();
    for round in 0..3 {
        let [first, second] = [1, 2].map(|n| format!("{}.c", round * 2 + n));
        let before = format!("{}.c", round * 2);
        trigger.write(&first);
        trigger.start_and_hold();
        trigger.change_while_undisturbed(&second);
        assert_eq!(trigger.release(), files_named(&[&before, &first]));
        trigger.start_and_hold();
    }
    assert_eq!(trigger.release(), files_named(&["6.c"]));
}

#[test]
fn an_interrupted_first_run_is_a_first_run_again() {
    let mut trigger = TestTrigger::holding();
    trigger.write("a.c");
    trigger.hold(true);
    trigger.start_and_hold();
    trigger.write("other");
    trigger.evaluate_when_ready();
    assert!(trigger.running_command().is_some(), "other files don't interrupt it");
    trigger.hold(false);
    trigger.write("b.c");
    let clock = trigger.assert_runs("", &["a.c", "b.c"]);
    trigger.write("b.c");
    trigger.assert_runs(&clock, &["b.c"]);
}

#[test]
fn an_interrupted_command_starts_again_if_a_deletion_was_forgotten() {
    let mut trigger = TestTrigger::holding();
    trigger.write("a.c");
    trigger.write("b.c");
    trigger.assert_runs("", &["a.c", "b.c"]);
    trigger.hold(true);
    trigger.write("b.c");
    trigger.start_and_hold();
    trigger.hold(false);
    trigger.remove_and_forget("b.c");
    trigger.assert_runs("", &["a.c"]);
}

#[test]
fn a_command_that_fails_by_itself_isnt_given_its_files_again() {
    let script = format!("{HOLDING}; exit 3");
    let mut trigger =
        TestTrigger::with_script(&script, |_| ["suffix", "c"].map(Value::text).to_vec());
    trigger.write("a.c");
    let clock = trigger.assert_runs("", &["a.c"]);
    trigger.write("b.c");
    trigger.assert_runs(&clock, &["b.c"]);
}
