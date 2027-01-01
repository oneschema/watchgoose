// SPDX-License-Identifier: MPL-2.0

use super::imp::{flag, parse_rel_path};
use crate::{
    error::CommandError,
    filename::{ClientPath, SuffixSet},
    glob::GlobText,
    value::{Object, Value},
    wildmatch::Options,
};
use gander::RelPath;
use watchgoose_sys::CaseSensitivity;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathGenerator {
    pub path: RelPath,
    pub depth: Depth,
}

impl PathGenerator {
    fn parse(value: &Value) -> Result<Self, CommandError> {
        let invalid = || {
            CommandError::query_parse(
                "expected object with 'path' and 'depth' properties",
            )
        };
        let (path, depth) = match value.as_object() {
            Some(spec) => {
                let depth =
                    spec.get("depth").and_then(Value::as_int).ok_or_else(|| {
                        CommandError::query_parse("path.depth must be an integer")
                    })?;
                let path = spec.get("path").and_then(Value::as_string);
                // <llm-prose>
                // Any negative depth means unlimited, not only `-1`.
                // </llm-prose>
                let depth =
                    usize::try_from(depth).map_or(Depth::Unlimited, Depth::Levels);
                (path.ok_or_else(invalid)?, depth)
            }
            None => (value.as_string().ok_or_else(invalid)?, Depth::Unlimited),
        };
        Ok(Self { path: parse_rel_path("path", &ClientPath::new(path))?, depth })
    }
}

// <llm-prose>
/// The derived `Ord` relies on `Unlimited` coming last, because a search keeps the larger
/// depth when two generators have the same path.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Depth {
    // <llm-prose>
    /// `Levels(0)` includes only direct children of the directory.
    // </llm-prose>
    Levels(usize),
    Unlimited,
}

#[derive(Clone, Debug)]
pub enum NameGenerator {
    Globs(Vec<GlobText>),
    Suffixes(SuffixSet),
}

impl NameGenerator {
    pub(super) fn parse(
        spec: &Object,
        case: CaseSensitivity,
    ) -> Result<Option<Self>, CommandError> {
        match (parse_globs(spec, case)?, parse_suffixes(spec)?) {
            (Some(_), Some(_)) => Err(CommandError::query_parse(
                "'suffix' cannot be used together with the 'glob' generator",
            )),
            (Some(globs), None) => Ok(Some(Self::Globs(globs))),
            (None, Some(suffixes)) => Ok(Some(Self::Suffixes(suffixes))),
            (None, None) => Ok(None),
        }
    }
}

pub(super) fn parse_paths(
    spec: &Object,
) -> Result<Option<Vec<PathGenerator>>, CommandError> {
    let Some(paths) = spec.get("path") else { return Ok(None) };
    let paths = paths
        .as_array()
        .ok_or_else(|| CommandError::query_parse("'path' must be an array"))?;
    paths.iter().map(PathGenerator::parse).collect::<Result<_, _>>().map(Some)
}

fn parse_globs(
    spec: &Object,
    case: CaseSensitivity,
) -> Result<Option<Vec<GlobText>>, CommandError> {
    let Some(globs) = spec.get("glob") else { return Ok(None) };
    let globs = globs
        .as_array()
        .ok_or_else(|| CommandError::query_parse("'glob' must be an array"))?;
    let options = Options {
        case,
        include_dotfiles: flag(spec, "glob_includedotfiles", false)?,
        no_escape: flag(spec, "glob_noescape", false)?,
    };
    let parse = |glob: &Value| {
        let glob = glob
            .as_string()
            .ok_or_else(|| CommandError::query_parse("expected json string object"))?;
        if glob.starts_with(b"/") {
            return Err(CommandError::query_parse(format!(
                "glob `{}` is an absolute path.  All globs must be relative paths!",
                String::from_utf8_lossy(glob)
            )));
        }
        GlobText::new(glob, options).map_err(CommandError::query_parse)
    };
    globs.iter().map(parse).collect::<Result<_, _>>().map(Some)
}

fn parse_suffixes(spec: &Object) -> Result<Option<SuffixSet>, CommandError> {
    let Some(suffixes) = spec.get("suffix") else { return Ok(None) };
    let suffixes = suffixes.as_string_or_list().ok_or_else(|| {
        CommandError::query_parse("'suffix' must be a string or an array of strings")
    })?;
    Ok(Some(SuffixSet::new(&suffixes)))
}
