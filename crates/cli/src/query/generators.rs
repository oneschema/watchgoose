// SPDX-License-Identifier: MPL-2.0

use super::parse_rel_path;
use crate::{
    error::CommandError,
    filename::ClientPath,
    value::{Object, Value},
};
use watchy::RelPath;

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

pub(super) fn parse_paths(
    spec: &Object,
) -> Result<Option<Vec<PathGenerator>>, CommandError> {
    let Some(paths) = spec.get("path") else { return Ok(None) };
    let paths = paths
        .as_array()
        .ok_or_else(|| CommandError::query_parse("'path' must be an array"))?;
    paths.iter().map(PathGenerator::parse).collect::<Result<_, _>>().map(Some)
}
