// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::CommandError,
    glob::{Glob, GlobText},
    query::generators::Depth,
    search::{Search, imp::Reason},
};
use gander::{
    FileKind, PathRef, RelPath,
    view::{View, Which},
};
use std::collections::BTreeMap;

pub(super) const MAX_BATCH_LEN: usize = 64 * 1024;

impl<'a> Search<'a> {
    // <llm-prose>
    /// Visits files selected by `path` generators, from each generator's path (its
    /// _start_) down to its depth.
    ///
    /// - A file start selects that file.
    /// - A directory start selects its contents, not itself.
    ///
    /// Every file is visited at most once even with nested starts, so a few nested starts
    /// can't make the search take very long.
    // </llm-prose>
    pub(in crate::search) fn look_below(
        &mut self,
        view: &View,
        starts: &BTreeMap<RelPath, Depth>,
    ) -> Result<(), CommandError> {
        let which = if self.is_fresh() { Which::Existing } else { Which::Everything };
        let mut starts = starts.iter().peekable();
        while let Some((outermost, depth)) = starts.next() {
            let mut enclosing = vec![EnclosingStart::new(outermost, *depth, None)];
            let mut files = view.files(outermost, which);
            while let Some((path, file)) = files.next() {
                self.check()?;
                // <llm-prose>
                // `enclosing` tracks starts at or above `path`, outermost first. Both
                // `starts` and `files` are in path order, with directories before their
                // contents, so taking every start up to `path` finds them all.
                // </llm-prose>
                while let Some((start, depth)) =
                    starts.next_if(|(start, _)| PathRef::from(*start) <= path)
                {
                    enclosing.retain(|outer| start.is_at_or_below(outer.path));
                    let outer = enclosing.last().map(|outer| outer.lists_through);
                    enclosing.push(EnclosingStart::new(start, *depth, outer));
                }
                while enclosing.pop_if(|start| !path.is_at_or_below(start.path)).is_some()
                {
                }
                let Some(start) = enclosing.last() else { continue };
                let is_dir_start = PathRef::from(start.path) == path
                    && file.kind() == Some(FileKind::Dir);
                let listing =
                    if is_dir_start { enclosing.iter().nth_back(1) } else { Some(start) };
                if listing.is_some_and(|start| Level::of(path) <= start.lists_through) {
                    self.visit(path, file, Reason::Chosen)?;
                }
                let mut has_start_below = || {
                    starts
                        .peek()
                        .is_some_and(|(next, _)| next.is_at_or_below(&path.to_path()))
                };
                if Level::of(path) >= start.lists_through && !has_start_below() {
                    files.skip_contents();
                }
            }
        }
        Ok(())
    }

    pub(in crate::search) fn look_for_globs(
        &mut self,
        view: &View,
        globs: &'a [GlobText],
    ) -> Result<(), CommandError> {
        let relative_root = self.query.relative_root();
        let is_dir = relative_root.is_root()
            || view
                .file(relative_root)
                .is_some_and(|file| file.exists() && file.kind() == Some(FileKind::Dir));
        if !is_dir {
            return if self.is_fresh() {
                Err(CommandError::query_exec(format!(
                    "glob_generator could not resolve {relative_root}, check your \
                     relative_root parameter!",
                )))
            } else {
                // <llm-prose>
                // `relative_root` may have been a directory at the client's clock, so
                // this isn't an error. `look` already visited its files so the client
                // hears they're gone.
                // </llm-prose>
                Ok(())
            };
        }
        // <llm-prose>
        // Clients such as build systems send thousands of single-file globs, so matching
        // every glob against every file would be far too slow.
        // </llm-prose>
        let mut by_start: BTreeMap<RelPath, Vec<&GlobText>> = BTreeMap::new();
        for glob in globs {
            let Some(start) = glob.search_start() else { continue };
            by_start.entry(relative_root.join_path(start)).or_default().push(glob);
        }
        for (start, globs) in by_start {
            let mut left = globs.as_slice();
            while !left.is_empty() {
                let mut len = 0;
                let fitting = left.iter().take_while(|glob| {
                    len += glob.len();
                    len <= MAX_BATCH_LEN
                });
                let (batch, rest) = left.split_at(fitting.count().max(1));
                left = rest;
                self.look_for_batch(view, &start, batch)?;
            }
        }
        Ok(())
    }

    fn look_for_batch(
        &mut self,
        view: &View,
        start: &RelPath,
        batch: &[&GlobText],
    ) -> Result<(), CommandError> {
        self.caller.check()?;
        let globs = batch.iter().map(|glob| glob.compile());
        let globs: Result<Vec<_>, _> = globs.collect();
        let mut globs = globs.map_err(CommandError::query_exec)?;
        let max_names = globs
            .iter()
            .map(Glob::max_names)
            .try_fold(0, |max: usize, names| Some(max.max(names?)));
        let mut files = view.files(start, Which::Existing);
        while let Some((path, file)) = files.next() {
            self.check()?;
            let Some(name) = self.query.name_of(path) else { continue };
            let names = name.as_bytes().split(|byte| *byte == b'/').count();
            for glob in &mut globs {
                if glob.matches(name.as_bytes(), &self.automata.limits)? {
                    self.visit(path, file, Reason::Chosen)?;
                    break;
                }
            }
            if max_names.is_some_and(|max| names >= max) {
                files.skip_contents();
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct EnclosingStart<'a> {
    path: &'a RelPath,
    // <llm-prose>
    /// Deepest level selected by this start or any enclosing start above it.
    // </llm-prose>
    lists_through: Level,
}

impl<'a> EnclosingStart<'a> {
    fn new(path: &'a RelPath, depth: Depth, outer: Option<Level>) -> Self {
        let own = depth.last_level_below(Level::of(path.into()));
        let lists_through = outer.map_or(own, |outer| outer.max(own));
        Self { path, lists_through }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Level(pub(super) usize);

impl Level {
    pub(super) fn of(path: PathRef<'_>) -> Self {
        Self(path.components().count())
    }
}

impl Depth {
    fn last_level_below(self, start: Level) -> Level {
        match self {
            Self::Levels(limit) => Level(start.0.saturating_add(limit).saturating_add(1)),
            Self::Unlimited => Level(usize::MAX),
        }
    }
}
