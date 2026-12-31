// SPDX-License-Identifier: MPL-2.0

use watchy_types::units::ProcessId;

pub fn in_parentheses(process: Option<ProcessId>) -> String {
    process.map_or_else(String::new, |process| format!(" (process {process})"))
}
