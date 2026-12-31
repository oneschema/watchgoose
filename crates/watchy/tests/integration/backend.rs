// SPDX-License-Identifier: MPL-2.0

use watchy::Watchy;

// <llm-prose>
/// The tests that call this also run with `Watchy::connect` in `watchy-cli`'s tests, so
/// they can use only what works in both cases.
// </llm-prose>
pub(crate) async fn watchy() -> Watchy {
    Watchy::new()
}
