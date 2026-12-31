// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
/// This enum is uninhabited because Windows has nothing Tokio can wait on.
// </llm-prose>
#[derive(Clone, Debug)]
pub enum EventSource {}
