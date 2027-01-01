// SPDX-License-Identifier: MPL-2.0

use crate::project_config::{ProjectConfig, ProjectConfigError};
use std::{cmp::Ordering, path::Path, sync::Arc};
use watchgoose_core::{
    path::RelPath,
    store::{HiddenPaths, HiddenPathsId, Visibility},
};

// <llm-prose>
/// Controls which paths a watch leaves out.
///
/// The default is [`Ignore::Project`], so programs watching the same directory agree and
/// can share one watch. To see fewer paths in your results, use
/// [`Query::filter`](crate::Query::filter) instead of [`Ignore::Rules`].
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub enum Ignore {
    // <llm-prose>
    /// Uses the project's `.watchmanconfig`, or the default rules if there is none. The
    /// file is read once when the watch starts (see [`ProjectConfig`]).
    ///
    /// Unusable `ignore_dirs` entries, such as `../a`, are skipped instead of failing the
    /// watch, and [`ProjectConfig::mistakes`] lists them.
    // </llm-prose>
    #[default]
    Project,
    // <llm-prose>
    /// Applies only these rules and doesn't read `.watchmanconfig`.
    // </llm-prose>
    Rules(IgnoreRules),
    // <llm-prose>
    /// Uses a custom function for logic that rules can't express. The function must not
    /// wait for a sync of its own root or hold a handle to this watch (see
    /// [`HiddenPaths::new`]).
    // </llm-prose>
    Function(HiddenPaths),
    // <llm-prose>
    /// Reports every path. This is slow in a large repository because `.git/objects` can
    /// hold more files than the rest of the tree.
    // </llm-prose>
    Nothing,
}

pub(crate) fn only_entries(path: &RelPath) -> Visibility {
    match path.components().count() {
        0 => Visibility::Reported,
        1 => Visibility::ContentsHidden,
        _ => Visibility::HiddenWithContents,
    }
}

// <llm-prose>
/// Records the `Ignore` setting chosen for a root so the roots' task can check whether a
/// later caller asks for the same one.
///
/// For a function, we store only its ID. A function can hold a `Gander`, so keeping the
/// function itself would prevent the task from ever ending.
// </llm-prose>
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IgnoreChoice {
    Project,
    Rules(IgnoreRules),
    Function(HiddenPathsId),
}

impl IgnoreChoice {
    pub(crate) fn new(ignore: &Ignore) -> Self {
        match ignore {
            Ignore::Project => Self::Project,
            Ignore::Rules(rules) => Self::Rules(rules.clone()),
            Ignore::Function(function) => Self::Function(function.id()),
            Ignore::Nothing => Self::Rules(IgnoreRules(Vec::new())),
        }
    }
}

#[derive(Debug)]
pub(crate) struct AppliedIgnore {
    pub(crate) rules: Option<Arc<IgnoreRules>>,
    pub(crate) hidden: Option<HiddenPaths>,
}

impl AppliedIgnore {
    pub(crate) fn new(ignore: Ignore, root: &Path) -> Result<Self, ProjectConfigError> {
        let rules = match ignore {
            Ignore::Project => ProjectConfig::read(root)?.rules,
            Ignore::Rules(rules) => rules,
            Ignore::Nothing => IgnoreRules(Vec::new()),
            Ignore::Function(function) => {
                return Ok(Self { rules: None, hidden: Some(function) });
            }
        };
        let rules = Arc::new(rules);
        let hidden = (!rules.0.is_empty()).then(|| {
            let rules = rules.clone();
            HiddenPaths::new(move |path| rules.visibility(path))
        });
        Ok(Self { rules: Some(rules), hidden })
    }
}

// <llm-prose>
/// Ignore rules represented as plain data, with paths relative to the root.
///
/// Names are compared exactly even on a case-insensitive volume, so a rule must spell
/// each name the way a directory listing shows it.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreRules(pub Vec<IgnoreRule>);

impl IgnoreRules {
    // <llm-prose>
    /// Returns the [`Visibility`] of `path`, or [`Visibility::Reported`] if no rule
    /// applies to it.
    // </llm-prose>
    pub fn visibility(&self, path: &RelPath) -> Visibility {
        self.rule_for(path).map_or(Visibility::Reported, |(_, visibility)| visibility)
    }

    // <llm-prose>
    /// Returns the rule that hides `path` or its contents, along with the resulting
    /// [`Visibility`], or `None` if no rule applies.
    // </llm-prose>
    pub fn rule_for(&self, path: &RelPath) -> Option<(&IgnoreRule, Visibility)> {
        let rules = self.0.iter().map(|rule| (rule, rule.visibility(path)));
        let applying =
            rules.filter(|(_, visibility)| *visibility != Visibility::Reported);
        // <llm-prose>
        // `max_by_key` picks the last element on a tie, so `.rev()` makes ties go to the
        // first matching rule. The daemon relies on this to report the user's rule ahead
        // of an equal project rule.
        // </llm-prose>
        applying.rev().max_by_key(|(rule, visibility)| {
            let hides_path = *visibility == Visibility::HiddenWithContents;
            (hides_path, rule.part == IgnoredPart::Directory)
        })
    }
}

// <llm-prose>
/// A single rule in [`IgnoreRules`].
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreRule {
    // <llm-prose>
    /// The directory's path, relative to the root.
    // </llm-prose>
    pub directory: RelPath,
    pub part: IgnoredPart,
    pub source: IgnoreSource,
}

impl IgnoreRule {
    fn visibility(&self, path: &RelPath) -> Visibility {
        let Some(below) = path.strip_prefix(&self.directory) else {
            return Visibility::Reported;
        };
        let reported_levels = match self.part {
            IgnoredPart::Directory => return Visibility::HiddenWithContents,
            IgnoredPart::Contents => 0,
            IgnoredPart::SubdirectoryContents => 1,
        };
        match below.components().count().cmp(&reported_levels) {
            Ordering::Less => Visibility::Reported,
            Ordering::Equal => Visibility::ContentsHidden,
            Ordering::Greater => Visibility::HiddenWithContents,
        }
    }
}

// <llm-prose>
/// Which part of a directory an [`IgnoreRule`] leaves out.
///
/// The examples on each variant assume rules for `build`, `.jj`, and `.git`.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoredPart {
    // <llm-prose>
    /// Leaves out `build` and everything inside it.
    // </llm-prose>
    Directory,
    // <llm-prose>
    /// Reports `.jj` itself, but nothing inside it.
    // </llm-prose>
    Contents,
    // <llm-prose>
    /// Reports `.git/index.lock` and `.git/objects`, but leaves out `.git/objects/ab`.
    // </llm-prose>
    SubdirectoryContents,
}

// <llm-prose>
/// Where an [`IgnoreRule`] came from.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IgnoreSource {
    // <llm-prose>
    /// Added by the calling program. Use this variant for your own rules.
    // </llm-prose>
    Program,
    // <llm-prose>
    /// From `ignore-dirs` in the user's `config.toml`, read only by the daemon.
    // </llm-prose>
    UserIgnoreDirs,
    // <llm-prose>
    /// From `ignore_dirs` in the project's `.watchmanconfig`.
    // </llm-prose>
    ProjectIgnoreDirs,
    // <llm-prose>
    /// From `ignore_vcs` in the project's `.watchmanconfig`.
    // </llm-prose>
    ProjectIgnoreVcs,
    // <llm-prose>
    /// The built-in `ignore_vcs` default, used when the project doesn't set one.
    // </llm-prose>
    DefaultIgnoreVcs,
    // <llm-prose>
    /// The name of a source sent by a newer daemon that this version doesn't recognize.
    // </llm-prose>
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> RelPath {
        RelPath::new(text.as_bytes()).expect("path is valid")
    }

    #[test]
    fn a_rule_hides_a_part_of_its_directory() {
        let rule = |directory, part| IgnoreRule {
            directory: path(directory),
            part,
            source: IgnoreSource::Program,
        };
        let rules = IgnoreRules(vec![
            rule(".git", IgnoredPart::SubdirectoryContents),
            rule("sub/.jj", IgnoredPart::Contents),
            rule("build", IgnoredPart::Directory),
        ]);
        for (text, expected) in [
            ("", Visibility::Reported),
            ("src/.git/objects/ab", Visibility::Reported),
            (".git", Visibility::Reported),
            (".git/index.lock", Visibility::ContentsHidden),
            (".git/objects", Visibility::ContentsHidden),
            (".git/objects/ab", Visibility::HiddenWithContents),
            ("sub/.jj", Visibility::ContentsHidden),
            ("sub/.jj/repo", Visibility::HiddenWithContents),
            ("build", Visibility::HiddenWithContents),
            ("build/a/b", Visibility::HiddenWithContents),
            ("builda", Visibility::Reported),
            ("Build", Visibility::Reported),
            ("src/build", Visibility::Reported),
        ] {
            assert_eq!(rules.visibility(&path(text)), expected, "{text}");
        }
    }

    #[test]
    fn a_rule_for_a_whole_directory_is_named_first() {
        let rule = |directory, part, source| IgnoreRule {
            directory: path(directory),
            part,
            source,
        };
        let vcs = IgnoreSource::ProjectIgnoreVcs;
        let git = rule(".git", IgnoredPart::SubdirectoryContents, vcs.clone());
        let jj = rule(".git/objects/.jj", IgnoredPart::Contents, vcs);
        let objects = rule(".git/objects", IgnoredPart::Directory, IgnoreSource::Program);
        let project = IgnoreSource::ProjectIgnoreDirs;
        let equal = rule(".git/objects", IgnoredPart::Directory, project);
        let all = vec![git.clone(), jj.clone(), objects.clone(), equal];
        let rules = IgnoreRules(all);
        let hidden = Visibility::HiddenWithContents;
        for (text, expected) in [
            (".git", None),
            (".git/refs", Some((&git, Visibility::ContentsHidden))),
            (".git/objects", Some((&objects, hidden))),
            (".git/objects/.jj/repo", Some((&objects, hidden))),
        ] {
            assert_eq!(rules.rule_for(&path(text)), expected, "{text}");
        }
        let rules = IgnoreRules(vec![git.clone(), jj]);
        let above = rules.rule_for(&path(".git/objects/.jj"));
        assert_eq!(above, Some((&git, hidden)));
    }
}
