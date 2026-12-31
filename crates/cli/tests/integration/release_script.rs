// SPDX-License-Identifier: MPL-2.0

use std::{
    fs,
    process::{Command, Output},
};
use tempfile::TempDir;

const FAMILIES: &str = r#"
[[family]]
name = "files"
tests = ['^files ']
systems = ["linux"]

[[family]]
name = "jj"
tests = ['^scm jj::']
systems = ["linux"]

[[family]]
name = "elsewhere"
tests = ['^windows ']
systems = ["windows"]
"#;

const RAN: &str = "<system-out>running 1 test</system-out>";
const SKIPPED: &str = "<system-out>running 1 test\nskipped: no jj\n</system-out>";
const SKIPPED_BY_NEXTEST: &str = "<skipped/>";
const SKIPPED_WITH_REASON: &str = "<skipped message=\"it is ignored\"/>";

fn report(families: &str, cases: &str) -> Output {
    let dir = TempDir::new().expect("directory created");
    let families_file = dir.path().join("families.toml");
    fs::write(&families_file, families).expect("file written");
    let junit = dir.path().join("junit.xml");
    let report = format!(
        "<testsuites>\
         <testsuite name=\"files\"><testcase name=\"one\">{RAN}</testcase></testsuite>\
         <testsuite name=\"scm\">{cases}</testsuite>\
         </testsuites>"
    );
    fs::write(&junit, report).expect("file written");
    Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/release-tests/run.py"))
        .arg("--report")
        .args([&families_file, &junit])
        .output()
        .expect("python3 is installed")
}

#[test]
fn a_release_needs_a_test_of_each_family() {
    for (jj_tests, expected, is_success) in [
        (
            &[RAN, SKIPPED][..],
            "files: 1 tests ran, 0 were skipped\n\
             jj: 1 tests ran, 1 were skipped\n\
             skipped: scm jj::1: no jj\n\
             2 tests ran, 1 were skipped\n",
            true,
        ),
        (
            &[SKIPPED],
            "files: 1 tests ran, 0 were skipped\n\
             jj: 0 tests ran, 1 were skipped\n\
             skipped: scm jj::0: no jj\n\
             1 tests ran, 1 were skipped\n\
             error: no test ran for: jj\n",
            false,
        ),
        (
            &[SKIPPED_BY_NEXTEST, SKIPPED_WITH_REASON],
            "files: 1 tests ran, 0 were skipped\n\
             jj: 0 tests ran, 2 were skipped\n\
             skipped: scm jj::0: nextest gave no reason\n\
             skipped: scm jj::1: it is ignored\n\
             1 tests ran, 2 were skipped\n\
             error: no test ran for: jj\n",
            false,
        ),
        (
            &[],
            "files: 1 tests ran, 0 were skipped\n\
             jj: 0 tests ran, 0 were skipped\n\
             1 tests ran, 0 were skipped\n\
             error: no test ran for: jj\n\
             error: no test of jj matches ^scm jj::\n",
            false,
        ),
    ] {
        let cases = jj_tests.iter().enumerate();
        let cases = cases.map(|(index, output)| {
            format!("<testcase name=\"jj::{index}\">{output}</testcase>")
        });
        let output = report(FAMILIES, &cases.collect::<String>());
        let printed = String::from_utf8(output.stdout).expect("it is UTF-8");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(printed.trim_start(), expected, "{stderr}");
        assert_eq!(output.status.success(), is_success, "{stderr}");
    }
}

#[test]
fn each_regex_needs_a_test() {
    let families = FAMILIES.replace("'^scm jj::'", "'^scm jj::', '^renamed '");
    let output = report(&families, &format!("<testcase name=\"jj::0\">{RAN}</testcase>"));
    let printed = String::from_utf8(output.stdout).expect("it is UTF-8");
    let expected =
        "2 tests ran, 0 were skipped\nerror: no test of jj matches ^renamed \n";
    assert!(printed.ends_with(expected), "{printed}");
    assert!(!output.status.success());
}
