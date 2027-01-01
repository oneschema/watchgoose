// SPDX-License-Identifier: MPL-2.0

use super::{
    builds::Build,
    disk::MADE,
    interest::Interest,
    steps::{Pick, TriggerStep},
    world::World,
};
use crate::{registry::testing::block, value::Value};
use std::slice;

impl World {
    pub(super) fn trigger(&mut self, step: TriggerStep) {
        let names: Vec<&'static str> = self.builds.keys().copied().collect();
        let name_of = |pick: Pick| Some(names[pick.of(names.len())?]);
        match step {
            TriggerStep::Set { name, interest, fails, is_held } => {
                let dir = self.dirs_of_builds.join(self.now.0.to_string());
                // <llm-prose>
                // As in Watchman, a trigger has no `case_sensitive` option.
                // </llm-prose>
                let interest = Interest { ignores_case: false, ..interest };
                let mut build = Build::new(name, dir, interest, fails);
                if is_held {
                    build.hold();
                }
                let answer = self.command("trigger", slice::from_ref(&build.definition));
                let old = self.builds.insert(name, build);
                let disposition = if old.is_some() { "replaced" } else { "created" };
                assert_eq!(answer["disposition"], Value::text(disposition));
                self.old_builds.extend(old.map(|old| (old.starts(), old)));
            }
            TriggerStep::SetAgain(pick) => {
                let Some(name) = name_of(pick) else { return };
                let definition = self.builds[name].definition.clone();
                let answer = self.command("trigger", &[definition]);
                assert_eq!(answer["disposition"], Value::text("already_defined"));
            }
            TriggerStep::Delete(pick) => {
                let Some(name) = name_of(pick) else { return };
                let answer = self.command("trigger-del", &[Value::text(name)]);
                assert_eq!(answer["deleted"], Value::Bool(true));
                let old = self.builds.remove(name).expect("it was just picked");
                self.old_builds.push((old.starts(), old));
            }
            TriggerStep::Hold(pick) => {
                let Some(name) = name_of(pick) else { return };
                self.builds.get_mut(name).expect("it was just picked").hold();
            }
            TriggerStep::Release(pick) => {
                let Some(name) = name_of(pick) else { return };
                self.builds.get_mut(name).expect("it was just picked").release();
            }
            TriggerStep::LetWrite(pick) => {
                let Some(name) = name_of(pick) else { return };
                self.may_be_made = true;
                self.builds[name].let_write(&self.root.path().join(MADE));
            }
        }
    }

    pub(super) fn check_builds(&mut self) {
        if self.disk.is_locked() {
            return;
        }
        for build in self.builds.values().filter(|build| !build.is_held()) {
            build.forbid_writes();
        }
        self.wait_for("the commands of the triggers know every file", |world| {
            world.announce();
            world.look();
            let running = world.running_triggers();
            let builds = world.builds.iter().filter(|(_, build)| !build.is_held());
            let running = running
                .into_iter()
                .filter(|name| !world.builds[name.as_str()].is_held())
                .map(|name| format!("{name} is still running"));
            let mistakes = builds.flat_map(|(name, build)| {
                let mistakes = build.mistakes(&world.disk).into_iter();
                mistakes.map(move |mistake| format!("{name}: {mistake}"))
            });
            mistakes.chain(running).collect()
        });
        self.look();
        if self.builds.values().all(|build| !build.is_held()) {
            self.may_be_made = false;
        }
    }

    pub(super) fn running_triggers(&self) -> Vec<String> {
        let roots = block(self.test_root.registry.list());
        let roots = roots.expect("the registry is running").into_iter();
        let triggers = roots.flat_map(|root| root.triggers);
        let running = triggers.filter(|trigger| trigger.activity.running.is_some());
        running.map(|trigger| trigger.spec.name().to_string()).collect()
    }
}
