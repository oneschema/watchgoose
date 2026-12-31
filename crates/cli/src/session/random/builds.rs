// SPDX-License-Identifier: MPL-2.0

use super::{
    disk::{Disk, Entry, TreePath},
    interest::{Expected, Interest},
};
use crate::value::Value;
use rustix::fs::{CWD, Mode, mkfifoat};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

const SCRIPT: &str = r#"
exec 2>/dev/null
echo "start $$ $WATCHMAN_SINCE" >> "$0/log"
while IFS= read -r name; do
    text=
    if [ -L "$name" ]; then kind=l
    elif [ -d "$name" ]; then kind=d
    elif [ -f "$name" ]; then kind=f; read -r text < "$name"
    else kind=gone
    fi
    echo "saw $$ $kind $name $text" >> "$0/log"
done
if [ -p "$0/hold" ]; then read -r _ < "$0/hold"; fi
if [ -e "$0/writes" ] && mv "$0/writes" "$0/claimed"; then
    read -r made < "$0/claimed"
    echo "$$" > "$made"
fi
echo "end $$" >> "$0/log"
exit "$1"
"#;

#[derive(Debug)]
pub(super) struct Build {
    pub(super) interest: Interest,
    pub(super) definition: Value,
    dir: PathBuf,
    hold: Option<File>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    kind: String,
    text: String,
}

#[derive(Debug, Default)]
struct Run {
    pid: String,
    is_first: bool,
    seen: Vec<(TreePath, Seen)>,
    has_ended: bool,
}

impl Build {
    pub(super) fn new(name: &str, dir: PathBuf, interest: Interest, fails: bool) -> Self {
        fs::create_dir(&dir).expect("directory created");
        let mut definition = interest.filter();
        definition.remove("case_sensitive");
        let command = [
            Value::text("sh"),
            Value::text("-c"),
            Value::text(SCRIPT),
            Value::path(&dir),
            Value::text(if fails { "1" } else { "0" }),
        ];
        definition.insert("name".to_owned(), Value::text(name));
        definition.insert("command".to_owned(), Value::Array(command.to_vec()));
        definition.insert("stdin".to_owned(), Value::text("NAME_PER_LINE"));
        Self { interest, definition: Value::Object(definition), dir, hold: None }
    }

    pub(super) fn hold(&mut self) {
        if self.hold.is_none() {
            let path = self.dir.join("hold");
            mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).expect("pipe created");
            let pipe = OpenOptions::new().read(true).write(true).open(path);
            self.hold = Some(pipe.expect("the pipe can be opened"));
        }
    }

    pub(super) fn release(&mut self) {
        if let Some(pipe) = self.hold.take() {
            // <llm-prose>
            // Removing the pipe before closing it prevents a command from opening it
            // afterward and waiting forever.
            // </llm-prose>
            fs::remove_file(self.dir.join("hold")).expect("pipe removed");
            drop(pipe);
        }
    }

    pub(super) fn is_held(&self) -> bool {
        self.hold.is_some()
    }

    pub(super) fn let_write(&self, path: &Path) {
        let text = format!("{}\n", path.display());
        let new = self.dir.join("new-writes");
        fs::write(&new, text).expect("file written");
        fs::rename(new, self.dir.join("writes")).expect("file renamed");
    }

    pub(super) fn forbid_writes(&self) {
        let _ = fs::remove_file(self.dir.join("writes"));
    }

    pub(super) fn starts(&self) -> usize {
        self.runs().len()
    }

    fn runs(&self) -> Vec<Run> {
        let log = fs::read_to_string(self.dir.join("log")).unwrap_or_default();
        let mut runs: Vec<Run> = Vec::new();
        for line in log.split_inclusive('\n').filter_map(|line| line.strip_suffix('\n')) {
            let mut words = line.splitn(5, ' ');
            let what = words.next().expect("a line has words");
            let pid = words.next().expect("a line has a process ID").to_owned();
            if what == "start" {
                let is_first = words.next() == Some("");
                runs.push(Run { pid, is_first, ..Run::default() });
                continue;
            }
            let run = runs.last_mut().expect("a command starts first");
            assert_eq!(run.pid, pid, "only one command runs at a time: {log}");
            if what == "end" {
                run.has_ended = true;
                continue;
            }
            let mut next = || words.next().expect("the line is complete").to_owned();
            let kind = next();
            let name = TreePath::new(&next());
            run.seen.push((name, Seen { kind, text: next() }));
        }
        runs
    }

    pub(super) fn mistakes(&self, disk: &Disk) -> Vec<String> {
        let runs = self.runs();
        let mut files = BTreeMap::new();
        for run in runs.iter().filter(|run| run.has_ended) {
            if run.is_first {
                files.clear();
            }
            files.extend(run.seen.iter().cloned());
        }
        let expected = self.interest.files_on(disk);
        let mut mistakes = Vec::new();
        for (name, Expected { path, entry, .. }) in &expected {
            let text = match entry {
                Entry::File { contents } => contents.trim_end(),
                Entry::Dir | Entry::Symlink => "",
            };
            let kind = entry.letter().to_owned();
            let now = Seen { kind, text: text.to_owned() };
            match files.get(name) {
                // <llm-prose>
                // A write through another hard link can leave metadata unchanged, in
                // which case the trigger hears about it late.
                // </llm-prose>
                Some(seen) if disk.is_linked(path) && seen.kind == now.kind => {}
                Some(seen) if *seen == now => {}
                seen => mistakes.push(format!("{name} is {now:?}, not {seen:?}")),
            }
        }
        // <llm-prose>
        // Unless the expression checks only names, a trigger may never hear that a file
        // stopped matching. Because it never runs without files, it may also not hear
        // that the last file is gone.
        // </llm-prose>
        if self.interest.term.is_about_names() && !expected.is_empty() {
            for (name, seen) in &files {
                // <llm-prose>
                // We check only files in the root. Deeper down, a command can see a file
                // that comes and goes in a new directory, while the daemon reports only
                // the directory (see "Known limits" in `docs/design.md`).
                // </llm-prose>
                let is_in_root = self.interest.path_of(name).parent().is_none();
                if is_in_root && seen.kind != "gone" && !expected.contains_key(name) {
                    mistakes.push(format!("{name} is gone, and the last command had it"));
                }
            }
        }
        if !mistakes.is_empty() {
            mistakes.push(format!("{runs:#?}"));
        }
        mistakes
    }
}
