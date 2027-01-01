// SPDX-License-Identifier: MPL-2.0

use gander::Gander;

// <llm-prose>
/// The tests that call this also run with `Gander::connect_watchgoose` in
/// `watchgoose-cli`'s tests, so they can use only what works in both cases.
// </llm-prose>
pub(crate) async fn gander() -> Gander {
    Gander::new()
}
