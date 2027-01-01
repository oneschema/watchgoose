// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{Watched, WorkingCopy};
use watchgoose_scm::{Repository, Revision, ScmError};

fn committed() -> WorkingCopy {
    let copy = WorkingCopy::git();
    copy.write("a", "a");
    copy.commit("one");
    copy
}

#[test]
fn a_comparer_rejects_what_is_from_another_watch() {
    let copy = committed();
    let watched = Watched::new(&copy.top);
    let again = Watched::new(&copy.top);
    let commit = watched.merge_base("main").expect("there is a merge base");
    let own = watched.repository().expect("the root is in a repository");
    let other = again.repository().expect("the root is in a repository");
    watched.sync();
    again.sync();
    for (view, repository) in [(watched.view(), &other), (again.view(), &own)] {
        let compared = watched.compare_with(view, repository, &commit);
        let error = compared.expect_err("one of them is from another watch");
        assert!(
            matches!(&error, ScmError::OtherWatch { root } if *root == copy.top),
            "{error}"
        );
    }
    watched
        .compare_with(watched.view(), &own, &commit)
        .expect("both are from this watch");
}

#[test]
fn a_runtime_that_has_shut_down_is_an_error() {
    let copy = committed();
    let watched = Watched::new(&copy.top);
    let repository = watched.repository().expect("the root is in a repository");
    let commit = watched.merge_base("main").expect("there is a merge base");
    let view = watched.view();
    let main = Revision::new("main").expect("the name is valid");
    let (stopped, root, mut comparer) = watched.shut_down();
    let errors = [
        stopped.block_on(Repository::find(&root)).map(drop),
        stopped.block_on(repository.merge_base(&main)).map(drop),
        stopped.block_on(comparer.compare(view, &repository, &commit)).map(drop),
    ];
    for error in errors {
        assert!(matches!(error, Err(ScmError::Stopped)), "{error:?}");
    }
}
