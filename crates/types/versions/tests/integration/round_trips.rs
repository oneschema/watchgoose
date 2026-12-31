// SPDX-License-Identifier: MPL-2.0

use hegel::{TestCase, generators as gs};
use serde::{Serialize, de::DeserializeOwned};
use watchy_types_versions::v1::paths::PathBytes;

fn through_bser<T: Serialize + DeserializeOwned>(value: &T) -> T {
    let bytes = serde_bser::ser::serialize(Vec::new(), value).expect("it is BSER");
    serde_bser::from_slice(&bytes).expect("the message is valid")
}

fn through_json<T: Serialize + DeserializeOwned>(value: &T) -> T {
    let text = serde_json::to_string(value).expect("it is JSON");
    serde_json::from_str(&text).expect("the message is valid")
}

#[hegel::test]
fn bser_keeps_every_byte_of_a_path(tc: TestCase) {
    let path = PathBytes(tc.draw(gs::binary().max_size(40)));
    assert_eq!(through_bser(&path), path);
}

#[hegel::test]
fn json_keeps_every_path_that_is_utf8(tc: TestCase) {
    let path = PathBytes(tc.draw(gs::text().max_size(40)).into_bytes());
    assert_eq!(through_json(&path), path);
}
